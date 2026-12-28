use crate::error::ApiError;
use crate::state::{AppState, AuthContext};
use crate::util::{now_secs, parse_json_body, parse_json_body_or_object, qs, qs_i64};
use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxPath, Query, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/api/debug", get(debug))
        .route(
            "/api/amp-api/{*path}",
            get(passthrough)
                .post(passthrough)
                .put(passthrough)
                .delete(passthrough)
                .patch(passthrough),
        )
        .route("/api/batch", post(batch))
        .route("/api/audit", get(audit))
        .route("/api/device/tidbyt/report", post(device_report))
        .route("/api/device/tidbyt/logs", post(device_logs))
        .route("/api/device/tidbyt/update", post(device_update))
        .route("/api/device/tidbyt/cmd", get(device_cmd))
        .route("/api/device/tidbyt/status", get(device_status))
        .route("/api/device/tidbyt/opencode", post(device_opencode))
        .route(
            "/api/device/serial/ops",
            get(serial_ops_get).post(serial_ops_post),
        )
        .route(
            "/api/device/serial/results",
            get(serial_results_get).post(serial_results_post),
        )
        .route("/api/device/serial/console", get(serial_console))
        .route("/api/device/serial/file", get(serial_file))
        .route("/serial-ws", get(serial_ws))
        .route("/party", get(party_page))
        .route("/party/join", get(party_page))
        .route("/party/{party_id}", get(party_page))
        .route("/demo", get(demo_page))
        .route("/ledger", get(ledger_page))
        .route("/radar", get(radar_page))
        .route("/bench", get(bench_page))
        .route("/tidbyt", get(tidbyt_page))
        .route("/tidbyt-status", get(tidbyt_status_page))
        .route("/serial", get(serial_page))
        .route("/sites/{filename}", get(site_asset))
}

pub async fn health(State(state): State<Arc<AppState>>) -> Response {
    if state.config.mock_enabled {
        return Json(json!({
            "status": "ok",
            "browser": "mock (TONEARM_MOCK=1)",
            "watchdog": null,
            "surface": crate::config::SURFACE,
            "session": {"state": "mock", "since": state.music.is_mock().then(now_secs).unwrap_or(0.0)}
        }))
        .into_response();
    }
    let wd = state.browser.health();
    match state.browser.check().await {
        Ok(()) => Json(json!({
            "status": "ok", "browser": "authorized", "watchdog": wd,
            "surface": crate::config::SURFACE,
            "session": state.music.session_state()
        }))
        .into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "degraded", "detail": e.0, "watchdog": wd,
                "surface": crate::config::SURFACE,
                "session": state.music.session_state()
            })),
        )
            .into_response(),
    }
}

pub async fn metrics(State(state): State<Arc<AppState>>) -> Response {
    let wd = state.browser.health();
    state.metrics.gauge(
        "tonearm_renderer_consecutive_failures",
        wd.get("consecutive_failures")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0),
        &[],
        "Watchdog: consecutive failed renderer pings (0 = healthy; recovery resets this)",
    );
    state.metrics.gauge(
        "tonearm_renderer_last_ping_ok",
        if wd.get("last_ok").and_then(|x| x.as_bool()).unwrap_or(false) {
            1.0
        } else {
            0.0
        },
        &[],
        "Watchdog: 1 when the last ping succeeded",
    );
    state.metrics.gauge(
        "tonearm_renderer_recycles",
        wd.get("recycles").and_then(|x| x.as_f64()).unwrap_or(0.0),
        &[],
        "Watchdog: dead-tab recycles since start",
    );
    let aud = state.audio.status();
    state.metrics.gauge(
        "tonearm_audio_listeners",
        aud.get("listeners").and_then(|x| x.as_f64()).unwrap_or(0.0),
        &[],
        "Active /api/audio/stream.mp3 listeners",
    );
    state.metrics.gauge(
        "tonearm_audio_pipeline_running",
        if aud
            .get("running")
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
        {
            1.0
        } else {
            0.0
        },
        &[],
        "Audio capture pipeline up (parec|ffmpeg)",
    );
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        state.metrics.render(),
    )
        .into_response()
}

