//! `winios logs` — live device syslog with filtering, colors and an audio dB meter.

use regex::Regex;
use tokio::sync::broadcast::error::RecvError;
use winios_core::{AppEvent, LogLevel, NotificationLevel, TelemetryConfig};
use winios_telemetry::{LogFilter, SyslogStreamer};

use super::{ctrl_c, print_json_line};
use crate::app::AppContext;
use crate::cli::LogsArgs;
use crate::ui::{self, AudioMeter};
use crate::EXIT_OK;

/// Number of peaks kept in the `--audio` sparkline.
pub const SPARKLINE_LEN: usize = 32;

/// Build the library filter from flags and config defaults.
pub fn build_filter(args: &LogsArgs, telemetry: &TelemetryConfig) -> LogFilter {
    let process = if args.all_processes {
        None
    } else {
        args.process
            .clone()
            .or_else(|| telemetry.process_filter.clone())
            .filter(|p| !p.trim().is_empty())
    };
    LogFilter {
        process,
        pattern: args.filter.clone().filter(|p| !p.is_empty()),
        min_level: args.level.map(LogLevel::from),
    }
}

/// `winios logs`.
pub async fn run(ctx: &AppContext, args: &LogsArgs) -> anyhow::Result<u8> {
    let cfg = ctx.config.get();
    let filter = build_filter(args, &cfg.telemetry);
    let compiled = filter
        .compile()
        .map_err(|e| anyhow::Error::new(e).context("invalid log filter"))?;
    let highlight = filter.pattern.as_deref().and_then(|p| Regex::new(p).ok());
    let p = ctx.ui.palette();

    // Subscribe before starting so no early lines are missed.
    let mut rx = ctx.bus.subscribe();
    let streamer = SyslogStreamer::new(ctx.runner.clone(), cfg.telemetry.clone(), ctx.bus.clone());
    let handle = streamer
        .start(args.udid.clone(), filter.clone())
        .map_err(|e| anyhow::Error::new(e).context("could not start the syslog stream"))?;

    if !args.json {
        let mut what = vec![];
        if let Some(proc_name) = &filter.process {
            what.push(format!("process {proc_name}"));
        }
        if let Some(pat) = &filter.pattern {
            what.push(format!("matching /{pat}/"));
        }
        if let Some(lvl) = filter.min_level {
            what.push(format!("level ≥ {}", ui::level_tag(lvl)));
        }
        let scope = if what.is_empty() {
            "all processes".to_string()
        } else {
            what.join(", ")
        };
        ctx.ui.note(format!(
            "Streaming {} ({scope}) — Ctrl-C to stop",
            if args.audio {
                "audio telemetry"
            } else {
                "syslog"
            }
        ));
    }

    let mut meter = AudioMeter::new(SPARKLINE_LEN);
    let interrupt = ctrl_c();
    tokio::pin!(interrupt);
    // The streamer reconnects on its own; this only fires if its task ends unexpectedly.
    let mut liveness = tokio::time::interval(std::time::Duration::from_millis(500));
    let result: anyhow::Result<()> = async {
        loop {
            tokio::select! {
                _ = &mut interrupt => break,
                _ = liveness.tick() => {
                    if handle.is_finished() {
                        ctx.ui.warn("syslog stream ended unexpectedly");
                        break;
                    }
                }
                ev = rx.recv() => match ev {
                    Ok(AppEvent::Syslog(entry)) if !args.audio => {
                        if !compiled.matches(&entry) {
                            continue;
                        }
                        if args.json {
                            print_json_line(ctx, &entry)?;
                        } else {
                            ctx.ui.println(ui::format_syslog_entry(&entry, highlight.as_ref(), p));
                        }
                    }
                    Ok(AppEvent::AudioTelemetry(frame)) if args.audio => {
                        if args.json {
                            print_json_line(ctx, &frame)?;
                        } else {
                            ctx.ui.println(meter.render(&frame, p));
                        }
                    }
                    Ok(AppEvent::Notification(n)) => {
                        let text = format!("{}: {}", n.title, ui::one_line(&n.message));
                        match n.level {
                            NotificationLevel::Error => ctx.ui.error(text),
                            NotificationLevel::Warning => ctx.ui.warn(text),
                            _ => ctx.ui.note(text),
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => {
                        ctx.ui.warn(format!("{n} log events dropped (output too slow — narrow the filter)"));
                    }
                    Err(RecvError::Closed) => break,
                },
            }
        }
        Ok(())
    }
    .await;

    handle.stop();
    handle.join().await;
    result?;
    if !args.json {
        ctx.ui.note("Log stream stopped.");
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::LevelArg;

    #[test]
    fn filter_uses_config_default_process() {
        let tc = TelemetryConfig {
            process_filter: Some("Runner".into()),
            ..TelemetryConfig::default()
        };
        let f = build_filter(&LogsArgs::default(), &tc);
        assert_eq!(f.process.as_deref(), Some("Runner"));
        assert_eq!(f.pattern, None);
        assert_eq!(f.min_level, None);

        let args = LogsArgs {
            process: Some("SpringBoard".into()),
            filter: Some("Peak".into()),
            level: Some(LevelArg::Error),
            ..LogsArgs::default()
        };
        let f = build_filter(&args, &tc);
        assert_eq!(f.process.as_deref(), Some("SpringBoard"));
        assert_eq!(f.pattern.as_deref(), Some("Peak"));
        assert_eq!(f.min_level, Some(LogLevel::Error));

        let all = LogsArgs {
            all_processes: true,
            ..LogsArgs::default()
        };
        assert_eq!(build_filter(&all, &tc).process, None);
    }
}
