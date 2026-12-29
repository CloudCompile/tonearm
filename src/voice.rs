use crate::music::Music;
use regex::Regex;
use serde_json::{json, Value};

fn norm(text: &str) -> String {
    let t = text.trim().to_lowercase();
    let collapsed = Regex::new(r"\s+").unwrap().replace_all(&t, " ");
    collapsed.trim_end_matches(['.', '!', '?']).to_string()
}

pub fn parse(text: &str) -> Value {
    let raw = text.trim();
    let t = norm(raw);
    if t.is_empty() {
        return json!({"intent": "unmatched", "text": raw});
    }
    let transport = |cmd: &str| json!({"intent": "transport", "command": cmd});
    match t.as_str() {
        "pause" | "stop" => return transport("pause"),
        "resume" | "play" => return transport("play"),
        "toggle" => return transport("toggle"),
        "next" | "skip" | "skip song" => return transport("next"),
        "previous" | "back" | "go back" => return transport("previous"),
        _ => {}
    }
    let re_shuffle = Regex::new(r"^(?:shuffle|shuffle\s+(?P<mode>on|off))$").unwrap();
    if let Some(m) = re_shuffle.captures(&t) {
        let mode = m.name("mode").map(|x| x.as_str()).unwrap_or("on");
        return json!({"intent": "shuffle", "mode": if mode == "off" { "off" } else { "on" }});
    }
    let re_repeat =
        Regex::new(r"^(?:repeat|repeat\s+(?P<mode>off|one|all|song|playlist))$").unwrap();
    if let Some(m) = re_repeat.captures(&t) {
        let mode = m.name("mode").map(|x| x.as_str()).unwrap_or("all");
        let value = match mode {
            "off" => 0,
            "one" | "song" => 1,
            _ => 2,
        };
        return json!({"intent": "repeat", "mode": value});
    }
    let re_volume =
        Regex::new(r"^(?:set\s+)?(?:the\s+)?volume\s+(?:to\s+)?(?P<v>\d{1,3})\s*%?$").unwrap();
    if let Some(m) = re_volume.captures(&t) {
        let pct: i64 = m["v"].parse().unwrap_or(0).clamp(0, 100);
        return json!({"intent": "volume", "value": ((pct as f64 / 100.0) * 100.0).round() / 100.0});
    }
    let re_play = Regex::new(r"^(?:hey\s+tonearm[,\s]+)?(?:please\s+)?(?:play|put\s+on|listen\s+to|start)\s+(?:some\s+|the\s+)?(?P<rest>.+?)\s*$").unwrap();
    if let Some(m) = re_play.captures(&t) {
        let mut rest = m["rest"].trim().to_string();
        let mut kind = "songs".to_string();
        let re_type = Regex::new(r"^(?P<type>song|track|tune|album|record|lp|artist|band|singer|playlist|mix)\s+(?:called\s+|named\s+)?(?P<what>.+?)\s*$").unwrap();
        if let Some(tm) = re_type.captures(&rest) {
            kind = match &tm["type"] {
                "album" | "record" | "lp" => "albums",
                "artist" | "band" | "singer" => "artists",
                "playlist" | "mix" => "playlists",
                _ => "songs",
            }
            .to_string();
            rest = tm["what"].trim().to_string();
        }
        let mut artist: Option<String> = None;
        let re_by = Regex::new(r"^(?P<what>.+?)\s+by\s+(?P<artist>.+?)\s*$").unwrap();
        if let Some(bm) = re_by.captures(&rest) {
            let next_rest = bm["what"].trim().to_string();
            let next_artist = bm["artist"].trim().to_string();
            rest = next_rest;
            artist = Some(next_artist);
        }
        if rest.is_empty() {
            return json!({"intent": "unmatched", "text": raw});
        }
        return json!({"intent": "play_query", "query": rest, "type": kind, "artist": artist});
    }
    json!({"intent": "unmatched", "text": raw})
}

async fn search(
    music: &Music,
    term: &str,
    types: &str,
    limit: usize,
) -> Result<Value, crate::browser::BrowserError> {
    let data = music
        .api_music(
            &format!(
                "/v1/catalog/us/search?term={}&types={types}&limit={limit}",
                crate::util::percent_encode(term)
            ),
            false,
        )
        .await?;
    let mut out = serde_json::Map::new();
    if let Some(results) = data.get("results").and_then(|x| x.as_object()) {
        for (kind, group) in results {
            let rows: Vec<Value> = group
                .get("data")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Music::item_row).collect())
                .unwrap_or_default();
            out.insert(kind.clone(), json!(rows));
        }
    }
    Ok(Value::Object(out))
}

fn pick(results: &Value, kind: &str, artist: Option<&str>) -> Option<Value> {
    let rows = results.get(kind).and_then(|x| x.as_array())?;
    if rows.is_empty() {
        return None;
    }
    if let Some(want) = artist {
        let want = want.to_lowercase();
        let filtered: Vec<Value> = rows
            .iter()
            .filter(|r| {
                r.get("artist")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&want)
                    || r.get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&want)
            })
            .cloned()
            .collect();
        if !filtered.is_empty() {
            return filtered.into_iter().next();
        }
    }
    rows.first().cloned()
}