pub async fn debug(State(state): State<Arc<AppState>>) -> Json<Value> {
    let tab_url = if state.config.mock_enabled {
        None
    } else {
        state.browser.tab_url().await
    };
    let wh =
        if state.config.webhooks_enabled {
            state.webhooks.snapshot().ok().map(
                |s| json!({"hooks": s["hooks"], "pending": s["pending"], "recent": s["recent"]}),
            )
        } else {
            None
        };
    Json(json!({
        "tab_url": tab_url,
        "renderer": state.browser.health(),
        "recent_calls": state.browser.recent_calls(),
        "webhooks": wh,
        "note": "recent_calls is a 50-entry ring buffer of raw CDP calls (watchdog pings and stream drains included)"
    }))
}

pub async fn passthrough(
    State(state): State<Arc<AppState>>,
    AxPath(path): AxPath<String>,
    method: Method,
    uri: axum::http::Uri,
    body: bytes::Bytes,
) -> Response {
    let mut full_path = format!("/{}", path.trim_start_matches('/'));
    if let Some(q) = uri.query() {
        full_path.push('?');
        full_path.push_str(q);
    }
    let parsed = if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        if body.is_empty() {
            None
        } else {
            match parse_json_body(&body) {
                Ok(v) => Some(v),
                Err(_) => return ApiError::bad_request("body must be JSON").into_response(),
            }
        }
    } else {
        None
    };
    match state
        .music
        .raw_api(&full_path, method.as_str(), parsed.as_ref(), false)
        .await
    {
        Err(e) => crate::error::browser_error(&e.0).into_response(),
        Ok(res) => {
            let payload = if res.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&res.body).unwrap_or_else(|_| json!(res.body))
            };
            let status = StatusCode::from_u16(res.status).unwrap_or(StatusCode::BAD_GATEWAY);
            if status == StatusCode::NO_CONTENT {
                status.into_response()
            } else {
                (status, Json(payload)).into_response()
            }
        }
    }
}

pub async fn batch(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let auth = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let api_key = parts.uri.query().and_then(|q| {
        q.split('&').find_map(|pair| {
            let mut kv = pair.splitn(2, '=');
            if kv.next() == Some("api_key") {
                kv.next().map(|v| v.to_string())
            } else {
                None
            }
        })
    });
    let body = match to_bytes(body, 2 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return ApiError::bad_request(format!("could not read body: {e}")).into_response()
        }
    };
    let parsed = match parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(raw) = parsed.get("requests").and_then(|x| x.as_array()) else {
        return ApiError::bad_request("requests is required").into_response();
    };
    if raw.len() > 10 {
        return ApiError::bad_request(
            "max 10 requests per batch — the point is collapsing round trips, not shipping a work queue",
        )
        .into_response();
    }
    let mut entries: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (i, entry) in raw.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            return ApiError::bad_request(format!("request[{i}] must be an object with a 'path'"))
                .into_response();
        };
        let path = obj.get("path").and_then(|x| x.as_str()).unwrap_or("");
        if !path.starts_with("/api/") {
            return ApiError::bad_request(format!(
                "request[{i}].path must start with /api/ — batch only serves this server's own reads"
            ))
            .into_response();
        }
        let denied = ["/api/batch", "/api/stream", "/api/audio/", "/metrics"];
        if denied.iter().any(|d| path.starts_with(d)) {
            return ApiError::bad_request(format!(
                "request[{i}].path: {} can't ride inside a batch envelope",
                path.split('?').next().unwrap_or(path)
            ))
            .into_response();
        }
        let params = match obj.get("params") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(m)) => {
                let mut out = Vec::new();
                for (k, v) in m {
                    if !(v.is_string() || v.is_number() || v.is_boolean()) {
                        return ApiError::bad_request(format!(
                            "request[{i}].params must be a flat string/value object"
                        ))
                        .into_response();
                    }
                    out.push((
                        k.clone(),
                        match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        },
                    ));
                }
                out
            }
            _ => {
                return ApiError::bad_request(format!(
                    "request[{i}].params must be a flat string/value object"
                ))
                .into_response()
            }
        };
        entries.push((path.to_string(), params));
    }
    let Some(router) = state.self_router.get() else {
        return ApiError::internal("batch router unavailable").into_response();
    };
    let mut results = Vec::new();
    for (path, mut params) in entries {
        if let Some(key) = &api_key {
            params.push(("api_key".into(), key.clone()));
        }
        let query = params
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let sep = if path.contains('?') { '&' } else { '?' };
        let uri = if query.is_empty() {
            path.clone()
        } else {
            format!("{path}{sep}{query}")
        };
        let mut builder = axum::http::Request::builder().method("GET").uri(uri);
        if let Some(a) = &auth {
            builder = builder.header(header::AUTHORIZATION, a);
        }
        let request = match builder.body(Body::empty()) {
            Ok(r) => r,
            Err(e) => {
                results.push(json!({"status": 502, "body": {"error": {"code": "batch_entry_failed", "hint": e.to_string()}}}));
                continue;
            }
        };
        let resp = router
            .clone()
            .oneshot(request)
            .await
            .expect("router is infallible");
        let status = resp.status().as_u16();
        let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024)
            .await
            .unwrap_or_default();
        let body = serde_json::from_slice::<Value>(&bytes)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
        results.push(json!({"status": status, "body": body}));
    }
    Json(Value::Array(results)).into_response()
}

