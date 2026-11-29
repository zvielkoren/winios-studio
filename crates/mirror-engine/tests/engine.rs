#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end MirrorEngine tests: WdaScreenshot against wiremock, UxPlay/QuickTime
//! against loopback sockets with a scripted CommandRunner (no real processes).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use winios_core::process::mock::MockCommandRunner;
use winios_core::{
    AppEvent, CommandOutput, CommandRunner, CommandSpec, EventBus, LineStream, MirrorConfig,
    MirrorState, StreamLine, VideoBackend,
};
use winios_mirror_engine::{FrameFormat, MirrorEngine, MirrorError, VideoFrame};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Runner whose streamed processes stay alive until `exit` is called.
#[derive(Debug, Default)]
struct HangingRunner {
    calls: Mutex<Vec<CommandSpec>>,
    senders: Mutex<Vec<mpsc::Sender<StreamLine>>>,
}

impl HangingRunner {
    fn calls(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap().clone()
    }

    async fn exit(&self, code: i32) {
        let senders: Vec<_> = self.senders.lock().unwrap().drain(..).collect();
        for tx in senders {
            let _ = tx
                .send(StreamLine::Stderr("fatal: device gone".into()))
                .await;
            let _ = tx.send(StreamLine::Exit(Some(code))).await;
        }
    }
}

#[async_trait]
impl CommandRunner for HangingRunner {
    async fn run(&self, spec: &CommandSpec) -> winios_core::Result<CommandOutput> {
        self.calls.lock().unwrap().push(spec.clone());
        Ok(CommandOutput::ok(""))
    }

    async fn stream(&self, spec: &CommandSpec) -> winios_core::Result<LineStream> {
        self.calls.lock().unwrap().push(spec.clone());
        let (tx, rx) = mpsc::channel(16);
        self.senders.lock().unwrap().push(tx);
        Ok(LineStream::from_parts(rx, CancellationToken::new()))
    }
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v
}

/// SPS of a 1280x720 x264 High profile stream.
const SPS_720P: &[u8] = &[
    0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9, 0x40, 0x50, 0x05, 0xbb, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00,
    0x10, 0x00, 0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60,
];
const PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];

fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![0x80, if marker { 0x80 | 96 } else { 96 }];
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(&ts.to_be_bytes());
    p.extend_from_slice(&7u32.to_be_bytes());
    p.extend_from_slice(payload);
    p
}

fn stap_a(nals: &[&[u8]]) -> Vec<u8> {
    let mut v = vec![0x78];
    for n in nals {
        v.extend_from_slice(&(n.len() as u16).to_be_bytes());
        v.extend_from_slice(n);
    }
    v
}

async fn next_frame(rx: &mut broadcast::Receiver<Arc<VideoFrame>>) -> Arc<VideoFrame> {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for a frame")
        .unwrap()
}

async fn wait_state(engine: &MirrorEngine, state: MirrorState) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while engine.status().state != state {
        assert!(
            tokio::time::Instant::now() < deadline,
            "state never became {state:?}: {:?}",
            engine.status()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn drain_states(rx: &mut broadcast::Receiver<AppEvent>) -> Vec<MirrorState> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::MirrorStatus(s) = ev {
            out.push(s.state);
        }
    }
    out
}

