use crate::browser::{Browser, BrowserError};
use crate::cache::ReadCache;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::mock_kit::MockKit;
use crate::util::now_secs;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct RawResponse {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<String>,
}

impl RawResponse {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

pub struct Music {
    pub config: Config,
    pub cache: Arc<ReadCache>,
    pub metrics: Arc<Metrics>,
    pub browser: Option<Arc<Browser>>,
    pub mock: Option<Arc<MockKit>>,
    session: Mutex<Value>,
}

fn j(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

impl Music {
    pub fn new(
        config: Config,
        cache: Arc<ReadCache>,
        metrics: Arc<Metrics>,
        mock: Option<Arc<MockKit>>,
        browser: Option<Arc<Browser>>,
    ) -> Self {
        Self {
            config,
            cache,
            metrics,
            browser,
            mock,
            session: Mutex::new(json!({"state": "unknown", "since": 0.0})),
        }
    }

    pub fn session_state(&self) -> Value {
        self.session.lock().unwrap().clone()
    }

    fn note_session(&self, status: u16, body: &str) {
        let mut s = self.session.lock().unwrap();
        if status == 200 && s.get("state").and_then(|x| x.as_str()) != Some("ok") {
            *s = json!({"state": "ok", "since": now_secs()});
        } else if status == 403
            && body.chars().take(400).collect::<String>().contains("40300")
            && s.get("state").and_then(|x| x.as_str()) != Some("expired")
        {
            *s = json!({"state": "expired", "since": now_secs()});
        }
    }

    pub fn is_mock(&self) -> bool {
        self.mock.is_some()
    }

    // ---------------------------------------------------------- normalizers
    pub fn song_row(t: &Value) -> Value {
        let attrs = t.get("attributes").cloned().unwrap_or_else(|| json!({}));
        let mut art = attrs
            .get("artwork")
            .and_then(|a| a.get("url"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if !art.is_empty() {
            art = art.replace("{w}", "600").replace("{h}", "600");
        }
        let params = attrs
            .get("playParams")
            .cloned()
            .unwrap_or_else(|| json!({}));
        json!({
            "id": params.get("catalogId").cloned().filter(|x| !x.is_null()).unwrap_or_else(|| t.get("id").cloned().unwrap_or(Value::Null)),
            "library_id": t.get("id").cloned().unwrap_or(Value::Null),
            "catalog_id": params.get("catalogId").cloned().unwrap_or(Value::Null),
            "name": attrs.get("name").cloned().unwrap_or(Value::Null),
            "artist": attrs.get("artistName").cloned().unwrap_or(Value::Null),
            "album": attrs.get("albumName").cloned().unwrap_or(Value::Null),
            "artwork": if art.is_empty() { Value::Null } else { json!(art) },
            "duration_ms": attrs.get("durationInMillis").cloned().unwrap_or(Value::Null)
        })
    }

    pub fn item_row(t: &Value) -> Value {
        let mut row = Self::song_row(t);
        let attrs = t.get("attributes").cloned().unwrap_or_else(|| json!({}));
        let art = attrs
            .get("artwork")
            .and_then(|a| a.get("url"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .replace("{w}", "600")
            .replace("{h}", "600");
        if let Some(m) = row.as_object_mut() {
            m.insert("type".into(), t.get("type").cloned().unwrap_or(Value::Null));
            m.insert(
                "artwork".into(),
                if art.is_empty() {
                    Value::Null
                } else {
                    json!(art)
                },
            );
            m.insert(
                "track_number".into(),
                attrs.get("trackNumber").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "play_count".into(),
                attrs.get("playCount").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "release_date".into(),
                attrs.get("releaseDate").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "genres".into(),
                attrs.get("genreNames").cloned().unwrap_or(Value::Null),
            );
            m.insert("attributes".into(), attrs);
        }
        row
    }

    // ---------------------------------------------------------- raw calls
    async fn raw_api_now(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        timeout: u64,
    ) -> Result<RawResponse, BrowserError> {
        if method != "GET" {
            self.cache.after_mutation();
        }
        if let Some(mock) = &self.mock {
            let result = mock.raw_api(path, method, body).or_else(|err| {
                if method == "GET" {
                    mock.api_music(path)
                } else {
                    Err(err)
                }
            });
            return match result {
                Ok(v) => {
                    if let Some(status) = v.get("status").and_then(|x| x.as_u64()) {
                        if v.as_object().map(|o| o.len()).unwrap_or(0) == 1 {
                            return Ok(RawResponse {
                                status: status as u16,
                                body: "{}".into(),
                                retry_after: None,
                            });
                        }
                    }
                    Ok(RawResponse {
                        status: 200,
                        body: v.to_string(),
                        retry_after: None,
                    })
                }
                Err(e) => Err(BrowserError(e.0)),
            };
        }
        let browser = self
            .browser
            .as_ref()
            .ok_or_else(|| BrowserError("no browser configured".into()))?;
        browser.wait_ready(30).await?;
        let body_js = match body {
            Some(b) => format!("init.body = {};", j(&Value::String(j(b)))),
            None => String::new(),
        };
        let js = format!(
            "(async () => {{\n  const inst = MusicKit.getInstance();\n  const init = {{\n    method: {},\n    headers: {{ 'Authorization': 'Bearer ' + inst.developerToken,\n               'Media-User-Token': inst.musicUserToken,\n               'Origin': 'https://music.apple.com' }},\n  }};\n  {body_js}\n  const res = await fetch('https://amp-api.music.apple.com' + {}, init);\n  return {{status: res.status,\n           retryAfter: res.headers.get('Retry-After'),\n           body: await res.text()}};\n}})()",
            j(&json!(method)),
            j(&json!(path))
        );
        let res = browser.eval(&js, timeout).await?;
        let status = res.get("status").and_then(|x| x.as_u64()).unwrap_or(502) as u16;
        let body = res
            .get("body")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let retry_after = res
            .get("retryAfter")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        self.metrics.inc(
            "tonearm_apple_requests_total",
            &[("code", format!("{}xx", status / 100))],
            "amp-api responses by status class",
        );
        if status == 429 {
            self.metrics.inc(
                "tonearm_apple_429_total",
                &[],
                "Apple rate-limit hits (Retry-After honored in the fetch layer)",
            );
        }
        self.note_session(status, &body);
        Ok(RawResponse {
            status,
            body,
            retry_after,
        })
    }

    async fn get_with_backoff(&self, path: &str, timeout: u64) -> RawResponse {
        let mut res = match self.raw_api_now(path, "GET", None, timeout).await {
            Ok(r) => r,
            Err(e) => RawResponse {
                status: 502,
                body: e.0,
                retry_after: None,
            },
        };
        for attempt in 0..2 {
            if res.status != 429 {
                return res;
            }
            let ra = res
                .retry_after
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let delay = if ra > 0.0 {
                ra.min(5.0)
            } else {
                0.5 * (attempt as f64 + 1.0)
            };
            tokio::time::sleep(std::time::Duration::from_secs_f64(delay)).await;
            res = match self.raw_api_now(path, "GET", None, timeout).await {
                Ok(r) => r,
                Err(e) => RawResponse {
                    status: 502,
                    body: e.0,
                    retry_after: None,
                },
            };
        }
        res
    }

    pub async fn raw_api(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        fresh: bool,
    ) -> Result<RawResponse, BrowserError> {
        if method != "GET" || self.mock.is_some() {
            return self.raw_api_now(path, method, body, 60).await;
        }
        let fetch = || async { self.get_with_backoff(path, 60).await };
        if !self.cache.enabled || fresh {
            return Ok(fetch().await);
        }
        let value = self
            .cache
            .coalesce(
                path,
                fresh,
                || async {
                    let r = fetch().await;
                    json!({"status": r.status, "body": r.body, "retry_after": r.retry_after})
                },
                |v| v.get("status").and_then(|x| x.as_u64()) == Some(200),
            )
            .await;
        Ok(RawResponse {
            status: value.get("status").and_then(|x| x.as_u64()).unwrap_or(502) as u16,
            body: value
                .get("body")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            retry_after: value
                .get("retry_after")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
        })
    }

    pub async fn api_music(&self, path: &str, fresh: bool) -> Result<Value, BrowserError> {
        if let Some(mock) = &self.mock {
            return mock.api_music(path).map_err(|e| BrowserError(e.0));
        }
        let res = self.raw_api(path, "GET", None, fresh).await?;
        if res.status != 200 {
            return Err(BrowserError(format!(
                "apple api: HTTP {} — {}",
                res.status,
                res.body.chars().take(150).collect::<String>()
            )));
        }
        serde_json::from_str(&res.body).map_err(|e| BrowserError(format!("bad apple json: {e}")))
    }

    pub async fn paginated(
        &self,
        first_path: &str,
        fresh: bool,
    ) -> Result<Vec<Value>, BrowserError> {
        let limit = first_path
            .split("limit=")
            .nth(1)
            .and_then(|s| s.split('&').next())
            .map(|s| s.to_string());
        let mut out = Vec::new();
        let mut path = Some(first_path.to_string());
        let mut guard = 0;
        while let Some(p) = path {
            if guard >= 1000 {
                break;
            }
            let full = if p.starts_with('/') {
                p.clone()
            } else {
                format!("/{p}")
            };
            let data = self.api_music(&full, fresh).await?;
            if let Some(arr) = data.get("data").and_then(|x| x.as_array()) {
                out.extend(arr.iter().cloned());
            }
            let nxt = data
                .get("next")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            path = nxt.map(|mut n| {
                if let Some(limit) = &limit {
                    if !n.contains("limit=") {
                        n.push_str(if n.contains('?') { "&" } else { "?" });
                        n.push_str(&format!("limit={limit}"));
                    }
                }
                if n.starts_with('/') {
                    n
                } else {
                    format!("/{n}")
                }
            });
            guard += 1;
        }
        Ok(out)
    }

    // ---------------------------------------------------------- library
    pub async fn playlist_tracks(
        &self,
        playlist_id: &str,
        fresh: bool,
    ) -> Result<Vec<Value>, BrowserError> {
        if let Some(mock) = &self.mock {
            return Ok(mock
                .playlist_tracks(playlist_id)
                .iter()
                .map(Self::song_row)
                .collect());
        }
        match self
            .paginated(
                &format!("/v1/me/library/playlists/{playlist_id}/tracks?limit=100"),
                fresh,
            )
            .await
        {
            Ok(rows) => Ok(rows.iter().map(Self::song_row).collect()),
            Err(e) if e.0.contains("404") => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    pub async fn find_library_playlist(
        &self,
        name: &str,
        fresh: bool,
    ) -> Result<Option<String>, BrowserError> {
        if let Some(mock) = &self.mock {
            return Ok(mock.find_playlist(name));
        }
        let rows = self
            .paginated("/v1/me/library/playlists?limit=100", fresh)
            .await?;
        for pl in rows {
            let n = pl
                .get("attributes")
                .and_then(|a| a.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if n.eq_ignore_ascii_case(name) {
                return Ok(pl.get("id").and_then(|x| x.as_str()).map(|s| s.to_string()));
            }
        }
        Ok(None)
    }

    // ---------------------------------------------------------- favorites
    pub async fn set_favorite(
        &self,
        kind: &str,
        resource_id: &str,
        favorited: bool,
    ) -> Result<(), BrowserError> {
        if self.mock.is_some() {
            let path = format!("/v1/me/favorites?ids[{kind}]={resource_id}");
            let r = self
                .raw_api_now(&path, if favorited { "POST" } else { "DELETE" }, None, 30)
                .await?;
            if r.status >= 400 {
                return Err(BrowserError(format!("favorites -> HTTP {}", r.status)));
            }
            return Ok(());
        }
        let browser = self.browser.as_ref().unwrap();
        browser.wait_ready(30).await?;
        self.cache.after_mutation();
        let url =
            format!(
            "https://amp-api.music.apple.com/v1/me/favorites?art%5Burl%5D=f&ids%5B{}-songs%5D={}",
            if kind == "library" { "library" } else { "songs" },
            resource_id
        );
        let method = if favorited { "POST" } else { "DELETE" };
        let js = format!(
            "(async () => {{\n  const inst = MusicKit.getInstance();\n  const r = await fetch({}, {{\n    method: {},\n    headers: {{ 'Authorization': 'Bearer ' + inst.developerToken,\n               'Media-User-Token': inst.musicUserToken,\n               'Origin': 'https://music.apple.com' }}\n  }});\n  return r.status;\n}})()",
            j(&json!(url)),
            j(&json!(method))
        );
        let status = browser.eval(&js, 30).await?;
        let code = status.as_u64().unwrap_or(0);
        if !matches!(code, 200 | 201 | 202 | 204) {
            return Err(BrowserError(format!("favorites {method} -> HTTP {code}")));
        }
        Ok(())
    }

    pub async fn rate_song(&self, song_id: &str, like: bool) -> Result<u16, BrowserError> {
        let (method, body) = if like {
            (
                "PUT",
                Some(json!({"type": "ratings", "attributes": {"value": 1}})),
            )
        } else {
            ("DELETE", None)
        };
        let res = self
            .raw_api(
                &format!("/v1/me/ratings/songs/{song_id}"),
                method,
                body.as_ref(),
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 204) {
            return Err(BrowserError(format!(
                "rating -> HTTP {}: {}",
                res.status,
                res.body.chars().take(120).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn get_rating(
        &self,
        song_id: &str,
        fresh: bool,
    ) -> Result<Option<i64>, BrowserError> {
        let res = self
            .raw_api(
                &format!("/v1/me/ratings/songs/{song_id}"),
                "GET",
                None,
                fresh,
            )
            .await?;
        if res.status == 404 {
            return Ok(None);
        }
        if res.status != 200 {
            return Err(BrowserError(format!("rating GET -> HTTP {}", res.status)));
        }
        let v: Value = serde_json::from_str(&res.body).unwrap_or(json!({}));
        Ok(v.get("data")
            .and_then(|d| d.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.get("attributes"))
            .and_then(|a| a.get("value"))
            .and_then(|x| x.as_i64()))
    }

    // ---------------------------------------------------------- writes
    pub async fn library_add(&self, catalog_ids: &[String]) -> Result<u16, BrowserError> {
        let res = self
            .raw_api(
                &format!("/v1/me/library?ids[songs]={}", catalog_ids.join(",")),
                "POST",
                None,
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 202) {
            return Err(BrowserError(format!(
                "library add -> HTTP {}: {}",
                res.status,
                res.body.chars().take(120).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn library_remove(
        &self,
        library_ids: &[String],
    ) -> Result<Vec<String>, BrowserError> {
        for lid in library_ids {
            let res = self
                .raw_api(
                    &format!("/v1/me/library/songs/{lid}"),
                    "DELETE",
                    None,
                    false,
                )
                .await?;
            if res.status != 204 && res.status != 202 && res.status != 200 {
                return Err(BrowserError(format!(
                    "library remove {lid} -> HTTP {}",
                    res.status
                )));
            }
        }
        Ok(library_ids.to_vec())
    }

    pub async fn library_add_albums(&self, album_ids: &[String]) -> Result<u16, BrowserError> {
        let res = self
            .raw_api(
                &format!("/v1/me/library?ids[albums]={}", album_ids.join(",")),
                "POST",
                None,
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 202) {
            return Err(BrowserError(format!(
                "library add albums -> HTTP {}: {}",
                res.status,
                res.body.chars().take(120).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn library_remove_album(&self, album_id: &str) -> Result<u16, BrowserError> {
        let res = self
            .raw_api(
                &format!("/v1/me/library/albums/{album_id}"),
                "DELETE",
                None,
                false,
            )
            .await?;
        if res.status != 204 && res.status != 202 && res.status != 200 {
            return Err(BrowserError(format!(
                "library remove album -> HTTP {}",
                res.status
            )));
        }
        Ok(res.status)
    }

    pub async fn playlist_create(
        &self,
        name: &str,
        description: &str,
    ) -> Result<String, BrowserError> {
        let body = json!({
            "attributes": {"name": name, "description": description},
            "relationships": {"tracks": {"data": []}}
        });
        let res = self
            .raw_api("/v1/me/library/playlists", "POST", Some(&body), false)
            .await?;
        let status = if self.mock.is_some() && res.status == 200 {
            201
        } else {
            res.status
        };
        if status != 201 {
            return Err(BrowserError(format!(
                "playlist create -> HTTP {}: {}",
                res.status,
                res.body.chars().take(150).collect::<String>()
            )));
        }
        let v = res.json();
        v.get("data")
            .and_then(|d| d.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.get("id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| BrowserError("playlist create returned no id".into()))
    }

    pub async fn playlist_add_tracks(
        &self,
        playlist_id: &str,
        catalog_ids: &[String],
    ) -> Result<u16, BrowserError> {
        let data: Vec<Value> = catalog_ids
            .iter()
            .map(|c| json!({"id": c, "type": "songs"}))
            .collect();
        let res = self
            .raw_api(
                &format!("/v1/me/library/playlists/{playlist_id}/tracks"),
                "POST",
                Some(&json!({"data": data})),
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 202 | 204) {
            return Err(BrowserError(format!(
                "playlist add -> HTTP {}: {}",
                res.status,
                res.body.chars().take(150).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn playlist_set_tracks(
        &self,
        playlist_id: &str,
        library_ids: &[String],
    ) -> Result<u16, BrowserError> {
        let data: Vec<Value> = library_ids
            .iter()
            .map(|id| json!({"id": id, "type": "library-songs"}))
            .collect();
        let res = self
            .raw_api(
                &format!("/v1/me/library/playlists/{playlist_id}/tracks"),
                "PUT",
                Some(&json!({"data": data})),
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 202 | 204) {
            return Err(BrowserError(format!(
                "playlist set -> HTTP {}: {}",
                res.status,
                res.body.chars().take(150).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn playlist_rename(
        &self,
        playlist_id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<u16, BrowserError> {
        let mut attrs = serde_json::Map::new();
        if let Some(n) = name {
            attrs.insert("name".into(), json!(n));
        }
        if let Some(d) = description {
            attrs.insert("description".into(), json!(d));
        }
        let res = self
            .raw_api(
                &format!("/v1/me/library/playlists/{playlist_id}"),
                "PATCH",
                Some(&json!({"attributes": attrs})),
                false,
            )
            .await?;
        if !matches!(res.status, 200 | 202 | 204) {
            return Err(BrowserError(format!(
                "playlist rename -> HTTP {}: {}",
                res.status,
                res.body.chars().take(150).collect::<String>()
            )));
        }
        Ok(res.status)
    }

    pub async fn playlist_delete(&self, playlist_id: &str) -> Result<u16, BrowserError> {
        let res = self
            .raw_api(
                &format!("/v1/me/library/playlists/{playlist_id}"),
                "DELETE",
                None,
                false,
            )
            .await?;
        if res.status != 204 && res.status != 200 {
            return Err(BrowserError(format!(
                "playlist delete -> HTTP {}",
                res.status
            )));
        }
        Ok(res.status)
    }

    // ---------------------------------------------------------- playback
    fn mock(&self) -> Result<&Arc<MockKit>, BrowserError> {
        self.mock
            .as_ref()
            .ok_or_else(|| BrowserError("mock mode is off".into()))
    }

    pub fn now_playing(&self) -> Result<Value, BrowserError> {
        self.mock().map(|m| m.now_playing())
    }

    pub async fn now_playing_async(&self) -> Result<Value, BrowserError> {
        if self.mock.is_some() {
            return self.now_playing();
        }
        let js = r#"(() => {
      const mk = MusicKit.getInstance();
      let item = mk.nowPlayingItem;
      if (!item && mk._playbackController && mk._playbackController._queue) {
        const q = mk._playbackController._queue;
        const cur = q._queueItems && q._queueItems[q._nextPlayableItemIndex];
        item = cur && (cur.item || cur);
      }
      const art = item && item.attributes && item.attributes.artwork;
      return {
        isPlaying: !!mk.isPlaying,
        state: mk.playbackState,
        id: item ? (item.id || item.attributes?.playParams?.id) || null : null,
        isLibrary: item ? !!String(item.id || "").startsWith("i.") : false,
        title: item ? (item.title || item.attributes?.name) : null,
        artist: item ? item.artistName : null,
        album: item ? (item.albumName || item.attributes?.albumName) : null,
        durationMs: item ? (item.playbackDurationMillis || item.attributes?.durationInMillis) : null,
        artworkUrl: art ? art.url.replace('{w}', '600').replace('{h}', '600') : null,
        progress: typeof mk.currentPlaybackProgress === 'number' ? mk.currentPlaybackProgress : null,
        elapsedMs: mk.currentPlaybackTime != null ? Math.round(mk.currentPlaybackTime * 1000) : null,
      };
    })()"#;
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(js, 15).await
    }

    pub async fn queue(&self) -> Result<Vec<Value>, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.queue_items());
        }
        let js = r#"(() => {
      const mk = MusicKit.getInstance();
      const q = mk._playbackController && mk._playbackController._queue;
      const items = q ? (q._queueItems || []) : [];
      return items.map(e => {
        const t = e.item || e;
        return {id: t.id, title: t.title, artist: t.artistName, kind: t.kind};
      });
    })()"#;
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        let v = self.browser.as_ref().unwrap().eval(js, 15).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn queue_add(&self, catalog_id: &str, play_next: bool) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            return m
                .queue_add(catalog_id, play_next)
                .map_err(|e| BrowserError(e.0));
        }
        let fn_name = if play_next { "playNext" } else { "playLater" };
        let js = format!(
            "(async () => {{\n  const mk = MusicKit.getInstance();\n  await mk.{fn_name}({{songs: [{}]}});\n  return true;\n}})()",
            j(&json!(catalog_id))
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 30).await?;
        Ok(())
    }

    pub async fn queue_reorder(&self, ids: &[String]) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            return m.queue_reorder(ids).map_err(|e| BrowserError(e.0));
        }
        let id_list = ids
            .iter()
            .map(|i| j(&json!(i)))
            .collect::<Vec<_>>()
            .join(", ");
        let len = ids.len();
        let js = format!(
            r#"(async () => {{
          const mk = MusicKit.getInstance();
          const cur = mk.nowPlayingItem && (mk.nowPlayingItem.id || mk.nowPlayingItem.attributes?.playParams?.id);
          const wasPlaying = !!mk.isPlaying;
          await mk.setQueue({{songs: [{id_list}]}});
          let items = [];
          for (let n = 0; n < 20; n++) {{
            await new Promise(r => setTimeout(r, 150));
            items = (mk._playbackController?._queue?._queueItems || mk._playbackController?._queue?.items || mk.queue?._queueItems || mk.queue?.items || []);
            if (items.length >= {len}) break;
          }}
          const key = it => {{ const t = it?.item || it; return t?.id || t?.attributes?.playParams?.id; }};
          let idx = items.findIndex(it => key(it) === cur);
          if (idx < 0) idx = 0;
          if (idx > 0 && mk.changeToMediaAtIndex) await mk.changeToMediaAtIndex(idx);
          if (wasPlaying && mk.play) await mk.play();
          return {{idx, items: items.length, wasPlaying}};
        }})()"#
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 30).await?;
        Ok(())
    }

    pub async fn playback_command(&self, cmd: &str) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            return m.playback_command(cmd).map_err(|e| BrowserError(e.0));
        }
        let call = match cmd {
            "play" => "mk.play()",
            "pause" => "mk.pause()",
            "toggle" => "mk.isPlaying ? mk.pause() : mk.play()",
            "next" => "mk.skipToNextItem()",
            "previous" => "mk.skipToPreviousItem()",
            _ => return Err(BrowserError(format!("unknown playback command {cmd:?}"))),
        };
        let js = format!(
            "(async () => {{\n  const mk = MusicKit.getInstance();\n  try {{ await {call}; }} catch (e) {{ return {{warn: String(e).slice(0, 120)}}; }}\n  return true;\n}})()"
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 15).await?;
        Ok(())
    }

    pub async fn playback_back(&self, threshold_ms: i64) -> Result<Value, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.playback_back(threshold_ms));
        }
        let js = format!(
            r#"(async () => {{
      const mk = MusicKit.getInstance();
      const elapsed = (mk.currentPlaybackTime || 0) * 1000;
      if (elapsed > {threshold_ms}) {{
        try {{ await mk.seekToTime(0); return {{back: "restart", elapsed}}; }}
        catch (e) {{ return {{warn: String(e).slice(0, 120)}}; }}
      }}
      await mk.skipToPreviousItem();
      return {{back: "previous", elapsed}};
    }})()"#
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 15).await
    }

    pub async fn playback_property(&self, name: &str) -> Result<Value, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.playback_property(name));
        }
        let js = format!("(() => MusicKit.getInstance()[{}])()", j(&json!(name)));
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 10).await
    }

    pub async fn set_playback_property(
        &self,
        name: &str,
        value: &Value,
    ) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            m.set_playback_property(name, value);
            return Ok(());
        }
        let js = format!(
            "(() => {{ MusicKit.getInstance()[{}] = {}; }})()",
            j(&json!(name)),
            j(value)
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 10).await?;
        Ok(())
    }

    pub async fn playback_settings(&self) -> Result<Value, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.playback_settings());
        }
        let js = r#"(() => {
      const mk = MusicKit.getInstance();
      return {shuffle: mk.shuffle ?? null, repeat: mk.repeatMode ?? null,
              volume: typeof mk.volume === 'number' ? mk.volume : null,
              isPlaying: !!mk.isPlaying};
    })()"#;
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(js, 10).await
    }

    pub async fn play_song(&self, catalog_id: &str) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            return m.play_song(catalog_id).map_err(|e| BrowserError(e.0));
        }
        let js = format!(
            "(async () => {{\n  const mk = MusicKit.getInstance();\n  await mk.setQueue({{songs: [{}]}});\n  await mk.play();\n  return true;\n}})()",
            j(&json!(catalog_id))
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 30).await?;
        Ok(())
    }

    pub async fn play_collection(&self, kind: &str, resource_id: &str) -> Result<(), BrowserError> {
        if let Some(m) = &self.mock {
            return m
                .play_collection(kind, resource_id)
                .map_err(|e| BrowserError(e.0));
        }
        let js = format!(
            "(async () => {{\n  const mk = MusicKit.getInstance();\n  await mk.setQueue({{{}: {}}});\n  await mk.play();\n  return true;\n}})()",
            j(&json!(kind)),
            j(&json!(resource_id))
        );
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(&js, 30).await?;
        Ok(())
    }

    pub async fn snapshot(&self) -> Result<Value, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.snapshot());
        }
        let mut st = self.playback_settings().await?;
        let np = self.now_playing_async().await?;
        if let (Some(obj), Some(np_obj)) = (st.as_object_mut(), np.as_object()) {
            for (k, v) in np_obj {
                obj.insert(k.clone(), v.clone());
            }
            obj.insert("queue".into(), json!(self.queue().await?));
        }
        Ok(st)
    }