pub async fn audit(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let identity = auth.0;
    if identity.as_ref().map(|i| !i.is_master).unwrap_or(true) {
        return ApiError::new(
            403,
            "audit_admin_only",
            "the audit log is master-key only — scoped keys don't audit each other",
        )
        .into_response();
    }
    let since = qs(&q, "since")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let limit = qs_i64(&q, "limit", 200).unwrap_or(200);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0);
    if state.store.enabled {
        match state.store.audit_since(since, limit, offset) {
            Ok(mut v) => {
                v["source"] = json!("store");
                Json(v).into_response()
            }
            Err(e) => ApiError::from(e).into_response(),
        }
    } else {
        let ring = state.audit_ring.lock().unwrap();
        let mut rows: Vec<Value> = ring
            .iter()
            .filter(|e| e.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0) > since)
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            b.get("ts")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                .partial_cmp(&a.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total = rows.len();
        let start = offset.max(0) as usize;
        let items: Vec<Value> = rows
            .into_iter()
            .skip(start)
            .take(limit.max(0) as usize)
            .collect();
        let nxt = start + items.len();
        Json(json!({
            "total": total, "count": items.len(), "items": items,
            "next_offset": if nxt < total && !items.is_empty() { Some(nxt) } else { None },
            "source": "ring (store off — last 1000, this boot)"
        }))
        .into_response()
    }
}

fn require_write(auth: &AuthContext) -> Result<(), ApiError> {
    match &auth.0 {
        Some(id) if id.can_write() => Ok(()),
        _ => Err(ApiError::new(403, "forbidden", "write key required")),
    }
}

pub async fn device_report(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    body: bytes::Bytes,
) -> Response {
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let device = obj
        .get("device")
        .and_then(|x| x.as_str())
        .unwrap_or("tidbyt")
        .to_string();
    if device.len() > 40 {
        return ApiError::bad_request("device is too long").into_response();
    }
    let mut report = obj;
    report.insert("device".into(), json!(device));
    let received = now_secs();
    report.insert("received_at".into(), json!(received));
    report.insert(
        "key_id".into(),
        json!(auth
            .0
            .as_ref()
            .map(|i| i.describe())
            .unwrap_or_else(|| "keyless".into())),
    );
    let version = report
        .get("version")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    {
        let mut last = state.device_last.lock().unwrap();
        last.insert(device.clone(), Value::Object(report));
        let mut reqs = state.update_requested.lock().unwrap();
        if let Some(req) = reqs.get(&device) {
            if req.get("version").and_then(|x| x.as_str()) == version.as_deref() {
                reqs.remove(&device);
            }
        }
    }
    Json(json!({"ok": true, "received_at": received})).into_response()
}

pub async fn device_logs(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = require_write(&auth) {
        return e.into_response();
    }
    let raw = String::from_utf8_lossy(&body);
    let mut n = 0;
    for line in raw.lines().take(120) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let clipped: String = line.chars().take(240).collect();
        state.serial.push_console(format!("[wifi] {clipped}"));
        n += 1;
    }
    Json(json!({"ok": true, "stored": n})).into_response()
}

