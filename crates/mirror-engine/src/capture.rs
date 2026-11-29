//! Capture backends and the external helper commands they launch.
//!
//! | Backend | Helper | Transport into WinIOS Studio |
//! |---|---|---|
//! | `UxPlay` | `uxplay` (AirPlay receiver, runs natively on Windows) | RTP/H.264 over UDP to `127.0.0.1:<video_port>` |
//! | `QuickTimeUsb` | `qvh` inside WSL2 (where usbipd attached the iPhone) | raw Annex-B H.264 served on TCP `<video_port>` |
//! | `WdaScreenshot` | none (WebDriverAgent over iproxy) | PNG screenshots polled over HTTP |
//! | `UsbScreenshot` | `idevicescreenshot` (see [`crate::usb`]) | PNG file per frame, polled over USB |
//!
//! ## UxPlay flags (default [`CaptureCommands::uxplay`])
//!
//! ```text
//! uxplay -n "WinIOS Studio" -nh -fps <fps> -a \
//!        -vrtp "config-interval=1 ! udpsink host=127.0.0.1 port=<video_port>"
//! ```
//!
//! * `-n NAME -nh` — AirPlay receiver name shown in the iPhone's *Screen Mirroring*
//!   menu (without the `@hostname` suffix).
//! * `-fps N` — maximum frame rate requested from the iPhone (clamped to 1..=60).
//! * `-a` — disable audio (only video is mirrored).
//! * `-vrtp PIPELINE` — instead of rendering, forward the decrypted H.264 stream
//!   through GStreamer's `rtph264pay` followed by `PIPELINE`. `config-interval=1`
//!   re-sends SPS/PPS with every IDR so the decoder can (re)start at any keyframe.
//!
//! ## QuickTime USB helper (default [`CaptureCommands::quicktime`])
//!
//! ```text
//! wsl -e qvh gstreamer "--pipeline=queue name=video_target ! h264parse !
//!     video/x-h264,stream-format=byte-stream,alignment=au !
//!     tcpserversink host=0.0.0.0 port=<video_port>
//!     queue name=audio_target ! fakesink" --udid=<udid>
//! ```
//!
//! The helper must act as a **TCP server** emitting an Annex-B byte stream; the
//! engine connects to `127.0.0.1:<video_port>` (WSL2 forwards listening ports to the
//! Windows host's localhost). Any other helper honouring that contract can be
//! plugged in with [`crate::MirrorEngine::with_capture_commands`].

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::MissedTickBehavior;
use winios_core::{CommandSpec, LineStream, StreamLine};

use crate::engine::FrameSink;
use crate::h264::{self, AccessUnitAssembler, AnnexBSplitter, NAL_SPS};
use crate::rtp::{H264Depacketizer, RtpError};
use crate::wda::WdaClient;
use crate::{FrameFormat, MirrorError, Result};

/// Maximum WDA screenshot polling rate.
pub const MAX_SCREENSHOT_FPS: u32 = 10;
/// Consecutive screenshot failures tolerated before the session errors out.
pub const MAX_SCREENSHOT_FAILURES: u32 = 5;
/// How long to keep retrying the TCP connection to the QuickTime helper.
pub const HELPER_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Delay between TCP connection attempts.
const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Recent helper output lines kept for error messages.
const RECENT_LINES: usize = 5;

/// An external command with `{placeholder}` arguments.
///
/// Placeholders: `{port}` (video port), `{fps}` (target fps), `{name}` (AirPlay
/// receiver name) and `{udid}` (device UDID). An argument containing `{udid}` is
/// **omitted** when no UDID is given, so put flag and value in one argument
/// (`--udid={udid}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTemplate {
    /// Program to run (resolved by the [`winios_core::CommandRunner`]).
    pub program: String,
    /// Argument templates.
    pub args: Vec<String>,
}

/// Values substituted into a [`CommandTemplate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateVars {
    pub port: u16,
    pub fps: u32,
    pub name: String,
    pub udid: Option<String>,
}

