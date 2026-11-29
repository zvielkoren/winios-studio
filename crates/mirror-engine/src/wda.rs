//! WebDriverAgent (WDA) HTTP client.
//!
//! WDA runs on the iPhone and is reachable from Windows through
//! `iproxy 8100 8100` (usbmuxd port forwarding), so the default base URL is
//! `http://127.0.0.1:8100`. Touch input uses the W3C WebDriver *actions* API with a
//! `touch` pointer; hardware buttons use WDA's custom `/wda/*` endpoints.
//!
//! All JSON payload construction and response parsing lives in pure functions
//! (`*_actions`, `parse_*`) so it can be unit tested without a device.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use reqwest::Method;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use winios_core::{HardwareButton, TouchGesture};

use crate::{MirrorError, Result};

/// Default per-request timeout. Generous because a swipe action only returns once
/// the gesture has been performed on the device.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect timeout (WDA is always local through iproxy).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for the `GET /status` readiness probe.
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);
/// Hold time of a tap (`pointerDown` → `pointerUp`).
pub const TAP_HOLD_MS: u64 = 50;
/// Identifier of the W3C touch pointer source.
const POINTER_ID: &str = "finger1";

/// Low-level failure of a WDA call, before mapping to [`MirrorError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WdaFailure {
    /// The session id is unknown to WDA (expired, WDA restarted, ...).
    InvalidSession,
    /// Any other transport / HTTP / protocol error.
    Other(String),
}

impl From<WdaFailure> for MirrorError {
    fn from(f: WdaFailure) -> Self {
        match f {
            WdaFailure::InvalidSession => MirrorError::Wda("invalid session id".into()),
            WdaFailure::Other(msg) => MirrorError::Wda(msg),
        }
    }
}

/// WebDriverAgent HTTP client.
///
/// Cheap to clone: clones share the HTTP connection pool and the cached WDA session,
/// which is created lazily on the first session-scoped call and transparently
/// recreated when WDA reports `invalid session id`.
#[derive(Debug, Clone)]
pub struct WdaClient {
    base_url: String,
    http: reqwest::Client,
    session: Arc<Mutex<Option<String>>>,
}

