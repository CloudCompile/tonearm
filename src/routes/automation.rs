use crate::bridge;
use crate::error::{browser_error, ApiError};
use crate::keys::url_token;
use crate::smartlists::{self, SmartlistError};
use crate::state::{AppState, AuthContext};
use crate::store::digest_secret;
use crate::store::StoreError;
use crate::util::{now_secs, parse_json_body_or_object, qs, qs_i64};
use crate::voice;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/webhooks", get(webhooks_list).post(webhooks_create))
        .route("/api/webhooks/deliveries", get(webhooks_deliveries))
        .route(
            "/api/webhooks/{hook_id}",
            patch(webhooks_update).delete(webhooks_delete),
        )
        .route("/api/webhooks/{hook_id}/test", post(webhooks_test))
        .route(
            "/api/smartlists",
            get(smartlists_list).post(smartlists_create),
        )
        .route(
            "/api/smartlists/{list_id}",
            get(smartlists_get)
                .patch(smartlists_update)
                .delete(smartlists_delete),
        )
        .route("/api/smartlists/{list_id}/preview", get(smartlists_preview))
        .route(
            "/api/smartlists/{list_id}/refresh",
            post(smartlists_refresh),
        )
        .route("/api/watcher", get(watcher_info))
        .route("/api/watcher/refresh", post(watcher_refresh))
        .route("/api/bridge/status", get(bridge_status))
        .route("/api/bridge/sync", post(bridge_sync))
        .route("/api/bridge/library", get(bridge_library))
        .route("/api/voice/command", post(voice_command))
}

fn webhooks_disabled() -> ApiError {
    ApiError::new(
        501,
        "webhooks_disabled",
        "outbound webhooks are off — set TONEARM_WEBHOOKS=1 to enable automation",
    )
}

fn store_disabled(e: StoreError) -> ApiError {
    match e {
        StoreError::Disabled => ApiError::new(
            501,
            "store_disabled",
            "the local store is disabled — set TONEARM_STORE=1 (data lives only on your volume either way)",
        ),
        other => ApiError::from(other),
    }
}

pub async fn webhooks_list(State(state): State<Arc<AppState>>) -> Response {
    match state.webhooks.snapshot() {
        Ok(v) => Json(v).into_response(),
        Err(_) => webhooks_disabled().into_response(),
    }
}

pub async fn webhooks_deliveries(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = qs_i64(&q, "limit", 50).unwrap_or(50).max(1) as usize;
    match state.webhooks.deliveries(limit) {
        Ok(v) => Json(v).into_response(),
        Err(_) => webhooks_disabled().into_response(),
    }
}

pub async fn webhooks_create(State(state): State<Arc<AppState>>, body: bytes::Bytes) -> Response {
    if !state.config.webhooks_enabled {
        return webhooks_disabled().into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(url) = obj.get("url").and_then(|x| x.as_str()) else {
        return ApiError::bad_request("url is required").into_response();
    };
    let events = obj.get("events").and_then(|x| x.as_array()).map(|a| {
        a.iter()
            .filter_map(|e| e.as_str().map(|s| s.to_string()))
            .collect::<Vec<_>>()
    });
    let secret = obj
        .get("secret")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let enabled = obj.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
    match state.webhooks.add_hook(url, events, secret, enabled).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => ApiError::bad_request(e).into_response(),
    }
}

