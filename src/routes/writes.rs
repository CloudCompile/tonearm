use crate::browser::BrowserError;
use crate::error::{browser_error, ApiError};
use crate::music::Music;
use crate::state::AppState;
use crate::util::{
    iso_now, now_secs, parse_id_list, parse_json_body, percent_encode, qs, qs_bool, qs_i64,
};
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/write/favorites/{song_id}",
            post(favorite).delete(unfavorite),
        )
        .route(
            "/api/write/ratings/songs/{song_id}",
            get(get_rating).put(rate_song),
        )
        .route("/api/write/library/add", post(add_library))
        .route("/api/write/library/add-albums", post(add_albums))
        .route(
            "/api/write/library/albums/{library_album_id}",
            delete(remove_album),
        )
        .route("/api/write/library/{library_song_id}", delete(remove_song))
        .route("/api/write/playlists", post(create_playlist))
        .route(
            "/api/write/playlists/{playlist_id}/tracks",
            post(add_tracks).put(set_tracks),
        )
        .route(
            "/api/write/playlists/{playlist_id}",
            patch(rename_playlist).delete(delete_playlist),
        )
        .route("/api/write/restore", post(restore))
        .route(
            "/api/write/sweeps/dedupe",
            get(dedupe_plan).post(dedupe_execute),
        )
        .route("/api/write/sweeps/rate", get(rate_plan).post(rate_execute))
        .route("/api/write/sweeps/never-played", get(never_played))
        .route("/api/write/sweeps/digest", get(digest))
}

fn writes_guard(state: &AppState) -> Result<(), ApiError> {
    if state.config.enable_writes {
        Ok(())
    } else {
        Err(ApiError::new(
            501,
            "writes_disabled",
            "tonearm ships with mutations off so it can never touch your library by accident. To enable, set TONEARM_ENABLE_WRITES=1 in the environment.",
        ))
    }
}

fn sweeps_guard(state: &AppState) -> Result<(), ApiError> {
    if state.config.enable_writes {
        Ok(())
    } else {
        Err(ApiError::new(
            501,
            "writes_disabled",
            "batch sweeps mutate your library — they ship off like every other write. To enable, set TONEARM_ENABLE_WRITES=1 in the environment.",
        ))
    }
}

