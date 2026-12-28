use crate::error::{browser_error, ApiError};
use crate::routes::library::parse_ttml;
use crate::state::{AppState, AuthContext};
use crate::util::{qs, qs_bool, qs_i64, qs_str};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::DynamicImage;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/playback/artwork-tile", get(artwork_tile))
        .route("/api/playback/artwork-raw", get(artwork_raw))
        .route("/api/playback/lyrics-now", get(lyrics_now))
        .route("/api/playback/artwork-background", get(artwork_background))
        .route("/api/playback/now-playing", get(now_playing))
        .route("/api/playback/queue", get(queue).put(queue_reorder))
        .route("/api/playback/volume", get(get_volume))
        .route("/api/playback/volume/{value}", post(set_volume))
        .route("/api/playback/settings", get(settings))
        .route("/api/playback/shuffle/{mode}", post(shuffle))
        .route("/api/playback/repeat/{mode}", post(repeat))
        .route("/api/playback/play-song/{catalog_id}", post(play_song))
        .route("/api/playback/play-collection", post(play_collection))
        .route("/api/playback/play-next", post(play_next))
        .route("/api/playback/play-later", post(play_later))
        .route("/api/playback/back", post(back))
        .route("/api/playback/{command}", post(command))
        .route("/api/stream", get(stream))
        .route("/api/audio/stream.mp3", get(audio_mp3))
        .route("/api/audio/stream.ogg", get(audio_ogg))
        .route("/api/audio/stream.opus", get(audio_opus))
        .route("/api/audio/stream.pcm", get(audio_pcm))
        .route("/api/audio/status", get(audio_status))
        .route("/api/overlay/now-playing.json", get(overlay_json))
        .route("/api/overlay/now-playing.txt", get(overlay_txt))
}

fn audio_cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn raw_cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn fetch_artwork(url: &str, max_bytes: usize) -> Result<DynamicImage, String> {
    let resp = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let bytes = &bytes[..bytes.len().min(max_bytes)];
    image::load_from_memory(bytes).map_err(|e| e.to_string())
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = Cursor::new(&mut out);
    let mut enc = JpegEncoder::new_with_quality(&mut cursor, quality);
    enc.encode_image(img).map_err(|e| e.to_string())?;
    Ok(out)
}

fn current_artwork_url(state: &AppState) -> Result<String, ApiError> {
    let now = state.music.now_playing().map_err(|e| browser_error(&e.0))?;
    let url = now
        .get("artworkUrl")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        Err(ApiError::new(404, "not_found", "no artwork"))
    } else {
        Ok(url)
    }
}

pub async fn artwork_tile(State(state): State<Arc<AppState>>) -> Response {
    let url = match current_artwork_url(&state) {
        Ok(u) => u.replace("{w}", "96").replace("{h}", "96"),
        Err(e) => return e.into_response(),
    };
    if let Some(cached) = audio_cache().lock().unwrap().get(&url).cloned() {
        return (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            cached,
        )
            .into_response();
    }
    let img = match fetch_artwork(&url, 300_000).await {
        Ok(i) => i,
        Err(e) => {
            return ApiError::new(
                502,
                "upstream_unavailable",
                format!("artwork tile unavailable: {e}"),
            )
            .into_response()
        }
    };
    let gray = img.grayscale().to_rgb8();
    let resized = image::imageops::resize(&gray, 24, 24, FilterType::Lanczos3);
    let encoded = match encode_jpeg(&DynamicImage::ImageRgb8(resized), 82) {
        Ok(b) => b,
        Err(e) => {
            return ApiError::new(
                502,
                "upstream_unavailable",
                format!("artwork tile unavailable: {e}"),
            )
            .into_response()
        }
    };
    {
        let mut cache = audio_cache().lock().unwrap();
        if cache.len() >= 2 {
            cache.clear();
        }
        cache.insert(url, encoded.clone());
    }
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        encoded,
    )
        .into_response()
}

