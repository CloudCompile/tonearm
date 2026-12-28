use crate::config::Config;
use crate::metrics::Metrics;
use crate::util::now_secs;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

pub const MUSIC_URL: &str = "https://music.apple.com/";
pub const PING_JS: &str = "(() => 1 + 1)()";
pub const READY_JS: &str = r#"(() => {
  try {
    const inst = window.MusicKit && MusicKit.getInstance();
    if (!inst) return {ready: false};
    return {ready: !!inst.musicUserToken, authorized: !!inst.musicUserToken};
  } catch (e) { return {ready: false}; }
})()"#;

#[derive(Debug, Clone)]
pub struct BrowserError(pub String);

impl std::fmt::Display for BrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for BrowserError {}

impl From<tokio_tungstenite::tungstenite::Error> for BrowserError {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        BrowserError(e.to_string())
    }
}

struct CdpConn {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

#[derive(Clone)]
pub struct Watchdog {
    pub running: bool,
    pub last_ping_ts: Option<f64>,
    pub last_ok: Option<bool>,
    pub consecutive_failures: u32,
    pub recycles: u64,
    pub last_action: Option<String>,
    pub armed: bool,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            running: true,
            last_ping_ts: None,
            last_ok: None,
            consecutive_failures: 0,
            recycles: 0,
            last_action: None,
            armed: false,
        }
    }
}

impl Watchdog {
    pub fn to_json(&self) -> Value {
        json!({
            "running": self.running,
            "last_ping_ts": self.last_ping_ts,
            "last_ok": self.last_ok,
            "consecutive_failures": self.consecutive_failures,
            "recycles": self.recycles,
            "last_action": self.last_action
        })
    }
}

pub struct Browser {
    pub config: Config,
    pub metrics: Arc<Metrics>,
    conn: AsyncMutex<Option<CdpConn>>,
    recent: Mutex<VecDeque<Value>>,
    watchdog: Mutex<Watchdog>,
}

impl Browser {
    pub fn new(config: Config, metrics: Arc<Metrics>) -> Self {
        Self {
            config,
            metrics,
            conn: AsyncMutex::new(None),
            recent: Mutex::new(VecDeque::with_capacity(50)),
            watchdog: Mutex::new(Watchdog::default()),
        }
    }

    pub fn health(&self) -> Value {
        self.watchdog.lock().unwrap().to_json()
    }

    pub fn set_armed(&self, armed: bool) {
        self.watchdog.lock().unwrap().armed = armed;
    }

    pub fn recent_calls(&self) -> Vec<Value> {
        self.recent.lock().unwrap().iter().cloned().collect()
    }

    fn record(&self, method: &str, what: &str, ms: i64, ok: bool, error: Option<String>) {
        let mut rec = json!({"ts": now_secs(), "call": method, "what": what, "ms": ms, "ok": ok});
        if let Some(e) = error {
            rec["error"] = json!(e.chars().take(160).collect::<String>());
        }
        let mut r = self.recent.lock().unwrap();
        if r.len() >= 50 {
            r.pop_front();
        }
        r.push_back(rec);
    }

