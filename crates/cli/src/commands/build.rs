//! `winios build` — remote build inside the macOS VM.

use std::path::{Path, PathBuf};

use anyhow::Context;
use winios_build_pipeline::{
    BuildArtifact, BuildConfiguration, BuildKind, BuildPipeline, BuildRequest,
};

use super::{interruptible, print_json, Interruptible};
use crate::app::AppContext;
use crate::cli::{BuildArgs, BuildOpts};
use crate::render::RenderOptions;
use crate::ui;
use crate::{EXIT_INTERRUPTED, EXIT_OK};

/// File (inside [`AppContext::state_dir`]) recording the most recent artifact.
pub const LAST_BUILD_FILE: &str = "last-build.json";

/// Translate CLI flags into a [`BuildRequest`].
pub fn build_request(opts: &BuildOpts) -> BuildRequest {
    BuildRequest {
        kind: if opts.xcode {
            BuildKind::Xcode
        } else {
            BuildKind::Flutter
        },
        configuration: if opts.release {
            BuildConfiguration::Release
        } else if opts.profile {
            BuildConfiguration::Profile
        } else {
            BuildConfiguration::Debug
        },
        project_dir: opts.project.clone(),
        clean: opts.clean,
    }
}

/// Location of the last-build record.
pub fn last_build_path(state_dir: &Path) -> PathBuf {
    state_dir.join(LAST_BUILD_FILE)
}

/// Persist `artifact` as the most recent build.
pub async fn save_last_build(state_dir: &Path, artifact: &BuildArtifact) -> anyhow::Result<()> {
    tokio::fs::create_dir_all(state_dir)
        .await
        .with_context(|| format!("could not create {}", state_dir.display()))?;
    let json = serde_json::to_vec_pretty(artifact)?;
    let path = last_build_path(state_dir);
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, json).await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(())
}

/// Load the most recent build record, if any.
pub async fn load_last_build(state_dir: &Path) -> anyhow::Result<Option<BuildArtifact>> {
    let path = last_build_path(state_dir);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                format!("corrupt build record {}", path.display())
            })?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("could not read {}", path.display()))),
    }
}

/// Run a build with progress rendering. `Ok(None)` means interrupted by Ctrl-C.
pub async fn run_build(
    ctx: &AppContext,
    opts: &BuildOpts,
    quiet: bool,
) -> anyhow::Result<Option<BuildArtifact>> {
    let cfg = ctx.config.get();
    let pipeline = BuildPipeline::new(ctx.runner.clone(), cfg.build, cfg.vm, ctx.bus.clone());
    let request = build_request(opts);
    let p = ctx.ui.palette();
    ctx.ui.eprintln(p.bold(format!(
        "Building {} ({:?}){}…",
        match request.kind {
            BuildKind::Flutter => "Flutter app",
            BuildKind::Xcode => "Xcode project",
        },
        request.configuration,
        request
            .project_dir
            .as_ref()
            .map(|d| format!(" from {}", d.display()))
            .unwrap_or_default()
    )));
    let options = RenderOptions {
        build_logs: !quiet,
        notifications: true,
    };
    match interruptible(ctx, options, pipeline.build(request)).await {
        Interruptible::Interrupted => Ok(None),
        Interruptible::Done(Err(err)) => Err(anyhow::Error::new(err).context("build failed")),
        Interruptible::Done(Ok(artifact)) => {
            if let Err(err) = save_last_build(&ctx.state_dir, &artifact).await {
                tracing::warn!(error = %format!("{err:#}"), "could not record the last build");
            }
            Ok(Some(artifact))
        }
    }
}

/// `winios build`.
pub async fn run(ctx: &AppContext, args: &BuildArgs) -> anyhow::Result<u8> {
    let Some(artifact) = run_build(ctx, &args.opts, args.quiet || args.json).await? else {
        ctx.ui.warn("Build interrupted.");
        return Ok(EXIT_INTERRUPTED);
    };
    if args.json {
        print_json(ctx, &artifact)?;
    } else {
        ctx.ui.success(format!(
            "Built {} in {}",
            artifact.ipa_path.display(),
            ui::human_duration(artifact.duration_ms)
        ));
        if let Some(bundle) = &artifact.bundle_id {
            ctx.ui.note(format!("bundle id: {bundle}"));
        }
        ctx.ui.println(artifact.ipa_path.display().to_string());
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_flags_to_request() {
        let r = build_request(&BuildOpts::default());
        assert_eq!(r, BuildRequest::default());
        let r = build_request(&BuildOpts {
            xcode: true,
            release: true,
            profile: false,
            project: Some(PathBuf::from("C:\\app")),
            clean: true,
        });
        assert_eq!(r.kind, BuildKind::Xcode);
        assert_eq!(r.configuration, BuildConfiguration::Release);
        assert_eq!(r.project_dir, Some(PathBuf::from("C:\\app")));
        assert!(r.clean);
        let r = build_request(&BuildOpts {
            profile: true,
            ..Default::default()
        });
        assert_eq!(r.configuration, BuildConfiguration::Profile);
    }

    #[tokio::test]
    async fn last_build_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        assert!(load_last_build(&state).await.unwrap().is_none());
        let a = BuildArtifact {
            build_id: "b1".into(),
            ipa_path: PathBuf::from("C:\\out\\Runner.ipa"),
            bundle_id: Some("com.example.app".into()),
            duration_ms: 1234,
        };
        save_last_build(&state, &a).await.unwrap();
        assert_eq!(load_last_build(&state).await.unwrap(), Some(a));
    }
}
