mod common;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{base_config, get_json, json, make_app, post_json};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tonearm::webhooks::WebhookEngine;

#[derive(Clone, Default)]
struct Received {
    events: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

async fn hook_handler(
    State(state): State<Received>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    state.events.lock().unwrap().push((headers, body));
    StatusCode::OK
}

async fn start_receiver() -> (Received, String) {
    let state = Received::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route("/hook", post(hook_handler))
        .with_state(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (state, format!("http://127.0.0.1:{port}"))
}

#[tokio::test]
async fn webhooks_manage_deliver_sign_and_redact() {
    let (received, base) = start_receiver().await;
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.webhooks_enabled = true;
    cfg.webhook_allow_private = true;
    cfg.webhook_attempts = 1;
    let (state, app) = make_app(cfg);
    state.webhooks.start();

    let (status, hook) = post_json(
        &app,
        "/api/webhooks",
        json!({"url": format!("{base}/hook"), "events": ["track.change"], "secret": "s3cret"}),
    )
    .await;
    assert_eq!(status, 200, "{hook}");
    let hook_id = hook["id"].as_str().unwrap().to_string();
    assert_eq!(hook["has_secret"], true);
    assert!(hook.get("secret").is_none());
    assert_eq!(hook["events"], json!(["track.change"]));

    let (status, tested) =
        post_json(&app, &format!("/api/webhooks/{hook_id}/test"), json!({})).await;
    assert_eq!(status, 200, "{tested}");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["status"], 200);

    let captured = received.events.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    let (headers, body) = &captured[0];
    assert_eq!(body["type"], "webhook.test");
    assert_eq!(headers["x-tonearm-event"], "webhook.test");
    assert_eq!(headers["x-tonearm-attempt"], "1");
    let ts = headers["x-tonearm-timestamp"].to_str().unwrap().to_string();
    let expected = format!(
        "sha256={}",
        WebhookEngine::sign("s3cret", body.to_string().as_bytes(), Some(&ts))
    );
    assert_eq!(headers["x-tonearm-signature"].to_str().unwrap(), expected);

    state.webhooks.emit("track.change", json!({"id": "song-1"}));
    for _ in 0..40 {
        if received.events.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let captured = received.events.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[1].1["type"], "track.change");
    assert_eq!(captured[1].1["data"]["id"], "song-1");

    let (status, snapshot) = get_json(&app, "/api/webhooks").await;
    assert_eq!(status, 200);
    assert_eq!(snapshot["enabled"], true);
    assert_eq!(snapshot["hooks"][0]["has_secret"], true);
    assert!(snapshot["hooks"][0]["stats"]["delivered"].as_i64().unwrap() >= 2);
    let (status, deliveries) = get_json(&app, "/api/webhooks/deliveries?limit=10").await;
    assert_eq!(status, 200);
    assert!(deliveries["count"].as_i64().unwrap() >= 2);

    let (status, updated) = json(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/webhooks/{hook_id}"),
        Some(json!({"enabled": false, "secret": ""})),
        &[],
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated["has_secret"], false);

    state.webhooks.emit("track.change", json!({"id": "song-2"}));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        received.events.lock().unwrap().len(),
        2,
        "disabled hook receives nothing"
    );

    let (status, listing) = get_json(&app, "/api/webhooks").await;
    assert_eq!(status, 200);
    assert_eq!(listing["hooks"].as_array().unwrap().len(), 1);

    let (status, _) = json(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/webhooks/{hook_id}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, err) = json(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/webhooks/{hook_id}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 404, "{err}");
    let (status, _) = post_json(&app, &format!("/api/webhooks/{hook_id}/test"), json!({})).await;
    assert_eq!(status, 404);

    let (status, err) = post_json(&app, "/api/webhooks", json!({"url": "ftp://example.com"})).await;
    assert_eq!(status, 400, "{err}");
    let (status, err) = post_json(
        &app,
        "/api/webhooks",
        json!({"url": format!("{base}/hook"), "events": ["nope"]}),
    )
    .await;
    assert_eq!(status, 400, "{err}");
}

