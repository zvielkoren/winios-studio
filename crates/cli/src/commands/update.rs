//! `winios update` — check GitHub Releases for a newer WinIOS Studio.

use std::path::Path;

use anyhow::{bail, Context};
use winios_core::{CommandSpec, UpdateChannel};
use winios_updater::{default_download_dir, UpdateChecker, UpdateState, UpdateStatus};

use super::print_json;
use crate::app::AppContext;
use crate::cli::UpdateArgs;
use crate::ui::{Palette, Tone};
use crate::{EXIT_FAILURE, EXIT_OK};

/// Human-readable summary lines for an update check.
pub fn format_status(s: &UpdateStatus, p: Palette) -> Vec<String> {
    let mut lines = Vec::new();
    match (&s.latest, s.update_available) {
        (Some(rel), true) => {
            lines.push(format!(
                "{} WinIOS Studio {} is available (you have {}){}",
                p.paint(Tone::Accent, "⬆"),
                p.bold(&rel.version),
                s.current_version,
                if s.skipped {
                    " — skipped in config"
                } else {
                    ""
                }
            ));
            if let Some(date) = rel.published_at {
                lines.push(format!("  released {}", date.format("%Y-%m-%d")));
            }
            lines.push(format!("  {}", rel.html_url));
            match &rel.installer {
                Some(inst) => lines.push(format!(
                    "  installer: {} ({}){}",
                    inst.name,
                    human_size(inst.size),
                    if inst.sha256.is_some() {
                        ""
                    } else {
                        " — no checksum published"
                    }
                )),
                None => lines.push("  no Windows installer attached to this release".into()),
            }
            let notes: Vec<&str> = rel
                .notes
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(8)
                .collect();
            if !notes.is_empty() {
                lines.push(String::new());
                lines.extend(notes.iter().map(|l| format!("  {}", p.paint(Tone::Dim, l))));
            }
        }
        (Some(rel), false) => lines.push(format!(
            "{} WinIOS Studio {} is up to date (latest release: {})",
            p.paint(Tone::Success, "✔"),
            s.current_version,
            rel.version
        )),
        (None, _) => lines.push(format!(
            "{} No releases published yet (running {})",
            p.paint(Tone::Dim, "•"),
            s.current_version
        )),
    }
    lines
}

/// `12.3 MB` style size.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// `cmd /C start "" <installer>` — starts the installer detached from this console.
pub fn launch_spec(installer: &Path) -> anyhow::Result<CommandSpec> {
    let s = installer.to_string_lossy();
    if s.chars()
        .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\n' | '\r'))
    {
        bail!("refusing to launch an installer whose path contains shell metacharacters: {s}");
    }
    Ok(CommandSpec::new("cmd")
        .args(["/C", "start", ""])
        .arg(s.into_owned()))
}

/// Run `winios update`.
pub async fn run(ctx: &AppContext, args: &UpdateArgs) -> anyhow::Result<u8> {
    let mut cfg = ctx.config.get().updates;
    if args.prerelease {
        cfg.channel = UpdateChannel::Prerelease;
    }
    let checker = UpdateChecker::new(winios_updater::pinned(cfg), env!("CARGO_PKG_VERSION"))?;
    let spinner = ctx.ui.spinner("Checking for updates…");
    let result = checker.check().await;
    spinner.finish_and_clear();
    let status = result.context("update check failed")?;

    if let Ok(path) = UpdateState::default_path() {
        let state = UpdateState {
            last_checked: Some(status.checked_at),
            last_seen_version: status.latest.as_ref().map(|r| r.version.clone()),
        };
        if let Err(err) = state.save(&path).await {
            tracing::debug!(%err, "could not save update state");
        }
    }

    let want_download = args.download || args.install;
    if args.json && !want_download {
        print_json(ctx, &status)?;
        return Ok(EXIT_OK);
    }
    if !args.json {
        for line in format_status(&status, ctx.ui.palette()) {
            ctx.ui.println(line);
        }
    }
    if !want_download {
        return Ok(EXIT_OK);
    }
    if !status.update_available {
        ctx.ui.note("Nothing to download.");
        return Ok(EXIT_OK);
    }
    let Some(installer) = status.latest.as_ref().and_then(|r| r.installer.clone()) else {
        ctx.ui.error("The latest release has no Windows installer.");
        return Ok(EXIT_FAILURE);
    };
    let dir = match &args.dir {
        Some(d) => d.clone(),
        None => default_download_dir()?,
    };
    let bar = ctx.ui.bar(
        installer.size.max(1),
        format!("Downloading {}", installer.name),
    );
    let file = checker
        .download_installer(&installer, &dir, |done, total| {
            if let Some(t) = total {
                bar.set_length(t.max(1));
            }
            bar.set_position(done);
        })
        .await;
    bar.finish_and_clear();
    let file = file.context("installer download failed")?;
    if args.json {
        print_json(
            ctx,
            &serde_json::json!({ "status": status, "installerPath": file }),
        )?;
    } else {
        ctx.ui
            .success(format!("Verified installer saved to {}", file.display()));
    }
    if args.install {
        ctx.runner
            .run_checked(&launch_spec(&file)?)
            .await
            .context("could not start the installer")?;
        ctx.ui
            .note("Installer started — follow its prompts (close WinIOS Studio if it is running).");
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use winios_updater::{AssetKind, ReleaseAsset, ReleaseInfo};

    fn status(update: bool) -> UpdateStatus {
        UpdateStatus {
            current_version: "0.1.0".into(),
            latest: Some(ReleaseInfo {
                version: "0.2.0".into(),
                tag: "v0.2.0".into(),
                name: "0.2.0".into(),
                notes: "- first\n\n- second".into(),
                html_url: "https://example.invalid/r".into(),
                published_at: None,
                prerelease: false,
                installer: Some(ReleaseAsset {
                    name: "x-setup.exe".into(),
                    download_url: "u".into(),
                    size: 5 * 1024 * 1024,
                    sha256: None,
                    kind: AssetKind::NsisInstaller,
                }),
                assets: vec![],
            }),
            update_available: update,
            skipped: false,
            checked_at: Utc::now(),
        }
    }

    #[test]
    fn formats_available_and_up_to_date() {
        let p = Palette::plain();
        let lines = format_status(&status(true), p).join("\n");
        assert!(lines.contains("0.2.0 is available (you have 0.1.0)"));
        assert!(lines.contains("x-setup.exe (5.0 MB) — no checksum published"));
        assert!(lines.contains("- second"));
        let lines = format_status(&status(false), p).join("\n");
        assert!(lines.contains("0.1.0 is up to date"));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
    }

    #[test]
    fn launch_spec_rejects_metacharacters() {
        let ok = launch_spec(Path::new(
            r"C:\Users\me\AppData\Local\WinIOS-Studio\cache\updates\a b-setup.exe",
        ))
        .unwrap();
        assert_eq!(ok.program, "cmd");
        assert_eq!(ok.args[..3], ["/C", "start", ""]);
        assert!(launch_spec(Path::new(r"C:\x&calc.exe")).is_err());
    }
}
