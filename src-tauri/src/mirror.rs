//! Mirror frame transport: `MirrorEngine` frame broadcast → `tauri::ipc::Channel`.
//!
//! ## Why base64?
//!
//! A `Channel<T: Serialize>` message is JSON. Serializing `Vec<u8>` as JSON
//! yields an array of numbers (~3.5–4× the payload size and very slow to parse
//! in JS), while base64 is 1.33× and decodes with a tight `atob` loop. Raw
//! `InvokeResponseBody::Raw` would avoid the overhead but loses the frame
//! metadata (seq, size, format, keyframe, timestamp) unless we invent a binary
//! header; at mirror resolutions (≈ 100–300 KiB/frame) base64 JSON stays well
//! within budget, keeps the payload self-describing and debuggable, and the UI
//! drops frames while a decode is in flight, so there is no backlog.
//!
//! ## Lag handling
//!
//! The engine's frame broadcast is bounded. If the forwarder lags, frames are
//! dropped; for H.264 that would corrupt the decoder state, so the
//! [`FrameGate`] then suppresses delta frames until the next keyframe.

use std::sync::Arc;

use base64::Engine as _;
use serde::Serialize;
use tauri::ipc::{Channel, IpcResponse};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::sync::CancellationToken;
use winios_mirror_engine::{FrameFormat, VideoFrame};

/// One frame as delivered to the webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorFramePayload {
    /// Frame sequence number.
    pub seq: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `jpeg` | `png` | `h264` (Annex-B access unit).
    pub format: FrameFormat,
    /// Whether this is a keyframe (always true for still images).
    pub keyframe: bool,
    /// Capture timestamp in microseconds.
    pub timestamp_us: u64,
    /// Base64 (standard alphabet, padded) frame bytes.
    pub data: String,
}

impl MirrorFramePayload {
    /// Encode a frame for the channel.
    pub fn from_frame(frame: &VideoFrame) -> Self {
        Self {
            seq: frame.seq,
            width: frame.width,
            height: frame.height,
            format: frame.format,
            keyframe: frame.keyframe,
            timestamp_us: frame.timestamp_us,
            data: base64::engine::general_purpose::STANDARD.encode(&frame.data),
        }
    }
}

/// Decides which frames may be forwarded so the H.264 decoder never sees a
/// delta frame whose reference was dropped.
#[derive(Debug, Clone)]
pub struct FrameGate {
    awaiting_keyframe: bool,
    dropped: u64,
}

impl Default for FrameGate {
    fn default() -> Self {
        // A session must start on a keyframe.
        Self {
            awaiting_keyframe: true,
            dropped: 0,
        }
    }
}

impl FrameGate {
    /// Whether `frame` should be forwarded.
    pub fn admit(&mut self, frame: &VideoFrame) -> bool {
        if frame.format != FrameFormat::H264 {
            return true;
        }
        if frame.keyframe {
            self.awaiting_keyframe = false;
            return true;
        }
        if self.awaiting_keyframe {
            self.dropped += 1;
            return false;
        }
        true
    }

    /// The receiver skipped `n` frames.
    pub fn on_lagged(&mut self, n: u64) {
        self.dropped += n;
        self.awaiting_keyframe = true;
    }

    /// Frames dropped so far (lag + gating).
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// Forward frames to `channel` until cancelled, the engine closes the
/// broadcast, or the webview drops the channel.
pub async fn forward_frames<T>(
    mut rx: broadcast::Receiver<Arc<VideoFrame>>,
    channel: Channel<T>,
    encode: impl Fn(&VideoFrame) -> T,
    cancel: CancellationToken,
) where
    T: IpcResponse,
{
    let mut gate = FrameGate::default();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            received = rx.recv() => match received {
                Ok(frame) => {
                    if !gate.admit(&frame) {
                        continue;
                    }
                    if let Err(err) = channel.send(encode(&frame)) {
                        tracing::info!(%err, "mirror channel closed by the webview");
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    tracing::debug!(n, "mirror forwarder lagged; waiting for keyframe");
                    gate.on_lagged(n);
                }
                Err(RecvError::Closed) => break,
            },
        }
    }
    tracing::debug!(dropped = gate.dropped(), "mirror forwarder stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;
    use tauri::ipc::InvokeResponseBody;

    fn frame(seq: u64, format: FrameFormat, keyframe: bool) -> VideoFrame {
        VideoFrame {
            seq,
            width: 1179,
            height: 2556,
            format,
            keyframe,
            timestamp_us: 1_000 * seq,
            data: bytes::Bytes::copy_from_slice(&[0, 0, 0, 1, 0x65, seq as u8]),
        }
    }

    #[test]
    fn payload_encoding_is_camel_case_base64() {
        let p = MirrorFramePayload::from_frame(&frame(3, FrameFormat::H264, true));
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["seq"], 3);
        assert_eq!(json["format"], "h264");
        assert_eq!(json["timestampUs"], 3000);
        assert_eq!(json["keyframe"], true);
        assert_eq!(json["data"], "AAAAAWUD");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(p.data)
            .unwrap();
        assert_eq!(decoded, vec![0, 0, 0, 1, 0x65, 3]);
    }

    #[test]
    fn gate_waits_for_keyframes_on_h264_only() {
        let mut g = FrameGate::default();
        assert!(!g.admit(&frame(1, FrameFormat::H264, false)));
        assert!(g.admit(&frame(2, FrameFormat::H264, true)));
        assert!(g.admit(&frame(3, FrameFormat::H264, false)));
        g.on_lagged(5);
        assert!(!g.admit(&frame(9, FrameFormat::H264, false)));
        assert!(g.admit(&frame(10, FrameFormat::Jpeg, false)));
        assert!(g.admit(&frame(11, FrameFormat::H264, true)));
        assert_eq!(g.dropped(), 7);
    }

    #[tokio::test]
    async fn forwards_frames_through_a_channel() {
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = received.clone();
        let channel: Channel<MirrorFramePayload> = Channel::new(move |body| {
            if let InvokeResponseBody::Json(json) = body {
                sink.lock().unwrap().push(json);
            }
            Ok(())
        });
        let (tx, rx) = broadcast::channel(8);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(forward_frames(
            rx,
            channel,
            MirrorFramePayload::from_frame,
            cancel.clone(),
        ));
        tx.send(Arc::new(frame(1, FrameFormat::H264, false)))
            .unwrap(); // gated
        tx.send(Arc::new(frame(2, FrameFormat::H264, true)))
            .unwrap();
        tx.send(Arc::new(frame(3, FrameFormat::H264, false)))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(tx); // closes the broadcast → forwarder exits
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        let got = received.lock().unwrap().clone();
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("\"seq\":2"));
        assert!(got[1].contains("\"seq\":3"));
    }
}
