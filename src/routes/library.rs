use crate::error::{browser_error, ApiError};
use crate::music::Music;
use crate::state::AppState;
use crate::util::{now_secs, percent_encode, qs, qs_bool, qs_f64, qs_i64, qs_str};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

const LIB_RESOURCES: &[&str] = &["songs", "albums", "artists", "playlists", "music-videos"];
const CATALOG_RESOURCES: &[&str] = &[
    "songs",
    "albums",
    "artists",
    "playlists",
    "music-videos",
    "stations",
    "curators",
    "search-hints",
    "record-labels",
];

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/library/playlists/{playlist_id}/tracks",
            get(library_playlist_tracks),
        )
        .route("/api/library/export", get(library_export))
        .route("/api/library/diff", get(library_diff))
        .route("/api/library/search", get(library_search))
        .route("/api/library/recently-added", get(library_recently_added))
        .route("/api/library/{resource}", get(library_list))
        .route("/api/library/{resource}/{resource_id}", get(library_item))
        .route(
            "/api/library/{resource}/{resource_id}/{relationship}",
            get(library_relationship),
        )
        .route("/api/catalog/search", get(catalog_search))
        .route("/api/catalog/hints", get(catalog_hints))
        .route("/api/catalog/songs/{song_id}/lyrics", get(song_lyrics))
        .route("/api/catalog/charts", get(catalog_charts))
        .route("/api/catalog/{resource}", get(catalog_by_ids))
        .route("/api/catalog/{resource}/{resource_id}", get(catalog_item))
        .route(
            "/api/catalog/{resource}/{resource_id}/{relationship}",
            get(catalog_relationship),
        )
        .route(
            "/api/personal/recommendations",
            get(personal_recommendations),
        )
        .route("/api/personal/heavy-rotation", get(personal_heavy_rotation))
        .route(
            "/api/personal/recently-played",
            get(personal_recently_played),
        )
        .route("/api/personal/made-for-you", get(personal_made_for_you))
        .route("/api/favorites", get(list_favorites))
        .route("/api/history/recently-played", get(history_recently_played))
        .route("/api/history/stats", get(history_stats))
        .route("/api/history/stats/series", get(history_stats_series))
}

fn valid_library_resource(resource: &str) -> Result<(), ApiError> {
    if LIB_RESOURCES.contains(&resource) {
        Ok(())
    } else {
        Err(ApiError::new(
            404,
            "not_found",
            format!("unknown library resource {resource:?}. Valid: {LIB_RESOURCES:?}"),
        ))
    }
}

fn valid_catalog_resource(resource: &str) -> Result<(), ApiError> {
    if CATALOG_RESOURCES.contains(&resource) {
        Ok(())
    } else {
        Err(ApiError::new(
            404,
            "not_found",
            format!("unknown catalog resource {resource:?}. Valid: {CATALOG_RESOURCES:?}"),
        ))
    }
}

fn storefront(raw: Option<String>) -> Result<String, ApiError> {
    let sf = raw.unwrap_or_else(|| "us".into()).to_lowercase();
    if Regex::new(r"^[a-z]{2}$").unwrap().is_match(&sf) {
        Ok(sf)
    } else {
        Err(ApiError::bad_request(format!(
            "bad storefront {sf:?} — use a 2-letter ISO code (us, gb, de, jp, …)"
        )))
    }
}