impl CommandTemplate {
    /// Template for `program` with `args`.
    pub fn new<I, S>(program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// Substitute placeholders and build a [`CommandSpec`].
    pub fn render(&self, vars: &TemplateVars) -> CommandSpec {
        let args = self.args.iter().filter_map(|a| {
            if a.contains("{udid}") && vars.udid.is_none() {
                return None;
            }
            Some(
                a.replace("{port}", &vars.port.to_string())
                    .replace("{fps}", &vars.fps.to_string())
                    .replace("{name}", &vars.name)
                    .replace("{udid}", vars.udid.as_deref().unwrap_or_default()),
            )
        });
        CommandSpec::new(self.program.clone()).args(args)
    }
}

/// External helper commands used by the capture backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCommands {
    /// AirPlay receiver forwarding RTP/H.264 to UDP `{port}`.
    pub uxplay: CommandTemplate,
    /// USB capture helper serving Annex-B H.264 on TCP `{port}`.
    pub quicktime: CommandTemplate,
    /// AirPlay receiver name (`{name}`).
    pub receiver_name: String,
}

impl Default for CaptureCommands {
    fn default() -> Self {
        Self {
            uxplay: CommandTemplate::new(
                "uxplay",
                [
                    "-n",
                    "{name}",
                    "-nh",
                    "-fps",
                    "{fps}",
                    "-a",
                    "-vrtp",
                    "config-interval=1 ! udpsink host=127.0.0.1 port={port}",
                ],
            ),
            quicktime: CommandTemplate::new(
                "wsl",
                [
                    "-e",
                    "qvh",
                    "gstreamer",
                    "--pipeline=queue name=video_target ! h264parse ! \
                     video/x-h264,stream-format=byte-stream,alignment=au ! \
                     tcpserversink host=0.0.0.0 port={port} \
                     queue name=audio_target ! fakesink",
                    "--udid={udid}",
                ],
            ),
            receiver_name: "WinIOS Studio".into(),
        }
    }
}

/// Detect the image format of a screenshot from its magic bytes.
pub fn detect_image_format(data: &[u8]) -> FrameFormat {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        FrameFormat::Jpeg
    } else {
        FrameFormat::Png
    }
}