pub async fn device_update(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = require_write(&auth) {
        return e.into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let device: String = obj
        .get("device")
        .and_then(|x| x.as_str())
        .unwrap_or("tidbyt-a2dp")
        .chars()
        .take(40)
        .collect();
    let version: String = obj
        .get("version")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .chars()
        .take(48)
        .collect();
    state.update_requested.lock().unwrap().insert(
        device.clone(),
        json!({"version": version, "armed_at": now_secs()}),
    );
    Json(json!({"ok": true, "armed": device, "version": version})).into_response()
}

pub async fn device_cmd(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let device = qs(&q, "device").unwrap_or_else(|| "tidbyt-a2dp".into());
    let version = qs(&q, "version").unwrap_or_default();
    let mut reqs = state.update_requested.lock().unwrap();
    let mut active = false;
    if let Some(req) = reqs.get(&device) {
        let armed = req.get("armed_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let expired = now_secs() - armed > 1800.0;
        let target = req.get("version").and_then(|x| x.as_str()).unwrap_or("");
        let caught_up = !target.is_empty() && target == version;
        if expired || caught_up {
            reqs.remove(&device);
        } else {
            active = true;
        }
    }
    Json(json!({"cmd": if active { "update" } else { "none" }}))
}

pub async fn device_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let now = now_secs();
    let mut sessions = state.device_opencode.lock().unwrap().clone();
    for value in sessions.values_mut() {
        let received = value
            .get("received_at")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        if now - received > 120.0 {
            value["state"] = json!("idle");
            value["activity"] = json!("idle");
        }
    }
    Json(json!({
        "devices": *state.device_last.lock().unwrap(),
        "opencode": sessions
    }))
}

pub async fn device_opencode(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    body: bytes::Bytes,
) -> Response {
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(session_id) = obj.get("session_id").and_then(|x| x.as_str()) else {
        return ApiError::bad_request("session_id is required").into_response();
    };
    if session_id.len() > 80 {
        return ApiError::bad_request("session_id is too long").into_response();
    }
    let state_str = obj.get("state").and_then(|x| x.as_str()).unwrap_or("busy");
    let report = json!({
        "session_id": session_id,
        "state": if ["busy", "idle", "error"].contains(&state_str) { state_str } else { "busy" },
        "project": obj.get("project").and_then(|x| x.as_str()).unwrap_or("").chars().take(18).collect::<String>(),
        "activity": obj.get("activity").and_then(|x| x.as_str()).unwrap_or("working").chars().take(20).collect::<String>(),
        "received_at": now_secs(),
        "key_id": auth.0.as_ref().map(|i| i.describe()).unwrap_or_else(|| "keyless".into())
    });
    let mut sessions = state.device_opencode.lock().unwrap();
    sessions.insert(session_id.to_string(), report.clone());
    if sessions.len() > 12 {
        if let Some(oldest) = sessions
            .iter()
            .min_by(|a, b| {
                a.1["received_at"]
                    .as_f64()
                    .partial_cmp(&b.1["received_at"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(k, _)| k.clone())
        {
            sessions.remove(&oldest);
        }
    }
    Json(json!({"ok": true, "received_at": report["received_at"]})).into_response()
}

pub async fn serial_ops_post(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = require_write(&auth) {
        return e.into_response();
    }
    let v = match parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    match state.serial.push_op(v) {
        Ok(n) => Json(json!({"ok": true, "pending": n})).into_response(),
        Err(e) => ApiError::bad_request(e).into_response(),
    }
}

pub async fn serial_ops_get(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let pop = qs_i64(&q, "pop", 1).unwrap_or(1) != 0;
    let token = qs(&q, "token").unwrap_or_default();
    Json(json!({"ops": state.serial.get_ops(pop, &token)}))
}

pub async fn serial_results_post(
    State(state): State<Arc<AppState>>,
    body: bytes::Bytes,
) -> Response {
    let v = match parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let stored = state.serial.push_result(v);
    Json(json!({"ok": true, "stored": stored})).into_response()
}

pub async fn serial_results_get(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let n = qs_i64(&q, "n", 20).unwrap_or(20).max(1) as usize;
    Json(json!({"results": state.serial.results(n)}))
}

pub async fn serial_console(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let n = qs_i64(&q, "n", 150).unwrap_or(150).max(1) as usize;
    Json(json!({"log": state.serial.console(n)}))
}

pub async fn serial_file(Query(q): Query<HashMap<String, String>>) -> Response {
    let url = qs(&q, "url").unwrap_or_default();
    let Ok(parsed) = url::Url::parse(&url) else {
        return ApiError::bad_request("host not allowed").into_response();
    };
    let host = parsed
        .host_str()
        .map(|h| {
            if let Some(port) = parsed.port() {
                format!("{h}:{port}")
            } else {
                h.to_string()
            }
        })
        .unwrap_or_default();
    if !matches!(parsed.scheme(), "http" | "https")
        || !crate::serial::ALLOWED_HOSTS.contains(&host.as_str())
    {
        return ApiError::bad_request("host not allowed").into_response();
    }
    match reqwest::get(&url).await {
        Err(e) => ApiError::new(
            502,
            "upstream_unavailable",
            format!(
                "file host unreachable: {}",
                e.to_string().chars().take(160).collect::<String>()
            ),
        )
        .into_response(),
        Ok(resp) => {
            let status = resp.status();
            match resp.bytes().await {
                Ok(bytes) => (
                    status,
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                    ],
                    bytes,
                )
                    .into_response(),
                Err(e) => ApiError::new(502, "upstream_unavailable", e.to_string()).into_response(),
            }
        }
    }
}

pub async fn serial_ws(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| serial_ws_loop(socket, state))
}

async fn serial_ws_loop(mut socket: WebSocket, state: Arc<AppState>) {
    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            Message::Binary(data) => {
                let text = String::from_utf8_lossy(&data).to_string();
                state.serial.push_console(text);
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open("/tmp/serial-capture.log")
                {
                    let _ = f.write_all(&data);
                }
            }
            Message::Text(text) => {
                state.serial.push_console(format!("[page] {text}"));
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

fn static_root() -> PathBuf {
    if let Ok(p) = std::env::var("TONEARM_STATIC_DIR") {
        return PathBuf::from(p);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static")
}

fn serve_static_file(path: PathBuf, content_type: Option<&str>) -> Response {
    match std::fs::read(&path) {
        Ok(bytes) => {
            let ct = content_type
                .map(|s| s.to_string())
                .unwrap_or_else(|| mime_for(&path).to_string());
            ([(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => ApiError::new(404, "not_found", "no such resource or route").into_response(),
    }
}

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|x| x.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

pub async fn party_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("party.html"),
        Some("text/html"),
    )
}

pub async fn demo_page() -> Response {
    serve_static_file(
        static_root().join("demo").join("index.html"),
        Some("text/html"),
    )
}

pub async fn ledger_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("ledger.html"),
        Some("text/html"),
    )
}

pub async fn radar_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("radar.html"),
        Some("text/html"),
    )
}

pub async fn bench_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("bench.html"),
        Some("text/html"),
    )
}

pub async fn tidbyt_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("tidbyt.html"),
        Some("text/html"),
    )
}

