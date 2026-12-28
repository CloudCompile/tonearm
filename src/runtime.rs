use crate::smartlists;
use crate::state::AppState;
use crate::util::{iso_now, now_secs};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

pub fn start(state: Arc<AppState>) {
    if state.store.enabled {
        if let Err(e) = state.store.start() {
            eprintln!("store failed to start (continuing without it): {e:?}");
        }
    }
    state.webhooks.start();
    start_snapshot_refresher(Arc::clone(&state));
    start_watchdog(Arc::clone(&state));
    if state.store.enabled {
        start_history_writer(Arc::clone(&state));
        start_snapshot_scheduler(Arc::clone(&state));
    }
    if state.config.export_interval > 0 {
        start_export_scheduler(Arc::clone(&state));
    }
    if state.config.digest_interval > 0 && state.config.webhooks_enabled {
        start_digest_scheduler(Arc::clone(&state));
    }
    if state.config.watcher_enabled
        && (state.config.webhooks_enabled
            || (!state.config.watcher_auto_playlist.is_empty() && state.config.enable_writes))
    {
        state.watcher_running.store(true, Ordering::SeqCst);
        start_watcher_scheduler(Arc::clone(&state));
    }
    if state.config.smartlist_interval > 0 && state.store.enabled {
        start_smartlist_scheduler(Arc::clone(&state));
    }
    if state.config.webhooks_enabled {
        start_stream_watcher(Arc::clone(&state));
    }
    if state.config.party_enabled && state.store.enabled {
        start_party_steerer(Arc::clone(&state));
    }
}

fn start_snapshot_refresher(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            match state.music.snapshot().await {
                Ok(snap) if !snap.is_null() => state.remember_stream(&snap),
                _ => {}
            }
        }
    });
}

fn start_watchdog(state: Arc<AppState>) {
    if !state.config.watchdog || state.config.mock_enabled {
        return;
    }
    let interval = state.config.watchdog_interval;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            state.browser.watchdog_tick().await;
        }
    });
}

fn start_history_writer(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut seq = 0i64;
        let mut current: Option<String> = None;
        let mut playing: Option<bool> = None;
        let mut pending: Option<(String, f64)> = None;
        let mut hooked = false;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if !hooked {
                if state.music.install_stream_hook().await.is_ok() {
                    hooked = true;
                } else {
                    continue;
                }
            }
            let entries = match state.music.drain_stream(seq).await {
                Ok(e) => e,
                Err(_) => continue,
            };
            for e in entries {
                seq = seq.max(e.get("seq").and_then(|x| x.as_i64()).unwrap_or(0));
                let key = e
                    .get("id")
                    .and_then(|x| x.as_str())
                    .or_else(|| e.get("title").and_then(|x| x.as_str()))
                    .map(|s| s.to_string());
                let Some(key) = key else { continue };
                let is_playing = e.get("isPlaying").and_then(|x| x.as_bool()).unwrap_or(true);
                let elapsed = e.get("elapsedMs").and_then(|x| x.as_i64()).unwrap_or(0);
                let started_at = e
                    .get("ts")
                    .and_then(|x| x.as_f64())
                    .map(|t| t / 1000.0)
                    .unwrap_or_else(now_secs);
                let was_playing = playing;
                playing = Some(is_playing);
                if !is_playing {
                    pending = None;
                    continue;
                }
                let title = e.get("title").and_then(|x| x.as_str());
                let artist = e.get("artist").and_then(|x| x.as_str());
                let album = e.get("album").and_then(|x| x.as_str());
                let art = e.get("artworkUrl").and_then(|x| x.as_str());
                let dur = e.get("durationMs").and_then(|x| x.as_i64());
                if current.as_deref() != Some(key.as_str()) || was_playing == Some(false) {
                    current = Some(key.clone());
                    if elapsed > 0 {
                        pending = None;
                        let _ = state
                            .store
                            .record_play(&key, title, artist, album, art, dur, started_at);
                    } else {
                        pending = Some((key.clone(), started_at));
                    }
                } else if let Some((pk, pstart)) = &pending {
                    if pk == &key && elapsed > 0 {
                        let _ = state
                            .store
                            .record_play(&key, title, artist, album, art, dur, *pstart);
                        pending = None;
                    }
                }
            }
            if state.config.store_history_max > 0 {
                let _ = state.store.trim_plays(state.config.store_history_max);
            }
        }
    });
}

