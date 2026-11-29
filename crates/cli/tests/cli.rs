#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end dispatch tests through a `MockCommandRunner`-backed `AppContext`
//! (no hardware, Docker, WSL or network required).

use clap::Parser;
use winios_cli::{AppContext, Cli};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{CheckStatus, DoctorCheck};

fn context(dir: &tempfile::TempDir) -> AppContext {
    AppContext::with_runner(
        MockCommandRunner::new().shared(),
        dir.path().join("config.toml"),
    )
    .unwrap()
}

fn cli(args: &[&str]) -> Cli {
    let mut full = vec!["winios"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).unwrap()
}

#[tokio::test]
async fn doctor_json_dispatch_with_mock_runner() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    let code = winios_cli::run_and_report(&cli(&["doctor", "--json"]), &ctx).await;

    let stdout = ctx.ui.captured_stdout();
    let checks: Vec<DoctorCheck> = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("doctor --json must print a JSON array ({e}): {stdout}"));
    let any_fail = checks.iter().any(|c| c.status == CheckStatus::Fail);
    assert_eq!(
        code,
        u8::from(any_fail),
        "exit code must be 1 iff a check failed"
    );
}

#[tokio::test]
async fn doctor_table_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    let code = winios_cli::run_and_report(&cli(&["doctor"]), &ctx).await;
    let stdout = ctx.ui.captured_stdout();
    assert!(
        stdout.contains("WinIOS Studio environment check"),
        "{stdout}"
    );
    assert!(code <= 1);
}

#[tokio::test]
async fn config_set_get_reset_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    let path = dir.path().join("config.toml");

    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "set", "vm.ramGb", "12"]), &ctx).await,
        0
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("ramGb = 12"), "{text}");

    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "get", "vm.ramGb"]), &ctx).await,
        0
    );
    assert!(ctx.ui.captured_stdout().contains("12"));

    // Invalid value: exit 1, file unchanged.
    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "set", "vm.ramGb", "lots"]), &ctx).await,
        1
    );
    assert!(ctx.ui.captured_stderr().contains("invalid value"));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("ramGb = 12"));

    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "reset"]), &ctx).await,
        0
    );
    let reloaded = winios_core::ConfigManager::load_from(&path).unwrap();
    assert_eq!(reloaded.get(), winios_core::AppConfig::default());
}

#[tokio::test]
async fn config_show_json_and_path() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "show", "--json"]), &ctx).await,
        0
    );
    let v: serde_json::Value = serde_json::from_str(&ctx.ui.captured_stdout()).unwrap();
    assert!(v["vm"]["ramGb"].is_number());

    let ctx = context(&dir);
    assert_eq!(
        winios_cli::run_and_report(&cli(&["config", "path"]), &ctx).await,
        0
    );
    assert!(ctx.ui.captured_stdout().trim().ends_with("config.toml"));
}

#[tokio::test]
async fn deploy_without_previous_build_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    let code = winios_cli::run_and_report(&cli(&["deploy", "--no-build"]), &ctx).await;
    assert_eq!(code, 1);
    assert!(ctx.ui.captured_stderr().contains("no previous build"));
}

#[tokio::test]
async fn deploy_missing_ipa_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir);
    let missing = dir.path().join("nope.ipa");
    let code =
        winios_cli::run_and_report(&cli(&["deploy", "--ipa", missing.to_str().unwrap()]), &ctx)
            .await;
    assert_eq!(code, 1);
    assert!(ctx.ui.captured_stderr().contains("IPA not found"));
}
