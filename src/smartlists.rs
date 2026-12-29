use crate::browser::BrowserError;
use crate::config::Config;
use crate::music::Music;
use crate::store::{Store, StoreError};
use crate::util::{now_secs, parse_when};
use serde_json::{json, Map, Value};
use uuid::Uuid;

pub const SORTS: &[&str] = &[
    "added_desc",
    "added_asc",
    "name",
    "artist",
    "play_count_desc",
    "release_date_desc",
];

#[derive(Debug)]
pub enum SmartlistError {
    BadRule(String),
    WritesDisabled(String),
    StoreDisabled(String),
    Browser(String),
    Other(String),
}

impl std::fmt::Display for SmartlistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SmartlistError::BadRule(m)
            | SmartlistError::WritesDisabled(m)
            | SmartlistError::StoreDisabled(m)
            | SmartlistError::Browser(m)
            | SmartlistError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl From<StoreError> for SmartlistError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Disabled => SmartlistError::StoreDisabled(
                "the local store is disabled — set TONEARM_STORE=1".into(),
            ),
            other => SmartlistError::Other(format!("store error: {other:?}")),
        }
    }
}

impl From<BrowserError> for SmartlistError {
    fn from(e: BrowserError) -> Self {
        SmartlistError::Browser(e.0)
    }
}

fn allowed_ops(field: &str) -> Option<&'static [&'static str]> {
    match field {
        "title" | "artist" | "album" => Some(&["contains", "equals", "starts", "ends"]),
        "genre" => Some(&["contains"]),
        "play_count" => Some(&["eq", "gt", "gte", "lt", "lte"]),
        "release_date" | "added" => Some(&["after", "before"]),
        "last_played" => Some(&["within_days", "older_than_days", "never"]),
        _ => None,
    }
}

pub fn validate_rules(rules: &Value) -> Result<Vec<Value>, SmartlistError> {
    let arr = match rules {
        Value::Null => Vec::new(),
        Value::Array(a) => a.clone(),
        _ => {
            return Err(SmartlistError::BadRule(
                "rules must be a list of {field, op, value}".into(),
            ))
        }
    };
    let mut out = Vec::new();
    for r in arr {
        let Some(obj) = r.as_object() else {
            return Err(SmartlistError::BadRule("rule must be an object".into()));
        };
        let field = obj.get("field").and_then(|x| x.as_str()).unwrap_or("");
        let op = obj.get("op").and_then(|x| x.as_str()).unwrap_or("");
        let Some(ops) = allowed_ops(field) else {
            return Err(SmartlistError::BadRule(format!(
                "unknown rule field {field:?} — known: album, added, artist, genre, last_played, play_count, release_date, title"
            )));
        };
        if !ops.contains(&op) {
            return Err(SmartlistError::BadRule(format!(
                "field {field:?} accepts ops {ops:?}, not {op:?}"
            )));
        }
        if op != "never" && !obj.contains_key("value") {
            return Err(SmartlistError::BadRule(format!(
                "rule {field} {op} needs a value"
            )));
        }
        out.push(json!({"field": field, "op": op, "value": obj.get("value")}));
    }
    Ok(out)
}

pub fn validate_sort(sort: &str) -> Result<String, SmartlistError> {
    if SORTS.contains(&sort) {
        Ok(sort.to_string())
    } else {
        Err(SmartlistError::BadRule(format!(
            "sort must be one of {SORTS:?}, not {sort:?}"
        )))
    }
}

pub fn new_list_id() -> String {
    format!("sl-{}", Uuid::new_v4().simple())
}

fn row_play_count(row: &Value) -> Option<i64> {
    row.get("attributes")
        .and_then(|a| a.get("playCount"))
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
}

