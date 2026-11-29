//! Streaming HTTP download with SHA-256 verification and safe, flattened `.zip`
//! extraction into the WinIOS `bin` directory.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{BootstrapError, Result};

/// Refuse downloads larger than this (guards against a misconfigured mirror).
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Refuse archives that decompress to more than this (zip-bomb guard).
pub const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Download `url` into `dest`, hashing while streaming. `on_progress` receives
/// `(downloaded, content_length)` after every chunk. If `expected_sha256` is
/// given and does not match, `dest` is deleted and
/// [`BootstrapError::ChecksumMismatch`] is returned. Returns the lower-case hex
/// SHA-256 of the downloaded bytes.
pub async fn download_to_file<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<String>
where
    F: FnMut(u64, Option<u64>),
{
    let download_err = |detail: String| BootstrapError::Download {
        url: url.to_string(),
        detail,
    };
    let mut resp = client.get(url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(download_err(format!("HTTP {status}")));
    }
    let total = resp.content_length();
    if total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
        return Err(download_err(format!(
            "archive is {} bytes, larger than the {MAX_DOWNLOAD_BYTES}-byte limit",
            total.unwrap_or_default()
        )));
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut file = tokio::fs::File::create(dest).await?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let result: Result<()> = async {
        while let Some(chunk) = resp.chunk().await? {
            downloaded += chunk.len() as u64;
            if downloaded > MAX_DOWNLOAD_BYTES {
                return Err(download_err(format!(
                    "download exceeded the {MAX_DOWNLOAD_BYTES}-byte limit"
                )));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            on_progress(downloaded, total);
        }
        file.flush().await?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(dest).await;
        return Err(e);
    }
    if let Some(t) = total {
        if downloaded != t {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(download_err(format!(
                "truncated download: got {downloaded} of {t} bytes"
            )));
        }
    }

    let actual = hex::encode(hasher.finalize());
    match expected_sha256 {
        Some(expected) if !expected.trim().eq_ignore_ascii_case(&actual) => {
            let _ = tokio::fs::remove_file(dest).await;
            Err(BootstrapError::ChecksumMismatch {
                url: url.to_string(),
                expected: expected.trim().to_ascii_lowercase(),
                actual,
            })
        }
        Some(_) => Ok(actual),
        None => {
            tracing::warn!(%url, sha256 = %actual, "no published checksum; integrity not verified");
            Ok(actual)
        }
    }
}

/// Extract every file of the `.zip` at `archive` directly into `dest_dir`,
/// dropping directory components (so `pkg/bin/tool.exe` lands at
/// `dest_dir/tool.exe`). Entries with unsafe paths (absolute, `..`) are skipped.
/// Blocking — call through [`tokio::task::spawn_blocking`].
pub fn extract_zip_flat(archive: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let archive_err = |e: zip::result::ZipError| BootstrapError::Archive(e.to_string());
    std::fs::create_dir_all(dest_dir)?;
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(io::BufReader::new(file)).map_err(archive_err)?;
    let mut written = Vec::new();
    let mut budget = MAX_EXTRACTED_BYTES;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(archive_err)?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else {
            tracing::warn!(entry = %entry.name(), "skipping zip entry with unsafe path");
            continue;
        };
        let Some(file_name) = name.file_name() else {
            continue;
        };
        if entry.size() > budget {
            return Err(BootstrapError::Archive(format!(
                "archive expands beyond {MAX_EXTRACTED_BYTES} bytes"
            )));
        }
        let out_path = dest_dir.join(file_name);
        let mut out = std::fs::File::create(&out_path)?;
        let copied = io::copy(&mut (&mut entry).take(budget), &mut out)?;
        budget = budget.saturating_sub(copied);
        if written.contains(&out_path) {
            tracing::debug!(path = %out_path.display(), "duplicate file name in archive overwritten");
        } else {
            written.push(out_path);
        }
    }
    Ok(written)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::io::{Cursor, Write};

    /// Build an in-memory zip with the given `(path, contents)` entries.
    pub fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                if name.ends_with('/') {
                    w.add_directory(*name, opts).unwrap();
                } else {
                    w.start_file(*name, opts).unwrap();
                    w.write_all(data).unwrap();
                }
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::make_zip;
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn extract_flattens_and_skips_unsafe_entries() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        let bytes = make_zip(&[
            ("pkg/", b""),
            ("pkg/bin/tool.exe", b"exe"),
            ("pkg/lib.dll", b"dll"),
            ("../evil.exe", b"evil"),
        ]);
        std::fs::write(&archive, bytes).unwrap();
        let out = dir.path().join("bin");
        let files = extract_zip_flat(&archive, &out).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(std::fs::read(out.join("tool.exe")).unwrap(), b"exe");
        assert_eq!(std::fs::read(out.join("lib.dll")).unwrap(), b"dll");
        assert!(!dir.path().join("evil.exe").exists());
        assert!(!out.join("evil.exe").exists());
    }

    #[test]
    fn extract_rejects_non_zip() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        std::fs::write(&archive, b"not a zip").unwrap();
        assert!(matches!(
            extract_zip_flat(&archive, dir.path()),
            Err(BootstrapError::Archive(_))
        ));
    }

    #[tokio::test]
    async fn download_verifies_checksum_and_reports_progress() {
        let server = MockServer::start().await;
        let body = b"hello world".to_vec();
        Mock::given(method("GET"))
            .and(path("/f.zip"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dl").join("f.zip");
        let client = reqwest::Client::new();
        let url = format!("{}/f.zip", server.uri());
        let expected = hex::encode(Sha256::digest(&body));

        let mut last = (0, None);
        let sha = download_to_file(
            &client,
            &url,
            &dest,
            Some(&expected.to_uppercase()),
            |d, t| last = (d, t),
        )
        .await
        .unwrap();
        assert_eq!(sha, expected);
        assert_eq!(last, (11, Some(11)));
        assert_eq!(std::fs::read(&dest).unwrap(), body);

        let err = download_to_file(&client, &url, &dest, Some(&"0".repeat(64)), |_, _| {})
            .await
            .unwrap_err();
        assert!(matches!(err, BootstrapError::ChecksumMismatch { .. }));
        assert!(!dest.exists(), "mismatching download must be deleted");
    }

    #[tokio::test]
    async fn download_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let err = download_to_file(
            &reqwest::Client::new(),
            &format!("{}/missing.zip", server.uri()),
            &dir.path().join("x.zip"),
            None,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
    }
}