pub async fn webhooks_update(
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
    body: bytes::Bytes,
) -> Response {
    if !state.config.webhooks_enabled {
        return webhooks_disabled().into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let url = obj
        .get("url")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let events = obj.get("events").and_then(|x| x.as_array()).map(|a| {
        a.iter()
            .filter_map(|e| e.as_str().map(|s| s.to_string()))
            .collect::<Vec<_>>()
    });
    let secret = obj
        .get("secret")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let enabled = obj.get("enabled").and_then(|x| x.as_bool());
    match state
        .webhooks
        .update_hook(&hook_id, url, events, secret, enabled)
        .await
    {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => ApiError::new(404, "not_found", format!("no webhook with id {hook_id:?}"))
            .into_response(),
        Err(e) => ApiError::bad_request(e).into_response(),
    }
}

pub async fn webhooks_delete(
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
) -> Response {
    match state.webhooks.remove_hook(&hook_id) {
        Err(_) => webhooks_disabled().into_response(),
        Ok(false) => ApiError::new(404, "not_found", format!("no webhook with id {hook_id:?}"))
            .into_response(),
        Ok(true) => Json(json!({"ok": true})).into_response(),
    }
}

pub async fn webhooks_test(
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
) -> Response {
    if !state.config.webhooks_enabled {
        return webhooks_disabled().into_response();
    }
    match state.webhooks.test_hook(&hook_id).await {
        Err(e) => ApiError::bad_request(e).into_response(),
        Ok(None) => ApiError::new(404, "not_found", format!("no webhook with id {hook_id:?}"))
            .into_response(),
        Ok(Some(v)) => Json(v).into_response(),
    }
}

fn smartlist_err(e: SmartlistError) -> ApiError {
    match e {
        SmartlistError::BadRule(m) => ApiError::new(400, "bad_rule", m),
        SmartlistError::WritesDisabled(m) => ApiError::new(501, "writes_disabled", m),
        SmartlistError::StoreDisabled(m) => ApiError::new(501, "store_disabled", m),
        SmartlistError::Browser(m) => browser_error(&m),
        SmartlistError::Other(m) => ApiError::bad_request(m),
    }
}

fn store_guard<T>(r: Result<T, StoreError>) -> Result<T, ApiError> {
    r.map_err(store_disabled)
}

pub async fn smartlists_list(State(state): State<Arc<AppState>>) -> Response {
    match store_guard(state.store.smartlist_rows()) {
        Ok(items) => Json(json!({
            "enabled": true, "items": items,
            "scheduler_interval": state.config.smartlist_interval
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn smartlists_create(State(state): State<Arc<AppState>>, body: bytes::Bytes) -> Response {
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(name) = obj.get("name").and_then(|x| x.as_str()) else {
        return ApiError::bad_request("name is required").into_response();
    };
    let rules = match smartlists::validate_rules(obj.get("rules").unwrap_or(&json!([]))) {
        Ok(r) => Value::Array(r),
        Err(e) => return smartlist_err(e).into_response(),
    };
    let sort = match smartlists::validate_sort(
        obj.get("sort")
            .and_then(|x| x.as_str())
            .unwrap_or("added_desc"),
    ) {
        Ok(s) => s,
        Err(e) => return smartlist_err(e).into_response(),
    };
    let desc = obj
        .get("description")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let limit = obj
        .get("limit")
        .and_then(|x| x.as_i64())
        .unwrap_or(0)
        .max(0);
    let refresh = obj
        .get("refresh_s")
        .and_then(|x| x.as_i64())
        .unwrap_or(0)
        .max(0);
    let id = smartlists::new_list_id();
    if let Err(e) = store_guard(
        state
            .store
            .smartlist_add(&id, name, desc, &rules, &sort, limit, refresh),
    ) {
        return e.into_response();
    }
    match store_guard(state.store.smartlist_get(&id)) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => ApiError::new(404, "not_found", "smartlist not found").into_response(),
        Err(e) => e.into_response(),
    }
}

fn get_smartlist(state: &AppState, id: &str) -> Result<Value, ApiError> {
    match store_guard(state.store.smartlist_get(id))? {
        Some(v) => Ok(v),
        None => Err(ApiError::new(
            404,
            "not_found",
            format!("no smartlist with id {id:?}"),
        )),
    }
}

pub async fn smartlists_get(
    State(state): State<Arc<AppState>>,
    Path(list_id): Path<String>,
) -> Response {
    match get_smartlist(&state, &list_id) {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn smartlists_update(
    State(state): State<Arc<AppState>>,
    Path(list_id): Path<String>,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = get_smartlist(&state, &list_id) {
        return e.into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let mut fields = Map::new();
    for key in ["name", "description"] {
        if let Some(v) = obj.get(key) {
            if !v.is_null() {
                fields.insert(key.to_string(), v.clone());
            }
        }
    }
    if let Some(rules) = obj.get("rules") {
        match smartlists::validate_rules(rules) {
            Ok(r) => {
                fields.insert("rules".into(), Value::Array(r));
            }
            Err(e) => return smartlist_err(e).into_response(),
        }
    }
    if let Some(sort) = obj.get("sort").and_then(|x| x.as_str()) {
        match smartlists::validate_sort(sort) {
            Ok(s) => {
                fields.insert("sort".into(), json!(s));
            }
            Err(e) => return smartlist_err(e).into_response(),
        }
    }
    if let Some(limit) = obj.get("limit").and_then(|x| x.as_i64()) {
        fields.insert("limit_n".into(), json!(limit.max(0)));
    }
    if let Some(refresh) = obj.get("refresh_s").and_then(|x| x.as_i64()) {
        fields.insert("refresh_s".into(), json!(refresh.max(0)));
    }
    if let Err(e) = store_guard(state.store.smartlist_update(&list_id, &fields)) {
        return ApiError::bad_request(format!("{e}")).into_response();
    }
    match get_smartlist(&state, &list_id) {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn smartlists_delete(
    State(state): State<Arc<AppState>>,
    Path(list_id): Path<String>,
) -> Response {
    if let Err(e) = get_smartlist(&state, &list_id) {
        return e.into_response();
    }
    match store_guard(state.store.smartlist_delete(&list_id)) {
        Ok(()) => Json(json!({
            "ok": true,
            "note": "definition deleted; any materialized Apple playlist was left alone"
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn smartlists_preview(
    State(state): State<Arc<AppState>>,
    Path(list_id): Path<String>,
) -> Response {
    let sl = match get_smartlist(&state, &list_id) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    match smartlists::preview(&state.store, &sl) {
        Ok(v) => Json(v).into_response(),
        Err(e) => smartlist_err(e).into_response(),
    }
}

pub async fn smartlists_refresh(
    State(state): State<Arc<AppState>>,
    Path(list_id): Path<String>,
) -> Response {
    let sl = match get_smartlist(&state, &list_id) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    match smartlists::materialize_list(&state.config, &state.store, &state.music, &sl).await {
        Ok(v) => {
            state.webhooks.emit("smartlist.updated", v.clone());
            Json(v).into_response()
        }
        Err(e) => smartlist_err(e).into_response(),
    }
}

pub async fn watcher_info(State(state): State<Arc<AppState>>) -> Response {
    match crate::watcher::info(&state.store, &state.config) {
        Ok(v) => Json(v).into_response(),
        Err(e) => store_disabled(e).into_response(),
    }
}

pub async fn watcher_refresh(State(state): State<Arc<AppState>>) -> Response {
    if !state.config.watcher_enabled {
        return ApiError::new(
            501,
            "watcher_disabled",
            "the release watcher is off — set TONEARM_WATCHER=1 (and see the verify-live note in the README: the artist->catalog mapping strategy is unverified against a real Apple account)",
        )
        .into_response();
    }
    if !state
        .watcher_running
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return ApiError::new(
            501,
            "watcher_not_running",
            "watcher is enabled but not running — check the startup log (it refuses to start with nothing to notify and nowhere to add)",
        )
        .into_response();
    }
    match crate::watcher::refresh(&state.store, &state.music, &state.config, &state.webhooks).await
    {
        Ok(v) => Json(v).into_response(),
        Err(e) if e == "watcher_disabled" => ApiError::new(
            501,
            "watcher_disabled",
            "the release watcher is off — set TONEARM_WATCHER=1",
        )
        .into_response(),
        Err(e) => ApiError::new(502, "renderer_unavailable", e).into_response(),
    }
}

fn require_bridge(state: &AppState) -> Result<(), ApiError> {
    if state.config.bridge_enabled() {
        Ok(())
    } else {
        Err(ApiError::new(
            501,
            "bridge_disabled",
            "no Jellyfin/Plex server configured — set TONEARM_JELLYFIN_URL or TONEARM_PLEX_URL",
        ))
    }
}

pub async fn bridge_status(State(state): State<Arc<AppState>>) -> Response {
    if let Err(e) = require_bridge(&state) {
        return e.into_response();
    }
    match bridge::status(&state.store, &state.config) {
        Ok(v) => Json(v).into_response(),
        Err(e) => store_disabled(e).into_response(),
    }
}

pub async fn bridge_sync(State(state): State<Arc<AppState>>) -> Response {
    if let Err(e) = require_bridge(&state) {
        return e.into_response();
    }
    if let Err(e) = store_guard(state.store.library_count()) {
        return e.into_response();
    }
    let (rows, mut errors) = bridge::fetch_all(&state.config).await;
    let mut report = match bridge::enrich(&state.store, &rows) {
        Ok(v) => v,
        Err(e) => return store_disabled(e).into_response(),
    };
    if let Some(existing) = report.get("errors").and_then(|x| x.as_array()).cloned() {
        errors.extend(existing);
    }
    report["errors"] = Value::Array(errors);
    Json(report).into_response()
}

pub async fn bridge_library(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = require_bridge(&state) {
        return e.into_response();
    }
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100).clamp(0, 1000);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0).max(0);
    let items = match store_guard(state.store.library_with_metadata(limit, offset)) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let total = match store_guard(state.store.library_count()) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    Json(json!({"items": items, "count": items.len(), "total": total})).into_response()
}

pub async fn voice_command(State(state): State<Arc<AppState>>, body: bytes::Bytes) -> Response {
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let text = obj.get("text").and_then(|x| x.as_str()).unwrap_or("");
    if text.trim().is_empty() {
        return ApiError::bad_request("text is required").into_response();
    }
    let execute = obj.get("execute").and_then(|x| x.as_bool()).unwrap_or(true);
    match voice::resolve(&state.music, text, execute).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub fn dev_routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/dev/party-fixtures", get(dev_list).post(dev_seed))
}

pub async fn dev_list() -> Json<Value> {
    Json(json!({"sets": ["demo", "worst", "empty", "one", "many"]}))
}

pub async fn dev_seed(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let set_name = qs(&q, "set").unwrap_or_else(|| "worst".into());
    if !["demo", "worst", "empty", "one", "many"].contains(&set_name.as_str()) {
        return ApiError::bad_request(format!(
            "unknown fixture set {set_name:?}; valid: ['demo', 'worst', 'empty', 'one', 'many']"
        ))
        .into_response();
    }
    if !state.store.enabled {
        return ApiError::new(
            501,
            "disabled",
            "fixtures need the local store: the local store is disabled — set TONEARM_STORE=1",
        )
        .into_response();
    }
    let host_key_id = auth
        .0
        .as_ref()
        .map(|i| i.key_id.clone())
        .unwrap_or_else(|| "master".into());
    let party_id = "party_breakui";
    if state.store.reset_party(party_id).is_err() {
        return ApiError::new(501, "disabled", "fixtures need the local store").into_response();
    }
    let name = match set_name.as_str() {
        "demo" => "Friday listening party",
        "worst" => "Aleksandra's 40th — bring one song each, we start at eight and the queue closes when the pizza does",
        "empty" => "Nobody here yet",
        "one" => "Party of one",
        _ => "The whole group chat",
    };
    let invite = url_token(24);
    if let Err(e) = state.store.party_create(
        party_id,
        &digest_secret(&invite),
        &name.chars().take(80).collect::<String>(),
        &host_key_id,
    ) {
        return store_disabled(e).into_response();
    }
    let worst_guests = [
        "Aleksandra Wiśniewska-Kowalczyk",
        "Đặng Thị Ngọc Hân",
        "Christopher Alexander Montgomery III",
        "Seán O'Brien-Ó Súilleabháin",
        "Alexandria Konstantinopolous-Wettstein",
        "María José de la Cruz y Fernández",
        "نور الهدى عبد الرحمن",
        "王秀英",
        "👩🏽‍💻 Priya",
        "🦊 Fox",
        "BRENDAN O'CONNOR-MCMAHON-SMITH",
        "Jo",
        "J",
        "Sam  Lee",
        "Ana",
        "Tom",
        "Priya",
        "卢卡斯",
        "Mikkel Østergaard",
        "Zoë",
    ];
    let guests: Vec<&str> = match set_name.as_str() {
        "demo" => vec!["Jo", "Priya", "Sam"],
        "worst" | "many" => worst_guests.to_vec(),
        "empty" => vec![],
        _ => vec!["Jo"],
    };
    let mut guest_ids = Vec::new();
    for (i, g) in guests.iter().enumerate() {
        let gid = format!("guest_fix{i:02}");
        let _ = state
            .store
            .party_join(party_id, &gid, &digest_secret(&url_token(16)), g);
        guest_ids.push(gid);
    }
    let demo_sg = [
        ("Long Division", "Mock Artist 1", None),
        ("Night Bus", "Mock Artist 2", None),
        ("Deep Focus", "Mock Artist 3", None),
    ];
    let worst_sg: [(&str, Option<&str>, Option<&str>); 8] = [
        ("Dancing with the Devil in the Pale Moonlight (feat. Someone, Someone Else & Another Person) [Extended Club Mix / Radio Edit] (Remastered 2024 Digital Deluxe Edition)", Some("Artist One, Artist Two, Artist Three, Artist Four, Artist Five"), None),
        ("bartholomew.fitzgerald@northwind-industries-holdings.example.com", Some("bartholomew.fitzgerald@northwind-industries-holdings.example.com"), Some("http://127.0.0.1:9/never-loads/{w}x{h}bb.jpg")),
        ("夜に駆ける", Some("YOASOBI"), None),
        ("أغنية الحب", Some("فيروز"), None),
        ("🦊 Fox", Some("👩🏽‍💻 Priya"), None),
        ("<script>alert(1)</script>", Some("&amp; <b>bold</b>"), None),
        ("Untitled", None, None),
        ("OK", Some("Jo"), None),
    ];
    let suggestions: Vec<(&str, Option<&str>, Option<&str>)> = match set_name.as_str() {
        "demo" => demo_sg
            .iter()
            .map(|(t, a, art)| (*t, Some(*a), *art))
            .collect(),
        "worst" => worst_sg.iter().map(|(t, a, art)| (*t, *a, *art)).collect(),
        "one" => vec![("A", Some("Jo"), None)],
        "empty" => vec![],
        _ => {
            let mut v = Vec::new();
            for _ in 0..12 {
                v.extend(worst_sg.iter().map(|(t, a, art)| (*t, *a, *art)));
            }
            v.push(("Encore", Some("Tom"), None));
            v
        }
    };
    let mut suggestion_ids = Vec::new();
    if !guest_ids.is_empty() {
        for (i, (title, artist, art)) in suggestions.iter().enumerate() {
            let gid = &guest_ids[i % guest_ids.len()];
            if let Ok(Some((sid, _))) = state.store.party_suggest(
                party_id,
                gid,
                &format!("catalog{i:03}"),
                title,
                *artist,
                *art,
            ) {
                suggestion_ids.push(sid);
            }
        }
        if let Some(first) = suggestion_ids.first() {
            for gid in &guest_ids {
                let _ = state.store.party_vote(party_id, first, gid);
            }
        }
        if suggestion_ids.len() > 1 && guest_ids.len() > 1 {
            let _ = state
                .store
                .party_vote(party_id, &suggestion_ids[1], &guest_ids[0]);
        }
    }
    Json(json!({
        "set": set_name, "party_id": party_id, "invite": invite,
        "guests": guests.len(), "suggestions": suggestion_ids.len(),
        "seeded_at": now_secs()
    }))
    .into_response()
}

pub fn _unused(_: &Map<String, Value>) {}