pub async fn artwork_raw(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let size = qs_i64(&q, "size", 32).unwrap_or(32).clamp(1, 256) as u32;
    let mode = qs_str(&q, "mode", "split");
    let url = match current_artwork_url(&state) {
        Ok(u) => u
            .replace("{w}", &(size * 4).to_string())
            .replace("{h}", &(size * 4).to_string()),
        Err(e) => return e.into_response(),
    };
    let key = format!("{mode}:{size}:{url}");
    if let Some(cached) = raw_cache().lock().unwrap().get(&key).cloned() {
        return (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            cached,
        )
            .into_response();
    }
    let img = match fetch_artwork(&url, 300_000).await {
        Ok(i) => i,
        Err(e) => {
            return ApiError::new(
                502,
                "upstream_unavailable",
                format!("artwork raw unavailable: {e}"),
            )
            .into_response()
        }
    };
    let (w, h, processed) = if mode == "backdrop" {
        let resized = image::imageops::resize(&img.to_rgb8(), 64, 32, FilterType::Lanczos3);
        let blurred = image::imageops::blur(&resized, 0.35);
        let mut out = DynamicImage::ImageRgb8(blurred).brighten(-46);
        if out.width() != 64 || out.height() != 32 {
            out = DynamicImage::ImageRgb8(image::imageops::resize(
                &out.to_rgb8(),
                64,
                32,
                FilterType::Lanczos3,
            ));
        }
        (64usize, 32usize, out)
    } else {
        let resized = image::imageops::resize(&img.to_rgb8(), size, size, FilterType::Lanczos3);
        (
            size as usize,
            size as usize,
            DynamicImage::ImageRgb8(resized),
        )
    };
    let rgb = processed.to_rgb8();
    let mut bytes = Vec::with_capacity(w * h * 2);
    for px in rgb.pixels() {
        let r5 = (px[0] as u16) >> 3;
        let g6 = (px[1] as u16) >> 2;
        let b5 = (px[2] as u16) >> 3;
        let v = (r5 << 11) | (g6 << 5) | b5;
        bytes.push((v >> 8) as u8);
        bytes.push((v & 0xff) as u8);
    }
    {
        let mut cache = raw_cache().lock().unwrap();
        if cache.len() >= 4 {
            cache.clear();
        }
        cache.insert(key, bytes.clone());
    }
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        bytes,
    )
        .into_response()
}

pub async fn artwork_background(State(state): State<Arc<AppState>>) -> Response {
    let url = match current_artwork_url(&state) {
        Ok(u) => u.replace("{w}", "600").replace("{h}", "600"),
        Err(e) => return e.into_response(),
    };
    if let Some(cached) = audio_cache().lock().unwrap().get(&url).cloned() {
        return (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            cached,
        )
            .into_response();
    }
    let img = match fetch_artwork(&url, 2_000_000).await {
        Ok(i) => i,
        Err(e) => {
            return ApiError::new(
                502,
                "upstream_unavailable",
                format!("artwork background unavailable: {e}"),
            )
            .into_response()
        }
    };
    let tile = image::imageops::resize(&img.to_rgb8(), 24, 24, FilterType::Lanczos3);
    let bg = image::imageops::resize(&img.to_rgb8(), 64, 32, FilterType::Lanczos3);
    let blurred = image::imageops::blur(&bg, 4.0);
    let dim = DynamicImage::ImageRgb8(blurred).brighten(-158);
    let mut canvas = dim.to_rgb8();
    if canvas.width() != 64 || canvas.height() != 32 {
        canvas = image::imageops::resize(&canvas, 64, 32, FilterType::Lanczos3);
    }
    image::imageops::overlay(&mut canvas, &tile, 40, 4);
    let encoded = match encode_jpeg(&DynamicImage::ImageRgb8(canvas), 78) {
        Ok(b) => b,
        Err(e) => {
            return ApiError::new(
                502,
                "upstream_unavailable",
                format!("artwork background unavailable: {e}"),
            )
            .into_response()
        }
    };
    {
        let mut cache = audio_cache().lock().unwrap();
        if cache.len() >= 2 {
            cache.clear();
        }
        cache.insert(url, encoded.clone());
    }
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        encoded,
    )
        .into_response()
}

pub async fn lyrics_now(State(state): State<Arc<AppState>>) -> Response {
    let now = match state.music.now_playing_async().await {
        Ok(v) => v,
        Err(e) => return browser_error(&e.0).into_response(),
    };
    let song_id = now
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if !now
        .get("isPlaying")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || song_id.is_empty()
    {
        return ApiError::new(404, "not_found", "nothing playing").into_response();
    }
    let elapsed = now.get("elapsedMs").and_then(|x| x.as_i64()).unwrap_or(0);
    let data = match state
        .music
        .api_music(&format!("/v1/catalog/us/songs/{song_id}/lyrics"), false)
        .await
    {
        Ok(v) => v,
        Err(e) => {
            if e.0.contains("404") {
                return ApiError::new(404, "not_found", "no lyrics for this song").into_response();
            }
            return browser_error(&e.0).into_response();
        }
    };
    let ttml = data
        .pointer("/data/0/attributes/ttml")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if ttml.is_empty() {
        return ApiError::new(404, "not_found", "no lyrics for this song").into_response();
    }
    let lines = parse_ttml(ttml);
    if lines.is_empty() {
        return ApiError::new(404, "not_found", "no lyrics for this song").into_response();
    }
    let mut cur_i = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if line
            .get("timeMs")
            .and_then(|x| x.as_i64())
            .unwrap_or(i64::MAX)
            <= elapsed
        {
            cur_i = i;
        } else {
            break;
        }
    }
    Json(json!({
        "song_id": song_id, "elapsedMs": elapsed,
        "prev": if cur_i > 0 { lines[cur_i - 1]["text"].clone() } else { json!("") },
        "cur": lines[cur_i]["text"],
        "next": if cur_i + 1 < lines.len() { lines[cur_i + 1]["text"].clone() } else { json!("") }
    }))
    .into_response()
}