pub async fn tidbyt_status_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("tidbyt-status.html"),
        Some("text/html"),
    )
}

pub async fn serial_page() -> Response {
    serve_static_file(
        static_root().join("sites").join("serial.html"),
        Some("text/html"),
    )
}

pub async fn site_asset(AxPath(filename): AxPath<String>) -> Response {
    if filename.contains('/') || filename.contains("..") || filename.starts_with('.') {
        return ApiError::new(404, "not_found", "no such resource or route").into_response();
    }
    let path = static_root().join("sites").join(&filename);
    if !path.is_file() {
        return ApiError::new(404, "not_found", "no such resource or route").into_response();
    }
    let ct = match filename.rsplit('.').next().unwrap_or("") {
        "js" => Some("text/javascript"),
        "css" => Some("text/css"),
        "html" => Some("text/html"),
        _ => None,
    };
    serve_static_file(path, ct)
}

pub async fn pwa_fallback(State(_state): State<Arc<AppState>>, uri: axum::http::Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/metrics" {
        return ApiError::new(404, "not_found", "no such resource or route").into_response();
    }
    let web_dist = std::env::var("TONEARM_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            static_root()
                .parent()
                .unwrap_or(Path::new("."))
                .join("tonearm")
                .join("web-dist")
        });
    let rel = path.trim_start_matches('/');
    if rel.contains("..") {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    let mut candidate = web_dist.join(rel);
    if rel.is_empty() || candidate.is_dir() {
        candidate = candidate.join("index.html");
    }
    if !candidate.is_file() {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    match std::fs::read(&candidate) {
        Ok(bytes) => ([(header::CONTENT_TYPE, mime_for(&candidate))], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}