pub async fn library_playlist_tracks(
    State(state): State<Arc<AppState>>,
    Path(playlist_id): Path<String>,
) -> Response {
    match state.music.playlist_tracks(&playlist_id, false).await {
        Ok(tracks) => Json(json!({"tracks": tracks})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn library_export(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = qs_i64(&q, "songs_limit", 100000).unwrap_or(100000).max(0) as usize;
    match state.music.export_library(limit).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn library_diff(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let since = match qs_f64(&q, "since", 0.0) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if since > now_secs() {
        return ApiError::bad_request("since is in the future").into_response();
    }
    let what = qs_str(&q, "what", "all");
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0);
    let result = match what.as_str() {
        "added" => state
            .store
            .library_added_since(since, limit, offset)
            .map(|v| json!({"added": v})),
        "updated" => state
            .store
            .library_updated_since(since, limit, offset)
            .map(|v| json!({"updated": v})),
        "removed" => state
            .store
            .library_removed_since(since, limit, offset)
            .map(|v| json!({"removed": v})),
        _ => (|| {
            Ok::<_, crate::store::StoreError>(json!({
                "added": state.store.library_added_since(since, limit, offset)?,
                "updated": state.store.library_updated_since(since, limit, offset)?,
                "removed": state.store.library_removed_since(since, limit, offset)?,
                "walk": state.store.get_cursor("library.walk")?
            }))
        })(),
    };
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

pub async fn library_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let term = qs(&q, "term").unwrap_or_default();
    if term.is_empty() {
        return ApiError::bad_request("term is required").into_response();
    }
    let limit = qs_i64(&q, "limit", 25).unwrap_or(25).min(25);
    let path = format!(
        "/v1/me/library/search?term={}&types=library-songs,library-albums,library-artists,library-playlists&limit={limit}",
        percent_encode(&term)
    );
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let mut out = Map::new();
            if let Some(results) = data.get("results").and_then(|x| x.as_object()) {
                for (kind, group) in results {
                    if let Some(rows) = group.get("data").and_then(|x| x.as_array()) {
                        if !rows.is_empty() {
                            out.insert(
                                kind.replace("library-", ""),
                                Value::Array(rows.iter().map(Music::item_row).collect()),
                            );
                        }
                    }
                }
            }
            Json(Value::Object(out)).into_response()
        }
    }
}

pub async fn library_recently_added(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = qs_i64(&q, "limit", 25).unwrap_or(25).min(25);
    match state
        .music
        .api_music(
            &format!("/v1/me/library/recently-added?limit={limit}"),
            false,
        )
        .await
    {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items})).into_response()
        }
    }
}

pub async fn library_list(
    State(state): State<Arc<AppState>>,
    Path(resource): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = valid_library_resource(&resource) {
        return e.into_response();
    }
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100).min(100);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0).max(0);
    let mut path = format!("/v1/me/library/{resource}?limit={limit}&offset={offset}");
    if let Some(term) = qs(&q, "term").filter(|s| !s.is_empty()) {
        path.push_str(&format!("&term={}", percent_encode(&term)));
    }
    if let Some(extend) = qs(&q, "extend").filter(|s| !s.is_empty()) {
        path.push_str(&format!("&extend={}", percent_encode(&extend)));
    }
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            let has_next = data.get("next").and_then(|x| x.as_str()).is_some();
            Json(json!({
                "items": items, "count": items.len(),
                "next_offset": if has_next { Some(offset + items.len() as i64) } else { None }
            }))
            .into_response()
        }
    }
}

pub async fn library_item(
    State(state): State<Arc<AppState>>,
    Path((resource, resource_id)): Path<(String, String)>,
) -> Response {
    if let Err(e) = valid_library_resource(&resource) {
        return e.into_response();
    }
    match state
        .music
        .api_music(&format!("/v1/me/library/{resource}/{resource_id}"), false)
        .await
    {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let Some(items) = data.get("data").and_then(|x| x.as_array()) else {
                return ApiError::new(404, "not_found", "not found in your library")
                    .into_response();
            };
            let Some(first) = items.first() else {
                return ApiError::new(404, "not_found", "not found in your library")
                    .into_response();
            };
            let mut out = Music::item_row(first);
            let mut rels = Map::new();
            if let Some(rels_src) = first.get("relationships").and_then(|x| x.as_object()) {
                for (name, rel) in rels_src {
                    let items: Vec<Value> = rel
                        .get("data")
                        .and_then(|x| x.as_array())
                        .map(|a| a.iter().map(Music::item_row).collect())
                        .unwrap_or_default();
                    rels.insert(name.clone(), json!({"items": items}));
                }
            }
            out["relationships"] = Value::Object(rels);
            Json(out).into_response()
        }
    }
}