fn start_snapshot_scheduler(state: Arc<AppState>) {
    let interval = state.config.store_sync_interval;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        loop {
            if state
                .browser
                .health()
                .get("last_ok")
                .and_then(|x| x.as_bool())
                != Some(false)
            {
                if let Ok(rows) = state
                    .music
                    .paginated("/v1/me/library/songs?limit=100", true)
                    .await
                {
                    let normalized: Vec<Value> =
                        rows.iter().map(crate::music::Music::item_row).collect();
                    for chunk in normalized.chunks(500) {
                        let _ = state.store.upsert_library_rows(chunk);
                    }
                    let _ = state.store.set_cursor(
                        "library.walk",
                        &json!({
                            "ran": true, "rows": normalized.len(),
                            "completed_at": now_secs()
                        }),
                    );
                }
            }
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    });
}

fn start_export_scheduler(state: Arc<AppState>) {
    let interval = state.config.export_interval;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let Ok(payload) = state.music.export_library(100000).await else {
                continue;
            };
            let dir = state.config.export_dir();
            let _ = std::fs::create_dir_all(&dir);
            let name = format!("export-{}.json", chrono_like_name());
            let path = dir.join(&name);
            let tmp = dir.join(format!("{name}.tmp"));
            if std::fs::write(&tmp, payload.to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
            prune_exports(&dir, state.config.export_keep);
            if state.store.enabled {
                let _ = state.store.set_cursor(
                    "export.last_run",
                    &json!({"ran": true, "file": name, "songs": payload["song_count"], "playlists": payload["playlist_count"]}),
                );
            }
        }
    });
}

fn chrono_like_name() -> String {
    crate::util::format_iso(now_secs())
        .replace(['-', ':'], "")
        .replace('T', "-")
        .trim_end_matches('Z')
        .to_string()
}

fn prune_exports(dir: &std::path::Path, keep: usize) {
    if keep == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("export-") && n.ends_with(".json")
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    if files.len() > keep {
        for f in &files[..files.len() - keep] {
            let _ = std::fs::remove_file(f);
        }
    }
}

fn start_digest_scheduler(state: Arc<AppState>) {
    let interval = state.config.digest_interval;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if let Ok(rows) = state
                .music
                .paginated("/v1/me/library/songs?limit=100", false)
                .await
            {
                let payload = build_digest(&rows);
                state.webhooks.emit("sweep.digest", payload);
            }
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    });
}

fn build_digest(rows: &[Value]) -> Value {
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for r in rows {
        let attrs = r.get("attributes").cloned().unwrap_or(json!({}));
        let key = if let Some(cid) = attrs
            .pointer("/playParams/catalogId")
            .and_then(|x| x.as_str())
        {
            format!("cat:{cid}")
        } else {
            format!(
                "nd:{}|{}|{}",
                attrs
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
                attrs
                    .get("artistName")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
                attrs
                    .get("durationInMillis")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0)
            )
        };
        if let Some((_, v)) = groups.iter_mut().find(|(k, _)| *k == key) {
            v.push(r.clone());
        } else {
            groups.push((key, vec![r.clone()]));
        }
    }
    let dupes: Vec<Vec<Value>> = groups
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(_, v)| v.iter().map(crate::music::Music::item_row).collect())
        .collect();
    let removable: usize = dupes.iter().map(|g| g.len() - 1).sum();
    let mut never = Vec::new();
    for r in rows {
        let a = r.get("attributes").cloned().unwrap_or(json!({}));
        let plays = a.get("playCount").and_then(|x| x.as_i64());
        if plays.is_none() || plays == Some(0) {
            let mut row = crate::music::Music::song_row(r);
            row["play_count"] = json!(plays);
            never.push(row);
        }
    }
    let available = never.iter().any(|x| !x["play_count"].is_null());
    json!({
        "generated_at": iso_now(), "library_size": rows.len(),
        "duplicate_groups": dupes.len(), "removable_rows": removable,
        "never_played": never.len(), "play_count_available": available,
        "sample_duplicates": dupes.iter().take(5).cloned().collect::<Vec<_>>(),
        "sample_never_played": never.iter().take(10).cloned().collect::<Vec<_>>()
    })
}