pub async fn favorite(
    State(state): State<Arc<AppState>>,
    Path(song_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let library_key = qs_bool(&q, "library_key", false);
    let kind = if library_key { "library" } else { "catalog" };
    match state.music.set_favorite(kind, &song_id, true).await {
        Ok(()) => {
            state
                .webhooks
                .emit("favorite.added", json!({"id": song_id, "key": kind}));
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn unfavorite(
    State(state): State<Arc<AppState>>,
    Path(song_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let library_key = qs_bool(&q, "library_key", false);
    let kind = if library_key { "library" } else { "catalog" };
    match state.music.set_favorite(kind, &song_id, false).await {
        Ok(()) => {
            state
                .webhooks
                .emit("favorite.removed", json!({"id": song_id, "key": kind}));
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn get_rating(
    State(state): State<Arc<AppState>>,
    Path(song_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let fresh = qs_bool(&q, "fresh", false);
    match state.music.get_rating(&song_id, fresh).await {
        Ok(v) => Json(json!({"song_id": song_id, "value": v})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn rate_song(
    State(state): State<Arc<AppState>>,
    Path(song_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let rating = qs(&q, "rating").unwrap_or_default();
    if rating != "like" && rating != "none" {
        return ApiError::bad_request(format!(
            "pass ?rating=like|none (the query param is 'rating'; got {rating:?} — favorites uses 'value', this route doesn't. Dislike is accepted by Apple but stores as like — not exposed)"
        ))
        .into_response();
    }
    match state.music.rate_song(&song_id, rating == "like").await {
        Ok(_) => {
            state
                .webhooks
                .emit("rating.changed", json!({"id": song_id, "rating": rating}));
            Json(json!({"ok": true, "rating": rating})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn add_library(
    State(state): State<Arc<AppState>>,
    body: bytes::Bytes,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let ids = match parse_id_list(&body, "catalog_ids") {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if ids.is_empty() {
        return ApiError::bad_request("catalog_ids is required").into_response();
    }
    match state.music.library_add(&ids).await {
        Ok(status) => {
            state.webhooks.emit("library.added", json!({"ids": ids}));
            Json(json!({
                "ok": true, "status": status,
                "note": "accepted asynchronously — verify via /api/library/songs"
            }))
            .into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn remove_song(
    State(state): State<Arc<AppState>>,
    Path(library_song_id): Path<String>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    match state
        .music
        .library_remove(std::slice::from_ref(&library_song_id))
        .await
    {
        Ok(_) => {
            state
                .webhooks
                .emit("library.removed", json!({"id": library_song_id}));
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn add_albums(
    State(state): State<Arc<AppState>>,
    body: bytes::Bytes,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let ids = match parse_id_list(&body, "catalog_album_ids") {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if ids.is_empty() {
        return ApiError::bad_request("catalog_album_ids is required").into_response();
    }
    match state.music.library_add_albums(&ids).await {
        Ok(status) => {
            state
                .webhooks
                .emit("library.album.added", json!({"ids": ids}));
            Json(json!({
                "ok": true, "status": status,
                "note": "accepted asynchronously — verify via /api/library/albums"
            }))
            .into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn remove_album(
    State(state): State<Arc<AppState>>,
    Path(library_album_id): Path<String>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    match state.music.library_remove_album(&library_album_id).await {
        Ok(_) => {
            state
                .webhooks
                .emit("library.album.removed", json!({"id": library_album_id}));
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn create_playlist(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let name = qs(&q, "name").unwrap_or_default();
    if name.is_empty() {
        return ApiError::bad_request("name is required").into_response();
    }
    let description = qs(&q, "description").unwrap_or_default();
    match state.music.playlist_create(&name, &description).await {
        Ok(pid) => {
            state
                .webhooks
                .emit("playlist.created", json!({"id": pid, "name": name}));
            Json(json!({"ok": true, "playlist_id": pid})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn add_tracks(
    State(state): State<Arc<AppState>>,
    Path(playlist_id): Path<String>,
    body: bytes::Bytes,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let ids = match parse_id_list(&body, "track_ids") {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if ids.is_empty() {
        return ApiError::bad_request("track_ids is required").into_response();
    }
    match state.music.playlist_add_tracks(&playlist_id, &ids).await {
        Ok(_) => {
            state.webhooks.emit(
                "playlist.tracks.added",
                json!({"playlist_id": playlist_id, "track_ids": ids}),
            );
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn set_tracks(
    State(state): State<Arc<AppState>>,
    Path(playlist_id): Path<String>,
    body: bytes::Bytes,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let parsed = match parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(arr) = parsed.as_array() else {
        return ApiError::bad_request("ordered_library_ids is required").into_response();
    };
    let ids: Vec<String> = arr
        .iter()
        .filter_map(|x| x.as_str().map(|s| s.to_string()))
        .collect();
    match state.music.playlist_set_tracks(&playlist_id, &ids).await {
        Ok(_) => {
            state.webhooks.emit(
                "playlist.tracks.replaced",
                json!({"playlist_id": playlist_id, "track_count": ids.len()}),
            );
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn rename_playlist(
    State(state): State<Arc<AppState>>,
    Path(playlist_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let name = qs(&q, "name");
    let description = qs(&q, "description");
    if name.is_none() && description.is_none() {
        return ApiError::bad_request("name and/or description required").into_response();
    }
    match state
        .music
        .playlist_rename(&playlist_id, name.as_deref(), description.as_deref())
        .await
    {
        Ok(_) => {
            state.webhooks.emit(
                "playlist.renamed",
                json!({"playlist_id": playlist_id, "name": name, "description": description}),
            );
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn delete_playlist(
    State(state): State<Arc<AppState>>,
    Path(playlist_id): Path<String>,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    match state.music.playlist_delete(&playlist_id).await {
        Ok(_) => {
            state
                .webhooks
                .emit("playlist.deleted", json!({"playlist_id": playlist_id}));
            Json(json!({"ok": true})).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}

async fn catalog_search_hit(state: &AppState, name: &str, artist: &str) -> Option<String> {
    let term = format!("{} {}", name, artist).trim().to_string();
    if term.is_empty() {
        return None;
    }
    let path = format!(
        "/v1/catalog/us/search?term={}&types=songs&limit=5",
        percent_encode(&term)
    );
    let data = state.music.api_music(&path, false).await.ok()?;
    let songs = data
        .pointer("/results/songs/data")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    for s in songs {
        let a = s.get("attributes").cloned().unwrap_or(json!({}));
        if norm(a.get("name").and_then(|x| x.as_str()).unwrap_or("")) == norm(name)
            && norm(a.get("artistName").and_then(|x| x.as_str()).unwrap_or("")) == norm(artist)
        {
            return s.get("id").and_then(|x| x.as_str()).map(|s| s.to_string());
        }
    }
    None
}

async fn build_restore_plan(
    state: &AppState,
    source: &Value,
    match_budget: i64,
) -> Result<Value, ApiError> {
    let existing_raw = state
        .music
        .paginated("/v1/me/library/playlists?limit=100", true)
        .await
        .map_err(|e| browser_error(&e.0))?;
    let mut existing = HashMap::new();
    for p in existing_raw {
        let name = p
            .get("attributes")
            .and_then(|a| a.get("name"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if let Some(id) = p.get("id").and_then(|x| x.as_str()) {
            existing.insert(norm(name), id.to_string());
        }
    }
    let mut plan = Vec::new();
    let mut totals = Map::new();
    for k in [
        "playlists",
        "exists",
        "create",
        "tracks",
        "catalog",
        "name_match",
        "unmatched",
    ] {
        totals.insert(k.into(), json!(0));
    }
    let mut searches = 0i64;
    if let Some(pls) = source.get("playlists").and_then(|x| x.as_array()) {
        for pl in pls {
            let name = pl
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let pid = existing.get(&norm(&name)).cloned();
            let mut actions = Vec::new();
            let mut unmatched = Vec::new();
            if let Some(tracks) = pl.get("tracks").and_then(|x| x.as_array()) {
                for t in tracks {
                    *totals.get_mut("tracks").unwrap() =
                        json!(totals["tracks"].as_i64().unwrap_or(0) + 1);
                    let tname = t
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tartist = t
                        .get("artist")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cid = t
                        .get("catalog_id")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    if let Some(cid) = cid {
                        *totals.get_mut("catalog").unwrap() =
                            json!(totals["catalog"].as_i64().unwrap_or(0) + 1);
                        actions.push(json!({"kind": "catalog", "catalog_id": cid, "name": tname, "artist": tartist}));
                        continue;
                    }
                    let hit = if searches < match_budget {
                        searches += 1;
                        catalog_search_hit(state, &tname, &tartist).await
                    } else {
                        None
                    };
                    if let Some(hit) = hit {
                        *totals.get_mut("name_match").unwrap() =
                            json!(totals["name_match"].as_i64().unwrap_or(0) + 1);
                        actions.push(json!({"kind": "name-match", "catalog_id": hit, "name": tname, "artist": tartist}));
                    } else {
                        *totals.get_mut("unmatched").unwrap() =
                            json!(totals["unmatched"].as_i64().unwrap_or(0) + 1);
                        unmatched.push(json!({
                            "name": tname, "artist": tartist,
                            "reason": "no catalog id in the export and no catalog search hit (local-only or not on Apple)"
                        }));
                    }
                }
            }
            let mode = if pid.is_some() { "exists" } else { "create" };
            *totals.get_mut(mode).unwrap() = json!(totals[mode].as_i64().unwrap_or(0) + 1);
            *totals.get_mut("playlists").unwrap() =
                json!(totals["playlists"].as_i64().unwrap_or(0) + 1);
            plan.push(json!({
                "name": name, "mode": mode, "playlist_id": pid,
                "track_count": actions.len() + unmatched.len(),
                "actions": actions, "unmatched": unmatched
            }));
        }
    }
    Ok(json!({
        "totals": Value::Object(totals),
        "playlists": plan,
        "note": "dry-run plan — nothing was touched. POST with execute=1 (and TONEARM_ENABLE_WRITES=1) to apply."
    }))
}

pub async fn restore(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
    body: bytes::Bytes,
) -> axum::response::Response {
    if let Err(e) = writes_guard(&state) {
        return e.into_response();
    }
    let source = match parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if !source
        .get("playlists")
        .map(|x| x.is_array())
        .unwrap_or(false)
    {
        return ApiError::bad_request(
            "body must be a /api/library/export JSON shape (needs a 'playlists' array)",
        )
        .into_response();
    }
    let execute = qs_i64(&q, "execute", 0).unwrap_or(0) != 0;
    let match_budget = qs_i64(&q, "match_budget", 2000).unwrap_or(2000);
    let plan = match build_restore_plan(&state, &source, match_budget).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if !execute {
        return Json(plan).into_response();
    }
    let mut report = json!({
        "created": [], "verified": [], "mismatch": [], "errors": [],
        "unmatched_total": plan["playlists"].as_array().map(|ps| ps.iter().map(|p| p["unmatched"].as_array().map(|a| a.len()).unwrap_or(0)).sum::<usize>()).unwrap_or(0)
    });
    if let Some(pls) = plan.get("playlists").and_then(|x| x.as_array()).cloned() {
        for p in pls {
            let name = p["name"].as_str().unwrap_or("").to_string();
            let pid_res: Result<String, BrowserError> = async {
                let mut pid = p
                    .get("playlist_id")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                if p["mode"].as_str() == Some("create") || pid.is_none() {
                    let new_pid = state.music.playlist_create(&name, "").await?;
                    if let Some(arr) = report["created"].as_array_mut() {
                        arr.push(json!({"name": name, "playlist_id": new_pid}));
                    }
                    pid = Some(new_pid);
                }
                let pid = pid.unwrap();
                let cids: Vec<String> = p["actions"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| {
                                x.get("catalog_id")
                                    .and_then(|c| c.as_str())
                                    .map(|s| s.to_string())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for chunk in cids.chunks(100) {
                    if !chunk.is_empty() {
                        state.music.playlist_add_tracks(&pid, chunk).await?;
                    }
                }
                Ok(pid)
            }
            .await;
            match pid_res {
                Err(e) => {
                    if let Some(arr) = report["errors"].as_array_mut() {
                        arr.push(json!({"name": name, "error": e.0.chars().take(200).collect::<String>()}));
                    }
                }
                Ok(pid) => {
                    let want = p["track_count"].as_i64().unwrap_or(0);
                    let mut ok = false;
                    for attempt in 0..3 {
                        let got = state
                            .music
                            .playlist_tracks(&pid, true)
                            .await
                            .map(|t| t.len() as i64);
                        if got.as_ref().ok() == Some(&want) {
                            ok = true;
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_secs_f64(
                            2.0 * (attempt as f64 + 1.0),
                        ))
                        .await;
                    }
                    if ok {
                        if let Some(arr) = report["verified"].as_array_mut() {
                            arr.push(json!({"name": name, "playlist_id": pid, "tracks": want}));
                        }
                    } else if let Some(arr) = report["mismatch"].as_array_mut() {
                        arr.push(json!({
                            "name": name, "playlist_id": pid, "expected": want,
                            "note": "track count did not match after retries — Apple's async apply may still be settling, or the playlist hit the 333-song/sync limits"
                        }));
                    }
                }
            }
        }
    }
    state.webhooks.emit(
        "playlist.restored",
        json!({
            "created": report["created"].as_array().map(|a| a.len()).unwrap_or(0),
            "verified": report["verified"].as_array().map(|a| a.len()).unwrap_or(0),
            "mismatch": report["mismatch"].as_array().map(|a| a.len()).unwrap_or(0),
            "unmatched_total": report["unmatched_total"]
        }),
    );
    Json(json!({"ok": true, "plan_totals": plan["totals"], "report": report})).into_response()
}

// ---------------------------------------------------------------- sweeps

async fn all_library_songs(state: &AppState) -> Result<Vec<Value>, ApiError> {
    state
        .music
        .paginated("/v1/me/library/songs?limit=100", false)
        .await
        .map_err(|e| browser_error(&e.0))
}

fn row_identity(row: &Value) -> String {
    let attrs = row.get("attributes").cloned().unwrap_or(json!({}));
    if let Some(cat) = attrs
        .get("playParams")
        .and_then(|p| p.get("catalogId"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
    {
        return format!("cat:{cat}");
    }
    let dur = attrs
        .get("durationInMillis")
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    format!(
        "nd:{}|{}|{dur}",
        attrs
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_lowercase(),
        attrs
            .get("artistName")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_lowercase()
    )
}

fn dedupe_from_rows(rows: &[Value]) -> Value {
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for r in rows {
        let key = row_identity(r);
        if let Some((_, items)) = groups.iter_mut().find(|(k, _)| *k == key) {
            items.push(r.clone());
        } else {
            groups.push((key, vec![r.clone()]));
        }
    }
    let dupes: Vec<Vec<Value>> = groups
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(_, v)| v.iter().map(Music::item_row).collect())
        .collect();
    let removable: usize = dupes.iter().map(|g| g.len() - 1).sum();
    json!({
        "library_size": rows.len(), "duplicate_groups": dupes.len(),
        "removable_rows": removable, "groups": dupes
    })
}

fn dedupe_plan_value(plan: Value) -> Value {
    let mut out = plan;
    out["note"] =
        json!("dry-run only — POST with execute=1 to apply (keeps the first row of each group)");
    out
}

pub async fn dedupe_plan(State(state): State<Arc<AppState>>) -> axum::response::Response {
    let rows = match all_library_songs(&state).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    Json(dedupe_plan_value(dedupe_from_rows(&rows))).into_response()
}

pub async fn dedupe_execute(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let execute = qs_i64(&q, "execute", 0).unwrap_or(0);
    if execute == 0 {
        return dedupe_plan(State(state)).await;
    }
    if let Err(e) = sweeps_guard(&state) {
        return e.into_response();
    }
    let rows = match all_library_songs(&state).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let plan = dedupe_plan_value(dedupe_from_rows(&rows));
    let mut removed = Vec::new();
    let mut errors = Vec::new();
    if let Some(groups) = plan.get("groups").and_then(|x| x.as_array()) {
        for group in groups {
            if let Some(items) = group.as_array() {
                for row in items.iter().skip(1) {
                    let lid = row
                        .get("library_id")
                        .and_then(|x| x.as_str())
                        .or_else(|| row.get("id").and_then(|x| x.as_str()))
                        .unwrap_or("")
                        .to_string();
                    match state.music.library_remove(std::slice::from_ref(&lid)).await {
                        Ok(_) => removed.push(lid),
                        Err(e) => errors.push(
                            json!({"id": lid, "error": e.0.chars().take(150).collect::<String>()}),
                        ),
                    }
                }
            }
        }
    }
    state.webhooks.emit(
        "library.deduped",
        json!({"removed_count": removed.len(), "removed": removed, "errors": errors}),
    );
    Json(json!({"ok": true, "removed": removed, "errors": errors, "removed_count": removed.len()}))
        .into_response()
}

fn rate_candidates_from_rows(
    rows: &[Value],
    artist: Option<&str>,
    album: Option<&str>,
    limit: usize,
) -> Vec<Value> {
    let mut picked = Vec::new();
    for r in rows {
        let attrs = r.get("attributes").cloned().unwrap_or(json!({}));
        if let Some(a) = artist {
            let hay = attrs
                .get("artistName")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            if !hay.contains(&a.to_lowercase()) {
                continue;
            }
        }
        if let Some(a) = album {
            let hay = attrs
                .get("albumName")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase();
            if !hay.contains(&a.to_lowercase()) {
                continue;
            }
        }
        picked.push(Music::song_row(r));
        if picked.len() >= limit {
            break;
        }
    }
    picked
}

async fn rate_plan_value(
    state: &AppState,
    artist: Option<&str>,
    album: Option<&str>,
    limit: usize,
) -> Result<Value, ApiError> {
    let rows = all_library_songs(state).await?;
    let picked = rate_candidates_from_rows(&rows, artist, album, limit);
    Ok(json!({
        "would_heart": picked.len(), "songs": picked,
        "note": "dry-run only — POST with execute=1 to apply. Rate sweeps only ADD hearts; they never clear one."
    }))
}

pub async fn rate_plan(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let artist = qs(&q, "artist");
    let album = qs(&q, "album");
    let limit = qs_i64(&q, "limit", 500).unwrap_or(500).max(0) as usize;
    match rate_plan_value(&state, artist.as_deref(), album.as_deref(), limit).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn rate_execute(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let execute = qs_i64(&q, "execute", 0).unwrap_or(0);
    let artist = qs(&q, "artist");
    let album = qs(&q, "album");
    let limit = qs_i64(&q, "limit", 500).unwrap_or(500).max(0) as usize;
    if execute == 0 {
        return rate_plan(State(state), Query(q)).await;
    }
    if let Err(e) = sweeps_guard(&state) {
        return e.into_response();
    }
    let plan = match rate_plan_value(&state, artist.as_deref(), album.as_deref(), limit).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let mut done = Vec::new();
    let mut skipped = Vec::new();
    let mut errors = Vec::new();
    if let Some(songs) = plan.get("songs").and_then(|x| x.as_array()) {
        for song in songs {
            let rid = song
                .get("catalog_id")
                .and_then(|x| x.as_str())
                .or_else(|| song.get("id").and_then(|x| x.as_str()))
                .unwrap_or("")
                .to_string();
            match state.music.get_rating(&rid, false).await {
                Ok(Some(1)) => skipped.push(rid),
                Ok(_) => match state.music.rate_song(&rid, true).await {
                    Ok(_) => done.push(rid),
                    Err(e) => errors.push(json!({"id": song.get("id"), "error": e.0.chars().take(150).collect::<String>()})),
                },
                Err(e) => errors.push(json!({"id": song.get("id"), "error": e.0.chars().take(150).collect::<String>()})),
            }
        }
    }
    state.webhooks.emit(
        "library.rated",
        json!({"hearted_count": done.len(), "hearted": done, "already_hearted": skipped, "errors": errors}),
    );
    Json(json!({
        "ok": true, "hearted": done, "already_hearted": skipped,
        "errors": errors, "hearted_count": done.len()
    }))
    .into_response()
}

fn never_played_from_rows(rows: &[Value], limit: usize, offset: usize) -> Value {
    let mut out = Vec::new();
    for r in rows {
        let attrs = r.get("attributes").cloned().unwrap_or(json!({}));
        let plays = attrs.get("playCount").and_then(|x| x.as_i64());
        if plays.is_none() || plays == Some(0) {
            let mut row = Music::song_row(r);
            row["play_count"] = json!(plays);
            out.push(row);
        }
    }
    let available = out.iter().any(|x| !x["play_count"].is_null());
    let sliced: Vec<Value> = out.iter().skip(offset).take(limit).cloned().collect();
    json!({
        "library_size": rows.len(), "never_played": out.len(),
        "play_count_available": available, "songs": sliced
    })
}

pub async fn never_played(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100).max(0) as usize;
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0).max(0) as usize;
    let rows = match all_library_songs(&state).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    Json(never_played_from_rows(&rows, limit, offset)).into_response()
}

pub async fn digest(State(state): State<Arc<AppState>>) -> axum::response::Response {
    let rows = match all_library_songs(&state).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let dedupe = dedupe_from_rows(&rows);
    let never = never_played_from_rows(&rows, 10, 0);
    Json(json!({
        "generated_at": iso_now(),
        "library_size": rows.len(),
        "duplicate_groups": dedupe["duplicate_groups"],
        "removable_rows": dedupe["removable_rows"],
        "never_played": never["never_played"],
        "play_count_available": never["play_count_available"],
        "sample_duplicates": dedupe["groups"].as_array().map(|a| a.iter().take(5).cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "sample_never_played": never["songs"]
    }))
    .into_response()
}

pub fn _unused_now() -> f64 {
    now_secs()
}
