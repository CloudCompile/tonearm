use crate::config::Config;
use crate::store::{Store, StoreError};
use crate::util::now_secs;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;

fn norm(s: Option<&str>) -> String {
    let re = Regex::new(r"[^a-z0-9]+").unwrap();
    re.replace_all(&s.unwrap_or("").to_lowercase(), " ")
        .trim()
        .to_string()
}

fn match_key(artist: Option<&str>, title: Option<&str>) -> (String, String) {
    (norm(artist), norm(title))
}

async fn get_text(url: &str, headers: &[(&str, &str)], timeout: f64) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs_f64(timeout.max(0.1)))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(text)
}

pub async fn jellyfin_items(
    base_url: &str,
    api_key: &str,
    timeout: f64,
) -> Result<Vec<Value>, String> {
    let base = base_url.trim_end_matches('/');
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in 0..100 {
        let url = format!(
            "{base}/Items?IncludeItemTypes=Audio&Recursive=true&Fields=Genres%2CMediaSources%2CPath%2CProviderIds%2CDateCreated&Limit=1000&StartIndex={}",
            page * 1000
        );
        let text = get_text(&url, &[("X-Emby-Token", api_key)], timeout).await?;
        let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let items = data
            .get("Items")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        if items.is_empty() {
            break;
        }
        let mut fresh = 0;
        for it in items {
            let sid = it.get("Id").cloned().unwrap_or(Value::Null);
            let sid_s = sid.as_str().unwrap_or("").to_string();
            if !sid_s.is_empty() && seen.contains(&sid_s) {
                continue;
            }
            if !sid_s.is_empty() {
                seen.insert(sid_s.clone());
            }
            fresh += 1;
            let artists = it
                .get("Artists")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    it.get("AlbumArtist")
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string())
                });
            let duration = it
                .get("RunTimeTicks")
                .and_then(|x| x.as_i64())
                .map(|t| t / 10000);
            out.push(json!({
                "source": "jellyfin", "source_id": sid,
                "title": it.get("Name"), "artist": artists,
                "album": it.get("Album"),
                "genres": it.get("Genres").cloned().unwrap_or_else(|| json!([])),
                "duration_ms": duration,
                "path": it.get("Path"), "raw": it
            }));
        }
        if fresh == 0 {
            break;
        }
    }
    Ok(out)
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?:^|\s){}="([^"]*)""#, regex::escape(name))).unwrap();
    re.captures(tag).map(|c| {
        c[1].replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
    })
}

