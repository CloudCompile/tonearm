use crate::config::Config;
use crate::keys::{hex, url_token};
use crate::metrics::Metrics;
use crate::util::{iso_now, now_secs};
use hmac::{Hmac, Mac};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::collections::VecDeque;
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;

pub const RETRYABLE_STATUS: &[u16] = &[408, 425, 429];
pub const EVENT_TYPES: &[&str] = &[
    "track.change",
    "playback.paused",
    "playback.resumed",
    "favorite.added",
    "favorite.removed",
    "rating.changed",
    "library.added",
    "library.removed",
    "library.album.added",
    "library.album.removed",
    "library.changed",
    "library.deduped",
    "library.rated",
    "playlist.created",
    "playlist.tracks.added",
    "playlist.tracks.replaced",
    "playlist.renamed",
    "playlist.deleted",
    "playlist.restored",
    "renderer.stalled",
    "renderer.recovered",
    "sweep.digest",
    "webhook.test",
    "release.found",
    "smartlist.updated",
    "party.suggestion_removed",
];

#[derive(Debug, Clone)]
pub struct WebhooksDisabled(pub String);

impl std::fmt::Display for WebhooksDisabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone)]
struct Job {
    hook: Value,
    event: Value,
    attempt: i64,
}

struct Inner {
    hooks: Vec<Value>,
    stats: Map<String, Value>,
}

pub struct WebhookEngine {
    pub config: Config,
    pub path: PathBuf,
    pub metrics: Arc<Metrics>,
    inner: Mutex<Inner>,
    pending: AtomicUsize,
    recent: Mutex<VecDeque<Value>>,
    tx: Mutex<Option<mpsc::UnboundedSender<Job>>>,
}

impl WebhookEngine {
    pub fn new(config: Config, metrics: Arc<Metrics>) -> Self {
        let path = config.webhooks_config_path();
        let hooks = load_hooks(&path);
        Self {
            config,
            path,
            metrics,
            inner: Mutex::new(Inner {
                hooks,
                stats: Map::new(),
            }),
            pending: AtomicUsize::new(0),
            recent: Mutex::new(VecDeque::with_capacity(100)),
            tx: Mutex::new(None),
        }
    }

