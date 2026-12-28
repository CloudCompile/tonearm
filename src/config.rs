use std::env;
use std::path::{Path, PathBuf};

pub const VERSION: &str = "1.0.0-rc.1";
pub const SURFACE: &str = "1.0";

fn env_str(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_string())
}

fn env_bool(name: &str, default: bool) -> bool {
    env::var(name).map(|v| v == "1").unwrap_or(default)
}

fn env_int(name: &str, default: i64) -> i64 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_float(name: &str, default: f64) -> f64 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn home_dir() -> PathBuf {
    if let Ok(h) = env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    if let Ok(p) = env::var("USERPROFILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(".")
}

fn load_master_key() -> String {
    if let Ok(k) = env::var("TONEARM_API_KEY") {
        if !k.is_empty() {
            return k;
        }
    }
    let path = home_dir()
        .join(".config")
        .join("tonearm")
        .join("master-key.txt");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(&path) {
                    if meta.permissions().mode() & 0o077 != 0 {
                        eprintln!(
                            "master key file {} has group/other permissions; ignoring it (run chmod 600)",
                            path.display()
                        );
                        return String::new();
                    }
                }
            }
            text.trim().to_string()
        }
        Err(_) => String::new(),
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub profile_dir: PathBuf,
    pub cdp_url: String,
    pub auto_chrome: bool,
    pub chrome_bin: String,
    pub headless: bool,
    pub host: String,
    pub port: u16,
    pub api_key: String,
    pub strict_bind: bool,
    pub enable_writes: bool,
    pub favorites_playlist_name: String,
    pub watchdog: bool,
    pub watchdog_interval: u64,
    pub watchdog_tries: u32,
    pub audio_enabled: bool,
    pub audio_display: String,
    pub audio_sink: String,
    pub audio_bitrate: String,
    pub audio_loudnorm: bool,
    pub audio_join_pad: bool,
    pub discord_enabled: bool,
    pub discord_client_id: String,
    pub lastfm_enabled: bool,
    pub lastfm_api_key: String,
    pub lastfm_secret: String,
    pub webhooks_enabled: bool,
    pub webhook_attempts: i64,
    pub webhook_timeout: f64,
    pub webhook_park_after: i64,
    pub webhook_park_s: f64,
    pub webhook_allow_private: bool,
    pub digest_interval: u64,
    pub watcher_enabled: bool,
    pub watcher_interval: u64,
    pub watcher_max_artists: usize,
    pub watcher_auto_playlist: String,
    pub smartlist_interval: u64,
    pub smartlist_min_refresh: i64,
    pub jellyfin_url: String,
    pub jellyfin_api_key: String,
    pub plex_url: String,
    pub plex_token: String,
    pub bridge_timeout: f64,
    pub mock_enabled: bool,
    pub store_enabled: bool,
    pub party_enabled: bool,
    pub public_url: String,
    pub store_sync_interval: u64,
    pub store_history_max: i64,
    pub export_interval: u64,
    pub export_keep: usize,
    pub cache_enabled: bool,
    pub cache_ttl: f64,
    pub sse_cap: usize,
    pub chrome_extra: Vec<String>,
    pub store_path_override: Option<PathBuf>,
    pub keys_file_override: Option<PathBuf>,
    pub webhooks_file_override: Option<PathBuf>,
    pub lastfm_creds_override: Option<PathBuf>,
    pub export_dir_override: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self::from_env()
    }
}