#[tokio::test]
async fn wda_screenshot_backend_streams_png_frames() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": {"ready": true}})))
        .mount(&server)
        .await;
    let b64 = base64::engine::general_purpose::STANDARD.encode(png(1170, 2532));
    Mock::given(method("GET"))
        .and(path("/screenshot"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": b64 })))
        .mount(&server)
        .await;

    let bus = EventBus::default();
    let mut events = bus.subscribe();
    let config = MirrorConfig {
        backend: VideoBackend::WdaScreenshot,
        wda_url: server.uri(),
        video_port: 0,
        target_fps: 60,
    };
    let engine = MirrorEngine::new(MockCommandRunner::new().shared(), config, bus);
    let mut frames = engine.subscribe_frames();
    engine.start(None).await.unwrap();

    let f0 = next_frame(&mut frames).await;
    let f1 = next_frame(&mut frames).await;
    assert_eq!(f0.format, FrameFormat::Png);
    assert!(f0.keyframe);
    assert_eq!((f0.width, f0.height), (1170, 2532));
    assert_eq!(f1.seq, f0.seq + 1);
    assert!(f1.timestamp_us >= f0.timestamp_us);
    // Polling is capped at 10 fps → ~100 ms apart.
    assert!(f1.timestamp_us - f0.timestamp_us >= 80_000);

    wait_state(&engine, MirrorState::Streaming).await;
    let st = engine.status();
    assert_eq!((st.width, st.height), (1170, 2532));
    assert!(st.latency_ms.is_some());
    assert!(st.fps > 0.0);

    engine.stop().await.unwrap();
    assert_eq!(engine.status().state, MirrorState::Idle);
    let states = drain_states(&mut events);
    assert_eq!(states.first(), Some(&MirrorState::Connecting));
    assert!(states.contains(&MirrorState::Streaming));
    assert_eq!(states.last(), Some(&MirrorState::Idle));

    // Stopping again: nothing to stop.
    assert!(matches!(engine.stop().await, Err(MirrorError::NotRunning)));
}

#[tokio::test]
async fn wda_backend_fails_fast_when_unreachable() {
    let config = MirrorConfig {
        backend: VideoBackend::WdaScreenshot,
        wda_url: "http://127.0.0.1:9".into(),
        ..MirrorConfig::default()
    };
    let engine = MirrorEngine::new(
        MockCommandRunner::new().shared(),
        config,
        EventBus::default(),
    );
    assert!(matches!(engine.start(None).await, Err(MirrorError::Wda(_))));
    assert_eq!(engine.status().state, MirrorState::Error);
    // stop() resets an errored engine to Idle.
    engine.stop().await.unwrap();
    assert_eq!(engine.status().state, MirrorState::Idle);
}

#[tokio::test]
async fn wda_backend_errors_after_repeated_screenshot_failures() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": {"ready": true}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/screenshot"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let config = MirrorConfig {
        backend: VideoBackend::WdaScreenshot,
        wda_url: server.uri(),
        video_port: 0,
        target_fps: 10,
    };
    let engine = MirrorEngine::new(
        MockCommandRunner::new().shared(),
        config,
        EventBus::default(),
    );
    engine.start(None).await.unwrap();
    wait_state(&engine, MirrorState::Error).await;
    assert!(engine.status().message.unwrap().contains("WebDriverAgent"));
    engine.stop().await.unwrap();
}

#[tokio::test]
async fn uxplay_backend_depacketizes_rtp() {
    let runner = Arc::new(HangingRunner::default());
    let port = free_udp_port();
    let config = MirrorConfig {
        backend: VideoBackend::UxPlay,
        video_port: port,
        target_fps: 120,
        ..MirrorConfig::default()
    };
    let engine = MirrorEngine::new(runner.clone(), config, EventBus::default());
    let mut frames = engine.subscribe_frames();
    engine.start(None).await.unwrap();

    let spec = &runner.calls()[0];
    assert_eq!(spec.program, "uxplay");
    assert!(
        spec.args.contains(&"60".to_string()),
        "fps clamped: {:?}",
        spec.args
    );
    assert!(spec.args.contains(&format!(
        "config-interval=1 ! udpsink host=127.0.0.1 port={port}"
    )));

    let tx = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dest = ("127.0.0.1", port);
    // Keyframe: STAP-A(SPS, PPS) + IDR, then a delta frame.
    tx.send_to(&rtp(1, 3000, false, &stap_a(&[SPS_720P, PPS])), dest)
        .await
        .unwrap();
    tx.send_to(&rtp(2, 3000, true, &[0x65, 0x88, 0x80, 0x40]), dest)
        .await
        .unwrap();
    tx.send_to(&rtp(3, 6000, true, &[0x41, 0x9a, 0x02]), dest)
        .await
        .unwrap();

    let key = next_frame(&mut frames).await;
    assert_eq!(key.format, FrameFormat::H264);
    assert!(key.keyframe);
    assert_eq!((key.width, key.height), (1280, 720));
    assert!(key.data.starts_with(&[0, 0, 0, 1, 0x67]));
    let delta = next_frame(&mut frames).await;
    assert!(!delta.keyframe);
    assert_eq!((delta.width, delta.height), (1280, 720));
    assert_eq!(&delta.data[..], &[0, 0, 0, 1, 0x41, 0x9a, 0x02]);

    wait_state(&engine, MirrorState::Streaming).await;

    // Helper dies → session errors with the helper's last output.
    runner.exit(1).await;
    wait_state(&engine, MirrorState::Error).await;
    let msg = engine.status().message.unwrap();
    assert!(msg.contains("uxplay exited (code 1)"), "{msg}");
    assert!(msg.contains("device gone"), "{msg}");
    engine.stop().await.unwrap();
}

