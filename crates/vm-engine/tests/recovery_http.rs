#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Apple recovery protocol against a local `wiremock` server (no network access).

use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;
use winios_vm_engine::recovery::{
    build_chunklist, find_release, DownloadProgress, RecoveryClient, BASE_SYSTEM_CHUNKLIST,
    BASE_SYSTEM_DMG,
};
use winios_vm_engine::VmError;
use wiremock::matchers::{body_string_contains, header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DMG_PATH: &str = "/content/downloads/14/48/041-91758/x/RecoveryImage/BaseSystem.dmg";
const CNKL_PATH: &str = "/content/downloads/14/48/041-91758/x/RecoveryImage/BaseSystem.chunklist";

fn image_bytes() -> Vec<u8> {
    (0..50_000u32)
        .map(|i| (i.wrapping_mul(31) % 253) as u8)
        .collect()
}

/// Mount session + RecoveryImage endpoints; returns nothing (mocks live on the server).
async fn mount_protocol(server: &MockServer, board_id: &str) {
    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("User-Agent", "InternetRecovery/1.0"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "session=SESS123; Path=/; HttpOnly"),
        )
        .mount(server)
        .await;
    let body = format!(
        "AP: 041-91758\nAU: {base}{DMG_PATH}\nAH: 00\nAT: expires=1~acl=dmg~hmac=aa\nCU: {base}{CNKL_PATH}\nCH: 00\nCT: expires=1~acl=cnkl~hmac=bb\n",
        base = server.uri()
    );
    Mock::given(method("POST"))
        .and(path("/InstallationPayload/RecoveryImage"))
        .and(header("Cookie", "session=SESS123"))
        .and(header("Content-Type", "text/plain"))
        .and(body_string_contains(format!("bid={board_id}")))
        .and(body_string_contains("sn=00000000000000000"))
        .and(body_string_contains("os=default"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

async fn mount_chunklist(server: &MockServer, data: &[u8]) {
    Mock::given(method("GET"))
        .and(path(CNKL_PATH))
        .and(header("Cookie", "AssetToken=expires=1~acl=cnkl~hmac=bb"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(build_chunklist(data, 8192)))
        .mount(server)
        .await;
}

async fn mount_full_image(server: &MockServer, data: &[u8]) {
    Mock::given(method("GET"))
        .and(path(DMG_PATH))
        .and(header("Cookie", "AssetToken=expires=1~acl=dmg~hmac=aa"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(data.to_vec()))
        .with_priority(5)
        .mount(server)
        .await;
}

type Log = Arc<Mutex<Vec<DownloadProgress>>>;

fn recorder() -> (Log, impl Fn(&DownloadProgress) + Send + Sync) {
    let log: Log = Arc::default();
    let l = log.clone();
    (log, move |p: &DownloadProgress| {
        l.lock().unwrap().push(p.clone())
    })
}

#[tokio::test]
async fn fetches_and_verifies_recovery_image() {
    let server = MockServer::start().await;
    let data = image_bytes();
    let release = find_release("sonoma").unwrap();
    mount_protocol(&server, release.board_id).await;
    mount_chunklist(&server, &data).await;
    mount_full_image(&server, &data).await;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("sonoma");
    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let (log, progress) = recorder();
    let files = client
        .fetch(release, &dest, false, &progress, &CancellationToken::new())
        .await
        .unwrap();

    assert!(!files.from_cache);
    assert_eq!(files.base_system, dest.join(BASE_SYSTEM_DMG));
    assert_eq!(std::fs::read(&files.base_system).unwrap(), data);
    assert!(files.chunklist.ends_with(BASE_SYSTEM_CHUNKLIST));
    assert!(!dest.join("BaseSystem.dmg.part").exists());
    let last = log
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|p| p.file.ends_with(".dmg.part"))
        .cloned()
        .unwrap();
    assert_eq!(last.downloaded, data.len() as u64);
    assert_eq!(last.percent(), Some(100.0));

    // Second fetch is served from the cache without touching the network.
    let offline = RecoveryClient::with_base_url("http://127.0.0.1:9").unwrap();
    let cached = offline
        .fetch(
            release,
            &dest,
            false,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(cached.from_cache);
}

#[tokio::test]
async fn resumes_partial_download_with_range() {
    let server = MockServer::start().await;
    let data = image_bytes();
    let release = find_release("ventura").unwrap();
    mount_protocol(&server, release.board_id).await;
    mount_chunklist(&server, &data).await;
    mount_full_image(&server, &data).await;
    let half = 20_000usize;
    Mock::given(method("GET"))
        .and(path(DMG_PATH))
        .and(header("Range", format!("bytes={half}-").as_str()))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header(
                    "Content-Range",
                    format!("bytes {half}-{}/{}", data.len() - 1, data.len()).as_str(),
                )
                .set_body_bytes(data[half..].to_vec()),
        )
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ventura");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("BaseSystem.dmg.part"), &data[..half]).unwrap();

    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let files = client
        .fetch(
            release,
            &dest,
            false,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(files.base_system).unwrap(), data);
    server.verify().await;
}

#[tokio::test]
async fn restarts_when_server_ignores_range() {
    let server = MockServer::start().await;
    let data = image_bytes();
    let release = find_release("sonoma").unwrap();
    mount_protocol(&server, release.board_id).await;
    mount_chunklist(&server, &data).await;
    mount_full_image(&server, &data).await; // always 200, even with Range

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("sonoma");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("BaseSystem.dmg.part"), b"stale junk").unwrap();

    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let files = client
        .fetch(
            release,
            &dest,
            false,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(files.base_system).unwrap(), data);
}

#[tokio::test]
async fn rejects_corrupt_image() {
    let server = MockServer::start().await;
    let data = image_bytes();
    let mut corrupt = data.clone();
    corrupt[30_000] ^= 0xFF;
    let release = find_release("sonoma").unwrap();
    mount_protocol(&server, release.board_id).await;
    mount_chunklist(&server, &data).await;
    mount_full_image(&server, &corrupt).await;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("sonoma");
    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let err = client
        .fetch(
            release,
            &dest,
            false,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, VmError::Recovery(ref m) if m.contains("integrity")),
        "{err:?}"
    );
    assert!(!dest.join(BASE_SYSTEM_DMG).exists());
    assert!(!dest.join("BaseSystem.dmg.part").exists());
}

#[tokio::test]
async fn force_redownload_ignores_cache() {
    let server = MockServer::start().await;
    let data = image_bytes();
    let release = find_release("sonoma").unwrap();
    mount_protocol(&server, release.board_id).await;
    mount_chunklist(&server, &data).await;
    mount_full_image(&server, &data).await;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("sonoma");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join(BASE_SYSTEM_DMG), b"old").unwrap();
    std::fs::write(dest.join(BASE_SYSTEM_CHUNKLIST), b"old").unwrap();

    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let files = client
        .fetch(
            release,
            &dest,
            true,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!files.from_cache);
    assert_eq!(std::fs::read(files.base_system).unwrap(), data);
}

#[tokio::test]
async fn missing_session_cookie_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    assert!(matches!(
        client.fetch_session().await,
        Err(VmError::Recovery(m)) if m.contains("session")
    ));
}

#[tokio::test]
async fn rejected_board_id_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).insert_header("Set-Cookie", "session=S; Path=/"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/InstallationPayload/RecoveryImage"))
        .and(header_exists("Cookie"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let client = RecoveryClient::with_base_url(server.uri()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let err = client
        .fetch(
            find_release("sonoma").unwrap(),
            dir.path(),
            false,
            &|_: &DownloadProgress| {},
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, VmError::Recovery(m) if m.contains("403")));
}