impl Config {
    pub fn from_env() -> Self {
        let home = home_dir();
        let base = env::var("TONEARM_PROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".config").join("tonearm").join("chrome-profile"));
        let cache_ttl = env_float("TONEARM_CACHE_TTL", 30.0);
        Self {
            profile_dir: base,
            cdp_url: env_str("TONEARM_CDP_URL", "http://127.0.0.1:9222"),
            auto_chrome: env_bool("TONEARM_AUTO_CHROME", true),
            chrome_bin: env_str("TONEARM_CHROME_BIN", "google-chrome"),
            headless: env_bool("TONEARM_HEADLESS", true),
            host: env_str("TONEARM_HOST", "127.0.0.1"),
            port: env_int("TONEARM_PORT", 8188) as u16,
            api_key: load_master_key(),
            strict_bind: env_bool("TONEARM_STRICT_BIND", false),
            enable_writes: env_bool("TONEARM_ENABLE_WRITES", false),
            favorites_playlist_name: env_str("TONEARM_FAV_PLAYLIST", "Favorite Songs"),
            watchdog: env_bool("TONEARM_WATCHDOG", true),
            watchdog_interval: env_int("TONEARM_WATCHDOG_INTERVAL", 60).max(1) as u64,
            watchdog_tries: env_int("TONEARM_WATCHDOG_TRIES", 3).max(1) as u32,
            audio_enabled: env_bool("TONEARM_AUDIO", false),
            audio_display: env_str("TONEARM_AUDIO_DISPLAY", ":2"),
            audio_sink: env_str("TONEARM_AUDIO_SINK", "tonearm_audio"),
            audio_bitrate: env_str("TONEARM_AUDIO_BITRATE", "160k"),
            audio_loudnorm: env_bool("TONEARM_AUDIO_LOUDNORM", false),
            audio_join_pad: env_bool("TONEARM_AUDIO_JOIN_PAD", true),
            discord_enabled: env_bool("TONEARM_DISCORD", false),
            discord_client_id: env_str("TONEARM_DISCORD_CLIENT_ID", ""),
            lastfm_enabled: env_bool("TONEARM_LASTFM", false),
            lastfm_api_key: env_str("TONEARM_LASTFM_API_KEY", ""),
            lastfm_secret: env_str("TONEARM_LASTFM_SECRET", ""),
            webhooks_enabled: env_bool("TONEARM_WEBHOOKS", false),
            webhook_attempts: env_int("TONEARM_WEBHOOK_ATTEMPTS", 5),
            webhook_timeout: env_float("TONEARM_WEBHOOK_TIMEOUT", 10.0),
            webhook_park_after: env_int("TONEARM_WEBHOOK_PARK_AFTER", 3),
            webhook_park_s: env_float("TONEARM_WEBHOOK_PARK_S", 900.0),
            webhook_allow_private: env_bool("TONEARM_WEBHOOKS_ALLOW_PRIVATE", false),
            digest_interval: env_int("TONEARM_DIGEST_INTERVAL", 0).max(0) as u64,
            watcher_enabled: env_bool("TONEARM_WATCHER", false),
            watcher_interval: env_int("TONEARM_WATCHER_INTERVAL", 86400).max(1) as u64,
            watcher_max_artists: env_int("TONEARM_WATCHER_MAX_ARTISTS", 100).max(0) as usize,
            watcher_auto_playlist: env_str("TONEARM_WATCHER_PLAYLIST", "").trim().to_string(),
            smartlist_interval: env_int("TONEARM_SMARTLIST_INTERVAL", 0).max(0) as u64,
            smartlist_min_refresh: env_int("TONEARM_SMARTLIST_MIN_REFRESH", 300),
            jellyfin_url: env_str("TONEARM_JELLYFIN_URL", "")
                .trim_end_matches('/')
                .to_string(),
            jellyfin_api_key: env_str("TONEARM_JELLYFIN_API_KEY", ""),
            plex_url: env_str("TONEARM_PLEX_URL", "")
                .trim_end_matches('/')
                .to_string(),
            plex_token: env_str("TONEARM_PLEX_TOKEN", ""),
            bridge_timeout: env_float("TONEARM_BRIDGE_TIMEOUT", 15.0),
            mock_enabled: env_bool("TONEARM_MOCK", false),
            store_enabled: env_bool("TONEARM_STORE", false),
            party_enabled: env_bool("TONEARM_PARTY", false),
            public_url: env_str("TONEARM_PUBLIC_URL", "")
                .trim_end_matches('/')
                .to_string(),
            store_sync_interval: env_int("TONEARM_STORE_SYNC_INTERVAL", 21600).max(1) as u64,
            store_history_max: env_int("TONEARM_STORE_HISTORY_MAX", 200000),
            export_interval: env_int("TONEARM_EXPORT_INTERVAL", 0).max(0) as u64,
            export_keep: env_int("TONEARM_EXPORT_KEEP", 7).max(0) as usize,
            cache_enabled: env_bool("TONEARM_CACHE", true) && cache_ttl > 0.0,
            cache_ttl,
            sse_cap: env_int("TONEARM_SSE_CAP", 3).max(0) as usize,
            chrome_extra: shlex_words(&env_str("TONEARM_CHROME_EXTRA", "")),
            store_path_override: env::var("TONEARM_STORE_PATH")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            keys_file_override: env::var("TONEARM_KEYS_FILE")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            webhooks_file_override: env::var("TONEARM_WEBHOOKS_FILE")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            lastfm_creds_override: env::var("TONEARM_LASTFM_CREDS")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            export_dir_override: env::var("TONEARM_EXPORT_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        }
    }

    pub fn home() -> PathBuf {
        home_dir()
    }

    pub fn store_db_path(&self) -> PathBuf {
        if let Some(p) = &self.store_path_override {
            return p.clone();
        }
        let data = Path::new("/data");
        if self.mock_enabled {
            let dir = if data.is_dir() {
                PathBuf::from("/data")
            } else {
                home_dir().join(".local").join("share").join("tonearm")
            };
            return dir.join("tonearm-mock.db");
        }
        if data.is_dir() {
            return PathBuf::from("/data/tonearm.db");
        }
        home_dir()
            .join(".local")
            .join("share")
            .join("tonearm")
            .join("store.db")
    }

    pub fn keys_file_path(&self) -> PathBuf {
        if let Some(p) = &self.keys_file_override {
            return p.clone();
        }
        self.store_db_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("keys.json")
    }

    pub fn webhooks_config_path(&self) -> PathBuf {
        if let Some(p) = &self.webhooks_file_override {
            return p.clone();
        }
        self.store_db_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("webhooks.json")
    }

    pub fn lastfm_creds_path(&self) -> PathBuf {
        if let Some(p) = &self.lastfm_creds_override {
            return p.clone();
        }
        self.store_db_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("lastfm.json")
    }

    pub fn export_dir(&self) -> PathBuf {
        if let Some(p) = &self.export_dir_override {
            return p.clone();
        }
        if Path::new("/data").is_dir() {
            return PathBuf::from("/data/exports");
        }
        home_dir()
            .join(".local")
            .join("share")
            .join("tonearm")
            .join("exports")
    }

    pub fn bridge_enabled(&self) -> bool {
        !self.jellyfin_url.is_empty() || !self.plex_url.is_empty()
    }
}

fn shlex_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn bind_guard(config: &Config) -> Result<(), String> {
    let local = matches!(config.host.as_str(), "127.0.0.1" | "localhost" | "::1" | "");
    if local || !config.api_key.is_empty() {
        return Ok(());
    }
    let detail = format!(
        "TONEARM IS EXPOSED WITHOUT AUTH — host={:?} binds beyond loopback and no master key is configured. \
Anyone who can reach this port can read your library, listening history and lyrics, and play audio through your account.\n  \
fix: set TONEARM_API_KEY=<secret> or create a private ~/.config/tonearm/master-key.txt, or bind to loopback (TONEARM_HOST=127.0.0.1).\n  \
inside a container this bind is expected — set TONEARM_STRICT_BIND=1 to make this condition fatal.",
        config.host
    );
    if config.strict_bind {
        return Err(format!("refusing to start: {detail}"));
    }
    eprintln!("{}", "=".repeat(72));
    eprintln!("{detail}");
    eprintln!("{}", "=".repeat(72));
    Ok(())
}
