#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! WebDriverAgent client tests against a wiremock server.

use base64::Engine as _;
use serde_json::{json, Value};
use winios_core::{HardwareButton, TouchGesture};
use winios_mirror_engine::{MirrorError, WdaClient};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ok(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "value": value, "sessionId": "S1" }))
}

async fn mount_session(server: &MockServer, id: &str, times: u64) {
    Mock::given(method("POST"))
        .and(path("/session"))
        .and(body_json(json!({ "capabilities": {} })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": { "sessionId": id, "capabilities": {} },
            "sessionId": id
        })))
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
}

async fn bodies(server: &MockServer, p: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == p)
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

#[tokio::test]
async fn status_ready_and_not_ready() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ok(json!({ "ready": true, "state": "success" })))
        .mount(&server)
        .await;
    assert!(WdaClient::new(server.uri()).is_ready().await);
    // Trailing slash in the base URL is tolerated.
    assert!(
        WdaClient::new(format!("{}/", server.uri()))
            .is_ready()
            .await
    );

    let down = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ok(json!({ "ready": false })))
        .mount(&down)
        .await;
    assert!(!WdaClient::new(down.uri()).is_ready().await);

    let broken = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&broken)
        .await;
    assert!(!WdaClient::new(broken.uri()).is_ready().await);
}

#[tokio::test]
async fn unreachable_wda_is_not_ready() {
    // Port 9 (discard) on localhost is essentially never listening.
    assert!(!WdaClient::new("http://127.0.0.1:9").is_ready().await);
    let err = WdaClient::new("http://127.0.0.1:9")
        .screenshot()
        .await
        .unwrap_err();
    assert!(matches!(err, MirrorError::Wda(_)));
}

#[tokio::test]
async fn session_is_created_once_and_reused_across_clones() {
    let server = MockServer::start().await;
    mount_session(&server, "S1", 1).await;
    Mock::given(method("GET"))
        .and(path("/session/S1/window/size"))
        .respond_with(ok(json!({ "width": 390, "height": 844 })))
        .expect(2)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    assert_eq!(client.session_id().await, None);
    assert_eq!(client.window_size().await.unwrap(), (390.0, 844.0));
    let clone = client.clone();
    assert_eq!(clone.window_size().await.unwrap(), (390.0, 844.0));
    assert_eq!(client.session_id().await.as_deref(), Some("S1"));
}

#[tokio::test]
async fn invalid_session_is_recreated_once() {
    let server = MockServer::start().await;
    mount_session(&server, "OLD", 1).await;
    mount_session(&server, "NEW", 1).await;
    Mock::given(method("GET"))
        .and(path("/session/OLD/window/size"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "value": { "error": "invalid session id", "message": "Session does not exist" }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session/NEW/window/size"))
        .respond_with(ok(json!({ "width": 430, "height": 932 })))
        .expect(1)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    assert_eq!(client.window_size().await.unwrap(), (430.0, 932.0));
    assert_eq!(client.session_id().await.as_deref(), Some("NEW"));
}

#[tokio::test]
async fn tap_sends_w3c_touch_actions() {
    let server = MockServer::start().await;
    mount_session(&server, "S1", 1).await;
    Mock::given(method("POST"))
        .and(path("/session/S1/actions"))
        .respond_with(ok(Value::Null))
        .expect(3)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    client
        .gesture(TouchGesture::Tap { x: 120.2, y: 340.7 })
        .await
        .unwrap();
    client
        .gesture(TouchGesture::LongPress {
            x: 10.0,
            y: 20.0,
            duration_ms: 900,
        })
        .await
        .unwrap();
    client
        .gesture(TouchGesture::Swipe {
            from_x: 200.0,
            from_y: 700.0,
            to_x: 200.0,
            to_y: 150.0,
            duration_ms: 250,
        })
        .await
        .unwrap();

    let sent = bodies(&server, "/session/S1/actions").await;
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0],
        json!({
            "actions": [{
                "type": "pointer",
                "id": "finger1",
                "parameters": { "pointerType": "touch" },
                "actions": [
                    { "type": "pointerMove", "duration": 0, "origin": "viewport", "x": 120, "y": 341 },
                    { "type": "pointerDown", "button": 0 },
                    { "type": "pause", "duration": 50 },
                    { "type": "pointerUp", "button": 0 }
                ]
            }]
        })
    );
    assert_eq!(sent[1]["actions"][0]["actions"][2]["duration"], 900);
    let swipe = &sent[2]["actions"][0]["actions"];
    assert_eq!(swipe[2]["type"], "pointerMove");
    assert_eq!(swipe[2]["duration"], 250);
    assert_eq!(swipe[2]["y"], 150);
}