impl WdaClient {
    /// Create a client for e.g. `http://127.0.0.1:8100`.
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            // WDA is always reached on localhost through iproxy; never route it
            // through a system/corporate proxy.
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self::with_http_client(base_url, http)
    }

    /// Create a client that uses a caller-provided [`reqwest::Client`].
    pub fn with_http_client(base_url: impl Into<String>, http: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into(),
            http,
            session: Arc::new(Mutex::new(None)),
        }
    }

    /// Base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The currently cached WDA session id, if one has been created.
    pub async fn session_id(&self) -> Option<String> {
        self.session.lock().await.clone()
    }

    /// Forget the cached session; the next session-scoped call creates a new one.
    pub async fn reset_session(&self) {
        *self.session.lock().await = None;
    }

    /// `GET /status` — true if WDA is reachable (and reports `value.ready`
    /// when that field is present).
    #[tracing::instrument(skip(self), fields(base_url = %self.base_url))]
    pub async fn is_ready(&self) -> bool {
        match self
            .call(Method::GET, "/status", None, Some(STATUS_TIMEOUT))
            .await
        {
            Ok(body) => parse_status_ready(&body),
            Err(err) => {
                tracing::debug!(?err, "WDA status probe failed");
                false
            }
        }
    }

    /// Perform a touch gesture (device points).
    #[tracing::instrument(skip(self))]
    pub async fn gesture(&self, gesture: TouchGesture) -> Result<()> {
        let payload = gesture_actions(&gesture)?;
        self.session_call(Method::POST, "/actions", Some(&payload))
            .await?;
        Ok(())
    }

    /// Press a hardware button / rotate.
    ///
    /// * `Home` → `POST /wda/homescreen`
    /// * `Lock` → toggles `POST /wda/lock` / `POST /wda/unlock` based on `GET /wda/locked`
    /// * `VolumeUp` / `VolumeDown` → `POST /session/{id}/wda/pressButton`
    /// * `Rotate` → toggles `/session/{id}/orientation` between `PORTRAIT` and `LANDSCAPE`
    #[tracing::instrument(skip(self))]
    pub async fn press(&self, button: HardwareButton) -> Result<()> {
        let empty = json!({});
        match button {
            HardwareButton::Home => {
                self.call(Method::POST, "/wda/homescreen", Some(&empty), None)
                    .await?;
            }
            HardwareButton::Lock => {
                let body = self.call(Method::GET, "/wda/locked", None, None).await?;
                let locked = parse_locked(&body)?;
                let path = if locked { "/wda/unlock" } else { "/wda/lock" };
                self.call(Method::POST, path, Some(&empty), None).await?;
            }
            HardwareButton::VolumeUp | HardwareButton::VolumeDown => {
                let name = if button == HardwareButton::VolumeUp {
                    "volumeUp"
                } else {
                    "volumeDown"
                };
                self.session_call(
                    Method::POST,
                    "/wda/pressButton",
                    Some(&press_button_payload(name)),
                )
                .await?;
            }
            HardwareButton::Rotate => {
                let body = self.session_call(Method::GET, "/orientation", None).await?;
                let current = parse_orientation(&body)?;
                let next = next_orientation(&current);
                self.session_call(
                    Method::POST,
                    "/orientation",
                    Some(&json!({ "orientation": next })),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Screen size in points `(width, height)`.
    #[tracing::instrument(skip(self))]
    pub async fn window_size(&self) -> Result<(f64, f64)> {
        let body = self.session_call(Method::GET, "/window/size", None).await?;
        parse_window_size(&body)
    }

    /// One PNG screenshot (`GET /screenshot`, base64 decoded).
    #[tracing::instrument(level = "debug", skip(self))]
    pub async fn screenshot(&self) -> Result<bytes::Bytes> {
        let body = self.call(Method::GET, "/screenshot", None, None).await?;
        decode_screenshot(&body)
    }

    // ------------------------------------------------------------------
    // Internals
    // ------------------------------------------------------------------

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }

    /// Perform one HTTP call and return the parsed JSON body.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<Value, WdaFailure> {
        let mut req = self.http.request(method.clone(), self.url(path));
        if let Some(body) = body {
            req = req.json(body);
        }
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| WdaFailure::Other(format!("{method} {path}: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| WdaFailure::Other(format!("{method} {path}: reading body: {e}")))?;
        let parsed = serde_json::from_slice::<Value>(&bytes);
        if let Ok(json) = &parsed {
            if let Some(failure) = response_failure(json) {
                return Err(match failure {
                    WdaFailure::Other(msg) => WdaFailure::Other(format!("{method} {path}: {msg}")),
                    other => other,
                });
            }
        }
        if !status.is_success() {
            let snippet: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
            return Err(WdaFailure::Other(format!(
                "{method} {path}: HTTP {status}: {snippet}"
            )));
        }
        parsed.map_err(|e| WdaFailure::Other(format!("{method} {path}: invalid JSON: {e}")))
    }

    /// Create a new WDA session (`POST /session`).
    async fn create_session(&self) -> Result<String> {
        let body = self
            .call(
                Method::POST,
                "/session",
                Some(&json!({ "capabilities": {} })),
                None,
            )
            .await?;
        let id = parse_session_id(&body)
            .ok_or_else(|| MirrorError::Wda("POST /session: response has no sessionId".into()))?;
        tracing::debug!(session_id = %id, "created WDA session");
        Ok(id)
    }

    /// Cached session id, creating a session if needed. The lock is held during
    /// creation so concurrent callers never create duplicate sessions.
    async fn ensure_session(&self) -> Result<String> {
        let mut guard = self.session.lock().await;
        if let Some(id) = guard.as_ref() {
            return Ok(id.clone());
        }
        let id = self.create_session().await?;
        *guard = Some(id.clone());
        Ok(id)
    }

    /// Forget `id` if it is still the cached session.
    async fn invalidate_session(&self, id: &str) {
        let mut guard = self.session.lock().await;
        if guard.as_deref() == Some(id) {
            *guard = None;
        }
    }

    /// Call `/session/{id}{suffix}`, recreating the session once on `invalid session id`.
    async fn session_call(
        &self,
        method: Method,
        suffix: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut attempt = 0;
        loop {
            let id = self.ensure_session().await?;
            let path = format!("/session/{id}{suffix}");
            match self.call(method.clone(), &path, body, None).await {
                Ok(v) => return Ok(v),
                Err(WdaFailure::InvalidSession) if attempt == 0 => {
                    tracing::info!(session_id = %id, "WDA session expired, recreating");
                    self.invalidate_session(&id).await;
                    attempt += 1;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

// ----------------------------------------------------------------------
// Pure payload builders
// ----------------------------------------------------------------------

/// W3C requires integer pointer coordinates.
fn coord(v: f64) -> i64 {
    // `as` saturates for out-of-range floats; inputs are validated as finite.
    v.round() as i64
}

fn validate_point(x: f64, y: f64) -> Result<()> {
    if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 {
        Ok(())
    } else {
        Err(MirrorError::Wda(format!(
            "invalid touch coordinates ({x}, {y})"
        )))
    }
}

fn pointer_sequence(actions: Vec<Value>) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": POINTER_ID,
            "parameters": { "pointerType": "touch" },
            "actions": actions,
        }]
    })
}

fn move_to(x: f64, y: f64, duration_ms: u64) -> Value {
    json!({ "type": "pointerMove", "duration": duration_ms, "origin": "viewport", "x": coord(x), "y": coord(y) })
}

fn down() -> Value {
    json!({ "type": "pointerDown", "button": 0 })
}

fn up() -> Value {
    json!({ "type": "pointerUp", "button": 0 })
}

fn pause(duration_ms: u64) -> Value {
    json!({ "type": "pause", "duration": duration_ms })
}

/// W3C actions payload for a tap: move → down → pause 50 ms → up.
pub fn tap_actions(x: f64, y: f64) -> Value {
    pointer_sequence(vec![move_to(x, y, 0), down(), pause(TAP_HOLD_MS), up()])
}

/// W3C actions payload for a long press held for `duration_ms`.
pub fn long_press_actions(x: f64, y: f64, duration_ms: u64) -> Value {
    pointer_sequence(vec![move_to(x, y, 0), down(), pause(duration_ms), up()])
}

/// W3C actions payload for a swipe from `(from_x, from_y)` to `(to_x, to_y)` over
/// `duration_ms` (minimum 1 ms so the move is interpolated, not teleported).
pub fn swipe_actions(from_x: f64, from_y: f64, to_x: f64, to_y: f64, duration_ms: u64) -> Value {
    pointer_sequence(vec![
        move_to(from_x, from_y, 0),
        down(),
        move_to(to_x, to_y, duration_ms.max(1)),
        up(),
    ])
}

/// Build the W3C actions payload for any [`TouchGesture`], validating coordinates.
pub fn gesture_actions(gesture: &TouchGesture) -> Result<Value> {
    match *gesture {
        TouchGesture::Tap { x, y } => {
            validate_point(x, y)?;
            Ok(tap_actions(x, y))
        }
        TouchGesture::LongPress { x, y, duration_ms } => {
            validate_point(x, y)?;
            Ok(long_press_actions(x, y, duration_ms))
        }
        TouchGesture::Swipe {
            from_x,
            from_y,
            to_x,
            to_y,
            duration_ms,
        } => {
            validate_point(from_x, from_y)?;
            validate_point(to_x, to_y)?;
            Ok(swipe_actions(from_x, from_y, to_x, to_y, duration_ms))
        }
    }
}

/// Payload for `POST /session/{id}/wda/pressButton`.
pub fn press_button_payload(name: &str) -> Value {
    json!({ "name": name })
}

/// Orientation to switch to when rotating from `current`
/// (any landscape variant → `PORTRAIT`, anything else → `LANDSCAPE`).
pub fn next_orientation(current: &str) -> &'static str {
    if current.to_ascii_uppercase().contains("LANDSCAPE") {
        "PORTRAIT"
    } else {
        "LANDSCAPE"
    }
}

// ----------------------------------------------------------------------
// Pure response parsers
// ----------------------------------------------------------------------

/// Detect a W3C (`value.error`) or legacy JSONWP (`status != 0`) error response.
pub(crate) fn response_failure(body: &Value) -> Option<WdaFailure> {
    if let Some(err) = body
        .get("value")
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
    {
        if err.eq_ignore_ascii_case("invalid session id") {
            return Some(WdaFailure::InvalidSession);
        }
        let message = body
            .get("value")
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return Some(WdaFailure::Other(if message.is_empty() {
            err.to_string()
        } else {
            format!("{err}: {message}")
        }));
    }
    match body.get("status").and_then(Value::as_i64) {
        None | Some(0) => None,
        // JSONWP status 6 = NoSuchDriver (invalid session).
        Some(6) => Some(WdaFailure::InvalidSession),
        Some(code) => {
            let detail = match body.get("value") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            Some(WdaFailure::Other(format!("WDA status {code}: {detail}")))
        }
    }
}

/// `GET /status` body → readiness. Absent `value.ready` means ready (HTTP 200).
pub fn parse_status_ready(body: &Value) -> bool {
    body.get("value")
        .and_then(|v| v.get("ready"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Extract the session id from a `POST /session` response (top-level or `value.sessionId`).
pub fn parse_session_id(body: &Value) -> Option<String> {
    body.get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| {
            body.get("value")
                .and_then(|v| v.get("sessionId"))
                .and_then(Value::as_str)
        })
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `GET /session/{id}/window/size` body → `(width, height)` in points.
pub fn parse_window_size(body: &Value) -> Result<(f64, f64)> {
    let value = body.get("value");
    let w = value.and_then(|v| v.get("width")).and_then(Value::as_f64);
    let h = value.and_then(|v| v.get("height")).and_then(Value::as_f64);
    match (w, h) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Ok((w, h)),
        _ => Err(MirrorError::Wda(format!(
            "unexpected window size response: {body}"
        ))),
    }
}

/// `GET /wda/locked` body → locked flag.
pub fn parse_locked(body: &Value) -> Result<bool> {
    body.get("value")
        .and_then(Value::as_bool)
        .ok_or_else(|| MirrorError::Wda(format!("unexpected /wda/locked response: {body}")))
}

/// `GET /session/{id}/orientation` body → orientation string.
pub fn parse_orientation(body: &Value) -> Result<String> {
    body.get("value")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| MirrorError::Wda(format!("unexpected orientation response: {body}")))
}

/// `GET /screenshot` body → decoded image bytes (base64 may contain line breaks).
pub fn decode_screenshot(body: &Value) -> Result<bytes::Bytes> {
    let encoded = body
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| MirrorError::Wda("screenshot response has no base64 value".into()))?;
    let cleaned: String = encoded
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let data = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|e| MirrorError::Wda(format!("screenshot is not valid base64: {e}")))?;
    if data.is_empty() {
        return Err(MirrorError::Wda("screenshot is empty".into()));
    }
    Ok(bytes::Bytes::from(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_payload_shape() {
        let v = tap_actions(100.4, 200.6);
        let seq = &v["actions"][0];
        assert_eq!(seq["type"], "pointer");
        assert_eq!(seq["parameters"]["pointerType"], "touch");
        let a = seq["actions"].as_array().unwrap();
        assert_eq!(a.len(), 4);
        assert_eq!(a[0]["type"], "pointerMove");
        assert_eq!(a[0]["x"], 100);
        assert_eq!(a[0]["y"], 201);
        assert_eq!(a[1]["type"], "pointerDown");
        assert_eq!(a[2], json!({"type": "pause", "duration": 50}));
        assert_eq!(a[3]["type"], "pointerUp");
    }

    #[test]
    fn long_press_and_swipe_payloads() {
        let lp = long_press_actions(1.0, 2.0, 800);
        assert_eq!(lp["actions"][0]["actions"][2]["duration"], 800);

        let sw = swipe_actions(10.0, 500.0, 10.0, 100.0, 300);
        let a = sw["actions"][0]["actions"].as_array().unwrap();
        assert_eq!(a[0]["y"], 500);
        assert_eq!(a[2]["type"], "pointerMove");
        assert_eq!(a[2]["duration"], 300);
        assert_eq!(a[2]["y"], 100);
        assert_eq!(a[3]["type"], "pointerUp");

        let instant = swipe_actions(0.0, 0.0, 1.0, 1.0, 0);
        assert_eq!(instant["actions"][0]["actions"][2]["duration"], 1);
    }

    #[test]
    fn gesture_validation() {
        assert!(gesture_actions(&TouchGesture::Tap {
            x: f64::NAN,
            y: 1.0
        })
        .is_err());
        assert!(gesture_actions(&TouchGesture::Tap { x: -1.0, y: 1.0 }).is_err());
        assert!(gesture_actions(&TouchGesture::Swipe {
            from_x: 0.0,
            from_y: 0.0,
            to_x: f64::INFINITY,
            to_y: 0.0,
            duration_ms: 10
        })
        .is_err());
        assert!(gesture_actions(&TouchGesture::LongPress {
            x: 5.0,
            y: 5.0,
            duration_ms: 500
        })
        .is_ok());
    }

    #[test]
    fn orientation_toggle() {
        assert_eq!(next_orientation("PORTRAIT"), "LANDSCAPE");
        assert_eq!(next_orientation("LANDSCAPE"), "PORTRAIT");
        assert_eq!(
            next_orientation("UIA_DEVICE_ORIENTATION_LANDSCAPERIGHT"),
            "PORTRAIT"
        );
        assert_eq!(
            next_orientation("UIA_DEVICE_ORIENTATION_PORTRAIT_UPSIDEDOWN"),
            "LANDSCAPE"
        );
    }

    #[test]
    fn parses_responses() {
        assert!(parse_status_ready(&json!({"value": {"ready": true}})));
        assert!(!parse_status_ready(&json!({"value": {"ready": false}})));
        assert!(parse_status_ready(&json!({"value": {"state": "success"}})));

        assert_eq!(
            parse_session_id(&json!({"sessionId": "A", "value": {}})).as_deref(),
            Some("A")
        );
        assert_eq!(
            parse_session_id(&json!({"value": {"sessionId": "B"}})).as_deref(),
            Some("B")
        );
        assert_eq!(parse_session_id(&json!({"value": {}})), None);

        assert_eq!(
            parse_window_size(&json!({"value": {"width": 390, "height": 844}})).unwrap(),
            (390.0, 844.0)
        );
        assert!(parse_window_size(&json!({"value": {}})).is_err());
        assert!(parse_locked(&json!({"value": true})).unwrap());
        assert_eq!(
            parse_orientation(&json!({"value": "PORTRAIT"})).unwrap(),
            "PORTRAIT"
        );
    }

    #[test]
    fn detects_errors() {
        assert_eq!(
            response_failure(&json!({"value": {"error": "invalid session id", "message": "x"}})),
            Some(WdaFailure::InvalidSession)
        );
        assert_eq!(
            response_failure(&json!({"status": 6, "value": "gone"})),
            Some(WdaFailure::InvalidSession)
        );
        assert!(matches!(
            response_failure(&json!({"value": {"error": "unknown error", "message": "boom"}})),
            Some(WdaFailure::Other(m)) if m == "unknown error: boom"
        ));
        assert!(matches!(
            response_failure(&json!({"status": 13, "value": "oops"})),
            Some(WdaFailure::Other(m)) if m.contains("oops")
        ));
        assert_eq!(response_failure(&json!({"status": 0, "value": null})), None);
        assert_eq!(response_failure(&json!({"value": {"ready": true}})), None);
    }

    #[test]
    fn decodes_screenshot_with_newlines() {
        let png = [0x89u8, b'P', b'N', b'G', 1, 2, 3];
        let enc = base64::engine::general_purpose::STANDARD.encode(png);
        let wrapped = format!("{}\r\n{}", &enc[..4], &enc[4..]);
        let out = decode_screenshot(&json!({ "value": wrapped })).unwrap();
        assert_eq!(&out[..], &png);
        assert!(decode_screenshot(&json!({ "value": "!!!" })).is_err());
        assert!(decode_screenshot(&json!({ "value": 3 })).is_err());
    }
}
