//! Background renderer that turns [`AppEvent`]s from the bus into progress bars
//! and log lines while a long-running library call is in flight.

use std::collections::HashMap;

use indicatif::ProgressBar;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::broadcast::Receiver;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_core::{AppEvent, BuildStage, EventBus, NotificationLevel, VmPhase};

use crate::ui::{self, Tone, Ui};

/// What the renderer should show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    /// Print streamed `BuildLog` lines above the progress bars.
    pub build_logs: bool,
    /// Print `Notification` events.
    pub notifications: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            build_logs: true,
            notifications: true,
        }
    }
}

/// Handle to a running renderer task. Call [`EventRenderer::finish`] when the
/// operation completes so queued events are drained and bars are cleared.
#[derive(Debug)]
pub struct EventRenderer {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl EventRenderer {
    /// Subscribe to `bus` and start rendering on `ui`.
    pub fn spawn(ui: &Ui, bus: &EventBus, options: RenderOptions) -> Self {
        let rx = bus.subscribe();
        let cancel = CancellationToken::new();
        let state = RenderState::new(ui.clone(), options);
        let task = tokio::spawn(render_loop(rx, cancel.clone(), state));
        Self { cancel, task }
    }

    /// Drain pending events, clear all bars and stop the task.
    pub async fn finish(self) {
        self.cancel.cancel();
        if let Err(e) = self.task.await {
            tracing::debug!(error = %e, "event renderer task ended abnormally");
        }
    }
}

async fn render_loop(
    mut rx: Receiver<AppEvent>,
    cancel: CancellationToken,
    mut state: RenderState,
) {
    loop {
        tokio::select! {
            biased;
            ev = rx.recv() => match ev {
                Ok(ev) => state.handle(&ev),
                Err(RecvError::Lagged(n)) => state.lagged(n),
                Err(RecvError::Closed) => break,
            },
            _ = cancel.cancelled() => {
                loop {
                    match rx.try_recv() {
                        Ok(ev) => state.handle(&ev),
                        Err(TryRecvError::Lagged(n)) => state.lagged(n),
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                break;
            }
        }
    }
    state.clear();
}

struct RenderState {
    ui: Ui,
    options: RenderOptions,
    install: HashMap<String, ProgressBar>,
    vm: Option<ProgressBar>,
    build: Option<ProgressBar>,
    sign: Option<ProgressBar>,
    deploy: HashMap<String, ProgressBar>,
    last_vm_phase: Option<VmPhase>,
}

impl RenderState {
    fn new(ui: Ui, options: RenderOptions) -> Self {
        Self {
            ui,
            options,
            install: HashMap::new(),
            vm: None,
            build: None,
            sign: None,
            deploy: HashMap::new(),
            last_vm_phase: None,
        }
    }

    fn lagged(&self, n: u64) {
        self.ui
            .note(format!("… {n} events skipped (terminal could not keep up)"));
    }

    fn handle(&mut self, ev: &AppEvent) {
        let p = self.ui.palette();
        match ev {
            AppEvent::InstallProgress(ip) => {
                let bar = self
                    .install
                    .entry(ip.component.clone())
                    .or_insert_with(|| self.ui.bar(100, ip.component.clone()));
                if let Some(pct) = ip.percent {
                    bar.set_position(pct.clamp(0.0, 100.0) as u64);
                }
                bar.set_message(format!("{}: {}", ip.component, ui::one_line(&ip.message)));
                if ip.done {
                    if let Some(bar) = self.install.remove(&ip.component) {
                        bar.finish_and_clear();
                    }
                    self.ui
                        .success(format!("{}: {}", ip.component, ui::one_line(&ip.message)));
                }
            }
            AppEvent::VmState(state) => {
                let text = format!("macOS VM: {}", ui::format_vm_state(state, p));
                let terminal = matches!(
                    state.phase,
                    VmPhase::Running | VmPhase::Stopped | VmPhase::Error | VmPhase::NotInstalled
                );
                if terminal {
                    if let Some(bar) = self.vm.take() {
                        bar.finish_and_clear();
                    }
                } else {
                    let ui = &self.ui;
                    let bar = self.vm.get_or_insert_with(|| ui.spinner(""));
                    bar.set_message(text.clone());
                }
                // Without live bars, print each phase change once.
                if !self.ui.progress_enabled() && self.last_vm_phase != Some(state.phase) {
                    self.ui.eprintln(&text);
                }
                self.last_vm_phase = Some(state.phase);
            }
            AppEvent::BuildProgress(bp) => {
                let ui = &self.ui;
                let bar = self.build.get_or_insert_with(|| ui.bar(100, ""));
                let pos = bp
                    .percent
                    .map(|v| v.clamp(0.0, 100.0) as u64)
                    .unwrap_or_else(|| ui::stage_percent(bp.stage));
                bar.set_position(pos);
                let msg = ui::one_line(&bp.message);
                let label = ui::stage_label(bp.stage);
                bar.set_message(if msg.is_empty() {
                    label.to_string()
                } else {
                    format!("{label} — {msg}")
                });
                if bp.stage.is_terminal() {
                    if let Some(bar) = self.build.take() {
                        bar.finish_and_clear();
                    }
                    match bp.stage {
                        BuildStage::Failed => self.ui.error(format!("Build failed: {msg}")),
                        BuildStage::Cancelled => self.ui.warn("Build cancelled"),
                        _ => {}
                    }
                } else if !self.ui.progress_enabled() {
                    self.ui.note(format!("[{label}] {msg}"));
                }
            }
            AppEvent::BuildLog(line) => {
                if self.options.build_logs {
                    let tone = ui::classify_build_line(&line.line);
                    self.ui.eprintln(p.paint(tone, &line.line));
                }
            }
            AppEvent::SignProgress(sp) => {
                let ui = &self.ui;
                let bar = self.sign.get_or_insert_with(|| ui.spinner(""));
                let text = format!("Signing: {} — {}", sp.stage, ui::one_line(&sp.message));
                bar.set_message(text.clone());
                if !self.ui.progress_enabled() {
                    self.ui.note(text);
                }
            }
            AppEvent::DeployProgress(dp) => {
                let bar = self
                    .deploy
                    .entry(dp.udid.clone())
                    .or_insert_with(|| self.ui.bar(100, ""));
                if let Some(pct) = dp.percent {
                    bar.set_position(pct.clamp(0.0, 100.0) as u64);
                }
                let text = format!(
                    "Installing on {}: {}",
                    short_udid(&dp.udid),
                    ui::one_line(&dp.message)
                );
                bar.set_message(text.clone());
                if dp.percent.is_some_and(|v| v >= 100.0) {
                    if let Some(bar) = self.deploy.remove(&dp.udid) {
                        bar.finish_and_clear();
                    }
                }
                if !self.ui.progress_enabled() {
                    self.ui.note(text);
                }
            }
            AppEvent::UsbLink(link) => {
                self.ui.note(format!(
                    "USB {} ({}) {}: {:?}",
                    link.busid, link.vid_pid, link.description, link.state
                ));
            }
            AppEvent::Notification(n) if self.options.notifications => {
                let text = format!("{}: {}", n.title, ui::one_line(&n.message));
                match n.level {
                    NotificationLevel::Error => self.ui.error(text),
                    NotificationLevel::Warning => self.ui.warn(text),
                    NotificationLevel::Success => self.ui.success(text),
                    NotificationLevel::Info => self
                        .ui
                        .eprintln(format!("{} {text}", p.paint(Tone::Accent, "ℹ"))),
                }
            }
            _ => {}
        }
    }

    fn clear(&mut self) {
        for (_, bar) in self.install.drain() {
            bar.finish_and_clear();
        }
        for (_, bar) in self.deploy.drain() {
            bar.finish_and_clear();
        }
        for bar in [self.vm.take(), self.build.take(), self.sign.take()]
            .into_iter()
            .flatten()
        {
            bar.finish_and_clear();
        }
    }
}

/// Shorten a 40/25-char UDID for display (`00008110…1A2B`).
pub fn short_udid(udid: &str) -> String {
    let chars: Vec<char> = udid.chars().collect();
    if chars.len() <= 14 {
        return udid.to_string();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use winios_core::{BuildLogLine, BuildProgress, Notification, VmState};

    #[test]
    fn short_udid_truncates_long_ids() {
        assert_eq!(short_udid("abc"), "abc");
        assert_eq!(short_udid("00008110001A2B3C4D5E6F70"), "00008110…6F70");
    }

    #[tokio::test]
    async fn renders_events_to_captured_output() {
        let ui = Ui::captured();
        let bus = EventBus::default();
        let r = EventRenderer::spawn(&ui, &bus, RenderOptions::default());
        bus.publish(AppEvent::BuildLog(BuildLogLine {
            build_id: "b".into(),
            line: "error: boom".into(),
            is_stderr: true,
        }));
        bus.publish(AppEvent::BuildProgress(BuildProgress {
            build_id: "b".into(),
            stage: BuildStage::Compiling,
            percent: None,
            message: "Runner".into(),
            timestamp: chrono::Utc::now(),
        }));
        bus.publish(AppEvent::VmState(VmState {
            phase: VmPhase::Booting,
            message: None,
        }));
        bus.publish(AppEvent::Notification(Notification {
            level: NotificationLevel::Warning,
            title: "Heads up".into(),
            message: "something".into(),
        }));
        r.finish().await;
        let err = ui.captured_stderr();
        assert!(err.contains("error: boom"), "{err}");
        assert!(err.contains("[Compiling] Runner"), "{err}");
        assert!(err.contains("macOS VM: ● Booting macOS"), "{err}");
        assert!(err.contains("⚠ Heads up: something"), "{err}");
    }

    #[tokio::test]
    async fn build_logs_can_be_suppressed() {
        let ui = Ui::captured();
        let bus = EventBus::default();
        let r = EventRenderer::spawn(
            &ui,
            &bus,
            RenderOptions {
                build_logs: false,
                notifications: true,
            },
        );
        bus.publish(AppEvent::BuildLog(BuildLogLine {
            build_id: "b".into(),
            line: "noise".into(),
            is_stderr: false,
        }));
        r.finish().await;
        assert!(!ui.captured_stderr().contains("noise"));
    }
}