fn start_watcher_scheduler(state: Arc<AppState>) {
    let interval = state.config.watcher_interval;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(interval.min(60))).await;
            let _ =
                crate::watcher::refresh(&state.store, &state.music, &state.config, &state.webhooks)
                    .await;
            if interval > 60 {
                tokio::time::sleep(Duration::from_secs(interval - 60)).await;
            }
        }
    });
}

fn start_smartlist_scheduler(state: Arc<AppState>) {
    let interval = state.config.smartlist_interval;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let Ok(lists) = state.store.smartlist_rows() else {
                continue;
            };
            for mut sl in lists {
                let Ok(rows) = state.store.library_rows() else {
                    continue;
                };
                let lp = state.store.last_played_index().unwrap_or_default();
                let matched = match smartlists::evaluate(&rows, &sl["rules"], &lp, now_secs()) {
                    Ok(v) => smartlists::sort_rows(v, sl.get("sort").and_then(|x| x.as_str())),
                    Err(_) => continue,
                };
                let mut fields = serde_json::Map::new();
                fields.insert("last_eval".into(), json!(now_secs()));
                fields.insert("last_count".into(), json!(matched.len()));
                let _ = state
                    .store
                    .smartlist_update(sl["id"].as_str().unwrap_or(""), &fields);
                let refresh = sl.get("refresh_s").and_then(|x| x.as_i64()).unwrap_or(0);
                let last_sync = sl.get("last_sync").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if state.config.enable_writes
                    && refresh > 0
                    && now_secs() - last_sync >= refresh as f64
                {
                    if let Some(obj) = sl.as_object_mut() {
                        obj.insert("last_eval".into(), json!(now_secs()));
                    }
                    let _ = smartlists::materialize_list(
                        &state.config,
                        &state.store,
                        &state.music,
                        &sl,
                    )
                    .await;
                }
            }
        }
    });
}

fn start_stream_watcher(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut seq = 0i64;
        let mut current: Option<String> = None;
        let mut playing: Option<bool> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Ok(entries) = state.music.drain_stream(seq).await else {
                continue;
            };
            for e in entries {
                seq = seq.max(e.get("seq").and_then(|x| x.as_i64()).unwrap_or(0));
                let id = e.get("id").and_then(|x| x.as_str()).map(|s| s.to_string());
                let now_playing = e
                    .get("isPlaying")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                if let (Some(prev), Some(cur)) = (&current, &id) {
                    if prev != cur && now_playing {
                        state.webhooks.emit("track.change", e.clone());
                    }
                }
                if let (Some(prev), Some(_cur)) = (playing, id.clone()) {
                    if prev && !now_playing {
                        state.webhooks.emit("playback.paused", e.clone());
                    } else if !prev && now_playing {
                        state.webhooks.emit("playback.resumed", e.clone());
                    }
                }
                current = id;
                playing = Some(now_playing);
            }
        }
    });
}

fn start_party_steerer(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Ok(Some(party)) = state.store.party_active() else {
                continue;
            };
            let Ok(now) = state.music.now_playing_async().await else {
                continue;
            };
            let track_id = now
                .get("id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let party_id = party["id"].as_str().unwrap_or("");
            let current_track = party.get("current_track_id").and_then(|x| x.as_str());
            if let Some(tid) = &track_id {
                if current_track != Some(tid.as_str()) {
                    let _ = state.store.party_track_changed(party_id, tid);
                }
            }
            if !now
                .get("isPlaying")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
            {
                continue;
            }
            let duration = now.get("durationMs").and_then(|x| x.as_i64());
            let elapsed = now.get("elapsedMs").and_then(|x| x.as_i64());
            if duration.is_none()
                || elapsed.is_none()
                || duration.unwrap() - elapsed.unwrap() > 20_000
            {
                continue;
            }
            let Ok(queue) = state.music.queue().await else {
                continue;
            };
            if queue.iter().any(|item| {
                item.get("id")
                    .and_then(|x| x.as_str())
                    .map(|id| Some(id) != track_id.as_deref())
                    .unwrap_or(false)
            }) {
                continue;
            }
            let Ok(Some(scheduled)) = state.store.party_schedule_next(party_id) else {
                continue;
            };
            let cid = scheduled["catalog_id"].as_str().unwrap_or("").to_string();
            if let Err(_e) = state.music.queue_add(&cid, true).await {
                let _ = state
                    .store
                    .party_unschedule(scheduled["suggestion_id"].as_str().unwrap_or(""));
            }
        }
    });
}