/// Pixel size of a PNG (IHDR) or baseline/progressive JPEG (SOFn) image.
pub fn image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if data.starts_with(&PNG_SIG) {
        if data.get(12..16)? != b"IHDR" {
            return None;
        }
        let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if data.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 4 <= data.len() {
            if data[i] != 0xff {
                return None;
            }
            let marker = data[i + 1];
            if marker == 0xff {
                i += 1;
                continue;
            }
            let len = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
            let is_sof = matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
            if is_sof {
                let seg = data.get(i + 4..i + 9)?;
                let h = u32::from(u16::from_be_bytes([seg[1], seg[2]]));
                let w = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// Watches a helper process's output and reports when it exits.
#[derive(Debug)]
pub(crate) struct HelperMonitor {
    name: String,
    stream: Option<LineStream>,
    recent: VecDeque<String>,
}

impl HelperMonitor {
    /// Monitor `stream` (the helper is killed when the monitor is dropped).
    pub(crate) fn new(name: impl Into<String>, stream: LineStream) -> Self {
        Self {
            name: name.into(),
            stream: Some(stream),
            recent: VecDeque::new(),
        }
    }

    /// Resolves (with a descriptive error) once the helper exits. Cancel-safe.
    pub(crate) async fn wait_exit(&mut self) -> MirrorError {
        let Some(stream) = self.stream.as_mut() else {
            return std::future::pending().await;
        };
        loop {
            match stream.next_line().await {
                Some(StreamLine::Stdout(line)) | Some(StreamLine::Stderr(line)) => {
                    tracing::debug!(helper = %self.name, "{line}");
                    if !line.trim().is_empty() {
                        if self.recent.len() >= RECENT_LINES {
                            self.recent.pop_front();
                        }
                        self.recent.push_back(line);
                    }
                }
                Some(StreamLine::Exit(code)) => return self.exit_error(code),
                None => return self.exit_error(None),
            }
        }
    }

    fn exit_error(&mut self, code: Option<i32>) -> MirrorError {
        self.stream = None;
        let code = code.map_or_else(|| "unknown".to_string(), |c| c.to_string());
        let tail = self.recent.iter().cloned().collect::<Vec<_>>().join(" | ");
        let detail = if tail.is_empty() {
            String::new()
        } else {
            format!(": {tail}")
        };
        MirrorError::Capture(format!("{} exited (code {code}){detail}", self.name))
    }
}

/// Receive RTP/H.264 on `socket` and emit access units until an error occurs
/// or the helper exits.
pub(crate) async fn run_rtp(
    socket: &UdpSocket,
    helper: &mut HelperMonitor,
    sink: &mut FrameSink,
) -> Result<()> {
    let mut depacketizer = H264Depacketizer::new();
    let mut buf = vec![0u8; 65_536];
    let mut dims: Option<(u32, u32)> = None;
    loop {
        tokio::select! {
            err = helper.wait_exit() => return Err(err),
            received = socket.recv(&mut buf) => {
                let n = received
                    .map_err(|e| MirrorError::Capture(format!("UDP receive failed: {e}")))?;
                match depacketizer.push(&buf[..n]) {
                    Ok(units) => {
                        for au in units {
                            if au.keyframe {
                                if let Some(d) = h264::find_sps_dimensions(&au.data) {
                                    dims = Some(d);
                                }
                            }
                            sink.emit(FrameFormat::H264, au.keyframe, au.data, dims, None);
                        }
                    }
                    Err(RtpError::Rtcp(_)) => {}
                    Err(err) => tracing::debug!(%err, "ignoring malformed RTP packet"),
                }
            }
        }
    }
}

/// Connect to the helper's TCP server, retrying until [`HELPER_CONNECT_TIMEOUT`].
pub(crate) async fn connect_helper(port: u16, helper: &mut HelperMonitor) -> Result<TcpStream> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + HELPER_CONNECT_TIMEOUT;
    loop {
        let attempt = tokio::select! {
            err = helper.wait_exit() => return Err(err),
            r = TcpStream::connect(addr) => r,
        };
        match attempt {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                tracing::info!(%addr, "connected to capture helper");
                return Ok(stream);
            }
            Err(err) if Instant::now() >= deadline => {
                return Err(MirrorError::Capture(format!(
                    "could not connect to capture helper at {addr}: {err}"
                )));
            }
            Err(err) => {
                tracing::trace!(%err, "capture helper not listening yet");
                tokio::select! {
                    err = helper.wait_exit() => return Err(err),
                    () = tokio::time::sleep(CONNECT_RETRY) => {}
                }
            }
        }
    }
}

/// Read an Annex-B H.264 byte stream and emit access units.
pub(crate) async fn run_annexb<R>(
    mut reader: R,
    helper: &mut HelperMonitor,
    sink: &mut FrameSink,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut splitter = AnnexBSplitter::new();
    let mut assembler = AccessUnitAssembler::new();
    let mut dims: Option<(u32, u32)> = None;
    let mut buf = vec![0u8; 256 * 1024];
    let mut seen_keyframe = false;

    let mut handle_nal = |nal: &[u8], sink: &mut FrameSink, dims: &mut Option<(u32, u32)>| {
        if h264::nal_type(nal) == Some(NAL_SPS) {
            if let Some(d) = h264::parse_sps_dimensions(nal) {
                *dims = Some(d);
            }
        }
        if let Some(au) = assembler.push(nal) {
            // A decoder cannot start from a delta frame.
            seen_keyframe |= au.keyframe;
            if seen_keyframe {
                sink.emit(FrameFormat::H264, au.keyframe, au.data, *dims, None);
            }
        }
    };

    loop {
        tokio::select! {
            err = helper.wait_exit() => return Err(err),
            read = reader.read(&mut buf) => {
                let n = read
                    .map_err(|e| MirrorError::Capture(format!("capture stream read failed: {e}")))?;
                if n == 0 {
                    if let Some(nal) = splitter.flush() {
                        handle_nal(&nal, sink, &mut dims);
                    }
                    return Err(MirrorError::Capture("capture stream closed by helper".into()));
                }
                for nal in splitter.push(&buf[..n]) {
                    handle_nal(&nal, sink, &mut dims);
                }
            }
        }
    }
}

/// Screenshot polling period for `target_fps` (capped at [`MAX_SCREENSHOT_FPS`]).
pub fn screenshot_interval(target_fps: u32) -> Duration {
    let fps = target_fps.clamp(1, MAX_SCREENSHOT_FPS);
    Duration::from_micros(1_000_000 / u64::from(fps))
}

/// Poll WDA screenshots at `interval` and emit them as image frames.
pub(crate) async fn run_wda(
    client: &WdaClient,
    interval: Duration,
    sink: &mut FrameSink,
) -> Result<()> {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut failures = 0u32;
    loop {
        ticker.tick().await;
        let started = Instant::now();
        match client.screenshot().await {
            Ok(image) => {
                failures = 0;
                let latency_ms = started.elapsed().as_secs_f32() * 1000.0;
                let format = detect_image_format(&image);
                let dims = image_dimensions(&image);
                sink.emit(format, true, image, dims, Some(latency_ms));
            }
            Err(err) => {
                failures += 1;
                tracing::warn!(%err, failures, "WDA screenshot failed");
                if failures >= MAX_SCREENSHOT_FAILURES {
                    return Err(err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_templates() {
        let cmds = CaptureCommands::default();
        let vars = TemplateVars {
            port: 7100,
            fps: 60,
            name: cmds.receiver_name.clone(),
            udid: None,
        };
        let spec = cmds.uxplay.render(&vars);
        assert_eq!(spec.program, "uxplay");
        assert_eq!(
            spec.args,
            vec![
                "-n",
                "WinIOS Studio",
                "-nh",
                "-fps",
                "60",
                "-a",
                "-vrtp",
                "config-interval=1 ! udpsink host=127.0.0.1 port=7100"
            ]
        );

        let spec = cmds.quicktime.render(&vars);
        assert_eq!(spec.program, "wsl");
        assert!(!spec.args.iter().any(|a| a.contains("udid")));
        assert!(spec.args[3].contains("tcpserversink host=0.0.0.0 port=7100"));

        let spec = cmds.quicktime.render(&TemplateVars {
            udid: Some("00008110-ABC".into()),
            ..vars
        });
        assert_eq!(
            spec.args.last().map(String::as_str),
            Some("--udid=00008110-ABC")
        );
    }

    #[test]
    fn png_and_jpeg_dimensions() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1170u32.to_be_bytes());
        png.extend_from_slice(&2532u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(image_dimensions(&png), Some((1170, 2532)));
        assert_eq!(detect_image_format(&png), FrameFormat::Png);

        // SOI, APP0 (len 4), SOF0 (h=480, w=640).
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x01,
            0xe0, 0x02, 0x80, 0x03,
        ];
        assert_eq!(image_dimensions(&jpeg), Some((640, 480)));
        assert_eq!(detect_image_format(&jpeg), FrameFormat::Jpeg);
        assert_eq!(image_dimensions(b"garbage"), None);
    }

    #[test]
    fn screenshot_interval_is_capped() {
        assert_eq!(screenshot_interval(60), Duration::from_millis(100));
        assert_eq!(screenshot_interval(5), Duration::from_millis(200));
        assert_eq!(screenshot_interval(0), Duration::from_secs(1));
    }
}
