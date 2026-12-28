use crate::config::Config;
use crate::music::Music;
use crate::store::{Store, StoreError};
use crate::util::{now_secs, percent_encode};
use crate::webhooks::WebhookEngine;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::Arc;

fn ascii_fold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            other if other.is_ascii() => other,
            _ => ' ',
        })
        .collect()
}

fn norm_name(s: &str) -> String {
    let s = ascii_fold(s);
    let re = Regex::new(r"[^a-z0-9]+").unwrap();
    re.replace_all(&s.to_lowercase(), " ").trim().to_string()
}

fn name_candidates(name: &str) -> Vec<String> {
    let re = Regex::new(r"(?i)\s*(?:&|,|feat\.?|ft\.?|with|x)\s+").unwrap();
    let mut out = Vec::new();
    if !name.trim().is_empty() {
        out.push(name.to_string());
    }
    let parts: Vec<&str> = re.splitn(name, 2).collect();
    if parts.len() > 1 && !parts[0].trim().is_empty() {
        out.push(parts[0].trim().to_string());
    }
    out
}

fn newest_album(albums: &[Value]) -> Option<Value> {
    let mut best: Option<(String, &Value)> = None;
    for a in albums {
        let d = a
            .get("attributes")
            .and_then(|x| x.get("releaseDate"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if d.is_empty() {
            continue;
        }
        if best.as_ref().map(|(bd, _)| d > bd.as_str()).unwrap_or(true) {
            best = Some((d.to_string(), a));
        }
    }
    best.map(|(d, a)| {
        json!({
            "id": a.get("id"), "name": a.get("attributes").and_then(|x| x.get("name")),
            "release_date": d
        })
    })
}

async fn run_pass(
    store: &Store,
    music: &Music,
    config: &Config,
    webhooks: &WebhookEngine,
) -> Value {
    let t0 = now_secs();
    let artists_raw = match music
        .paginated("/v1/me/library/artists?limit=100", true)
        .await
    {
        Ok(v) => v,
        Err(e) => return json!({"ran": false, "reason": e.0}),
    };
    let artists: Vec<Value> = artists_raw.iter().map(Music::item_row).collect();
    let mut summary = json!({
        "ran": true, "artists_seen": artists.len(), "checked": 0,
        "mapped": 0, "unmapped": 0, "new_releases": 0, "auto_added": 0
    });
    let mut budget = config.watcher_max_artists;
    let existing = store.watcher_artists().unwrap_or_default();
    for art in artists {
        if budget == 0 {
            summary["skipped_budget"] = json!(true);
            break;
        }
        if now_secs() - t0 > 90.0 {
            summary["time_budget_exhausted"] = json!(true);
            break;
        }
        let artist_id = art.get("library_id").and_then(|x| x.as_str()).unwrap_or("");
        let name = art.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if artist_id.is_empty() {
            continue;
        }
        let state = existing
            .iter()
            .find(|a| a.get("artist_id").and_then(|x| x.as_str()) == Some(artist_id))
            .cloned();
        let mut catalog_id = state
            .as_ref()
            .and_then(|s| s.get("catalog_artist_id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let need_mapping = catalog_id.is_none();
        if catalog_id.is_none() {
            for cand in name_candidates(name) {
                let path = format!(
                    "/v1/catalog/us/search?term={}&types=artists&limit=5",
                    percent_encode(&cand)
                );
                let Ok(hits) = music.api_music(&path, false).await else {
                    continue;
                };
                let rows = hits
                    .pointer("/results/artists/data")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let want = norm_name(&cand);
                for h in rows {
                    let got = norm_name(
                        h.get("attributes")
                            .and_then(|a| a.get("name"))
                            .and_then(|x| x.as_str())
                            .unwrap_or(""),
                    );
                    if got == want && got == norm_name(name) || got == want && cand != name {
                        if let Some(id) = h.get("id").and_then(|x| x.as_str()) {
                            let cname = h
                                .get("attributes")
                                .and_then(|a| a.get("name"))
                                .and_then(|x| x.as_str());
                            let _ = store.watcher_upsert_artist(
                                artist_id,
                                Some(name),
                                Some(id),
                                cname,
                                None,
                                None,
                                None,
                            );
                            catalog_id = Some(id.to_string());
                            break;
                        }
                    }
                }
                if catalog_id.is_some() {
                    break;
                }
            }
        }
        let Some(cid) = catalog_id else {
            let _ =
                store.watcher_upsert_artist(artist_id, Some(name), None, None, None, None, None);
            summary["unmapped"] = json!(summary["unmapped"].as_i64().unwrap_or(0) + 1);
            if need_mapping {
                budget = budget.saturating_sub(1);
                summary["checked"] = json!(summary["checked"].as_i64().unwrap_or(0) + 1);
            }
            continue;
        };
        summary["mapped"] = json!(summary["mapped"].as_i64().unwrap_or(0) + 1);
        let albums_path = format!("/v1/catalog/us/artists/{cid}/albums?limit=10");
        let albums = match music.api_music(&albums_path, false).await {
            Ok(v) => v
                .get("data")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let Some(fresh) = newest_album(&albums) else {
            budget = budget.saturating_sub(1);
            summary["checked"] = json!(summary["checked"].as_i64().unwrap_or(0) + 1);
            continue;
        };
        budget = budget.saturating_sub(1);
        summary["checked"] = json!(summary["checked"].as_i64().unwrap_or(0) + 1);
        let prev = state
            .as_ref()
            .and_then(|s| s.get("last_album_id"))
            .and_then(|x| x.as_str());
        if prev.is_none() {
            let _ = store.watcher_upsert_artist(
                artist_id,
                Some(name),
                Some(&cid),
                state
                    .as_ref()
                    .and_then(|s| s.get("catalog_artist_name"))
                    .and_then(|x| x.as_str()),
                fresh.get("id").and_then(|x| x.as_str()),
                fresh.get("name").and_then(|x| x.as_str()),
                fresh.get("release_date").and_then(|x| x.as_str()),
            );
            continue;
        }
        if prev == fresh.get("id").and_then(|x| x.as_str()) {
            continue;
        }
        let old_date = state
            .as_ref()
            .and_then(|s| s.get("last_release_date"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let new_date = fresh
            .get("release_date")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if new_date > old_date {
            let mut payload = json!({
                "artist_id": artist_id, "artist": name, "catalog_artist_id": cid,
                "album_id": fresh.get("id"), "album": fresh.get("name"),
                "release_date": new_date,
                "previous": {
                    "album_id": state.as_ref().and_then(|s| s.get("last_album_id")),
                    "album": state.as_ref().and_then(|s| s.get("last_album_name")),
                    "release_date": state.as_ref().and_then(|s| s.get("last_release_date"))
                }
            });
            if !config.watcher_auto_playlist.is_empty() && config.enable_writes {
                match auto_add(
                    music,
                    config,
                    fresh.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                )
                .await
                {
                    Ok(pid) => {
                        payload["auto_added_to"] = json!(pid);
                        summary["auto_added"] =
                            json!(summary["auto_added"].as_i64().unwrap_or(0) + 1);
                    }
                    Err(e) => {
                        payload["auto_add_error"] = json!(e.0.chars().take(200).collect::<String>())
                    }
                }
            } else if !config.watcher_auto_playlist.is_empty() {
                payload["auto_add_skipped"] = json!("TONEARM_ENABLE_WRITES is off");
            }
            webhooks.emit("release.found", payload);
            summary["new_releases"] = json!(summary["new_releases"].as_i64().unwrap_or(0) + 1);
        }
        let _ = store.watcher_upsert_artist(
            artist_id,
            Some(name),
            Some(&cid),
            state
                .as_ref()
                .and_then(|s| s.get("catalog_artist_name"))
                .and_then(|x| x.as_str()),
            fresh.get("id").and_then(|x| x.as_str()),
            fresh.get("name").and_then(|x| x.as_str()),
            Some(new_date),
        );
    }
    summary["seconds"] = json!((now_secs() - t0 * 1.0).max(0.0) * 0.0 + (now_secs() - t0));
    summary["seconds"] = json!((now_secs() - t0).max(0.0));
    summary["completed_at"] = json!(now_secs());
    let _ = store.set_cursor("watcher.pass", &summary);
    summary
}

async fn auto_add(
    music: &Music,
    config: &Config,
    album_id: &str,
) -> Result<String, crate::browser::BrowserError> {
    let mut pid = music
        .find_library_playlist(&config.watcher_auto_playlist, false)
        .await?;
    if pid.is_none() {
        pid = Some(
            music
                .playlist_create(
                    &config.watcher_auto_playlist,
                    "new releases (tonearm watcher)",
                )
                .await?,
        );
    }
    let pid = pid.unwrap();
    let tracks = music
        .paginated(
            &format!("/v1/catalog/us/albums/{album_id}/tracks?limit=100"),
            true,
        )
        .await?;
    let ids: Vec<String> = tracks
        .iter()
        .filter_map(|t| {
            Music::song_row(t)
                .get("id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
        .take(100)
        .collect();
    if !ids.is_empty() {
        music.playlist_add_tracks(&pid, &ids).await?;
    }
    Ok(pid)
}

pub async fn refresh(
    store: &Store,
    music: &Music,
    config: &Config,
    webhooks: &WebhookEngine,
) -> Result<Value, String> {
    if !config.watcher_enabled {
        return Err("watcher_disabled".into());
    }
    Ok(run_pass(store, music, config, webhooks).await)
}

pub fn info(store: &Store, config: &Config) -> Result<Value, StoreError> {
    let artists = store.watcher_artists()?;
    let mapped = artists
        .iter()
        .filter(|a| {
            a.get("catalog_artist_id")
                .and_then(|x| x.as_str())
                .is_some()
        })
        .count();
    let last = store.get_cursor("watcher.pass")?.unwrap_or(json!({}));
    Ok(json!({
        "enabled": config.watcher_enabled,
        "interval": config.watcher_interval,
        "max_artists_per_pass": config.watcher_max_artists,
        "auto_playlist": if config.watcher_auto_playlist.is_empty() { Value::Null } else { json!(config.watcher_auto_playlist) },
        "auto_add_active": !config.watcher_auto_playlist.is_empty() && config.enable_writes,
        "watched": artists.len(), "mapped": mapped, "unmapped": artists.len() - mapped,
        "artists": artists,
        "last_pass": if last.as_object().map(|m| m.is_empty()).unwrap_or(true) { Value::Null } else { last }
    }))
}

pub type SharedWatcher = Arc<()>;
