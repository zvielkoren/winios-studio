//! Pure parsing / encoding for the `flutter run --machine` JSON-RPC protocol.
//!
//! Every protocol message is one line containing a single-element JSON array:
//!
//! ```text
//! [{"event":"app.started","params":{"appId":"..."}}]          // event
//! [{"id":1,"result":{"code":0,"message":"Reloaded ..."}}]      // response
//! [{"id":1,"method":"app.restart","params":{...}}]            // request (stdin)
//! ```
//!
//! Any other line is plain tool output.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A decoded event from the flutter daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DaemonEvent {
    /// `daemon.connected`
    DaemonConnected { version: String, pid: Option<u32> },
    /// `daemon.logMessage`
    DaemonLogMessage { level: String, message: String },
    /// `app.start` — the app id is first known here.
    AppStart {
        app_id: String,
        device_id: Option<String>,
        directory: Option<String>,
        supports_restart: bool,
        launch_mode: Option<String>,
    },
    /// `app.debugPort` — VM service URI.
    AppDebugPort { app_id: String, ws_uri: String },
    /// `app.started` — the app is running and ready for reloads.
    AppStarted { app_id: String },
    /// `app.progress`
    AppProgress {
        app_id: String,
        id: Option<String>,
        progress_id: Option<String>,
        message: Option<String>,
        finished: bool,
    },
    /// `app.log`
    AppLog {
        app_id: String,
        log: String,
        error: bool,
    },
    /// `app.stop`
    AppStop {
        app_id: String,
        error: Option<String>,
    },
    /// Any event not modelled above.
    Other { event: String, params: Value },
}

/// Response to a request sent on stdin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonResponse {
    pub id: u64,
    pub result: Option<Value>,
    pub error: Option<String>,
}

impl DaemonResponse {
    /// `Ok(message)` if the request succeeded. `app.restart` reports failures as
    /// `{"code": non-zero, "message": ...}` inside `result`.
    pub fn outcome(&self) -> Result<String, String> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let code = self
            .result
            .as_ref()
            .and_then(|r| r.get("code"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let message = self
            .result
            .as_ref()
            .and_then(|r| r.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if code == 0 {
            Ok(message)
        } else {
            Err(if message.is_empty() {
                format!("flutter returned code {code}")
            } else {
                message
            })
        }
    }
}

/// One decoded protocol line.
#[derive(Debug, Clone, PartialEq)]
pub enum MachineMessage {
    Event(DaemonEvent),
    Response(DaemonResponse),
}

fn s(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
}

fn b(params: &Value, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn error_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| other.to_string()),
    }
}

fn decode_event(event: &str, params: Value) -> DaemonEvent {
    let app_id = || s(&params, "appId").unwrap_or_default();
    match event {
        "daemon.connected" => DaemonEvent::DaemonConnected {
            version: s(&params, "version").unwrap_or_default(),
            pid: params
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok()),
        },
        "daemon.logMessage" => DaemonEvent::DaemonLogMessage {
            level: s(&params, "level").unwrap_or_default(),
            message: s(&params, "message").unwrap_or_default(),
        },
        "app.start" => DaemonEvent::AppStart {
            app_id: app_id(),
            device_id: s(&params, "deviceId"),
            directory: s(&params, "directory"),
            supports_restart: b(&params, "supportsRestart"),
            launch_mode: s(&params, "launchMode"),
        },
        "app.debugPort" => DaemonEvent::AppDebugPort {
            app_id: app_id(),
            ws_uri: s(&params, "wsUri").unwrap_or_default(),
        },
        "app.started" => DaemonEvent::AppStarted { app_id: app_id() },
        "app.progress" => DaemonEvent::AppProgress {
            app_id: app_id(),
            id: s(&params, "id"),
            progress_id: s(&params, "progressId"),
            message: s(&params, "message"),
            finished: b(&params, "finished"),
        },
        "app.log" => DaemonEvent::AppLog {
            app_id: app_id(),
            log: s(&params, "log").unwrap_or_default(),
            error: b(&params, "error"),
        },
        "app.stop" => DaemonEvent::AppStop {
            app_id: app_id(),
            error: params.get("error").map(error_string),
        },
        other => DaemonEvent::Other {
            event: other.to_string(),
            params,
        },
    }
}

/// Decode a line of `flutter run --machine` output. Returns `None` for plain text
/// lines and for malformed JSON.
pub fn parse_machine_line(line: &str) -> Option<MachineMessage> {
    let t = line.trim();
    if !(t.starts_with("[{") && t.ends_with("}]")) {
        return None;
    }
    let arr: Vec<Value> = serde_json::from_str(t).ok()?;
    let obj = arr.into_iter().next()?;
    if let Some(event) = obj.get("event").and_then(Value::as_str).map(str::to_string) {
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        return Some(MachineMessage::Event(decode_event(&event, params)));
    }
    if obj.get("method").is_some() {
        // An echoed request (should not happen on stdout); not interesting.
        return None;
    }
    let id = obj.get("id").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })?;
    Some(MachineMessage::Response(DaemonResponse {
        id,
        result: obj.get("result").cloned(),
        error: obj.get("error").map(error_string),
    }))
}

