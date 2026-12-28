#![allow(dead_code)]

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use serde_json::Value;
use std::sync::Arc;
use tempfile::TempDir;
use tonearm::config::Config;
use tonearm::state::AppState;

pub fn base_config(tmp: &TempDir) -> Config {
    let mut c = Config::from_env();
    c.mock_enabled = true;
    c.store_enabled = true;
    c.enable_writes = true;
    c.party_enabled = true;
    c.auto_chrome = false;
    c.watchdog = false;
    c.cache_enabled = false;
    c.api_key = String::new();
    c.store_path_override = Some(tmp.path().join("tonearm-test.db"));
    c.keys_file_override = Some(tmp.path().join("keys.json"));
    c.webhooks_file_override = Some(tmp.path().join("webhooks.json"));
    c.party_enabled = true;
    c.watcher_enabled = false;
    c.bridge_timeout = 1.0;
    c
}

pub fn make_app(config: Config) -> (Arc<AppState>, Router) {
    let state = AppState::new(config);
    let _ = state.store.start();
    let app = tonearm::routes::build_router(Arc::clone(&state));
    (state, app)
}

pub async fn request(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let mut has_content_type = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(v) => {
            if !has_content_type {
                builder = builder.header("content-type", "application/json");
            }
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let req = builder.body(body).unwrap();
    let resp = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 20 * 1024 * 1024)
        .await
        .unwrap_or_default()
        .to_vec();
    (status, headers, bytes)
}

pub async fn json(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let (status, _, bytes) = request(app, method, uri, body, headers).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

pub async fn get_json(app: &Router, uri: &str) -> (StatusCode, Value) {
    json(app, Method::GET, uri, None, &[]).await
}

pub async fn post_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    json(app, Method::POST, uri, Some(body), &[]).await
}