pub async fn library_relationship(
    State(state): State<Arc<AppState>>,
    Path((resource, resource_id, relationship)): Path<(String, String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = valid_library_resource(&resource) {
        return e.into_response();
    }
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100).min(100);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0).max(0);
    let path = format!(
        "/v1/me/library/{resource}/{resource_id}/{relationship}?limit={limit}&offset={offset}"
    );
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items, "next": data.get("next").cloned().unwrap_or(Value::Null)}))
                .into_response()
        }
    }
}

pub async fn catalog_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let term = qs(&q, "term").unwrap_or_default();
    if term.is_empty() {
        return ApiError::bad_request("term is required").into_response();
    }
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let types = qs_str(&q, "types", "songs,albums,artists,playlists");
    let limit = qs_i64(&q, "limit", 10).unwrap_or(10).min(25);
    let path = format!(
        "/v1/catalog/{sf}/search?term={}&types={types}&limit={limit}",
        percent_encode(&term)
    );
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let mut out = Map::new();
            if let Some(results) = data.get("results").and_then(|x| x.as_object()) {
                for (kind, group) in results {
                    let rows: Vec<Value> = group
                        .get("data")
                        .and_then(|x| x.as_array())
                        .map(|a| a.iter().map(Music::item_row).collect())
                        .unwrap_or_default();
                    out.insert(kind.clone(), json!(rows));
                }
            }
            Json(Value::Object(out)).into_response()
        }
    }
}

pub async fn catalog_hints(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let term = qs(&q, "term").unwrap_or_default();
    if term.is_empty() {
        return ApiError::bad_request("term is required").into_response();
    }
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let types = qs_str(&q, "types", "songs,artists,albums,playlists");
    let path = format!(
        "/v1/catalog/{sf}/search/suggestions?term={}&kinds=topResults&types={types}",
        percent_encode(&term)
    );
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let mut out = Vec::new();
            if let Some(sugs) = data
                .pointer("/results/suggestions")
                .and_then(|x| x.as_array())
            {
                for s in sugs {
                    let Some(c) = s.get("content") else { continue };
                    if c.is_null() {
                        continue;
                    }
                    let a = c.get("attributes").cloned().unwrap_or(json!({}));
                    out.push(json!({
                        "id": c.get("id"), "kind": c.get("type"),
                        "title": a.get("name"), "artist": a.get("artistName")
                    }));
                }
            }
            Json(json!({"hints": out})).into_response()
        }
    }
}

fn ttml_time(s: &str) -> Option<i64> {
    let s = s.strip_suffix('s').unwrap_or(s);
    let parts: Vec<&str> = s.split(':').collect();
    let secs: f64 = parts.last()?.parse().ok()?;
    let mut total = secs;
    if parts.len() == 3 {
        total += parts[0].parse::<i64>().ok()? as f64 * 3600.0
            + parts[1].parse::<i64>().ok()? as f64 * 60.0;
    } else if parts.len() == 2 {
        total += parts[0].parse::<i64>().ok()? as f64 * 60.0;
    }
    Some((total * 1000.0) as i64)
}

