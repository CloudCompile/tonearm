use crate::error::ApiError;
use crate::keys::url_token;
use crate::state::{AppState, AuthContext};
use crate::store::digest_secret;
use crate::util::{parse_json_body_or_object, percent_encode};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/party", post(create))
        .route("/api/party/active", get(active))
        .route("/api/party/join", post(join))
        .route("/api/party/{party_id}", get(state))
        .route("/api/party/{party_id}/search", get(search))
        .route("/api/party/{party_id}/suggest", post(suggest))
        .route(
            "/api/party/{party_id}/suggestions/{suggestion_id}/vote",
            post(vote),
        )
        .route(
            "/api/party/{party_id}/suggestions/{suggestion_id}",
            delete(remove_suggestion),
        )
        .route(
            "/api/party/{party_id}/guests/{guest_id}",
            delete(remove_guest),
        )
        .route("/api/party/{party_id}/close", post(close))
        .route("/api/party/{party_id}/rotate-invite", post(rotate_invite))
        .route("/api/party/{party_id}/audio", get(party_audio))
        .route("/api/party/{party_id}/events", get(party_events))
}

fn enabled(state: &AppState) -> Result<(), ApiError> {
    if !state.config.party_enabled {
        return Err(ApiError::new(
            404,
            "not_found",
            "party mode is disabled (set TONEARM_PARTY=1)",
        ));
    }
    if !state.config.store_enabled {
        return Err(ApiError::new(
            501,
            "store_disabled",
            "party mode requires TONEARM_STORE=1",
        ));
    }
    Ok(())
}

fn invite_link(state: &AppState, invite: &str) -> (String, String) {
    let path = format!("/party/join?invite={}", urlencoding::encode(invite));
    let url = if state.config.public_url.is_empty() {
        path.clone()
    } else {
        format!("{}{}", state.config.public_url, path)
    };
    (path, url)
}

fn host_allowed(auth: &AuthContext, party: &Value) -> bool {
    match &auth.0 {
        None => true,
        Some(id) => {
            id.is_master
                || party.get("host_key_id").and_then(|x| x.as_str()) == Some(id.key_id.as_str())
        }
    }
}