pub async fn plex_items(base_url: &str, token: &str, timeout: f64) -> Result<Vec<Value>, String> {
    let base = base_url.trim_end_matches('/');
    let xml = get_text(
        &format!("{base}/library/sections"),
        &[("X-Plex-Token", token)],
        timeout,
    )
    .await?;
    let dir_re = Regex::new(r"<Directory\b[^>]*>").unwrap();
    let track_re = Regex::new(r"<Track\b[^>]*>").unwrap();
    let attr_re = Regex::new(r#"(\w+)="([^"]*)""#).unwrap();
    let mut out = Vec::new();
    for sec in dir_re.find_iter(&xml).map(|m| m.as_str()) {
        if xml_attr(sec, "type").as_deref() != Some("artist") {
            continue;
        }
        let Some(key) = xml_attr(sec, "key") else {
            continue;
        };
        let tracks_xml = get_text(
            &format!("{base}/library/sections/{key}/all?type=10"),
            &[("X-Plex-Token", token)],
            timeout,
        )
        .await?;
        for t in track_re.find_iter(&tracks_xml).map(|m| m.as_str()) {
            let raw: serde_json::Map<String, Value> = attr_re
                .captures_iter(t)
                .map(|c| (c[1].to_string(), json!(c[2].replace("&amp;", "&"))))
                .collect();
            out.push(json!({
                "source": "plex",
                "source_id": xml_attr(t, "ratingKey"),
                "title": xml_attr(t, "title"),
                "artist": xml_attr(t, "grandparentTitle").or_else(|| xml_attr(t, "originalTitle")),
                "album": xml_attr(t, "parentTitle"),
                "genres": [],
                "duration_ms": xml_attr(t, "duration").and_then(|s| s.parse::<i64>().ok()),
                "path": null, "raw": Value::Object(raw)
            }));
        }
    }
    Ok(out)
}

pub async fn fetch_all(config: &Config) -> (Vec<Value>, Vec<Value>) {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    if !config.jellyfin_url.is_empty() {
        match jellyfin_items(
            &config.jellyfin_url,
            &config.jellyfin_api_key,
            config.bridge_timeout,
        )
        .await
        {
            Ok(mut r) => rows.append(&mut r),
            Err(e) => errors.push(json!({"source": "jellyfin", "error": e})),
        }
    }
    if !config.plex_url.is_empty() {
        match plex_items(&config.plex_url, &config.plex_token, config.bridge_timeout).await {
            Ok(mut r) => rows.append(&mut r),
            Err(e) => errors.push(json!({"source": "plex", "error": e})),
        }
    }
    (rows, errors)
}

pub fn enrich(store: &Store, rows: &[Value]) -> Result<Value, StoreError> {
    let mut index: HashMap<(String, String), Vec<Value>> = HashMap::new();
    let mut album_index: HashMap<(String, String), Vec<Value>> = HashMap::new();
    for r in rows {
        let title = norm(r.get("title").and_then(|x| x.as_str()));
        if title.is_empty() {
            continue;
        }
        index
            .entry(match_key(
                r.get("artist").and_then(|x| x.as_str()),
                r.get("title").and_then(|x| x.as_str()),
            ))
            .or_default()
            .push(r.clone());
        album_index
            .entry(match_key(
                r.get("album").and_then(|x| x.as_str()),
                r.get("title").and_then(|x| x.as_str()),
            ))
            .or_default()
            .push(r.clone());
    }
    let library = store.library_rows()?;
    let mut matched = 0;
    let mut unmatched = Vec::new();
    for lib in &library {
        let title = norm(lib.get("name").and_then(|x| x.as_str()));
        let mut hit = if !title.is_empty() {
            index.get(&match_key(
                lib.get("artist").and_then(|x| x.as_str()),
                lib.get("name").and_then(|x| x.as_str()),
            ))
        } else {
            None
        };
        if hit.is_none() && !title.is_empty() {
            hit = album_index.get(&match_key(
                lib.get("album").and_then(|x| x.as_str()),
                lib.get("name").and_then(|x| x.as_str()),
            ));
        }
        let Some(hit) = hit else {
            unmatched.push(json!({
                "library_id": lib.get("library_id"), "name": lib.get("name"),
                "artist": lib.get("artist")
            }));
            continue;
        };
        let src = &hit[0];
        if let Some(lid) = lib.get("library_id").and_then(|x| x.as_str()) {
            store.upsert_track_metadata(
                lid,
                src.get("source")
                    .and_then(|x| x.as_str())
                    .unwrap_or("unknown"),
                src.get("source_id").and_then(|x| x.as_str()),
                src.get("genres").unwrap_or(&json!([])),
                src.get("duration_ms").and_then(|x| x.as_i64()),
                src.get("path").and_then(|x| x.as_str()),
                src.get("raw").unwrap_or(&json!({})),
            )?;
            matched += 1;
        }
    }
    let mut sources: Vec<String> = rows
        .iter()
        .filter_map(|r| {
            r.get("source")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    sources.sort();
    sources.dedup();
    Ok(json!({
        "sources": sources, "fetched": rows.len(), "library": library.len(),
        "matched": matched,
        "unmatched": unmatched.iter().take(100).cloned().collect::<Vec<_>>(),
        "unmatched_count": unmatched.len(), "errors": []
    }))
}

pub fn status(store: &Store, config: &Config) -> Result<Value, StoreError> {
    Ok(json!({
        "enabled": true,
        "sources": {"jellyfin": !config.jellyfin_url.is_empty(), "plex": !config.plex_url.is_empty()},
        "enriched": store.track_metadata_count()?
    }))
}

pub fn now() -> f64 {
    now_secs()
}