    pub fn start(self: &Arc<Self>) {
        if !self.config.webhooks_enabled {
            return;
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        *self.tx.lock().unwrap() = Some(tx);
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                engine.pending.fetch_sub(1, Ordering::SeqCst);
                let engine = Arc::clone(&engine);
                tokio::spawn(async move {
                    engine.attempt(job, false).await;
                });
            }
        });
    }

    fn require_enabled(&self) -> Result<(), WebhooksDisabled> {
        if self.config.webhooks_enabled {
            Ok(())
        } else {
            Err(WebhooksDisabled(
                "outbound webhooks are off — set TONEARM_WEBHOOKS=1 to enable automation".into(),
            ))
        }
    }

    fn save(&self, hooks: &[Value]) {
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(&json!({"hooks": hooks})).unwrap_or_default();
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    fn public_hook(&self, hook: &Value) -> Value {
        let id = hook.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let stats = self
            .inner
            .lock()
            .unwrap()
            .stats
            .get(id)
            .cloned()
            .unwrap_or_else(|| json!({}));
        let parked_until = stats
            .get("parked_until")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        json!({
            "id": hook.get("id").cloned().unwrap_or(Value::Null),
            "url": hook.get("url").cloned().unwrap_or(Value::Null),
            "events": hook.get("events").cloned().unwrap_or_else(|| json!([])),
            "enabled": hook.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
            "has_secret": hook.get("secret").and_then(|x| x.as_str()).map(|s| !s.is_empty()).unwrap_or(false),
            "created_at": hook.get("created_at").cloned().unwrap_or(Value::Null),
            "stats": {
                "delivered": stats.get("delivered").and_then(|x| x.as_i64()).unwrap_or(0),
                "failed": stats.get("failed").and_then(|x| x.as_i64()).unwrap_or(0),
                "dead_letters": stats.get("dead_letters").and_then(|x| x.as_i64()).unwrap_or(0),
                "parked": parked_until > now_secs(),
                "parked_until": if parked_until > 0.0 { json!(parked_until) } else { Value::Null },
                "last_status": stats.get("last_status").cloned().unwrap_or(Value::Null),
                "last_error": stats.get("last_error").cloned().unwrap_or(Value::Null),
                "last_attempt_at": stats.get("last_attempt_at").cloned().unwrap_or(Value::Null)
            }
        })
    }

    pub fn snapshot(&self) -> Result<Value, WebhooksDisabled> {
        self.require_enabled()?;
        let raw_hooks = self.inner.lock().unwrap().hooks.clone();
        let hooks: Vec<Value> = raw_hooks.iter().map(|h| self.public_hook(h)).collect();
        Ok(json!({
            "enabled": true,
            "hooks": hooks,
            "pending": self.pending.load(Ordering::SeqCst),
            "recent": self.recent(50),
            "note": Value::Null
        }))
    }

    pub fn deliveries(&self, limit: usize) -> Result<Value, WebhooksDisabled> {
        self.require_enabled()?;
        let items = self.recent(limit);
        Ok(json!({"count": items.len(), "items": items}))
    }

    pub fn recent(&self, limit: usize) -> Vec<Value> {
        let r = self.recent.lock().unwrap();
        let n = limit.clamp(1, 100);
        r.iter().rev().take(n).cloned().collect()
    }

    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    pub async fn add_hook(
        &self,
        url: &str,
        events: Option<Vec<String>>,
        secret: Option<String>,
        enabled: bool,
    ) -> Result<Value, String> {
        let url = validate_url(url)?;
        self.assert_public_target(&url).await?;
        let events = normalize_events(events)?;
        let secret = secret.filter(|s| !s.is_empty());
        let mut inner = self.inner.lock().unwrap();
        if let Some(existing) = inner
            .hooks
            .iter_mut()
            .find(|h| h["url"].as_str() == Some(&url))
        {
            existing["events"] = json!(events);
            existing["enabled"] = json!(enabled);
            if let Some(s) = &secret {
                existing["secret"] = json!(s);
            }
            let hooks = inner.hooks.clone();
            drop(inner);
            self.save(&hooks);
            return Ok(self.public_hook(
                &hooks
                    .iter()
                    .find(|h| h["url"].as_str() == Some(&url))
                    .cloned()
                    .unwrap_or(json!({})),
            ));
        }
        let hook = json!({
            "id": format!("wh_{}", &url_token(6).to_lowercase()),
            "url": url, "events": events, "secret": secret,
            "enabled": enabled, "created_at": now_secs()
        });
        inner.hooks.push(hook.clone());
        let hooks = inner.hooks.clone();
        drop(inner);
        self.save(&hooks);
        Ok(self.public_hook(&hook))
    }

    pub async fn update_hook(
        &self,
        id: &str,
        url: Option<String>,
        events: Option<Vec<String>>,
        secret: Option<String>,
        enabled: Option<bool>,
    ) -> Result<Option<Value>, String> {
        let mut new_url = None;
        if let Some(u) = url {
            let u = validate_url(&u)?;
            self.assert_public_target(&u).await?;
            new_url = Some(u);
        }
        let events = match events {
            Some(e) => Some(normalize_events(Some(e))?),
            None => None,
        };
        let mut inner = self.inner.lock().unwrap();
        let Some(hook) = inner
            .hooks
            .iter_mut()
            .find(|h| h["id"].as_str() == Some(id))
        else {
            return Ok(None);
        };
        if let Some(u) = new_url {
            hook["url"] = json!(u);
        }
        if let Some(e) = events {
            hook["events"] = json!(e);
        }
        if let Some(s) = secret {
            hook["secret"] = if s.is_empty() { Value::Null } else { json!(s) };
        }
        if let Some(e) = enabled {
            hook["enabled"] = json!(e);
        }
        let hook = hook.clone();
        let hooks = inner.hooks.clone();
        drop(inner);
        self.save(&hooks);
        Ok(Some(self.public_hook(&hook)))
    }

    pub fn remove_hook(&self, id: &str) -> Result<bool, WebhooksDisabled> {
        self.require_enabled()?;
        let mut inner = self.inner.lock().unwrap();
        let before = inner.hooks.len();
        inner.hooks.retain(|h| h["id"].as_str() != Some(id));
        if inner.hooks.len() == before {
            return Ok(false);
        }
        inner.stats.remove(id);
        let hooks = inner.hooks.clone();
        drop(inner);
        self.save(&hooks);
        Ok(true)
    }

    pub async fn test_hook(&self, id: &str) -> Result<Option<Value>, String> {
        let hook = self
            .inner
            .lock()
            .unwrap()
            .hooks
            .iter()
            .find(|h| h["id"].as_str() == Some(id))
            .cloned();
        let Some(hook) = hook else { return Ok(None) };
        let event = make_event("webhook.test", &json!({"hook_id": id}));
        let job = Job {
            hook,
            event,
            attempt: 1,
        };
        let res = self.attempt(job, true).await;
        Ok(Some(json!({
            "ok": res["ok"], "status": res["status"],
            "error": res["error"], "duration_ms": res["duration_ms"]
        })))
    }

    pub fn sign(secret: &str, body: &[u8], ts: Option<&str>) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("hmac key");
        if let Some(t) = ts {
            mac.update(t.as_bytes());
            mac.update(b".");
        }
        mac.update(body);
        hex(&mac.finalize().into_bytes())
    }

    pub fn make_event(event_type: &str, data: &Value) -> Value {
        make_event(event_type, data)
    }

    pub fn emit(&self, event_type: &str, data: Value) {
        if !self.config.webhooks_enabled {
            return;
        }
        let event = make_event(event_type, &data);
        let all_hooks = self.inner.lock().unwrap().hooks.clone();
        let hooks: Vec<Value> = all_hooks
            .iter()
            .filter(|h| self.hook_accepts(h, event_type))
            .cloned()
            .collect();
        let tx = self.tx.lock().unwrap().clone();
        for hook in hooks {
            self.pending.fetch_add(1, Ordering::SeqCst);
            if let Some(tx) = &tx {
                let _ = tx.send(Job {
                    hook,
                    event: event.clone(),
                    attempt: 1,
                });
            } else {
                self.pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    fn hook_accepts(&self, hook: &Value, event_type: &str) -> bool {
        if hook.get("enabled").and_then(|x| x.as_bool()) == Some(false) {
            return false;
        }
        let id = hook.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let parked = self
            .inner
            .lock()
            .unwrap()
            .stats
            .get(id)
            .and_then(|s| s.get("parked_until"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        if parked > now_secs() {
            return false;
        }
        let events = hook
            .get("events")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        events.is_empty() || events.iter().any(|e| e.as_str() == Some(event_type))
    }

    async fn assert_public_target(&self, url: &str) -> Result<(), String> {
        if self.config.webhook_allow_private {
            return Ok(());
        }
        let parsed = url::Url::parse(url).map_err(|e| format!("bad url: {e}"))?;
        let host = parsed.host_str().unwrap_or("");
        let port = parsed.port_or_known_default().unwrap_or(80);
        if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
            for addr in addrs {
                if !is_public_ip(addr.ip()) {
                    return Err(format!(
                        "url host {host:?} resolves to a non-public address ({}) — set TONEARM_WEBHOOKS_ALLOW_PRIVATE=1 to allow LAN receivers",
                        addr.ip()
                    ));
                }
            }
        }
        Ok(())
    }

    async fn attempt(&self, job: Job, no_retry: bool) -> Value {
        let t0 = Instant::now();
        let (status, error) = self.post(&job.hook, &job.event, job.attempt).await;
        let duration_ms = t0.elapsed().as_millis() as i64;
        let ok = status.map(|s| (200..300).contains(&s)).unwrap_or(false);
        let mut retry_scheduled = false;
        let mut final_attempt = job.attempt;
        if !ok && !no_retry {
            let retryable = status
                .map(|s| RETRYABLE_STATUS.contains(&s) || s >= 500)
                .unwrap_or(true);
            if retryable && job.attempt < self.config.webhook_attempts.max(1) {
                final_attempt = job.attempt + 1;
                retry_scheduled = true;
                let delays = [2u64, 10, 30, 120, 600];
                let idx = (job.attempt as usize)
                    .saturating_sub(1)
                    .min(delays.len() - 1);
                let delay = delays[idx];
                let tx = self.tx.lock().unwrap().clone();
                if let Some(tx) = tx {
                    let next = Job {
                        hook: job.hook.clone(),
                        event: job.event.clone(),
                        attempt: job.attempt + 1,
                    };
                    self.pending.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        let _ = tx.send(next);
                    });
                }
            }
        }
        self.note(
            job.hook.get("id").and_then(|x| x.as_str()).unwrap_or(""),
            ok,
            status,
            error.as_deref(),
            !ok && !retry_scheduled,
        );
        self.metrics.inc(
            "tonearm_webhook_deliveries_total",
            &[("result", if ok { "ok" } else { "failed" }.into())],
            "Webhook delivery attempts by result",
        );
        self.metrics.observe(
            "tonearm_webhook_delivery_duration_seconds",
            duration_ms as f64 / 1000.0,
            "Webhook delivery attempt duration",
        );
        let hook_url = job.hook.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let result = json!({
            "event_id": job.event.get("id"), "event": job.event.get("type"),
            "hook_id": job.hook.get("id"), "url": hook_url,
            "attempt": final_attempt, "status": status, "ok": ok,
            "error": error, "duration_ms": duration_ms,
            "retry_scheduled": retry_scheduled, "at": now_secs()
        });
        {
            let mut r = self.recent.lock().unwrap();
            if r.len() >= 100 {
                r.pop_front();
            }
            r.push_back(result.clone());
        }
        result
    }

    fn note(
        &self,
        id: &str,
        ok: bool,
        status: Option<u16>,
        error: Option<&str>,
        dead_letter: bool,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let s = inner
            .stats
            .entry(id.to_string())
            .or_insert_with(|| json!({"delivered": 0, "failed": 0, "last_status": null, "last_error": null, "last_attempt_at": null, "dead_letters": 0, "parked_until": null}));
        if ok {
            s["delivered"] = json!(s["delivered"].as_i64().unwrap_or(0) + 1);
            s["dead_letters"] = json!(0);
            s["parked_until"] = Value::Null;
        } else {
            s["failed"] = json!(s["failed"].as_i64().unwrap_or(0) + 1);
            if dead_letter {
                let dl = s["dead_letters"].as_i64().unwrap_or(0) + 1;
                s["dead_letters"] = json!(dl);
                if self.config.webhook_park_s > 0.0 && dl >= self.config.webhook_park_after {
                    s["parked_until"] = json!(now_secs() + self.config.webhook_park_s);
                }
            }
        }
        s["last_status"] = status.map(|s| json!(s)).unwrap_or(Value::Null);
        s["last_error"] = if ok {
            Value::Null
        } else {
            error
                .map(|e| json!(e.chars().take(300).collect::<String>()))
                .unwrap_or(Value::Null)
        };
        s["last_attempt_at"] = json!(now_secs());
    }

    async fn post(
        &self,
        hook: &Value,
        event: &Value,
        attempt: i64,
    ) -> (Option<u16>, Option<String>) {
        let Some(url) = hook.get("url").and_then(|x| x.as_str()) else {
            return (None, Some("hook has no url".into()));
        };
        let body = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
        let ts = now_secs() as i64;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("Content-Type", "application/json".parse().unwrap());
        headers.insert(
            "User-Agent",
            format!("tonearm/{}", crate::config::VERSION)
                .parse()
                .unwrap(),
        );
        headers.insert(
            "X-Tonearm-Event",
            event
                .get("type")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .parse()
                .unwrap(),
        );
        headers.insert(
            "X-Tonearm-Delivery",
            event
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .parse()
                .unwrap(),
        );
        headers.insert("X-Tonearm-Attempt", attempt.to_string().parse().unwrap());
        headers.insert("X-Tonearm-Timestamp", ts.to_string().parse().unwrap());
        if let Some(secret) = hook
            .get("secret")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
        {
            let sig = Self::sign(secret, body.as_bytes(), Some(&ts.to_string()));
            headers.insert(
                "X-Tonearm-Signature",
                format!("sha256={sig}").parse().unwrap(),
            );
        }
        if let Err(e) = self.assert_public_target(url).await {
            return (None, Some(e));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs_f64(
                self.config.webhook_timeout.max(0.1),
            ))
            .build();
        let Ok(client) = client else {
            return (None, Some("http client build failed".into()));
        };
        match client.post(url).headers(headers).body(body).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let _ = resp.bytes().await;
                (
                    Some(status),
                    if status >= 400 {
                        Some(format!("HTTP {status}"))
                    } else {
                        None
                    },
                )
            }
            Err(e) => (None, Some(e.to_string().chars().take(300).collect())),
        }
    }
}

