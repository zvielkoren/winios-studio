#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use serde_json::json;
use sha2::{Digest, Sha256};
use winios_core::{UpdateChannel, UpdateConfig};
use winios_updater::{AssetKind, UpdateChecker, UpdateError};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "acme/winios-studio";
const INSTALLER: &str = "WinIOS Studio_0.3.0_x64-setup.exe";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn config(server: &MockServer) -> UpdateConfig {
    UpdateConfig {
        repository: REPO.into(),
        api_base_url: server.uri(),
        ..UpdateConfig::default()
    }
}

fn releases(server: &MockServer, digest: Option<String>) -> serde_json::Value {
    let base = server.uri();
    json!([
        {
            "tag_name": "v0.4.0-beta.1", "name": "0.4.0 beta", "prerelease": true, "draft": false,
            "html_url": format!("{base}/r/0.4.0-beta.1"), "assets": []
        },
        {
            "tag_name": "v0.3.0", "name": "WinIOS Studio 0.3.0", "prerelease": false, "draft": false,
            "body": "## Changes\n- faster builds",
            "html_url": format!("{base}/r/0.3.0"),
            "published_at": "2026-11-01T10:00:00Z",
            "assets": [
                { "name": "WinIOS Studio_0.3.0_x64_en-US.msi", "size": 10,
                  "browser_download_url": format!("{base}/dl/app.msi") },
                { "name": INSTALLER, "size": 13,
                  "browser_download_url": format!("{base}/dl/setup.exe"), "digest": digest },
                { "name": "SHA256SUMS.txt", "size": 200,
                  "browser_download_url": format!("{base}/dl/SHA256SUMS.txt") }
            ]
        },
        {
            "tag_name": "v0.2.0", "prerelease": false, "draft": false,
            "html_url": format!("{base}/r/0.2.0"), "assets": []
        }
    ])
}

async fn mount_releases(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO}/releases")))
        .and(query_param("per_page", "30"))
        .and(header("accept", "application/vnd.github+json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn reports_stable_update_with_preferred_nsis_installer() {
    let server = MockServer::start().await;
    mount_releases(
        &server,
        releases(&server, Some(format!("sha256:{}", "a".repeat(64)))),
    )
    .await;
    let status = UpdateChecker::new(config(&server), "0.1.0")
        .unwrap()
        .check()
        .await
        .unwrap();
    assert!(status.update_available && status.should_prompt());
    let latest = status.latest.unwrap();
    assert_eq!(latest.version, "0.3.0");
    assert_eq!(latest.notes, "## Changes\n- faster builds");
    let inst = latest.installer.unwrap();
    assert_eq!(inst.kind, AssetKind::NsisInstaller);
    assert_eq!(inst.sha256.as_deref(), Some("a".repeat(64).as_str()));
}

#[tokio::test]
async fn up_to_date_and_skipped_and_prerelease_channel() {
    let server = MockServer::start().await;
    mount_releases(&server, releases(&server, None)).await;
    // SHA256SUMS fetched to fill missing digests.
    Mock::given(method("GET"))
        .and(path("/dl/SHA256SUMS.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&server)
        .await;

    let same = UpdateChecker::new(config(&server), "0.3.0")
        .unwrap()
        .check()
        .await
        .unwrap();
    assert!(!same.update_available);

    let mut skip_cfg = config(&server);
    skip_cfg.skipped_version = Some("v0.3.0".into());
    let skipped = UpdateChecker::new(skip_cfg, "0.1.0")
        .unwrap()
        .check()
        .await
        .unwrap();
    assert!(skipped.update_available && skipped.skipped && !skipped.should_prompt());

    let mut pre = config(&server);
    pre.channel = UpdateChannel::Prerelease;
    let s = UpdateChecker::new(pre, "0.3.0")
        .unwrap()
        .check()
        .await
        .unwrap();
    assert!(s.update_available);
    assert_eq!(s.latest.unwrap().version, "0.4.0-beta.1");
}

#[tokio::test]
async fn empty_repo_means_no_update() {
    let server = MockServer::start().await;
    mount_releases(&server, json!([])).await;
    let s = UpdateChecker::new(config(&server), "0.1.0")
        .unwrap()
        .check()
        .await
        .unwrap();
    assert!(!s.update_available && s.latest.is_none());
}

#[tokio::test]
async fn maps_404_and_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "1800000000"),
        )
        .mount(&server)
        .await;
    let c = UpdateChecker::new(config(&server), "0.1.0").unwrap();
    assert!(matches!(c.check().await, Err(UpdateError::RepoNotFound(_))));
    let err = c.check().await.unwrap_err();
    assert!(
        matches!(err, UpdateError::RateLimited { reset: Some(_) }),
        "{err}"
    );
}

#[tokio::test]
async fn rejects_invalid_current_version() {
    let cfg = UpdateConfig::default();
    assert!(matches!(
        UpdateChecker::new(cfg, "dev"),
        Err(UpdateError::InvalidVersion(_))
    ));
}

#[tokio::test]
async fn downloads_and_verifies_via_sha256sums() {
    let server = MockServer::start().await;
    let payload = b"MZ fake setup";
    mount_releases(&server, releases(&server, None)).await;
    Mock::given(method("GET"))
        .and(path("/dl/SHA256SUMS.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!("{}  {INSTALLER}\n", sha(payload))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/setup.exe"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(payload.to_vec()))
        .mount(&server)
        .await;

    let checker = UpdateChecker::new(config(&server), "0.1.0").unwrap();
    let status = checker.check().await.unwrap();
    let inst = status.latest.unwrap().installer.unwrap();
    assert_eq!(inst.sha256.as_deref(), Some(sha(payload).as_str()));

    let dir = tempfile::tempdir().unwrap();
    let progress = Arc::new(Mutex::new(Vec::new()));
    let p2 = progress.clone();
    let file = checker
        .download_installer(&inst, dir.path(), move |d, t| {
            p2.lock().unwrap().push((d, t))
        })
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), payload);
    assert_eq!(file.file_name().unwrap().to_str().unwrap(), INSTALLER);
    let p = progress.lock().unwrap();
    assert_eq!(p.first(), Some(&(0, Some(13))));
    assert_eq!(p.last().map(|x| x.0), Some(13));
}

#[tokio::test]
async fn refuses_unverified_and_mismatched_downloads() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/setup.exe"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"tampered".to_vec()))
        .mount(&server)
        .await;
    let checker = UpdateChecker::new(config(&server), "0.1.0").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut asset = winios_updater::ReleaseAsset {
        name: INSTALLER.into(),
        download_url: format!("{}/dl/setup.exe", server.uri()),
        size: 8,
        sha256: None,
        kind: AssetKind::NsisInstaller,
    };
    assert!(matches!(
        checker
            .download_installer(&asset, dir.path(), |_, _| {})
            .await,
        Err(UpdateError::NoChecksum(_))
    ));
    asset.sha256 = Some("0".repeat(64));
    assert!(matches!(
        checker
            .download_installer(&asset, dir.path(), |_, _| {})
            .await,
        Err(UpdateError::ChecksumMismatch { .. })
    ));
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "partial file must be removed"
    );
}
