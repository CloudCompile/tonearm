use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

const GRACE_S: f64 = 8.0;
const MAX_ENTRIES: usize = 500;

#[derive(Clone)]
struct Entry {
    expires_at: Instant,
    value: Value,
}

pub struct ReadCache {
    base_ttl: f64,
    pub enabled: bool,
    entries: Mutex<HashMap<String, Entry>>,
    blocked_until: Mutex<Instant>,
    inflight: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl ReadCache {
    pub fn new(base_ttl: f64, enabled: bool) -> Self {
        Self {
            base_ttl,
            enabled: enabled && base_ttl > 0.0,
            entries: Mutex::new(HashMap::new()),
            blocked_until: Mutex::new(Instant::now() - Duration::from_secs(1)),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    fn ttl_for(&self, key: &str) -> Duration {
        let secs = if key.contains("/v1/catalog/") {
            self.base_ttl * 10.0
        } else if key.contains("/v1/me/favorites") || key.contains("/v1/me/ratings") {
            self.base_ttl.min(10.0)
        } else {
            self.base_ttl
        };
        Duration::from_secs_f64(secs.max(0.0))
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let mut entries = self.entries.lock().unwrap();
        if let Some(e) = entries.get(key) {
            if e.expires_at > Instant::now() {
                return Some(e.value.clone());
            }
            entries.remove(key);
        }
        None
    }

    pub fn put(&self, key: &str, value: Value) {
        if !self.enabled {
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        entries.insert(
            key.to_string(),
            Entry {
                expires_at: Instant::now() + self.ttl_for(key),
                value,
            },
        );
        let now = Instant::now();
        entries.retain(|_, e| e.expires_at > now);
        while entries.len() > MAX_ENTRIES {
            if let Some(k) = entries.keys().next().cloned() {
                entries.remove(&k);
            }
        }
    }

    pub fn blocked(&self) -> bool {
        *self.blocked_until.lock().unwrap() > Instant::now()
    }

    pub fn after_mutation(&self) {
        self.entries.lock().unwrap().clear();
        *self.blocked_until.lock().unwrap() = Instant::now() + Duration::from_secs_f64(GRACE_S);
    }

    pub async fn coalesce<F, Fut, C>(
        &self,
        key: &str,
        fresh: bool,
        fetch: F,
        cache_when: C,
    ) -> Value
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Value>,
        C: FnOnce(&Value) -> bool,
    {
        if !self.enabled || fresh || self.blocked() {
            return fetch().await;
        }
        if let Some(v) = self.get(key) {
            return v;
        }
        let lock = {
            let mut inflight = self.inflight.lock().unwrap();
            inflight
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        if let Some(v) = self.get(key) {
            return v;
        }
        let value = fetch().await;
        if cache_when(&value) {
            self.put(key, value.clone());
        }
        self.inflight.lock().unwrap().remove(key);
        value
    }
}
