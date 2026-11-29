//! `winios mirror` — start screen mirroring and show a live status line.

use std::time::{Duration, Instant};

use tokio::sync::broadcast::error::RecvError;
use winios_core::{AppEvent, MirrorState, MirrorStatus};
use winios_mirror_engine::MirrorEngine;

use super::ctrl_c;
use crate::app::AppContext;
use crate::cli::MirrorArgs;
use crate::ui;
use crate::{EXIT_INTERRUPTED, EXIT_OK};

/// Frames-per-second over a measurement window.
pub fn measured_fps(frames: u64, elapsed: Duration) -> Option<f32> {
    let secs = elapsed.as_secs_f32();
    (secs > 0.0 && frames > 0).then(|| frames as f32 / secs)
}

/// `winios mirror`.
pub async fn run(ctx: &AppContext, args: &MirrorArgs) -> anyhow::Result<u8> {
    let cfg = ctx.config.get();
    let engine = MirrorEngine::new(ctx.runner.clone(), cfg.mirror, ctx.bus.clone());
    let p = ctx.ui.palette();
    let mut rx = ctx.bus.subscribe();
    let mut frames = engine.subscribe_frames();

    let line = ctx.ui.spinner("Connecting to the device…");
    let interrupt = ctrl_c();
    tokio::pin!(interrupt);

    let started = tokio::select! {
        r = engine.start(args.udid.clone()) => r,
        _ = &mut interrupt => {
            line.finish_and_clear();
            let _ = engine.stop().await;
            return Ok(EXIT_INTERRUPTED);
        }
    };
    if let Err(err) = started {
        line.finish_and_clear();
        return Err(anyhow::Error::new(err).context("could not start screen mirroring"));
    }
    ctx.ui
        .note("Mirroring started — the video is shown in WinIOS Studio. Ctrl-C to stop.");

    let mut status: MirrorStatus = engine.status();
    let mut last_state = None::<MirrorState>;
    let mut window_frames: u64 = 0;
    let mut window_start = Instant::now();
    let mut fps: Option<f32> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut frames_open = true;

    loop {
        tokio::select! {
            _ = &mut interrupt => break,
            _ = tick.tick() => {
                fps = measured_fps(window_frames, window_start.elapsed());
                window_frames = 0;
                window_start = Instant::now();
            }
            frame = frames.recv(), if frames_open => match frame {
                Ok(_) => window_frames += 1,
                Err(RecvError::Lagged(n)) => window_frames += n,
                Err(RecvError::Closed) => frames_open = false,
            },
            ev = rx.recv() => match ev {
                Ok(AppEvent::MirrorStatus(s)) => status = s,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
        }
        let text = ui::format_mirror_status(&status, fps, p);
        if ctx.ui.progress_enabled() {
            line.set_message(text);
        } else if last_state != Some(status.state) {
            ctx.ui.eprintln(text);
        }
        last_state = Some(status.state);
    }

    line.finish_and_clear();
    if let Err(err) = engine.stop().await {
        ctx.ui.warn(format!("Mirror did not stop cleanly: {err}"));
    } else {
        ctx.ui.note("Mirroring stopped.");
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_measurement() {
        assert_eq!(measured_fps(0, Duration::from_secs(1)), None);
        assert_eq!(measured_fps(10, Duration::ZERO), None);
        assert_eq!(measured_fps(60, Duration::from_secs(2)), Some(30.0));
    }
}
