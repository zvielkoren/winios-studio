//! Reading `CFBundleIdentifier` from an `.ipa` (`Payload/<App>.app/Info.plist`).

use std::io::{Cursor, Read, Seek};
use std::path::Path;

use crate::{Result, SignError};

/// Refuse to inflate an `Info.plist` larger than this (zip-bomb guard).
const MAX_INFO_PLIST_BYTES: u64 = 8 * 1024 * 1024;

/// Whether a zip entry name is the main app's `Info.plist`
/// (`Payload/<name>.app/Info.plist` — not a nested framework or extension).
pub fn is_main_info_plist(entry: &str) -> bool {
    let entry = entry.replace('\\', "/");
    let mut parts = entry.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("Payload"), Some(app), Some("Info.plist"), None) if app.ends_with(".app") && app.len() > 4
    )
}

/// Extract `CFBundleIdentifier` from an `Info.plist` (binary or XML).
pub fn bundle_id_from_info_plist(data: &[u8]) -> Result<String> {
    let value = plist::Value::from_reader(Cursor::new(data))
        .map_err(|e| SignError::InvalidIpa(format!("Info.plist is malformed: {e}")))?;
    value
        .as_dictionary()
        .and_then(|d| d.get("CFBundleIdentifier"))
        .and_then(plist::Value::as_string)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| SignError::InvalidIpa("Info.plist has no CFBundleIdentifier".into()))
}

/// Read the bundle id from any seekable `.ipa` source (blocking).
pub fn read_bundle_id_from<R: Read + Seek>(reader: R) -> Result<String> {
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| SignError::InvalidIpa(format!("not a valid zip archive: {e}")))?;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| SignError::InvalidIpa(format!("corrupt zip entry: {e}")))?;
        if !is_main_info_plist(file.name()) {
            continue;
        }
        if file.size() > MAX_INFO_PLIST_BYTES {
            return Err(SignError::InvalidIpa(
                "Info.plist is unreasonably large".into(),
            ));
        }
        let mut buf = Vec::with_capacity(usize::try_from(file.size()).unwrap_or(0));
        (&mut file)
            .take(MAX_INFO_PLIST_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| SignError::InvalidIpa(format!("failed to inflate Info.plist: {e}")))?;
        if buf.len() as u64 > MAX_INFO_PLIST_BYTES {
            return Err(SignError::InvalidIpa(
                "Info.plist is unreasonably large".into(),
            ));
        }
        return bundle_id_from_info_plist(&buf);
    }
    Err(SignError::InvalidIpa(
        "no Payload/*.app/Info.plist found in the ipa".into(),
    ))
}

/// Read the bundle id from an in-memory `.ipa`.
pub fn read_bundle_id_from_bytes(data: &[u8]) -> Result<String> {
    read_bundle_id_from(Cursor::new(data))
}

/// Read the bundle id of the `.ipa` at `path` on the blocking pool.
pub async fn read_bundle_id(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path)
            .map_err(|e| SignError::InvalidIpa(format!("cannot open {}: {e}", path.display())))?;
        read_bundle_id_from(std::io::BufReader::new(file))
    })
    .await
    .map_err(|e| SignError::InvalidIpa(format!("bundle id reader task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_info_plist_detection() {
        assert!(is_main_info_plist("Payload/Runner.app/Info.plist"));
        assert!(!is_main_info_plist(
            "Payload/Runner.app/Frameworks/Flutter.framework/Info.plist"
        ));
        assert!(!is_main_info_plist(
            "Payload/Runner.app/PlugIns/W.appex/Info.plist"
        ));
        assert!(!is_main_info_plist("Payload/.app/Info.plist"));
        assert!(!is_main_info_plist("Other/Runner.app/Info.plist"));
    }
}