#[tokio::test]
async fn uxplay_missing_binary_fails_start() {
    let config = MirrorConfig {
        backend: VideoBackend::UxPlay,
        video_port: free_udp_port(),
        ..MirrorConfig::default()
    };
    let engine = MirrorEngine::new(
        MockCommandRunner::new().shared(),
        config,
        EventBus::default(),
    );
    let err = engine.start(None).await.unwrap_err();
    assert!(matches!(
        err,
        MirrorError::Core(winios_core::CoreError::BinaryNotFound(_))
    ));
    assert_eq!(engine.status().state, MirrorState::Error);
}

#[tokio::test]
async fn quicktime_backend_reads_annexb_from_helper_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let runner = Arc::new(HangingRunner::default());
    let config = MirrorConfig {
        backend: VideoBackend::QuickTimeUsb,
        video_port: port,
        ..MirrorConfig::default()
    };
    let engine = MirrorEngine::new(runner.clone(), config, EventBus::default());
    let mut frames = engine.subscribe_frames();
    engine.start(Some("00008110-TEST".into())).await.unwrap();

    let spec = &runner.calls()[0];
    assert_eq!(spec.program, "wsl");
    assert_eq!(spec.args.last().unwrap(), "--udid=00008110-TEST");

    let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut stream = Vec::new();
    for nal in [
        &[0x09, 0xf0][..],
        SPS_720P,
        PPS,
        &[0x65, 0x88, 0x80, 0x40],
        &[0x09, 0xf0],
        &[0x41, 0x9a, 0x02],
        // A NAL is only complete once the next start code is seen, so the delta
        // frame is delivered when the following AU's AUD + slice arrive.
        &[0x09, 0xf0],
        &[0x41, 0x9a, 0x03],
    ] {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(nal);
    }
    // Deliver in awkward chunks.
    for chunk in stream.chunks(7) {
        sock.write_all(chunk).await.unwrap();
        sock.flush().await.unwrap();
    }

    let key = next_frame(&mut frames).await;
    assert!(key.keyframe);
    assert_eq!((key.width, key.height), (1280, 720));
    let delta = next_frame(&mut frames).await;
    assert!(!delta.keyframe);
    assert_eq!(
        &delta.data[..],
        &[0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x41, 0x9a, 0x02]
    );

    // Helper closes the stream → Error.
    drop(sock);
    wait_state(&engine, MirrorState::Error).await;
    assert!(engine.status().message.unwrap().contains("closed"));
    engine.stop().await.unwrap();
    assert_eq!(engine.status().state, MirrorState::Idle);
}

#[tokio::test]
async fn restart_replaces_session() {
    let runner = Arc::new(HangingRunner::default());
    let config = MirrorConfig {
        backend: VideoBackend::UxPlay,
        video_port: free_udp_port(),
        ..MirrorConfig::default()
    };
    let engine = MirrorEngine::new(runner.clone(), config, EventBus::default());
    engine.start(None).await.unwrap();
    // Second start must release the UDP port of the first session before rebinding.
    engine.start(None).await.unwrap();
    assert_eq!(runner.calls().len(), 2);
    assert!(engine.is_running().await);
    engine.stop().await.unwrap();
    assert!(!engine.is_running().await);
}

// ----------------------------------------------------------------------
// UsbScreenshot (idevicescreenshot)
// ----------------------------------------------------------------------

/// Fake libimobiledevice: `idevicescreenshot` writes a PNG to its last argument
/// once the developer disk image is "mounted".
#[derive(Debug)]
struct ScreenshotRunner {
    calls: Mutex<Vec<CommandSpec>>,
    mounted: std::sync::atomic::AtomicBool,
    version: &'static str,
}

impl ScreenshotRunner {
    fn new(mounted: bool, version: &'static str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            mounted: std::sync::atomic::AtomicBool::new(mounted),
            version,
        }
    }

    fn programs(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.program.clone())
            .collect()
    }
}