fn cookie_secure(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

fn set_party_cookie(resp: &mut Response, party_id: &str, key: &str, secure: bool) {
    let cookie = format!(
        "party_audio_{party_id}={key}; HttpOnly; SameSite=lax; Path=/api/party/{party_id}/audio; Max-Age=86400{}",
        if secure { "; Secure" } else { "" }
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn clear_party_cookie(resp: &mut Response, party_id: &str) {
    let cookie = format!(
        "party_audio_{party_id}=; HttpOnly; SameSite=lax; Path=/api/party/{party_id}/audio; Max-Age=0"
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = enabled(&state) {
        return e.into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let name = obj
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("Listening party")
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > 80 {
        return ApiError::bad_request("party name must be 1–80 characters").into_response();
    }
    let party_id = format!("party_{}", url_token(9));
    let invite = url_token(24);
    let party_key = url_token(32);
    let host_key_id = match &auth.0 {
        None => "master".to_string(),
        Some(id) if id.is_master => "master".to_string(),
        Some(id) => id.key_id.clone(),
    };
    let party =
        match state
            .store
            .party_create(&party_id, &digest_secret(&invite), &name, &host_key_id)
        {
            Ok(p) => p,
            Err(e) => return ApiError::from(e).into_response(),
        };
    let host_guest = format!("host_{}", url_token(8));
    match state
        .store
        .party_join(&party_id, &host_guest, &digest_secret(&party_key), "Host")
    {
        Ok(true) => {}
        Ok(false) => return ApiError::internal("could not initialize party host").into_response(),
        Err(e) => return ApiError::from(e).into_response(),
    }
    let (invite_path, invite_url) = invite_link(&state, &invite);
    let mut resp = Json(json!({
        "party_id": party["id"], "invite": invite, "party_key": party_key,
        "invite_path": invite_path, "invite_url": invite_url, "name": name
    }))
    .into_response();
    set_party_cookie(&mut resp, &party_id, &party_key, cookie_secure(&headers));
    resp
}

pub async fn active(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> Response {
    if let Err(e) = enabled(&state) {
        return e.into_response();
    }
    let party = match state.store.party_active() {
        Ok(Some(p)) => p,
        Ok(None) => return ApiError::new(404, "not_found", "no active party").into_response(),
        Err(e) => return ApiError::from(e).into_response(),
    };
    if !host_allowed(&auth, &party) {
        return ApiError::new(403, "forbidden", "active party belongs to another API key")
            .into_response();
    }
    match state
        .store
        .party_public_state(party["id"].as_str().unwrap_or(""), "")
    {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => ApiError::new(404, "not_found", "party not found").into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

pub async fn join(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> Response {
    if let Err(e) = enabled(&state) {
        return e.into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let invite = obj.get("invite").and_then(|x| x.as_str()).unwrap_or("");
    let name = obj
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > 40 {
        return ApiError::bad_request("guest name must be 1–40 characters").into_response();
    }
    let party = match state.store.party_by_invite(&digest_secret(invite)) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return ApiError::new(404, "not_found", "invite is invalid or party is closed")
                .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
    };
    let party_id = party["id"].as_str().unwrap_or("").to_string();
    let guest_id = format!("guest_{}", url_token(8));
    let party_key = url_token(32);
    match state
        .store
        .party_join(&party_id, &guest_id, &digest_secret(&party_key), &name)
    {
        Ok(true) => {}
        Ok(false) => {
            return ApiError::new(409, "conflict", "party is full (20 guests maximum)")
                .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
    }
    let mut resp = Json(json!({
        "party_id": party_id, "party_key": party_key,
        "party_url": format!("/party/{party_id}"), "name": name
    }))
    .into_response();
    set_party_cookie(&mut resp, &party_id, &party_key, cookie_secure(&headers));
    resp
}

fn guest(state: &AppState, headers: &HeaderMap, party_id: Option<&str>) -> Result<Value, ApiError> {
    enabled(state)?;
    let token = headers
        .get("X-Party-Key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if token.is_empty() {
        return Err(ApiError::new(
            401,
            "unauthorized",
            "pass X-Party-Key from the party join response",
        ));
    }
    let guest = state
        .store
        .party_guest_by_token(&digest_secret(token))
        .map_err(ApiError::from)?;
    let Some(guest) = guest else {
        return Err(ApiError::new(
            401,
            "unauthorized",
            "invalid or expired party key",
        ));
    };
    if let Some(pid) = party_id {
        if guest.get("party_id").and_then(|x| x.as_str()) != Some(pid) {
            return Err(ApiError::new(
                401,
                "unauthorized",
                "invalid or expired party key",
            ));
        }
    }
    let party = state
        .store
        .party_get(guest.get("party_id").and_then(|x| x.as_str()).unwrap_or(""))
        .map_err(ApiError::from)?;
    if party.is_none() {
        return Err(ApiError::new(
            401,
            "unauthorized",
            "party host credential is no longer valid",
        ));
    }
    Ok(guest)
}

fn guest_state(state: &AppState, party_id: &str, guest_id: &str) -> Result<Value, ApiError> {
    match state
        .store
        .party_public_state(party_id, guest_id)
        .map_err(ApiError::from)?
    {
        Some(v) => Ok(v),
        None => Err(ApiError::new(404, "not_found", "party not found")),
    }
}

pub async fn state(
    State(state): State<Arc<AppState>>,
    Path(party_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let g = match guest(&state, &headers, Some(&party_id)) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    match guest_state(&state, &party_id, g["id"].as_str().unwrap_or("")) {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    Path(party_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = guest(&state, &headers, Some(&party_id)) {
        return e.into_response();
    }
    let term = q
        .get("term")
        .cloned()
        .unwrap_or_default()
        .trim()
        .to_string();
    if term.chars().count() < 2 || term.chars().count() > 100 {
        return ApiError::bad_request("search term must be 2–100 characters").into_response();
    }
    let path = format!(
        "/v1/catalog/us/search?term={}&types=songs&limit=10",
        percent_encode(&term)
    );
    match state.music.api_music(&path, false).await {
        Err(_) => {
            ApiError::new(502, "renderer_unavailable", "catalog search unavailable").into_response()
        }
        Ok(data) => {
            let songs = data
                .pointer("/results/songs/data")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            let items: Vec<Value> = songs
                .iter()
                .map(|s| {
                    let a = s.get("attributes").cloned().unwrap_or(json!({}));
                    json!({
                        "id": s.get("id"),
                        "title": a.get("name"),
                        "artist": a.get("artistName"),
                        "artwork": a.get("artwork").and_then(|x| x.get("url"))
                    })
                })
                .collect();
            Json(json!({"items": items})).into_response()
        }
    }
}

pub async fn suggest(
    State(state): State<Arc<AppState>>,
    Path(party_id): Path<String>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> Response {
    let g = match guest(&state, &headers, Some(&party_id)) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    let allowed = match state
        .store
        .party_guest_action(g["id"].as_str().unwrap_or(""), 2.0)
    {
        Ok(v) => v,
        Err(e) => return ApiError::from(e).into_response(),
    };
    if !allowed {
        return ApiError::new(
            429,
            "rate_limited",
            "please wait before another party action",
        )
        .into_response();
    }
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let catalog_id = obj
        .get("catalog_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if catalog_id.is_empty()
        || catalog_id.chars().count() > 100
        || catalog_id.contains('/')
        || catalog_id.contains('?')
        || catalog_id.contains('#')
    {
        return ApiError::bad_request("catalog_id must be a catalog song id").into_response();
    }
    let data = match state
        .music
        .api_music(&format!("/v1/catalog/us/songs/{catalog_id}"), false)
        .await
    {
        Ok(v) => v,
        Err(e) => {
            return if e.0.contains("404") {
                ApiError::new(404, "not_found", "catalog song unavailable").into_response()
            } else {
                ApiError::new(502, "renderer_unavailable", "catalog song unavailable")
                    .into_response()
            }
        }
    };
    let row = data
        .get("data")
        .and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(json!({}));
    if row.get("type").and_then(|x| x.as_str()) != Some("songs") {
        return ApiError::bad_request("party suggestions must be catalog songs").into_response();
    }
    let attrs = row.get("attributes").cloned().unwrap_or(json!({}));
    let title = attrs
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or(&catalog_id);
    let artist = attrs.get("artistName").and_then(|x| x.as_str());
    let artwork = attrs
        .get("artwork")
        .and_then(|a| a.get("url"))
        .and_then(|x| x.as_str());
    match state.store.party_suggest(
        &party_id,
        g["id"].as_str().unwrap_or(""),
        &catalog_id,
        title,
        artist,
        artwork,
    ) {
        Err(e) => ApiError::from(e).into_response(),
        Ok(None) => ApiError::new(404, "not_found", "party is closed").into_response(),
        Ok(Some((_, added))) => Json(json!({
            "ok": true,
            "detail": if added { "suggestion added" } else { "song already suggested" }
        }))
        .into_response(),
    }
}

pub async fn vote(
    State(state): State<Arc<AppState>>,
    Path((party_id, suggestion_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> Response {
    let g = match guest(&state, &headers, Some(&party_id)) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    let obj = match parse_json_body_or_object(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let vote = obj.get("vote").and_then(|x| x.as_bool()).unwrap_or(true);
    let gid = g["id"].as_str().unwrap_or("");
    match state.store.party_guest_action(gid, 2.0) {
        Ok(false) => {
            return ApiError::new(
                429,
                "rate_limited",
                "please wait before another party action",
            )
            .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
        _ => {}
    }
    if vote {
        match state.store.party_guest_vote_count(&party_id, gid) {
            Ok(n) if n >= 10 => {
                return ApiError::new(409, "conflict", "each guest may have up to 10 active votes")
                    .into_response()
            }
            Err(e) => return ApiError::from(e).into_response(),
            _ => {}
        }
    }
    let result = if vote {
        state.store.party_vote(&party_id, &suggestion_id, gid)
    } else {
        state
            .store
            .party_unvote(&party_id, &suggestion_id, gid)
            .map(Some)
    };
    match result {
        Err(e) => ApiError::from(e).into_response(),
        Ok(None) => ApiError::new(404, "not_found", "queued suggestion not found").into_response(),
        Ok(Some(_)) => Json(json!({
            "ok": true,
            "detail": if vote { "vote recorded" } else { "vote removed" }
        }))
        .into_response(),
    }
}

fn host_party(
    state: &AppState,
    auth: &AuthContext,
    party_id: &str,
    deny: &str,
) -> Result<Value, ApiError> {
    enabled(state)?;
    let party = state.store.party_get(party_id).map_err(ApiError::from)?;
    match party {
        Some(p) if host_allowed(auth, &p) => Ok(p),
        _ => Err(ApiError::new(403, "forbidden", deny)),
    }
}

pub async fn remove_suggestion(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path((party_id, suggestion_id)): Path<(String, String)>,
) -> Response {
    if let Err(e) = host_party(
        &state,
        &auth,
        &party_id,
        "only the party host may remove suggestions",
    ) {
        return e.into_response();
    }
    match state
        .store
        .party_remove_suggestion(&party_id, &suggestion_id)
    {
        Ok(false) => ApiError::new(404, "not_found", "queued suggestion not found").into_response(),
        Err(e) => ApiError::from(e).into_response(),
        Ok(true) => {
            state.webhooks.emit(
                "party.suggestion_removed",
                json!({"party_id": party_id, "suggestion_id": suggestion_id}),
            );
            Json(json!({"ok": true})).into_response()
        }
    }
}

pub async fn remove_guest(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path((party_id, guest_id)): Path<(String, String)>,
) -> Response {
    if let Err(e) = host_party(
        &state,
        &auth,
        &party_id,
        "only the party host may remove guests",
    ) {
        return e.into_response();
    }
    match state.store.party_guest_revoke(&party_id, &guest_id) {
        Ok(false) => {
            return ApiError::new(404, "not_found", "active guest not found").into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
        Ok(true) => {}
    }
    let invite = url_token(24);
    match state
        .store
        .party_rotate_invite(&party_id, &digest_secret(&invite))
    {
        Ok(false) => {
            return ApiError::new(
                409,
                "conflict",
                "party closed before the invite could rotate",
            )
            .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
        Ok(true) => {}
    }
    let (invite_path, invite_url) = invite_link(&state, &invite);
    Json(json!({
        "ok": true, "detail": "guest removed; the invite was rotated",
        "invite": invite, "invite_path": invite_path, "invite_url": invite_url
    }))
    .into_response()
}

pub async fn close(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(party_id): Path<String>,
) -> Response {
    if let Err(e) = host_party(
        &state,
        &auth,
        &party_id,
        "only the party host may close this party",
    ) {
        return e.into_response();
    }
    match state.store.party_close(&party_id) {
        Ok(false) => ApiError::new(404, "not_found", "active party not found").into_response(),
        Err(e) => ApiError::from(e).into_response(),
        Ok(true) => {
            let mut resp = Json(json!({"ok": true})).into_response();
            clear_party_cookie(&mut resp, &party_id);
            resp
        }
    }
}

pub async fn rotate_invite(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(party_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let party = match host_party(
        &state,
        &auth,
        &party_id,
        "only the party host may rotate the invite",
    ) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let invite = url_token(24);
    match state
        .store
        .party_rotate_invite(&party_id, &digest_secret(&invite))
    {
        Ok(false) => {
            return ApiError::new(404, "not_found", "active party not found").into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
        Ok(true) => {}
    }
    if let Err(e) = state.store.party_rotate_guest_keys(&party_id) {
        return ApiError::from(e).into_response();
    }
    if let Ok(Some(old_host)) = state.store.party_host_guest_id(&party_id) {
        let _ = state.store.party_guest_revoke(&party_id, &old_host);
    }
    let host_key = url_token(32);
    let host_guest_id = format!("host_{}", url_token(8));
    match state
        .store
        .party_join(&party_id, &host_guest_id, &digest_secret(&host_key), "Host")
    {
        Ok(true) => {}
        _ => return ApiError::new(409, "conflict", "party guest limit reached").into_response(),
    }
    let (invite_path, invite_url) = invite_link(&state, &invite);
    let mut resp = Json(json!({
        "party_id": party_id, "invite": invite, "party_key": host_key,
        "invite_path": invite_path, "invite_url": invite_url, "name": party["name"]
    }))
    .into_response();
    set_party_cookie(&mut resp, &party_id, &host_key, cookie_secure(&headers));
    resp
}

fn cookie_value(headers: &HeaderMap, name: &str) -> String {
    let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
        return String::new();
    };
    for part in cookie.split(';') {
        let mut kv = part.trim().splitn(2, '=');
        if kv.next() == Some(name) {
            return kv.next().unwrap_or("").to_string();
        }
    }
    String::new()
}

struct PartyAudioGuard {
    state: Arc<AppState>,
    fmt: String,
    bitrate: String,
    loudnorm: bool,
}

impl Drop for PartyAudioGuard {
    fn drop(&mut self) {
        self.state
            .audio
            .unsubscribe(&self.fmt, &self.bitrate, self.loudnorm);
    }
}

pub async fn party_audio(
    State(state): State<Arc<AppState>>,
    Path(party_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = cookie_value(&headers, &format!("party_audio_{party_id}"));
    if token.is_empty() {
        return ApiError::new(401, "unauthorized", "invalid or expired party key").into_response();
    }
    let guest = match state
        .store
        .party_guest_for_party(&party_id, &digest_secret(&token))
    {
        Ok(Some(g)) => g,
        Ok(None) => {
            return ApiError::new(401, "unauthorized", "invalid or expired party key")
                .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
    };
    let party = match state.store.party_get(&party_id) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return ApiError::new(
                401,
                "unauthorized",
                "party host credential is no longer valid",
            )
            .into_response()
        }
        Err(e) => return ApiError::from(e).into_response(),
    };
    if !host_allowed(&AuthContext(None), &party) {
        return ApiError::new(
            401,
            "unauthorized",
            "party host credential is no longer valid",
        )
        .into_response();
    }
    if state.config.mock_enabled {
        return ApiError::new(404, "not_found", "audio is unavailable in mock mode")
            .into_response();
    }
    let (mut rx, meta) = match state.audio.subscribe("mp3", None, None, true).await {
        Ok(v) => v,
        Err(e) => return ApiError::new(400, "bad_request", e).into_response(),
    };
    let guard = PartyAudioGuard {
        state: Arc::clone(&state),
        fmt: "mp3".into(),
        bitrate: meta["bitrate"].as_str().unwrap_or("160k").into(),
        loudnorm: meta["loudnorm"].as_bool().unwrap_or(false),
    };
    let body = async_stream::stream! {
        let _g = guard;
        loop {
            match rx.recv().await {
                Ok(chunk) => yield Ok::<_, std::io::Error>(bytes::Bytes::from(chunk)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    let mut resp = Response::new(Body::from_stream(body));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    resp.headers_mut().insert(
        "X-Party-Guest",
        HeaderValue::from_str(guest["id"].as_str().unwrap_or("")).unwrap(),
    );
    resp.headers_mut().insert(
        "X-Tonearm-Join-Pad-Ms",
        HeaderValue::from_str(&meta["pad_ms"].as_i64().unwrap_or(0).to_string()).unwrap(),
    );
    let ph = meta["playhead_ms"]
        .as_i64()
        .map(|v| v.to_string())
        .unwrap_or_default();
    resp.headers_mut().insert(
        "X-Tonearm-Join-Playhead-Ms",
        HeaderValue::from_str(&ph).unwrap(),
    );
    resp.headers_mut().insert(
        "X-Tonearm-Join-Stale",
        HeaderValue::from_static(if meta["stale"].as_bool().unwrap_or(false) {
            "1"
        } else {
            "0"
        }),
    );
    resp
}

pub async fn party_events(
    State(state): State<Arc<AppState>>,
    Path(party_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let g = match guest(&state, &headers, Some(&party_id)) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    let gid = g["id"].as_str().unwrap_or("").to_string();
    let body = async_stream::stream! {
        while let Ok(Some(v)) = state.store.party_public_state(&party_id, &gid) {
            yield Ok::<_, std::io::Error>(bytes::Bytes::from(format!("event: party\ndata: {}\n\n", v)));
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    };
    let mut resp = Response::new(Body::from_stream(body));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    resp
}

pub fn _unused_status() -> StatusCode {
    StatusCode::OK
}