fn unescape_html(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn parse_ttml(ttml: &str) -> Vec<Value> {
    let p_re = Regex::new(r#"(?s)<p[^>]*begin="([^"]+)"[^>]*>(.*?)</p>"#).unwrap();
    let tag_re = Regex::new(r"<[^>]+>").unwrap();
    let mut lines = Vec::new();
    for cap in p_re.captures_iter(ttml) {
        let begin = &cap[1];
        let raw = tag_re.replace_all(&cap[2], "");
        let text = unescape_html(raw.trim()).trim().to_string();
        if !text.is_empty() {
            lines.push(json!({"timeMs": ttml_time(begin), "text": text}));
        }
    }
    lines
}

pub async fn song_lyrics(
    State(state): State<Arc<AppState>>,
    Path(song_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let path = format!("/v1/catalog/{sf}/songs/{song_id}/lyrics");
    match state.music.api_music(&path, false).await {
        Err(e) => {
            if e.0.contains("404") {
                ApiError::new(404, "not_found", "no lyrics for this song").into_response()
            } else {
                browser_error(&e.0).into_response()
            }
        }
        Ok(data) => {
            let ttml = data
                .pointer("/data/0/attributes/ttml")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if ttml.is_empty() {
                return ApiError::new(404, "not_found", "no lyrics for this song").into_response();
            }
            if qs_bool(&q, "raw", false) {
                (
                    [(header::CONTENT_TYPE, "application/xml")],
                    ttml.to_string(),
                )
                    .into_response()
            } else {
                Json(json!({"song_id": song_id, "lines": parse_ttml(ttml)})).into_response()
            }
        }
    }
}

pub async fn catalog_charts(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let types = qs_str(&q, "types", "songs");
    let limit = qs_i64(&q, "limit", 25).unwrap_or(25).min(50);
    let mut path = format!("/v1/catalog/{sf}/charts?types={types}&limit={limit}");
    if let Some(genre) = qs(&q, "genre").filter(|s| !s.is_empty()) {
        path.push_str(&format!("&genre={genre}"));
    }
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let mut out = Map::new();
            if let Some(results) = data.get("results").and_then(|x| x.as_object()) {
                for (kind, chart) in results {
                    let mut rows = Vec::new();
                    if let Some(arr) = chart.as_array() {
                        for c in arr {
                            if let Some(items) = c.get("data").and_then(|x| x.as_array()) {
                                rows.extend(items.iter().map(Music::item_row));
                            }
                        }
                    }
                    out.insert(kind.clone(), json!(rows));
                }
            }
            Json(Value::Object(out)).into_response()
        }
    }
}

pub async fn catalog_by_ids(
    State(state): State<Arc<AppState>>,
    Path(resource): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = valid_catalog_resource(&resource) {
        return e.into_response();
    }
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let ids = qs(&q, "ids").unwrap_or_default();
    let path = format!("/v1/catalog/{sf}/{resource}?ids={ids}");
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items})).into_response()
        }
    }
}

pub async fn catalog_item(
    State(state): State<Arc<AppState>>,
    Path((resource, resource_id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = valid_catalog_resource(&resource) {
        return e.into_response();
    }
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let mut path = format!("/v1/catalog/{sf}/{resource}/{resource_id}");
    if let Some(extend) = qs(&q, "extend").filter(|s| !s.is_empty()) {
        path.push_str(&format!("?extend={}", percent_encode(&extend)));
    }
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let Some(first) = data
                .get("data")
                .and_then(|x| x.as_array())
                .and_then(|a| a.first())
            else {
                return ApiError::new(404, "not_found", "not found in catalog").into_response();
            };
            let mut out = Music::item_row(first);
            out["relationships"] = first
                .get("relationships")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Json(out).into_response()
        }
    }
}

pub async fn catalog_relationship(
    State(state): State<Arc<AppState>>,
    Path((resource, resource_id, relationship)): Path<(String, String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let sf = match storefront(qs(&q, "storefront")) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let limit = qs_i64(&q, "limit", 100).unwrap_or(100).min(100);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0).max(0);
    let path = format!(
        "/v1/catalog/{sf}/{resource}/{resource_id}/{relationship}?limit={limit}&offset={offset}"
    );
    match state.music.api_music(&path, false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items, "next": data.get("next").cloned().unwrap_or(Value::Null)}))
                .into_response()
        }
    }
}

pub async fn personal_recommendations(State(state): State<Arc<AppState>>) -> Response {
    match state.music.api_music("/v1/me/recommendations", false).await {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let mut groups = Vec::new();
            for rec in data
                .get("data")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default()
            {
                let attrs = rec.get("attributes").cloned().unwrap_or(json!({}));
                let title = attrs
                    .get("title")
                    .and_then(|t| t.get("string").or(Some(t)))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut items = Vec::new();
                if let Some(rels) = rec.get("relationships").and_then(|x| x.as_object()) {
                    for rel in rels.values() {
                        if let Some(arr) = rel.get("data").and_then(|x| x.as_array()) {
                            items.extend(arr.iter().map(Music::item_row));
                        }
                    }
                }
                if !items.is_empty() {
                    groups.push(json!({
                        "id": rec.get("id"), "title": title,
                        "reason": attrs.get("reason"), "items": items
                    }));
                }
            }
            Json(json!({"groups": groups})).into_response()
        }
    }
}