pub fn make_event(event_type: &str, data: &Value) -> Value {
    json!({
        "id": format!("evt_{}", url_token(16).to_lowercase()),
        "type": event_type,
        "created_at": iso_now(),
        "tonearm_version": crate::config::VERSION,
        "data": data
    })
}

pub fn validate_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("url is required".into());
    }
    if url.len() > 2048 {
        return Err("url is too long (max 2048)".into());
    }
    let parsed = url::Url::parse(url)
        .map_err(|_| "url must be an absolute http:// or https:// URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().unwrap_or("").is_empty() {
        return Err("url must be an absolute http:// or https:// URL".into());
    }
    Ok(url.to_string())
}

pub fn normalize_events(events: Option<Vec<String>>) -> Result<Vec<String>, String> {
    let Some(events) = events else {
        return Ok(Vec::new());
    };
    if events.iter().any(|e| e == "*") {
        return Ok(Vec::new());
    }
    let mut unknown: Vec<String> = events
        .iter()
        .filter(|e| !EVENT_TYPES.contains(&e.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(format!("unknown event type(s): {}", unknown.join(", ")));
    }
    let mut out = events;
    out.sort();
    out.dedup();
    Ok(out)
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || o[0] >= 224)
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80)
        }
    }
}

fn load_hooks(path: &PathBuf) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(arr) = v.get("hooks").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut clean = Vec::new();
    for h in arr {
        let Some(url) = h
            .get("url")
            .and_then(|x| x.as_str())
            .and_then(|u| validate_url(u).ok())
        else {
            continue;
        };
        let events = normalize_events(h.get("events").and_then(|x| x.as_array()).map(|a| {
            a.iter()
                .filter_map(|e| e.as_str().map(|s| s.to_string()))
                .collect()
        }))
        .unwrap_or_default();
        let id = h
            .get("id")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("wh_{}", url_token(6).to_lowercase()));
        clean.push(json!({
            "id": id, "url": url, "events": events,
            "secret": h.get("secret").and_then(|x| x.as_str()).filter(|s| !s.is_empty()),
            "enabled": h.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
            "created_at": h.get("created_at").and_then(|x| x.as_f64()).unwrap_or_else(now_secs)
        }));
    }
    clean
}