pub async fn resolve(
    music: &Music,
    text: &str,
    execute: bool,
) -> Result<Value, crate::browser::BrowserError> {
    let intent = parse(text);
    let kind = intent["intent"].as_str().unwrap_or("unmatched").to_string();
    let mut out = json!({
        "text": text, "intent": kind, "executed": false,
        "action": null, "result": null, "error": null
    });
    match kind.as_str() {
        "transport" => {
            let cmd = intent["command"].as_str().unwrap_or("play").to_string();
            out["action"] = json!({"type": "transport", "command": cmd});
            if execute {
                if let Err(e) = music.playback_command(&cmd).await {
                    out["error"] = json!(e.0);
                    return Ok(out);
                }
                out["executed"] = json!(true);
            }
            out["result"] = json!({"command": cmd});
        }
        "shuffle" => {
            let mode = intent["mode"].as_str().unwrap_or("on");
            out["action"] = json!({"type": "shuffle", "mode": mode});
            if execute {
                if let Err(e) = music.set_playback_property("shuffle", &json!(mode)).await {
                    out["error"] = json!(e.0);
                    return Ok(out);
                }
                out["executed"] = json!(true);
            }
            out["result"] = json!({"shuffle": mode});
        }
        "repeat" => {
            let mode = intent["mode"].as_i64().unwrap_or(0);
            out["action"] = json!({"type": "repeat", "mode": mode});
            if execute {
                if let Err(e) = music.set_playback_property("repeat", &json!(mode)).await {
                    out["error"] = json!(e.0);
                    return Ok(out);
                }
                out["executed"] = json!(true);
            }
            out["result"] = json!({"repeat": mode});
        }
        "volume" => {
            let value = intent["value"].as_f64().unwrap_or(0.0);
            out["action"] = json!({"type": "volume", "value": value});
            if execute {
                if let Err(e) = music.set_playback_property("volume", &json!(value)).await {
                    out["error"] = json!(e.0);
                    return Ok(out);
                }
                out["executed"] = json!(true);
            }
            out["result"] = json!({"volume": value});
        }
        "play_query" => {
            let query = intent["query"].as_str().unwrap_or("");
            let artist = intent["artist"].as_str();
            let mut want = intent["type"].as_str().unwrap_or("songs").to_string();
            let mut results = match search(music, query, &want, 10).await {
                Ok(v) => v,
                Err(e) => {
                    out["error"] = json!(e.0);
                    return Ok(out);
                }
            };
            let mut picked = pick(&results, &want, artist);
            if picked.is_none() && want != "songs" {
                results = match search(music, query, "songs", 10).await {
                    Ok(v) => v,
                    Err(e) => {
                        out["error"] = json!(e.0);
                        return Ok(out);
                    }
                };
                picked = pick(&results, "songs", artist);
                if picked.is_some() {
                    want = "songs".into();
                }
            }
            let Some(picked) = picked else {
                out["error"] = json!(format!("no {want} matched {query:?}"));
                out["result"] = json!({"query": query, "type": want, "matches": []});
                return Ok(out);
            };
            out["result"] = json!({
                "query": query, "type": want,
                "matches": results.get(&want).and_then(|x| x.as_array()).map(|a| a.iter().take(5).cloned().collect::<Vec<_>>()).unwrap_or_default(),
                "picked": picked
            });
            match want.as_str() {
                "songs" => {
                    let Some(pid) = picked.get("id").and_then(|x| x.as_str()) else {
                        out["error"] = json!("matched song has no id");
                        return Ok(out);
                    };
                    out["action"] = json!({"type": "play_song", "id": pid});
                    if execute {
                        if let Err(e) = music.play_song(pid).await {
                            out["error"] = json!(e.0);
                            return Ok(out);
                        }
                        out["executed"] = json!(true);
                    }
                }
                "albums" | "playlists" => {
                    let singular = if want == "albums" {
                        "album"
                    } else {
                        "playlist"
                    };
                    let Some(pid) = picked.get("id").and_then(|x| x.as_str()) else {
                        out["error"] = json!(format!("matched {singular} has no id"));
                        return Ok(out);
                    };
                    out["action"] = json!({"type": "play_collection", "kind": singular, "id": pid});
                    if execute {
                        if let Err(e) = music.play_collection(singular, pid).await {
                            out["error"] = json!(e.0);
                            return Ok(out);
                        }
                        out["executed"] = json!(true);
                    }
                }
                _ => {
                    let artist_name = picked.get("name").and_then(|x| x.as_str()).unwrap_or(query);
                    let songs = match search(music, artist_name, "songs", 10).await {
                        Ok(v) => v,
                        Err(e) => {
                            out["error"] = json!(e.0);
                            return Ok(out);
                        }
                    };
                    let Some(song) = pick(&songs, "songs", Some(artist_name)) else {
                        out["error"] = json!(format!("no songs found for artist {artist_name:?}"));
                        return Ok(out);
                    };
                    out["result"]["picked_song"] = song.clone();
                    let Some(sid) = song.get("id").and_then(|x| x.as_str()) else {
                        out["error"] = json!("matched song has no id");
                        return Ok(out);
                    };
                    out["action"] = json!({"type": "play_song", "id": sid});
                    if execute {
                        if let Err(e) = music.play_song(sid).await {
                            out["error"] = json!(e.0);
                            return Ok(out);
                        }
                        out["executed"] = json!(true);
                    }
                }
            }
        }
        _ => {
            out["error"] = json!("could not map utterance to an action");
        }
    }
    Ok(out)
}