pub async fn personal_heavy_rotation(State(state): State<Arc<AppState>>) -> Response {
    match state
        .music
        .api_music("/v1/me/history/heavy-rotation", false)
        .await
    {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items})).into_response()
        }
    }
}

pub async fn personal_recently_played(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = qs_i64(&q, "limit", 20).unwrap_or(20).min(20);
    match state
        .music
        .api_music(&format!("/v1/me/recent/played?limit={limit}"), false)
        .await
    {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let items: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            Json(json!({"items": items})).into_response()
        }
    }
}

pub async fn personal_made_for_you(State(state): State<Arc<AppState>>) -> Response {
    match state
        .music
        .api_music("/v1/me/library/playlists?limit=100", false)
        .await
    {
        Err(e) => browser_error(&e.0).into_response(),
        Ok(data) => {
            let pls: Vec<Value> = data
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            let mixes: Vec<Value> = pls
                .into_iter()
                .filter(|p| {
                    let a = p.get("attributes").cloned().unwrap_or(json!({}));
                    a.get("playlistType").and_then(|x| x.as_str()) == Some("M3U_STREAM")
                        || a.get("name")
                            .and_then(|x| x.as_str())
                            .map(|n| n.contains("Mix"))
                            .unwrap_or(false)
                })
                .collect();
            Json(json!({"playlists": mixes})).into_response()
        }
    }
}

async fn favorites_playlist_id(state: &AppState, fresh: bool) -> Result<String, ApiError> {
    if !fresh {
        if let Some(id) = state.fav_pid_cache.lock().unwrap().clone() {
            return Ok(id);
        }
    }
    match state
        .music
        .find_library_playlist(&state.config.favorites_playlist_name, fresh)
        .await
    {
        Err(e) => Err(browser_error(&e.0)),
        Ok(Some(pid)) => {
            *state.fav_pid_cache.lock().unwrap() = Some(pid.clone());
            Ok(pid)
        }
        Ok(None) => {
            *state.fav_pid_cache.lock().unwrap() = None;
            Err(ApiError::new(
                404,
                "not_found",
                format!(
                    "no library playlist named {:?}",
                    state.config.favorites_playlist_name
                ),
            ))
        }
    }
}

pub async fn list_favorites(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let fresh = qs_bool(&q, "fresh", false);
    let pid = match favorites_playlist_id(&state, fresh).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    match state.music.playlist_tracks(&pid, fresh).await {
        Ok(tracks) => Json(json!({"count": tracks.len(), "playlist_id": pid, "tracks": tracks}))
            .into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn history_recently_played(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = qs_i64(&q, "limit", 50).unwrap_or(50);
    let offset = qs_i64(&q, "offset", 0).unwrap_or(0);
    match state.store.recently_played(limit, offset) {
        Ok(v) => Json(v).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

pub async fn history_stats(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let window = qs_str(&q, "window", "all");
    let limit = qs_i64(&q, "limit", 25).unwrap_or(25).min(100);
    let since = match window.as_str() {
        "day" => now_secs() - 86400.0,
        "week" => now_secs() - 604800.0,
        "month" => now_secs() - 2592000.0,
        "all" => 0.0,
        _ => return ApiError::bad_request("window is day | week | month | all").into_response(),
    };
    match state.store.stats(since, limit) {
        Ok(v) => Json(v).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

pub async fn history_stats_series(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let days = qs_i64(&q, "days", 30).unwrap_or(30);
    let since = now_secs() - days.clamp(0, 3650) as f64 * 86400.0;
    match state.store.plays_series(since) {
        Ok(series) => Json(json!({"days": days, "series": series})).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}