#[tokio::test]
async fn webhook_egress_guard_refuses_loopback_by_default() {
    let (received, base) = start_receiver().await;
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.webhooks_enabled = true;
    cfg.webhook_allow_private = false;
    let (state, app) = make_app(cfg);
    state.webhooks.start();
    let (status, err) = post_json(
        &app,
        "/api/webhooks",
        json!({"url": format!("{base}/hook")}),
    )
    .await;
    assert_eq!(status, 400, "{err}");
    assert_eq!(err["error"]["code"], "bad_request");
    assert!(err["error"]["hint"]
        .as_str()
        .unwrap()
        .contains("non-public"));
    assert!(received.events.lock().unwrap().is_empty());
}

async fn jellyfin_items_handler() -> Json<Value> {
    Json(json!({
        "Items": [{
            "Id": "jf-1",
            "Name": "Hello World",
            "Artists": ["The Artist"],
            "Album": "Album",
            "Genres": ["Rock"],
            "RunTimeTicks": 12300000,
            "Path": "/music/hello.flac"
        }]
    }))
}

async fn plex_sections() -> axum::response::Response {
    axum::response::IntoResponse::into_response((
        [("content-type", "application/xml")],
        "<MediaContainer><Directory key=\"1\" type=\"artist\" title=\"The Artist\"/></MediaContainer>",
    ))
}

async fn plex_tracks() -> axum::response::Response {
    axum::response::IntoResponse::into_response((
        [("content-type", "application/xml")],
        "<MediaContainer><Track ratingKey=\"px-1\" title=\"Hello World\" grandparentTitle=\"The Artist\" parentTitle=\"Album\" duration=\"123000\"/></MediaContainer>",
    ))
}

async fn start_media_servers() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route("/Items", get(jellyfin_items_handler))
        .route("/library/sections", get(plex_sections))
        .route("/library/sections/{key}/all", get(plex_tracks));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn bridge_fetches_jellyfin_and_plex_and_enriches_store() {
    let tmp = TempDir::new().unwrap();
    let base = start_media_servers().await;
    let mut cfg = base_config(&tmp);
    cfg.jellyfin_url = base.clone();
    cfg.jellyfin_api_key = "jf-key".into();
    cfg.plex_url = base;
    cfg.plex_token = "plex-token".into();
    let (state, app) = make_app(cfg);
    state
        .store
        .upsert_library_rows(&[json!({
            "library_id": "i.1", "catalog_id": "c.1", "name": "Hello, World!",
            "artist": "The Artist", "album": "Album", "attributes": {}
        })])
        .unwrap();

    let (status, st) = get_json(&app, "/api/bridge/status").await;
    assert_eq!(status, 200, "{st}");
    assert_eq!(st["enabled"], true);
    assert_eq!(st["sources"], json!({"jellyfin": true, "plex": true}));
    assert_eq!(st["enriched"], 0);

    let (status, sync) = post_json(&app, "/api/bridge/sync", json!({})).await;
    assert_eq!(status, 200, "{sync}");
    assert_eq!(sync["fetched"], 2, "{sync}");
    assert_eq!(sync["library"], 1);
    assert_eq!(sync["matched"], 1);
    assert_eq!(sync["unmatched_count"], 0);
    assert_eq!(sync["sources"], json!(["jellyfin", "plex"]));
    assert!(sync["errors"].as_array().unwrap().is_empty());

    let (status, lib) = get_json(&app, "/api/bridge/library").await;
    assert_eq!(status, 200, "{lib}");
    assert_eq!(lib["count"], 1);
    assert_eq!(lib["total"], 1);
    assert_eq!(lib["items"][0]["metadata"]["source"], "jellyfin");
    assert_eq!(lib["items"][0]["metadata"]["duration_ms"], 1230);
}
