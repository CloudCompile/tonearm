use crate::audio::AudioManager;
use crate::browser::Browser;
use crate::config::Config;
use crate::keys::{AuthIdentity, KeysRegistry, RateLimiter, SseCap};
use crate::metrics::Metrics;
use crate::music::Music;
use crate::serial::SerialState;
use crate::store::Store;
use crate::util::redact_state_snapshot;
use crate::webhooks::WebhookEngine;
use axum::Router;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Debug, Default)]
pub struct AuthContext(pub Option<AuthIdentity>);

pub struct AppState {
    pub config: Config,
    pub music: Arc<Music>,
    pub browser: Arc<Browser>,
    pub store: Store,
    pub keys: KeysRegistry,
    pub limiter: RateLimiter,
    pub sse_cap: SseCap,
    pub metrics: Arc<Metrics>,
    pub webhooks: Arc<WebhookEngine>,
    pub audio: Arc<AudioManager>,
    pub serial: Arc<SerialState>,
    pub stream_last: Mutex<Value>,
    pub stream_listeners: AtomicUsize,
    pub fav_pid_cache: Mutex<Option<String>>,
    pub device_last: Mutex<HashMap<String, Value>>,
    pub device_opencode: Mutex<HashMap<String, Value>>,
    pub update_requested: Mutex<HashMap<String, Value>>,
    pub audit_ring: Mutex<VecDeque<Value>>,
    pub watcher_running: AtomicBool,
    pub self_router: OnceLock<Router>,
}

impl AppState {
    pub fn new(config: Config) -> Arc<Self> {
        let metrics = Arc::new(Metrics::new());
        let cache = Arc::new(crate::cache::ReadCache::new(
            config.cache_ttl,
            config.cache_enabled,
        ));
        let mock = if config.mock_enabled {
            Some(Arc::new(crate::mock_kit::MockKit::new()))
        } else {
            None
        };
        let browser = Arc::new(Browser::new(config.clone(), Arc::clone(&metrics)));
        let music = Arc::new(Music::new(
            config.clone(),
            cache,
            Arc::clone(&metrics),
            mock,
            if config.mock_enabled {
                None
            } else {
                Some(Arc::clone(&browser))
            },
        ));
        let store = Store::new(config.store_enabled, config.store_db_path());
        let keys = KeysRegistry::new(config.keys_file_path());
        let webhooks = Arc::new(WebhookEngine::new(config.clone(), Arc::clone(&metrics)));
        let audio = Arc::new(AudioManager::new(config.clone()));
        Arc::new(Self {
            config,
            music,
            browser,
            store,
            keys,
            limiter: RateLimiter::new(),
            sse_cap: SseCap::new(),
            metrics,
            webhooks,
            audio,
            serial: Arc::new(SerialState::new()),
            stream_last: Mutex::new(redact_state_snapshot()),
            stream_listeners: AtomicUsize::new(0),
            fav_pid_cache: Mutex::new(None),
            device_last: Mutex::new(HashMap::new()),
            device_opencode: Mutex::new(HashMap::new()),
            update_requested: Mutex::new(HashMap::new()),
            audit_ring: Mutex::new(VecDeque::with_capacity(1000)),
            watcher_running: AtomicBool::new(false),
            self_router: OnceLock::new(),
        })
    }

    pub fn remember_stream(&self, value: &Value) {
        {
            let mut last = self.stream_last.lock().unwrap();
            if let (Some(dst), Some(src)) = (last.as_object_mut(), value.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        self.audio.note_playhead(
            value.get("elapsedMs").and_then(|x| x.as_i64()),
            value
                .get("isPlaying")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
        );
    }

    pub fn last_snapshot(&self) -> Value {
        self.stream_last.lock().unwrap().clone()
    }
}