#[async_trait]
impl CommandRunner for ScreenshotRunner {
    async fn run(&self, spec: &CommandSpec) -> winios_core::Result<CommandOutput> {
        use std::sync::atomic::Ordering;
        self.calls.lock().unwrap().push(spec.clone());
        match spec.program.as_str() {
            "idevicescreenshot" if self.mounted.load(Ordering::SeqCst) => {
                let path = spec.args.last().unwrap();
                std::fs::write(path, png(1170, 2532)).unwrap();
                Ok(CommandOutput::ok(format!("Screenshot saved to {path}")))
            }
            "idevicescreenshot" => Ok(CommandOutput::failed(
                1,
                "Could not start screenshotr service! Remember that you have to mount the \
                 Developer disk image on your device if you want to use the screenshotr service.",
            )),
            "ideviceinfo" => Ok(CommandOutput::ok(format!("{}\n", self.version))),
            "ideviceimagemounter" => {
                self.mounted.store(true, Ordering::SeqCst);
                Ok(CommandOutput::ok("Status: Complete"))
            }
            other => panic!("unexpected command {other}"),
        }
    }

    async fn stream(&self, spec: &CommandSpec) -> winios_core::Result<LineStream> {
        panic!("unexpected stream {}", spec.program)
    }
}

fn usb_config() -> MirrorConfig {
    MirrorConfig {
        backend: VideoBackend::UsbScreenshot,
        ..MirrorConfig::default()
    }
}

#[tokio::test]
async fn usb_screenshot_backend_streams_png_frames() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScreenshotRunner::new(true, "16.7.2"));
    let engine = MirrorEngine::new(runner.clone(), usb_config(), EventBus::default())
        .with_screenshot_path(dir.path().join("shot.png"))
        .with_ddi_dir(dir.path().join("ddi"));
    let mut frames = engine.subscribe_frames();
    engine.start(Some("udid-1".into())).await.unwrap();

    let first = next_frame(&mut frames).await;
    assert_eq!(first.format, FrameFormat::Png);
    assert_eq!((first.width, first.height), (1170, 2532));
    let second = next_frame(&mut frames).await;
    assert_eq!(second.seq, first.seq + 1);
    wait_state(&engine, MirrorState::Streaming).await;

    let call = runner.calls.lock().unwrap()[0].clone();
    assert_eq!(call.args[..2], ["-u".to_string(), "udid-1".into()]);
    assert!(!runner
        .programs()
        .contains(&"ideviceimagemounter".to_string()));
    engine.stop().await.unwrap();
}

#[tokio::test]
async fn usb_screenshot_mounts_developer_disk_image() {
    let dir = tempfile::tempdir().unwrap();
    let ddi = dir.path().join("ddi");
    std::fs::create_dir_all(ddi.join("16.7")).unwrap();
    std::fs::write(ddi.join("16.7").join("DeveloperDiskImage.dmg"), b"dmg").unwrap();
    std::fs::write(
        ddi.join("16.7").join("DeveloperDiskImage.dmg.signature"),
        b"sig",
    )
    .unwrap();
    let runner = Arc::new(ScreenshotRunner::new(false, "16.7.2"));
    let engine = MirrorEngine::new(runner.clone(), usb_config(), EventBus::default())
        .with_screenshot_path(dir.path().join("shot.png"))
        .with_ddi_dir(&ddi);
    let mut frames = engine.subscribe_frames();
    engine.start(None).await.unwrap();
    assert_eq!(next_frame(&mut frames).await.format, FrameFormat::Png);
    assert_eq!(
        runner.programs()[..4],
        [
            "idevicescreenshot",
            "ideviceinfo",
            "ideviceimagemounter",
            "idevicescreenshot"
        ]
    );
    engine.stop().await.unwrap();
}

#[tokio::test]
async fn usb_screenshot_without_disk_image_explains_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScreenshotRunner::new(false, "16.7.2"));
    let engine = MirrorEngine::new(runner.clone(), usb_config(), EventBus::default())
        .with_screenshot_path(dir.path().join("shot.png"))
        .with_ddi_dir(dir.path().join("ddi"));
    let err = engine.start(None).await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, MirrorError::Capture(_)), "{err:?}");
    assert!(
        msg.contains("developer disk image") && msg.contains("16.7"),
        "{msg}"
    );
    assert_eq!(engine.status().state, MirrorState::Error);

    let runner = Arc::new(ScreenshotRunner::new(false, "17.5"));
    let engine = MirrorEngine::new(runner, usb_config(), EventBus::default())
        .with_screenshot_path(dir.path().join("shot.png"))
        .with_ddi_dir(dir.path().join("ddi"));
    let msg = engine.start(None).await.unwrap_err().to_string();
    assert!(msg.contains("personalized"), "{msg}");
}