/// Encode a request line (without trailing newline).
pub fn encode_request(id: u64, method: &str, params: Value) -> String {
    json!([{ "id": id, "method": method, "params": params }]).to_string()
}

/// `app.restart` request: hot reload (`full_restart = false`) or hot restart.
pub fn app_restart_request(id: u64, app_id: &str, full_restart: bool) -> String {
    encode_request(
        id,
        "app.restart",
        json!({ "appId": app_id, "fullRestart": full_restart, "pause": false }),
    )
}

/// `app.stop` request.
pub fn app_stop_request(id: u64, app_id: &str) -> String {
    encode_request(id, "app.stop", json!({ "appId": app_id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/flutter_machine.jsonl");

    #[test]
    fn parses_fixture_session() {
        let msgs: Vec<_> = FIXTURE.lines().map(parse_machine_line).collect();
        assert!(msgs[0].is_none(), "plain text line");
        assert_eq!(
            msgs[1],
            Some(MachineMessage::Event(DaemonEvent::DaemonConnected {
                version: "0.6.1".into(),
                pid: Some(71234)
            }))
        );
        match &msgs[2] {
            Some(MachineMessage::Event(DaemonEvent::AppStart {
                app_id,
                device_id,
                supports_restart,
                launch_mode,
                ..
            })) => {
                assert_eq!(app_id, "5b7a1c2e-1111-4a2b-9c3d-abcdef012345");
                assert_eq!(device_id.as_deref(), Some("00008110-001A2B3C4D5E801E"));
                assert!(*supports_restart);
                assert_eq!(launch_mode.as_deref(), Some("run"));
            }
            other => panic!("unexpected {other:?}"),
        }
        match &msgs[4] {
            Some(MachineMessage::Event(DaemonEvent::AppProgress {
                message,
                finished,
                progress_id,
                ..
            })) => {
                assert_eq!(message.as_deref(), Some("Xcode build done."));
                assert!(*finished);
                assert!(progress_id.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
        match &msgs[5] {
            Some(MachineMessage::Event(DaemonEvent::AppDebugPort { ws_uri, .. })) => {
                assert_eq!(ws_uri, "ws://127.0.0.1:52345/abcDEF=/ws");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            &msgs[6],
            Some(MachineMessage::Event(DaemonEvent::AppStarted { app_id })) if app_id.starts_with("5b7a")
        ));
        assert!(matches!(
            &msgs[7],
            Some(MachineMessage::Event(DaemonEvent::AppLog { log, error: false, .. })) if log == "flutter: Hello from WinIOS"
        ));
        assert!(matches!(
            &msgs[8],
            Some(MachineMessage::Event(DaemonEvent::DaemonLogMessage { level, .. })) if level == "status"
        ));
        match &msgs[9] {
            Some(MachineMessage::Response(r)) => {
                assert_eq!(r.id, 1);
                assert_eq!(
                    r.outcome().unwrap(),
                    "Reloaded 1 of 512 libraries in 412ms."
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        match &msgs[10] {
            Some(MachineMessage::Response(r)) => {
                assert_eq!(r.id, 2);
                assert_eq!(r.outcome().unwrap_err(), "app 'bogus' not found");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            &msgs[11],
            Some(MachineMessage::Event(DaemonEvent::AppStop {
                error: None,
                ..
            }))
        ));
    }

    #[test]
    fn non_zero_code_is_failure() {
        let m =
            parse_machine_line(r#"[{"id":"3","result":{"code":1,"message":"Reload rejected"}}]"#);
        match m {
            Some(MachineMessage::Response(r)) => {
                assert_eq!(r.id, 3);
                assert_eq!(r.outcome().unwrap_err(), "Reload rejected");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ignores_garbage() {
        assert!(parse_machine_line("[{not json}]").is_none());
        assert!(parse_machine_line("hello").is_none());
        assert!(parse_machine_line("[]").is_none());
        assert!(parse_machine_line(r#"[{"id":1,"method":"app.restart"}]"#).is_none());
        assert!(matches!(
            parse_machine_line(r#"[{"event":"app.webLaunchUrl","params":{"url":"x"}}]"#),
            Some(MachineMessage::Event(DaemonEvent::Other { event, .. })) if event == "app.webLaunchUrl"
        ));
    }

    #[test]
    fn encodes_requests() {
        let line = app_restart_request(7, "abc", false);
        assert!(!line.contains('\n'));
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            v,
            json!([{"id":7,"method":"app.restart","params":{"appId":"abc","fullRestart":false,"pause":false}}])
        );
        let v: Value = serde_json::from_str(&app_restart_request(8, "abc", true)).unwrap();
        assert_eq!(v[0]["params"]["fullRestart"], json!(true));
        let v: Value = serde_json::from_str(&app_stop_request(9, "abc")).unwrap();
        assert_eq!(v[0]["method"], json!("app.stop"));
    }
}
