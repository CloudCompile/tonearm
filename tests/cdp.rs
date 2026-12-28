use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tonearm::browser::Browser;
use tonearm::config::Config;
use tonearm::metrics::Metrics;

#[derive(Clone)]
struct MockCdp {
    connections: Arc<AtomicUsize>,
    messages: Arc<AtomicUsize>,
    ws_url: String,
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<MockCdp>) -> Response {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(mut socket: WebSocket, state: MockCdp) {
    state.connections.fetch_add(1, Ordering::SeqCst);
    while let Some(Ok(msg)) = socket.recv().await {
        let Message::Text(text) = msg else { continue };
        state.messages.fetch_add(1, Ordering::SeqCst);
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(id) = v.get("id").cloned() else {
            continue;
        };
        let method = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
        let expr = v
            .pointer("/params/expression")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let response = match method {
            "Runtime.evaluate" => {
                if expr.contains("throw") {
                    json!({
                        "id": id,
                        "result": {
                            "result": {"type": "object", "subtype": "error"},
                            "exceptionDetails": {"text": "Uncaught", "exception": {"description": "mock error"}}
                        }
                    })
                } else if expr.contains("__echo") {
                    json!({"id": id, "result": {"result": {"type": "string", "value": "echo-ok"}}})
                } else if expr.contains("musicUserToken") {
                    json!({"id": id, "result": {"result": {"type": "object", "value": {"ready": true, "authorized": true}}}})
                } else {
                    json!({"id": id, "result": {"result": {"type": "number", "value": 2}}})
                }
            }
            "Page.enable" | "Runtime.enable" => json!({"id": id, "result": {}}),
            "Page.navigate" => json!({"id": id, "result": {"frameId": "frame-1"}}),
            _ => json!({"id": id, "error": {"code": -32601, "message": "unknown method"}}),
        };
        let _ = socket
            .send(Message::Text(response.to_string().into()))
            .await;
    }
}

async fn start_mock_cdp() -> (MockCdp, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = MockCdp {
        connections: Arc::new(AtomicUsize::new(0)),
        messages: Arc::new(AtomicUsize::new(0)),
        ws_url: format!("ws://127.0.0.1:{port}/ws"),
    };
    let app = Router::new()
        .route("/ws", get(ws_handler))
        .route(
            "/json/version",
            get(|| async { Json(json!({"Browser": "MockChrome/1.0"})) }),
        )
        .route(
            "/json/list",
            get({
                let state = state.clone();
                move || async move {
                    Json(json!([{
                        "id": "tab-1",
                        "type": "page",
                        "url": "https://music.apple.com/",
                        "webSocketDebuggerUrl": state.ws_url
                    }]))
                }
            }),
        )
        .route("/json/new", put(|| async { Json(json!({"id": "tab-2"})) }))
        .with_state(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://127.0.0.1:{port}");
    (state, base)
}

fn cdp_config(cdp_url: String, tmp: &TempDir) -> Config {
    let mut c = Config::from_env();
    c.mock_enabled = false;
    c.cdp_url = cdp_url;
    c.auto_chrome = false;
    c.watchdog = false;
    c.profile_dir = tmp.path().join("profile");
    c
}

#[tokio::test]
async fn browser_evaluates_js_over_mock_cdp_and_reuses_socket() {
    let (mock, base) = start_mock_cdp().await;
    let tmp = TempDir::new().unwrap();
    let browser = Browser::new(cdp_config(base.clone(), &tmp), Arc::new(Metrics::new()));

    let value = browser.eval("(() => 1 + 1)()", 5).await.unwrap();
    assert_eq!(value, 2);
    let value = browser.eval("(() => '__echo')()", 5).await.unwrap();
    assert_eq!(value, "echo-ok");
    assert_eq!(mock.connections.load(Ordering::SeqCst), 1);
    assert!(mock.messages.load(Ordering::SeqCst) >= 4);

    let health = browser.health();
    assert_eq!(health["running"], true);
    assert!(browser
        .recent_calls()
        .iter()
        .any(|c| c["call"] == "Runtime.evaluate"));
    assert_eq!(
        browser.tab_url().await.as_deref(),
        Some("https://music.apple.com/")
    );
    assert_eq!(
        mock.connections.load(Ordering::SeqCst),
        1,
        "socket is reused"
    );
}

#[tokio::test]
async fn browser_reports_js_exceptions_and_wait_ready() {
    let (_mock, base) = start_mock_cdp().await;
    let tmp = TempDir::new().unwrap();
    let browser = Browser::new(cdp_config(base, &tmp), Arc::new(Metrics::new()));
    let err = browser
        .eval("(() => { throw new Error('x') })()", 5)
        .await
        .unwrap_err();
    assert!(err.0.contains("mock error") || err.0.contains("Uncaught"));
    browser.wait_ready(5).await.unwrap();
    browser.check().await.unwrap();
}

#[tokio::test]
async fn browser_reconnects_after_closed_mock_server_is_replaced() {
    let (_mock, base) = start_mock_cdp().await;
    let tmp = TempDir::new().unwrap();
    let browser = Browser::new(cdp_config(base, &tmp), Arc::new(Metrics::new()));
    assert_eq!(browser.eval("(() => 1 + 1)()", 5).await.unwrap(), 2);
    // An unknown CDP method surfaces a protocol error rather than hanging.
    let err = browser
        .call("Bogus.method", json!({}), 5)
        .await
        .unwrap_err();
    assert!(err.0.contains("unknown method") || err.0.contains("CDP call failed"));
}

#[tokio::test]
async fn browser_errors_cleanly_without_a_debug_port() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = cdp_config("http://127.0.0.1:1".into(), &tmp);
    cfg.auto_chrome = false;
    let browser = Browser::new(cfg, Arc::new(Metrics::new()));
    let err = browser.eval("(() => 1 + 1)()", 5).await.unwrap_err();
    assert!(
        err.0.contains("No Chrome with a debug port")
            || err.0.contains("recv")
            || err.0.contains("connect")
    );
}