pub async fn now_playing(State(state): State<Arc<AppState>>) -> Response {
    match state.music.now_playing_async().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn queue(State(state): State<Arc<AppState>>) -> Response {
    match state.music.queue().await {
        Ok(items) => Json(json!({"items": items})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn queue_reorder(State(state): State<Arc<AppState>>, body: bytes::Bytes) -> Response {
    let parsed = match crate::util::parse_json_body(&body) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(ids) = parsed.get("ids").and_then(|x| x.as_array()) else {
        return ApiError::bad_request("ids is required").into_response();
    };
    let ids: Vec<String> = ids
        .iter()
        .filter_map(|x| x.as_str().map(|s| s.to_string()))
        .collect();
    match state.music.queue_reorder(&ids).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => {
            if e.0.to_lowercase().contains("no such queue item") {
                ApiError::new(404, "not_found", e.0).into_response()
            } else {
                browser_error(&e.0).into_response()
            }
        }
    }
}

pub async fn get_volume(State(state): State<Arc<AppState>>) -> Response {
    match state.music.playback_property("volume").await {
        Ok(v) => Json(json!({"volume": v})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn set_volume(State(state): State<Arc<AppState>>, Path(value): Path<String>) -> Response {
    let Ok(value) = value.parse::<f64>() else {
        return ApiError::bad_request("volume is 0.0 – 1.0").into_response();
    };
    if !(0.0..=1.0).contains(&value) {
        return ApiError::bad_request("volume is 0.0 – 1.0").into_response();
    }
    match state
        .music
        .set_playback_property("volume", &json!(value))
        .await
    {
        Ok(()) => Json(json!({"ok": true, "volume": value})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn settings(State(state): State<Arc<AppState>>) -> Response {
    match state.music.playback_settings().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn shuffle(State(state): State<Arc<AppState>>, Path(mode): Path<String>) -> Response {
    if mode != "on" && mode != "off" {
        return ApiError::bad_request("shuffle is 'on' or 'off'").into_response();
    }
    match state
        .music
        .set_playback_property("shuffle", &json!(mode))
        .await
    {
        Ok(()) => Json(json!({"ok": true, "shuffle": mode})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn repeat(State(state): State<Arc<AppState>>, Path(mode): Path<String>) -> Response {
    let Ok(mode) = mode.parse::<i64>() else {
        return ApiError::bad_request("repeat is 0 (none), 1 (one), 2 (all)").into_response();
    };
    if !(0..=2).contains(&mode) {
        return ApiError::bad_request("repeat is 0 (none), 1 (one), 2 (all)").into_response();
    }
    match state
        .music
        .set_playback_property("repeat", &json!(mode))
        .await
    {
        Ok(()) => Json(json!({"ok": true, "repeat": mode})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn play_song(
    State(state): State<Arc<AppState>>,
    Path(catalog_id): Path<String>,
) -> Response {
    match state.music.play_song(&catalog_id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn play_collection(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let kind = qs(&q, "kind").unwrap_or_default();
    if !matches!(kind.as_str(), "album" | "playlist" | "station") {
        return ApiError::bad_request("kind must be album, playlist, or station").into_response();
    }
    let id = qs(&q, "id").unwrap_or_default();
    match state.music.play_collection(&kind, &id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn play_next(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let id = qs(&q, "catalog_id").unwrap_or_default();
    match state.music.queue_add(&id, true).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn play_later(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let id = qs(&q, "catalog_id").unwrap_or_default();
    match state.music.queue_add(&id, false).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn back(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let threshold = qs_i64(&q, "threshold_ms", 10000).unwrap_or(10000);
    if !(0..=600000).contains(&threshold) {
        return ApiError::bad_request("threshold_ms out of range").into_response();
    }
    match state.music.playback_back(threshold).await {
        Ok(result) => {
            if let Some(w) = result.get("warn").and_then(|x| x.as_str()) {
                return ApiError::new(502, "renderer_unavailable", w).into_response();
            }
            let mut out = json!({"ok": true});
            if let (Some(o), Some(r)) = (out.as_object_mut(), result.as_object()) {
                for (k, v) in r {
                    o.insert(k.clone(), v.clone());
                }
            }
            Json(out).into_response()
        }
        Err(e) => browser_error(&e.0).into_response(),
    }
}

pub async fn command(State(state): State<Arc<AppState>>, Path(cmd): Path<String>) -> Response {
    if !matches!(
        cmd.as_str(),
        "play" | "pause" | "toggle" | "next" | "previous"
    ) {
        return ApiError::new(
            404,
            "not_found",
            format!("unknown playback command {cmd:?}"),
        )
        .into_response();
    }
    match state.music.playback_command(&cmd).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => browser_error(&e.0).into_response(),
    }
}

struct StreamGuard {
    state: Arc<AppState>,
    identity: Option<crate::keys::AuthIdentity>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.state
            .stream_listeners
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(id) = &self.identity {
            self.state.sse_cap.leave(id);
        }
    }
}

pub async fn stream(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> Response {
    let identity = auth.0.clone();
    if let Some(id) = &identity {
        if !state.sse_cap.enter(id, state.config.sse_cap) {
            return ApiError::new(
                429,
                "rate_limited",
                format!("key {} hit its concurrent-stream cap", id.describe()),
            )
            .into_response();
        }
    }
    state
        .stream_listeners
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    state.metrics.gauge(
        "tonearm_stream_listeners",
        state
            .stream_listeners
            .load(std::sync::atomic::Ordering::SeqCst) as f64,
        &[],
        "Active SSE /api/stream connections",
    );
    let guard = StreamGuard {
        state: Arc::clone(&state),
        identity,
    };
    let body = async_stream::stream! {
        let _guard = guard;
        let _ = state.music.install_stream_hook().await;
        let snap = match state.music.snapshot().await {
            Ok(v) => v,
            Err(_) => json!({}),
        };
        state.remember_stream(&snap);
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(format!("event: snapshot\ndata: {}\n\n", snap)));
        let mut after = 0i64;
        let mut last_send = Instant::now();
        let mut fails = 0u32;
        loop {
            match state.music.drain_stream(after).await {
                Ok(entries) => {
                    fails = 0;
                    for e in entries {
                        after = e.get("seq").and_then(|x| x.as_i64()).unwrap_or(after);
                        last_send = Instant::now();
                        state.remember_stream(&e);
                        yield Ok(bytes::Bytes::from(format!("event: update\ndata: {}\n\n", e)));
                    }
                }
                Err(_) => {
                    fails += 1;
                    if fails > 30 {
                        break;
                    }
                    last_send = Instant::now();
                    tokio::time::sleep(Duration::from_secs_f64((fails as f64).min(5.0))).await;
                    continue;
                }
            }
            if last_send.elapsed() > Duration::from_secs(15) {
                last_send = Instant::now();
                yield Ok(bytes::Bytes::from_static(b": hb\n\n"));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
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

fn audio_error(msg: impl Into<String>) -> Response {
    ApiError::new(400, "bad_request", msg).into_response()
}

async fn audio_stream(
    state: Arc<AppState>,
    fmt: &str,
    bitrate: Option<String>,
    loudnorm: Option<bool>,
    join_pad: bool,
) -> Response {
    if state.config.mock_enabled {
        return ApiError::new(
            404,
            "not_found",
            "no audio in mock mode (TONEARM_MOCK=1) — there is no renderer producing sound",
        )
        .into_response();
    }
    let (mut rx, meta) = match state
        .audio
        .subscribe(fmt, bitrate, loudnorm, join_pad)
        .await
    {
        Ok(v) => v,
        Err(e) => return audio_error(e),
    };
    let fmt_owned = fmt.to_string();
    let content_type = match fmt_owned.as_str() {
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        _ => "audio/pcm",
    };
    let state2 = Arc::clone(&state);
    let fmt_s = fmt_owned.clone();
    let fmt_pcm = fmt_owned == "pcm";
    let bitrate_s = meta["bitrate"].as_str().unwrap_or("").to_string();
    let loud_s = meta["loudnorm"].as_bool().unwrap_or(false);
    let pad_ms = meta["pad_ms"].as_i64().unwrap_or(0);
    let playhead = meta["playhead_ms"].as_i64();
    let stale = meta["stale"].as_bool().unwrap_or(false);
    let body = async_stream::stream! {
        let _g = AudioGuard { state: Arc::clone(&state2), fmt: fmt_s.clone(), bitrate: bitrate_s.clone(), loudnorm: loud_s };
        if fmt_pcm && pad_ms > 0 {
            yield Ok::<_, std::io::Error>(bytes::Bytes::from(vec![0u8; 44100 * 2 * 2 * 2]));
        }
        loop {
            match rx.recv().await {
                Ok(chunk) => yield Ok(bytes::Bytes::from(chunk)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    let mut resp = Response::new(Body::from_stream(body));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    resp.headers_mut().insert(
        "X-Tonearm-Join-Pad-Ms",
        HeaderValue::from_str(&pad_ms.to_string()).unwrap(),
    );
    let ph = playhead.map(|v| v.to_string()).unwrap_or_default();
    resp.headers_mut().insert(
        "X-Tonearm-Join-Playhead-Ms",
        HeaderValue::from_str(&ph).unwrap(),
    );
    resp.headers_mut().insert(
        "X-Tonearm-Join-Stale",
        HeaderValue::from_static(if stale { "1" } else { "0" }),
    );
    resp.headers_mut().insert(
        "X-Tonearm-Audio-Format",
        HeaderValue::from_str(&fmt_owned).unwrap(),
    );
    resp
}

struct AudioGuard {
    state: Arc<AppState>,
    fmt: String,
    bitrate: String,
    loudnorm: bool,
}

impl Drop for AudioGuard {
    fn drop(&mut self) {
        self.state
            .audio
            .unsubscribe(&self.fmt, &self.bitrate, self.loudnorm);
    }
}

pub async fn audio_mp3(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let loudnorm = q
        .get("loudnorm")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|v| v != 0);
    let join_pad = qs_bool(&q, "join_pad", true);
    audio_stream(state, "mp3", qs(&q, "bitrate"), loudnorm, join_pad).await
}

pub async fn audio_ogg(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let loudnorm = q
        .get("loudnorm")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|v| v != 0);
    audio_stream(state, "ogg", qs(&q, "bitrate"), loudnorm, true).await
}

pub async fn audio_opus(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let loudnorm = q
        .get("loudnorm")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|v| v != 0);
    audio_stream(state, "opus", qs(&q, "bitrate"), loudnorm, true).await
}

pub async fn audio_pcm(State(state): State<Arc<AppState>>) -> Response {
    audio_stream(state, "pcm", Some("160k".into()), Some(false), true).await
}

pub async fn audio_status(State(state): State<Arc<AppState>>) -> Response {
    if state.config.mock_enabled {
        return ApiError::new(
            404,
            "not_found",
            "no audio in mock mode (TONEARM_MOCK=1) — there is no renderer producing sound",
        )
        .into_response();
    }
    Json(state.audio.status()).into_response()
}

fn overlay_payload(snap: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "isPlaying",
        "state",
        "title",
        "artist",
        "album",
        "id",
        "durationMs",
        "elapsedMs",
        "progress",
        "volume",
        "shuffle",
        "repeat",
        "artworkUrl",
    ] {
        out.insert(
            key.to_string(),
            snap.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(out)
}

pub async fn overlay_json(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(overlay_payload(&state.last_snapshot()))
}

pub async fn overlay_txt(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let format = qs(&q, "format").unwrap_or_else(|| "{title} — {artist}".into());
    let format: String = format.chars().take(300).collect();
    let snap = overlay_payload(&state.last_snapshot());
    let fmt_ms = |ms: Option<i64>| -> String {
        match ms {
            None => String::new(),
            Some(ms) => {
                let s = ms / 1000;
                format!("{}:{:02}", s / 60, s % 60)
            }
        }
    };
    let mut out = format;
    for key in ["title", "artist", "album"] {
        let val = snap.get(key).and_then(|x| x.as_str()).unwrap_or("");
        out = out.replace(&format!("{{{key}}}"), val);
    }
    out = out.replace(
        "{elapsed}",
        &fmt_ms(snap.get("elapsedMs").and_then(|x| x.as_i64())),
    );
    out = out.replace(
        "{duration}",
        &fmt_ms(snap.get("durationMs").and_then(|x| x.as_i64())),
    );
    out = out.replace("— —", "—");
    out = out.trim().trim_matches(['-', '—']).trim().to_string();
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format!("{out}\n"),
    )
        .into_response()
}
