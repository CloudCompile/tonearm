use crate::error::ApiError;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now_millis() -> i64 {
    (now_secs() * 1000.0) as i64
}

pub fn qs(q: &HashMap<String, String>, key: &str) -> Option<String> {
    q.get(key).cloned()
}

pub fn qs_str(q: &HashMap<String, String>, key: &str, default: &str) -> String {
    q.get(key).cloned().unwrap_or_else(|| default.to_string())
}

pub fn qs_i64(q: &HashMap<String, String>, key: &str, default: i64) -> Result<i64, ApiError> {
    match q.get(key) {
        None => Ok(default),
        Some(v) if v.is_empty() => Ok(default),
        Some(v) => v
            .parse::<i64>()
            .map_err(|_| ApiError::bad_request(format!("{key}: expected an integer"))),
    }
}

pub fn qs_f64(q: &HashMap<String, String>, key: &str, default: f64) -> Result<f64, ApiError> {
    match q.get(key) {
        None => Ok(default),
        Some(v) if v.is_empty() => Ok(default),
        Some(v) => v
            .parse::<f64>()
            .map_err(|_| ApiError::bad_request(format!("{key}: expected a number"))),
    }
}

pub fn qs_bool(q: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match q.get(key).map(|s| s.to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

pub fn parse_json_body(body: &[u8]) -> Result<Value, ApiError> {
    if body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("body must be JSON"))
}

pub fn parse_json_body_or_object(body: &[u8]) -> Result<Map<String, Value>, ApiError> {
    let v = parse_json_body(body)?;
    match v {
        Value::Object(m) => Ok(m),
        Value::Null => Ok(Map::new()),
        _ => Err(ApiError::bad_request("body must be a JSON object")),
    }
}

pub fn parse_id_list(body: &[u8], field: &str) -> Result<Vec<String>, ApiError> {
    let v = parse_json_body(body)?;
    match v {
        Value::Array(arr) => Ok(arr
            .into_iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect()),
        Value::Object(m) => {
            if let Some(arr) = m.get(field) {
                if let Some(a) = arr.as_array() {
                    return Ok(a
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect());
                }
            }
            Err(ApiError::bad_request(format!("{field} is required")))
        }
        _ => Err(ApiError::bad_request(format!("{field} is required"))),
    }
}

pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in entries {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

pub fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key)
}

pub fn get_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

pub fn get_i64(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_f64().map(|f| f as i64))
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    })
}

pub fn get_bool(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(|x| x.as_bool())
}

pub fn iso_now() -> String {
    format_iso(now_secs())
}

pub fn format_iso(ts: f64) -> String {
    let secs = ts as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn parse_when(v: &Value) -> Result<f64, String> {
    if let Some(n) = v.as_f64() {
        return Ok(n);
    }
    let s = v.as_str().unwrap_or("").to_string();
    if let Ok(n) = s.parse::<f64>() {
        return Ok(n);
    }
    if s.len() < 10 {
        return Err(format!(
            "date values must be YYYY-MM-DD or epoch seconds, got {v:?}"
        ));
    }
    let parts: Vec<i64> = s[..10].split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() != 3 {
        return Err(format!(
            "date values must be YYYY-MM-DD or epoch seconds, got {v:?}"
        ));
    }
    let days = days_from_civil(parts[0], parts[1], parts[2]);
    let base = days as f64 * 86400.0;
    if !s.contains('T') && s.len() <= 10 {
        return Ok(base + 86399.0);
    }
    let time_part = &s[11..s.len().min(19)];
    let tp: Vec<i64> = time_part
        .split(':')
        .filter_map(|p| p.parse().ok())
        .collect();
    if tp.len() == 3 {
        Ok(base + tp[0] as f64 * 3600.0 + tp[1] as f64 * 60.0 + tp[2] as f64)
    } else {
        Ok(base + 86399.0)
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn percent_encode(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty() && s != "0" && s != "false",
        Some(Value::Null) | None => false,
        _ => true,
    }
}

pub fn json_or_null(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

pub fn canonical_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".to_string())
}

pub fn redact_state_snapshot() -> Value {
    json!({
        "isPlaying": false, "state": 0, "title": null, "artist": null,
        "album": null, "id": null, "durationMs": null, "elapsedMs": null,
        "progress": null, "volume": null, "shuffle": null, "repeat": null,
        "artworkUrl": null
    })
}