fn rule_matches(row: &Value, rule: &Value, last_played: &Map<String, Value>, now: f64) -> bool {
    let field = rule["field"].as_str().unwrap_or("");
    let op = rule["op"].as_str().unwrap_or("");
    let v = &rule["value"];
    if field == "last_played" {
        let mut ts: Option<f64> = None;
        for key in ["library_id", "catalog_id"] {
            if let Some(k) = row.get(key).and_then(|x| x.as_str()) {
                if let Some(t) = last_played.get(k).and_then(|x| x.as_f64()) {
                    ts = Some(ts.unwrap_or(0.0).max(t));
                }
            }
        }
        return match op {
            "never" => ts.is_none(),
            "within_days" => ts
                .map(|t| now - t <= v.as_f64().unwrap_or(0.0) * 86400.0)
                .unwrap_or(false),
            "older_than_days" => ts
                .map(|t| now - t > v.as_f64().unwrap_or(0.0) * 86400.0)
                .unwrap_or(true),
            _ => false,
        };
    }
    if field == "play_count" {
        let Some(pc) = row_play_count(row) else {
            return false;
        };
        let n = v
            .as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .unwrap_or(0);
        return match op {
            "eq" => pc == n,
            "gt" => pc > n,
            "gte" => pc >= n,
            "lt" => pc < n,
            "lte" => pc <= n,
            _ => false,
        };
    }
    if field == "genre" {
        let genres: Vec<String> = row
            .get("attributes")
            .and_then(|a| a.get("genreNames"))
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|g| g.as_str().map(|s| s.to_lowercase()))
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .or_else(|| {
                row.get("genres").and_then(|x| x.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|g| g.as_str().map(|s| s.to_lowercase()))
                        .collect()
                })
            })
            .unwrap_or_default();
        let q = v.as_str().unwrap_or("").to_lowercase();
        return genres.contains(&q);
    }
    if field == "added" || field == "release_date" {
        if field == "release_date" {
            let rd = row
                .get("attributes")
                .and_then(|a| a.get("releaseDate"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if rd.is_empty() {
                return false;
            }
            let q = v.as_str().unwrap_or("");
            return if op == "after" {
                rd.chars().take(10).collect::<String>() > q.chars().take(10).collect::<String>()
            } else {
                rd.chars().take(10).collect::<String>() <= q.chars().take(10).collect::<String>()
            };
        }
        let Ok(when) = parse_when(v) else {
            return false;
        };
        let rowv = row
            .get("first_seen")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        return if op == "after" {
            rowv > when
        } else {
            rowv <= when
        };
    }
    let s = if field == "title" {
        row.get("name").and_then(|x| x.as_str()).unwrap_or("")
    } else {
        row.get(field).and_then(|x| x.as_str()).unwrap_or("")
    }
    .to_lowercase();
    let q = v.as_str().unwrap_or("").to_lowercase();
    match op {
        "contains" => s.contains(&q),
        "equals" => s == q,
        "starts" => s.starts_with(&q),
        "ends" => s.ends_with(&q),
        _ => false,
    }
}

pub fn evaluate(
    rows: &[Value],
    rules: &Value,
    last_played: &Map<String, Value>,
    now: f64,
) -> Result<Vec<Value>, SmartlistError> {
    let rules = validate_rules(rules)?;
    Ok(rows
        .iter()
        .filter(|r| {
            rules
                .iter()
                .all(|rule| rule_matches(r, rule, last_played, now))
        })
        .cloned()
        .collect())
}

pub fn sort_rows(mut rows: Vec<Value>, sort: Option<&str>) -> Vec<Value> {
    match sort.unwrap_or("added_desc") {
        "added_asc" => rows.sort_by(|a, b| {
            a.get("first_seen")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                .partial_cmp(&b.get("first_seen").and_then(|x| x.as_f64()).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        "name" => rows.sort_by_key(|r| {
            r.get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_lowercase()
        }),
        "artist" => rows.sort_by_key(|r| {
            (
                r.get("artist")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
                r.get("album")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
                r.get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
            )
        }),
        "play_count_desc" => rows.sort_by(|a, b| {
            row_play_count(b)
                .unwrap_or(0)
                .cmp(&row_play_count(a).unwrap_or(0))
        }),
        "release_date_desc" => rows.sort_by(|a, b| {
            let da = a
                .get("attributes")
                .and_then(|x| x.get("releaseDate"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let db = b
                .get("attributes")
                .and_then(|x| x.get("releaseDate"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            db.cmp(da)
        }),
        _ => rows.sort_by(|a, b| {
            b.get("first_seen")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                .partial_cmp(&a.get("first_seen").and_then(|x| x.as_f64()).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
    rows
}

pub fn preview(store: &Store, sl: &Value) -> Result<Value, SmartlistError> {
    let rows = store.library_rows()?;
    let lp = store.last_played_index()?;
    let matched = evaluate(&rows, &sl["rules"], &lp, now_secs())?;
    let matched = sort_rows(matched, sl.get("sort").and_then(|x| x.as_str()));
    let cap = sl.get("limit").and_then(|x| x.as_i64()).unwrap_or(0).max(0) as usize;
    let items: Vec<Value> = if cap > 0 {
        matched.iter().take(cap).cloned().collect()
    } else {
        matched.clone()
    };
    Ok(json!({
        "id": sl["id"], "name": sl["name"], "total": matched.len(),
        "count": items.len(), "items": items
    }))
}

pub async fn materialize_list(
    config: &Config,
    store: &Store,
    music: &Music,
    sl: &Value,
) -> Result<Value, SmartlistError> {
    if !config.enable_writes {
        return Err(SmartlistError::WritesDisabled(
            "materializing touches Apple — set TONEARM_ENABLE_WRITES=1".into(),
        ));
    }
    let rows = store.library_rows()?;
    let lp = store.last_played_index()?;
    let matched = evaluate(&rows, &sl["rules"], &lp, now_secs())?;
    let matched = sort_rows(matched, sl.get("sort").and_then(|x| x.as_str()));
    let cap = sl.get("limit").and_then(|x| x.as_i64()).unwrap_or(0).max(0) as usize;
    let matched: Vec<Value> = if cap > 0 {
        matched.into_iter().take(cap).collect()
    } else {
        matched
    };
    let ids: Vec<String> = matched
        .iter()
        .filter_map(|r| {
            r.get("library_id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    let name = sl["name"].as_str().unwrap_or("");
    let mut pid = sl
        .get("playlist_id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let mut created = false;
    if pid.is_none() {
        pid = music.find_library_playlist(name, false).await?;
    }
    let pid = if let Some(p) = pid {
        p
    } else {
        created = true;
        let desc = sl
            .get("description")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("tonearm smart playlist");
        music.playlist_create(name, desc).await?
    };
    music.playlist_set_tracks(&pid, &ids).await?;
    let mut fields = Map::new();
    fields.insert("playlist_id".into(), json!(pid));
    fields.insert("last_sync".into(), json!(now_secs()));
    fields.insert("last_count".into(), json!(ids.len()));
    store.smartlist_update(sl["id"].as_str().unwrap_or(""), &fields)?;
    Ok(json!({
        "id": sl["id"], "name": sl["name"], "playlist_id": pid,
        "created": created, "count": ids.len()
    }))
}