    async fn version_ok(&self) -> bool {
        let url = format!("{}/json/version", self.config.cdp_url.trim_end_matches('/'));
        reqwest::Client::new()
            .get(url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    pub async fn ensure_chrome(&self) -> Result<(), BrowserError> {
        if self.version_ok().await {
            return Ok(());
        }
        if !self.config.auto_chrome {
            return Err(BrowserError(format!(
                "No Chrome with a debug port at {}. Start one or set TONEARM_AUTO_CHROME=1.",
                self.config.cdp_url
            )));
        }
        let port = self
            .config
            .cdp_url
            .rsplit(':')
            .next()
            .unwrap_or("9222")
            .trim_end_matches('/');
        let mut cmd = std::process::Command::new(&self.config.chrome_bin);
        cmd.arg(format!(
            "--user-data-dir={}",
            self.config.profile_dir.display()
        ))
        .arg(format!("--remote-debugging-port={port}"))
        .args([
            "--no-sandbox",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1400,2200",
            "--autoplay-policy=no-user-gesture-required",
            "--blink-settings=imageAnimationPolicy=2",
            "--force-prefers-reduced-motion",
        ]);
        if self.config.audio_enabled {
            cmd.env("DISPLAY", &self.config.audio_display)
                .env("PULSE_SINK", &self.config.audio_sink);
        } else if self.config.headless {
            cmd.arg("--headless=new");
        }
        for a in &self.config.chrome_extra {
            cmd.arg(a);
        }
        cmd.arg("about:blank");
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn()
            .map_err(|e| BrowserError(format!("could not launch chrome: {e}")))?;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.version_ok().await {
                return Ok(());
            }
        }
        Err(BrowserError(
            "Chrome did not come up with a debug port".into(),
        ))
    }

    async fn connect_locked(&self) -> Result<CdpConn, BrowserError> {
        self.ensure_chrome().await?;
        let base = self.config.cdp_url.trim_end_matches('/');
        let client = reqwest::Client::new();
        let tabs: Value = client
            .get(format!("{base}/json/list"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| BrowserError(format!("could not list tabs: {e}")))?
            .json()
            .await
            .map_err(|e| BrowserError(format!("bad tab list: {e}")))?;
        let find_music = |tabs: &Value| -> Option<Value> {
            tabs.as_array()?
                .iter()
                .find(|t| {
                    t.get("type").and_then(|x| x.as_str()) == Some("page")
                        && t.get("url")
                            .and_then(|x| x.as_str())
                            .map(|u| u.contains("music.apple.com"))
                            .unwrap_or(false)
                })
                .cloned()
        };
        let mut target = find_music(&tabs);
        if target.is_none() {
            let _ = client
                .put(format!("{base}/json/new?about:blank"))
                .timeout(Duration::from_secs(5))
                .send()
                .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let tabs: Value = client
                .get(format!("{base}/json/list"))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map_err(|e| BrowserError(format!("could not list tabs: {e}")))?
                .json()
                .await
                .map_err(|e| BrowserError(format!("bad tab list: {e}")))?;
            target = tabs.as_array().and_then(|a| {
                a.iter()
                    .find(|t| t.get("type").and_then(|x| x.as_str()) == Some("page"))
                    .cloned()
            });
        }
        let target =
            target.ok_or_else(|| BrowserError("no Chrome page target available".into()))?;
        let ws_url = target
            .get("webSocketDebuggerUrl")
            .and_then(|x| x.as_str())
            .ok_or_else(|| BrowserError("tab has no webSocketDebuggerUrl".into()))?
            .to_string();
        let (ws, _) = connect_async(&ws_url)
            .await
            .map_err(|e| BrowserError(format!("CDP websocket connect failed: {e}")))?;
        let mut conn = CdpConn { ws, next_id: 0 };
        self.watchdog.lock().unwrap().armed = true;
        self.raw_call(&mut conn, "Page.enable", json!({}), 10)
            .await?;
        self.raw_call(&mut conn, "Runtime.enable", json!({}), 10)
            .await?;
        let url = target.get("url").and_then(|x| x.as_str()).unwrap_or("");
        if !url.contains("music.apple.com") {
            let _ = self
                .raw_call(&mut conn, "Page.navigate", json!({"url": MUSIC_URL}), 10)
                .await;
        }
        Ok(conn)
    }

    async fn raw_call(
        &self,
        conn: &mut CdpConn,
        method: &str,
        params: Value,
        deadline_s: u64,
    ) -> Result<Value, BrowserError> {
        conn.next_id += 1;
        let id = conn.next_id;
        let msg = json!({"id": id, "method": method, "params": params});
        conn.ws
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| BrowserError(format!("{method}: send failed: {e}")))?;
        let deadline = Instant::now() + Duration::from_secs(deadline_s.max(1));
        loop {
            let now = Instant::now();
            if now >= deadline {
                let what = params
                    .get("expression")
                    .and_then(|x| x.as_str())
                    .unwrap_or(method);
                return Err(BrowserError(format!(
                    "{method} timed out after {deadline_s}s: {}",
                    what.chars().take(120).collect::<String>()
                )));
            }
            let wait = deadline.saturating_duration_since(now);
            match tokio::time::timeout(wait, conn.ws.next()).await {
                Err(_) => {
                    let what = params
                        .get("expression")
                        .and_then(|x| x.as_str())
                        .unwrap_or(method);
                    return Err(BrowserError(format!(
                        "{method} timed out after {deadline_s}s: {}",
                        what.chars().take(120).collect::<String>()
                    )));
                }
                Ok(None) => return Err(BrowserError(format!("{method}: websocket closed"))),
                Ok(Some(Err(e))) => {
                    return Err(BrowserError(format!("{method}: recv failed: {e}")))
                }
                Ok(Some(Ok(Message::Text(text)))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                        if let Some(err) = v.get("error") {
                            return Err(BrowserError(format!("{method}: {err}")));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(json!({})));
                    }
                }
                Ok(Some(Ok(Message::Binary(bin)))) => {
                    let Ok(v) = serde_json::from_slice::<Value>(&bin) else {
                        continue;
                    };
                    if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                        if let Some(err) = v.get("error") {
                            return Err(BrowserError(format!("{method}: {err}")));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(json!({})));
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) => {
                    return Err(BrowserError(format!("{method}: websocket closed")))
                }
                Ok(Some(Ok(_))) => continue,
            }
        }
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        deadline_s: u64,
    ) -> Result<Value, BrowserError> {
        let mut last_err = BrowserError("CDP busy".into());
        for attempt in 0..2 {
            let mut guard = self.conn.lock().await;
            if guard.is_none() {
                match self.connect_locked().await {
                    Ok(c) => *guard = Some(c),
                    Err(e) => {
                        drop(guard);
                        last_err = e;
                        if attempt == 1 {
                            return Err(last_err);
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                }
            }
            let t0 = Instant::now();
            let result = {
                let conn = guard.as_mut().unwrap();
                self.raw_call(conn, method, params.clone(), deadline_s)
                    .await
            };
            if let Err(e) = &result {
                *guard = None;
                drop(guard);
                let ms = t0.elapsed().as_millis() as i64;
                self.record(
                    method,
                    &short_what(&params, method),
                    ms,
                    false,
                    Some(e.0.clone()),
                );
                last_err = e.clone();
                if attempt == 1 {
                    return Err(BrowserError(format!(
                        "CDP call failed after reconnect: {}",
                        last_err.0
                    )));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            drop(guard);
            let ms = t0.elapsed().as_millis() as i64;
            self.record(method, &short_what(&params, method), ms, true, None);
            return result;
        }
        Err(last_err)
    }

    pub async fn eval(&self, js: &str, timeout_s: u64) -> Result<Value, BrowserError> {
        let t0 = Instant::now();
        let res = self
            .call(
                "Runtime.evaluate",
                json!({"expression": js, "awaitPromise": true, "returnByValue": true}),
                timeout_s.max(5),
            )
            .await?;
        self.metrics.observe(
            "tonearm_cdp_eval_duration_seconds",
            t0.elapsed().as_secs_f64(),
            "CDP Runtime.evaluate latency (all evals, including watchdog pings and stream drains)",
        );
        let inner = res.get("result").cloned().unwrap_or(json!({}));
        if inner.get("subtype").and_then(|x| x.as_str()) == Some("error")
            || res.get("exceptionDetails").is_some()
        {
            let detail = res.get("exceptionDetails").unwrap_or(&inner);
            return Err(BrowserError(
                serde_json::to_string(detail)
                    .unwrap_or_default()
                    .chars()
                    .take(500)
                    .collect(),
            ));
        }
        Ok(inner.get("value").cloned().unwrap_or(Value::Null))
    }

    pub async fn wait_ready(&self, timeout_s: u64) -> Result<(), BrowserError> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(timeout_s) {
            if let Ok(st) = self.eval(READY_JS, 10).await {
                if st.get("ready").and_then(|x| x.as_bool()) == Some(true) {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(BrowserError(
            "MusicKit is not authorized — the Chrome profile needs a one-time sign-in: run `tonearm login`".into(),
        ))
    }

    pub async fn check(&self) -> Result<(), BrowserError> {
        self.eval(PING_JS, 10).await?;
        self.wait_ready(10).await
    }

    pub async fn tab_url(&self) -> Option<String> {
        let base = self.config.cdp_url.trim_end_matches('/');
        let tabs: Value = reqwest::Client::new()
            .get(format!("{base}/json/list"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        tabs.as_array()?.iter().find_map(|t| {
            if t.get("type").and_then(|x| x.as_str()) == Some("page")
                && t.get("url")
                    .and_then(|x| x.as_str())
                    .map(|u| u.contains("music.apple.com"))
                    .unwrap_or(false)
            {
                t.get("url").and_then(|x| x.as_str()).map(|s| s.to_string())
            } else {
                None
            }
        })
    }

    pub async fn watchdog_tick(&self) {
        {
            let wd = self.watchdog.lock().unwrap();
            if !wd.armed || !self.config.watchdog {
                return;
            }
        }
        self.watchdog.lock().unwrap().last_ping_ts = Some(now_secs());
        let ok = self
            .call(
                "Runtime.evaluate",
                json!({"expression": PING_JS, "returnByValue": true}),
                10,
            )
            .await
            .is_ok();
        if ok {
            let mut wd = self.watchdog.lock().unwrap();
            wd.last_ok = Some(true);
            wd.consecutive_failures = 0;
            wd.last_action = Some("ping ok".into());
            return;
        }
        let should_recycle = {
            let mut wd = self.watchdog.lock().unwrap();
            wd.last_ok = Some(false);
            wd.consecutive_failures += 1;
            wd.last_action = Some("ping failed".into());
            wd.consecutive_failures >= self.config.watchdog_tries
        };
        if should_recycle {
            *self.conn.lock().await = None;
            {
                let mut wd = self.watchdog.lock().unwrap();
                wd.last_ok = None;
                wd.recycles += 1;
                wd.consecutive_failures = 0;
                wd.last_action = Some("recycled: tab was dead".into());
            }
        }
    }
}

fn short_what(params: &Value, method: &str) -> String {
    params
        .get("expression")
        .and_then(|x| x.as_str())
        .unwrap_or(method)
        .chars()
        .take(120)
        .collect()
}