    pub async fn install_stream_hook(&self) -> Result<(), BrowserError> {
        if self.mock.is_some() {
            return Ok(());
        }
        let js = r#"(() => {
  if (window.__tonearmHooked) return true;
  const mk = MusicKit.getInstance();
  window.__tonearmBuf = [];
  window.__tonearmSeq = 0;
  window.__tonearmLast = 0;
  const push = (ev) => {
    const now = Date.now();
    if (ev === 'playbackProgressDidChange' && now - window.__tonearmLast < 950) return;
    window.__tonearmLast = now;
    const item = mk.nowPlayingItem || {};
    const attrs = item.attributes || {};
    const art = attrs.artwork || {};
    window.__tonearmBuf.push({
      seq: ++window.__tonearmSeq, ev, ts: now,
      isPlaying: !!mk.isPlaying, state: mk.playbackState,
      title: item.title || attrs.name || null,
      artist: item.artistName || null,
      album: item.albumName || attrs.albumName || null,
      id: item.id || null,
      durationMs: item.playbackDurationMillis || attrs.durationInMillis || null,
      elapsedMs: mk.currentPlaybackTime != null ? Math.round(mk.currentPlaybackTime * 1000) : null,
      progress: typeof mk.currentPlaybackProgress === 'number' ? mk.currentPlaybackProgress : null,
      volume: typeof mk.volume === 'number' ? mk.volume : null,
      shuffle: mk.shuffle ?? null, repeat: mk.repeatMode ?? null,
      artworkUrl: art && art.url ? art.url.replace('{w}', '600').replace('{h}', '600') : null,
    });
    if (window.__tonearmBuf.length > 300) window.__tonearmBuf.splice(0, window.__tonearmBuf.length - 300);
  };
  for (const e of ['playbackStateDidChange', 'nowPlayingItemDidChange',
                   'queueItemsDidChange', 'playbackProgressDidChange',
                   'shuffleModeDidChange', 'repeatModeDidChange']) {
    mk.addEventListener(e, () => push(e));
  }
  setInterval(() => { if (mk.isPlaying) push('playbackProgressDidChange'); }, 5000);
  window.__tonearmHooked = true;
  return true;
})()"#;
        self.browser.as_ref().unwrap().wait_ready(30).await?;
        self.browser.as_ref().unwrap().eval(js, 15).await?;
        Ok(())
    }

    pub async fn drain_stream(&self, after_seq: i64) -> Result<Vec<Value>, BrowserError> {
        if let Some(m) = &self.mock {
            return Ok(m.drain_stream(after_seq));
        }
        let js = format!(
            "(() => {{\n      const buf = window.__tonearmBuf || [];\n      const after = {after_seq};\n      return buf.filter(e => e.seq > after);\n    }})()"
        );
        let v = self.browser.as_ref().unwrap().eval(&js, 15).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    // ---------------------------------------------------------- exporter helpers
    pub async fn export_library(&self, songs_limit: usize) -> Result<Value, BrowserError> {
        let mut songs = self
            .paginated("/v1/me/library/songs?limit=100", false)
            .await?;
        songs.truncate(songs_limit);
        let playlists = self
            .paginated("/v1/me/library/playlists?limit=100", false)
            .await?;
        let mut out_pls = Vec::new();
        for p in playlists {
            let pid = p.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let tracks = self.playlist_tracks(pid, false).await?;
            out_pls.push(json!({
                "id": pid,
                "name": p.get("attributes").and_then(|a| a.get("name")).cloned().unwrap_or(Value::Null),
                "tracks": tracks
            }));
        }
        Ok(json!({
            "exported_at": crate::util::iso_now(),
            "song_count": songs.len(),
            "songs": songs.iter().map(Self::song_row).collect::<Vec<_>>(),
            "playlist_count": out_pls.len(),
            "playlists": out_pls
        }))
    }

    pub fn cached_parse_ttml(ttml: &str) -> Vec<Value> {
        crate::routes::library::parse_ttml(ttml)
    }
}

pub fn json_escape_string(s: &str) -> String {
    serde_json::to_string(&Value::String(s.to_string())).unwrap_or_else(|_| "\"\"".into())
}