#[tokio::test]
async fn invalid_gesture_is_rejected_without_request() {
    let server = MockServer::start().await;
    let client = WdaClient::new(server.uri());
    let err = client
        .gesture(TouchGesture::Tap {
            x: f64::NAN,
            y: 0.0,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, MirrorError::Wda(_)));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn home_and_volume_buttons() {
    let server = MockServer::start().await;
    mount_session(&server, "S1", 1).await;
    Mock::given(method("POST"))
        .and(path("/wda/homescreen"))
        .respond_with(ok(Value::Null))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/S1/wda/pressButton"))
        .respond_with(ok(Value::Null))
        .expect(2)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    client.press(HardwareButton::Home).await.unwrap();
    client.press(HardwareButton::VolumeUp).await.unwrap();
    client.press(HardwareButton::VolumeDown).await.unwrap();
    let sent = bodies(&server, "/session/S1/wda/pressButton").await;
    assert_eq!(
        sent,
        vec![json!({"name": "volumeUp"}), json!({"name": "volumeDown"})]
    );
}

#[tokio::test]
async fn lock_toggles_based_on_locked_state() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/wda/locked"))
        .respond_with(ok(json!(false)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/wda/locked"))
        .respond_with(ok(json!(true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/wda/lock"))
        .respond_with(ok(Value::Null))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/wda/unlock"))
        .respond_with(ok(Value::Null))
        .expect(1)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    client.press(HardwareButton::Lock).await.unwrap(); // unlocked → lock
    client.press(HardwareButton::Lock).await.unwrap(); // locked → unlock
}

#[tokio::test]
async fn rotate_toggles_orientation() {
    let server = MockServer::start().await;
    mount_session(&server, "S1", 1).await;
    Mock::given(method("GET"))
        .and(path("/session/S1/orientation"))
        .respond_with(ok(json!("PORTRAIT")))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session/S1/orientation"))
        .respond_with(ok(json!("LANDSCAPE")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/S1/orientation"))
        .respond_with(ok(Value::Null))
        .expect(2)
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    client.press(HardwareButton::Rotate).await.unwrap();
    client.press(HardwareButton::Rotate).await.unwrap();
    let sent: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/session/S1/orientation" && r.method.as_str() == "POST")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(
        sent,
        vec![
            json!({"orientation": "LANDSCAPE"}),
            json!({"orientation": "PORTRAIT"})
        ]
    );
}

#[tokio::test]
async fn screenshot_is_base64_decoded() {
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/screenshot"))
        .respond_with(ok(json!(encoded)))
        .mount(&server)
        .await;
    let shot = WdaClient::new(server.uri()).screenshot().await.unwrap();
    assert_eq!(&shot[..], &png[..]);
}

#[tokio::test]
async fn http_and_wda_errors_map_to_wda_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/wda/homescreen"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "value": { "error": "unknown error", "message": "Springboard is not responding" }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/screenshot"))
        .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session"))
        .respond_with(ok(json!({})).set_body_json(json!({ "value": {} })))
        .mount(&server)
        .await;

    let client = WdaClient::new(server.uri());
    match client.press(HardwareButton::Home).await.unwrap_err() {
        MirrorError::Wda(msg) => assert!(msg.contains("Springboard is not responding"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
    match client.screenshot().await.unwrap_err() {
        MirrorError::Wda(msg) => assert!(msg.contains("503"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
    // Session response without an id.
    match client.window_size().await.unwrap_err() {
        MirrorError::Wda(msg) => assert!(msg.contains("sessionId"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
}
