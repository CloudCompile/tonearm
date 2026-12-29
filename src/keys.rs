use rand::distributions::Alphanumeric;
use rand::Rng;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_SSE_CAP: usize = 3;

#[derive(Clone, Debug)]
pub struct AuthIdentity {
    pub key_id: String,
    pub name: String,
    pub scopes: Vec<String>,
    pub rate: i64,
    pub is_master: bool,
}

impl AuthIdentity {
    pub fn master() -> Self {
        Self {
            key_id: "master".into(),
            name: "master".into(),
            scopes: vec!["read".into(), "write".into()],
            rate: 0,
            is_master: true,
        }
    }

    pub fn can_write(&self) -> bool {
        self.scopes.iter().any(|s| s == "write")
    }

    pub fn describe(&self) -> String {
        if self.is_master {
            "master".to_string()
        } else {
            self.key_id.clone()
        }
    }
}

pub fn hash_key(raw: &str) -> String {
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    hex(&h.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_raw_key() -> String {
    let s: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();
    format!("toneark_{s}")
}

pub fn url_token(bytes: usize) -> String {
    use base64::Engine;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill(&mut buf[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct KeysRegistry {
    pub path: PathBuf,
    lock: Mutex<()>,
}

impl KeysRegistry {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> Vec<Value> {
        let _g = self.lock.lock().unwrap();
        match fs::read_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) => v
                    .get("keys")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|k| k.get("id").and_then(|x| x.as_str()).is_some())
                    .collect(),
                Err(e) => {
                    eprintln!("keys file unreadable ({e}) — treating as empty");
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        }
    }

    fn save(&self, keys: &[Value]) {
        let _g = self.lock.lock().unwrap();
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(&json!({"keys": keys})).unwrap_or_default();
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn resolve(&self, raw: &str, master_key: &str) -> Option<AuthIdentity> {
        if raw.is_empty() {
            return None;
        }
        if !master_key.is_empty() && raw == master_key {
            return Some(AuthIdentity::master());
        }
        let h = hash_key(raw);
        for k in self.load() {
            if k.get("key_hash").and_then(|x| x.as_str()) == Some(h.as_str())
                && k.get("revoked").map(|x| x.is_null()).unwrap_or(true)
            {
                let id = k
                    .get("id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = k
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or(&id)
                    .to_string();
                let scopes = k
                    .get("scopes")
                    .and_then(|x| x.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["read".into()]);
                let rate = k.get("rate").and_then(|x| x.as_i64()).unwrap_or(0);
                return Some(AuthIdentity {
                    key_id: id,
                    name,
                    scopes,
                    rate,
                    is_master: false,
                });
            }
        }
        None
    }

    pub fn has_keys(&self) -> bool {
        !self.load().is_empty()
    }

    pub fn add(
        &self,
        name: &str,
        scopes: &[String],
        rate: i64,
    ) -> Result<(String, String), String> {
        for s in scopes {
            if s != "read" && s != "write" {
                return Err(format!("unknown scope {s:?} — known: ('read', 'write')"));
            }
        }
        let raw = new_raw_key();
        let kid = format!("k-{}", &hash_key(&url_token(8))[..8]);
        let keys = self.load();
        if keys
            .iter()
            .any(|k| k.get("name").and_then(|x| x.as_str()) == Some(name))
        {
            return Err(format!("a key named {name:?} already exists"));
        }
        let mut keys = keys;
        keys.push(json!({
            "id": kid, "name": name, "key_hash": hash_key(&raw),
            "scopes": scopes, "rate": rate, "created_at": now_secs()
        }));
        self.save(&keys);
        Ok((kid, raw))
    }

    pub fn list(&self) -> Vec<Value> {
        self.load()
            .into_iter()
            .map(|k| {
                json!({
                    "id": k.get("id").cloned().unwrap_or(Value::Null),
                    "name": k.get("name").cloned().unwrap_or(Value::Null),
                    "scopes": k.get("scopes").cloned().unwrap_or_else(|| json!(["read"])),
                    "rate": k.get("rate").and_then(|x| x.as_i64()).unwrap_or(0),
                    "created_at": k.get("created_at").cloned().unwrap_or(Value::Null),
                    "revoked": k.get("revoked").map(|x| !x.is_null()).unwrap_or(false)
                })
            })
            .collect()
    }

    pub fn revoke(&self, key_id: &str) -> bool {
        let mut keys = self.load();
        for k in &mut keys {
            let id = k.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let name = k.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if id == key_id || name == key_id {
                if k.get("revoked").map(|x| !x.is_null()).unwrap_or(false) {
                    return false;
                }
                k["revoked"] = json!(now_secs());
                self.save(&keys);
                return true;
            }
        }
        false
    }
}

pub struct RateLimiter {
    hits: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            hits: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, identity: &AuthIdentity) -> (bool, i64) {
        if identity.is_master || identity.rate <= 0 {
            return (true, 0);
        }
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap();
        let entry = hits.entry(identity.key_id.clone()).or_default();
        entry.retain(|t| now.duration_since(*t).as_secs_f64() < 60.0);
        let allowed = (entry.len() as i64) < identity.rate;
        entry.push(now);
        if !allowed {
            let oldest = entry.first().copied().unwrap_or(now);
            let retry = (60.0 - now.duration_since(oldest).as_secs_f64()).ceil() as i64 + 1;
            return (false, retry.max(1));
        }
        (true, 0)
    }
}

pub struct SseCap {
    counts: Mutex<HashMap<String, usize>>,
}

impl Default for SseCap {
    fn default() -> Self {
        Self::new()
    }
}

impl SseCap {
    pub fn new() -> Self {
        Self {
            counts: Mutex::new(HashMap::new()),
        }
    }

    pub fn enter(&self, identity: &AuthIdentity, cap: usize) -> bool {
        if identity.is_master {
            return true;
        }
        let mut counts = self.counts.lock().unwrap();
        let n = counts.get(&identity.key_id).copied().unwrap_or(0);
        if n >= cap {
            return false;
        }
        counts.insert(identity.key_id.clone(), n + 1);
        true
    }

    pub fn leave(&self, identity: &AuthIdentity) {
        if identity.is_master {
            return;
        }
        let mut counts = self.counts.lock().unwrap();
        if let Some(n) = counts.get_mut(&identity.key_id) {
            if *n <= 1 {
                counts.remove(&identity.key_id);
            } else {
                *n -= 1;
            }
        }
    }
}

pub fn cli(args: &[String], keys_path: PathBuf) {
    let registry = KeysRegistry::new(keys_path);
    if args.is_empty() {
        eprintln!("usage: tonearm keys add <name> [--scopes read|read,write] [--rate N] | list | revoke <id>");
        return;
    }
    match args[0].as_str() {
        "add" => {
            let Some(name) = args.get(1) else {
                eprintln!("name is required");
                return;
            };
            let mut scopes: Vec<String> = vec!["read".into()];
            let mut rate = 0i64;
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--scopes" && i + 1 < args.len() {
                    scopes = args[i + 1]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    i += 2;
                } else if args[i] == "--rate" && i + 1 < args.len() {
                    rate = args[i + 1].parse().unwrap_or(0);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if scopes.iter().any(|s| s == "write") && !scopes.iter().any(|s| s == "read") {
                scopes.push("read".into());
            }
            match registry.add(name, &scopes, rate) {
                Ok((kid, raw)) => {
                    println!(
                        "key created: {} ({}, scopes={}, rate={}/min)",
                        kid,
                        name,
                        scopes.join(","),
                        if rate == 0 {
                            "unlimited".to_string()
                        } else {
                            rate.to_string()
                        }
                    );
                    println!("\n  {raw}\n");
                    println!(
                        "Store it NOW — only its hash is kept; this is the only time it is shown."
                    );
                }
                Err(e) => eprintln!("{e}"),
            }
        }
        "list" => {
            for k in registry.list() {
                println!(
                    "{}  {:<16} scopes={:<12} rate={}  {}",
                    k["id"].as_str().unwrap_or("-"),
                    k["name"].as_str().unwrap_or("-"),
                    k["scopes"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(","))
                        .unwrap_or_default(),
                    k["rate"]
                        .as_i64()
                        .map(|r| if r == 0 {
                            "unltd".into()
                        } else {
                            r.to_string()
                        })
                        .unwrap_or_else(|| "unltd".into()),
                    if k["revoked"].as_bool().unwrap_or(false) {
                        "REVOKED"
                    } else {
                        "active"
                    }
                );
            }
        }
        "revoke" => {
            let Some(id) = args.get(1) else {
                eprintln!("key id is required");
                return;
            };
            if registry.revoke(id) {
                println!("revoked");
            } else {
                println!("no active key {id:?} (unknown or already revoked)");
            }
        }
        other => eprintln!("unknown keys subcommand {other:?}"),
    }
}
