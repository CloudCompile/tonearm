use crate::util::{now_millis, now_secs};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

const ARTISTS: [&str; 6] = [
    "Mock Artist 1",
    "Mock Artist 2",
    "Mock Artist 3",
    "Mock Artist 4",
    "Mock Artist 5",
    "Mock Artist 6",
];
const ALBUM_TITLES: [&str; 6] = [
    "Synth Sessions",
    "Plastic Fields",
    "Night Bus",
    "Glass Arcade",
    "Slow Neon",
    "Paper Static",
];
const SONG_WORDS: [&str; 14] = [
    "Signal",
    "Vapor",
    "Meridian",
    "Copper",
    "Lantern",
    "Drift",
    "Parallax",
    "Fountain",
    "Cinder",
    "Harbor",
    "Golden Hour",
    "Static Bloom",
    "Long Division",
    "Winter Index",
];
const LYRIC_LINES: [&str; 6] = [
    "we tune the instruments of the night",
    "a city drawn in carbon paper",
    "hold the note until the room agrees",
    "every streetlamp is a slow metronome",
    "the chorus is a door left open",
    "count the bridges, forget the names",
];

#[derive(Clone, Debug)]
pub struct MockError(pub String);

#[derive(Default)]
struct PlayState {
    queue: Vec<Value>,
    qi: usize,
    is_playing: bool,
    volume: f64,
    shuffle: String,
    repeat: i64,
    track_started: Option<Instant>,
    frozen_ms: i64,
}

struct State {
    songs: Vec<Value>,
    albums: Vec<Value>,
    artists: Vec<Value>,
    playlists: Vec<Value>,
    ratings: HashMap<String, i64>,
    favorites: HashSet<String>,
    player: PlayState,
    events: Vec<Value>,
    seq: i64,
    by_library_id: HashMap<String, Value>,
    by_catalog_id: HashMap<String, Value>,
}

pub struct MockKit {
    state: Mutex<State>,
    boot: f64,
}

impl Default for MockKit {
    fn default() -> Self {
        Self::new()
    }
}

fn catalog_raw(song: &Value) -> Value {
    let mut s = song.clone();
    s["type"] = json!("songs");
    if let Some(cid) = song
        .get("attributes")
        .and_then(|a| a.get("playParams"))
        .and_then(|p| p.get("catalogId"))
        .and_then(|x| x.as_str())
    {
        s["id"] = json!(cid);
    }
    s
}

fn mk_id(kind: &str, n: usize) -> String {
    match kind {
        "song" => format!("m.s{n}"),
        "album" => format!("m.al{n}"),
        "artist" => format!("m.ar{n}"),
        "playlist" => format!("m.pl{n}"),
        "video" => format!("m.mv{n}"),
        _ => format!("m.x{n}"),
    }
}

fn attrs(kind: &str, name: &str) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("name".into(), json!(name));
    match kind {
        "library-songs" | "songs" => {
            m.insert("artistName".into(), Value::Null);
            m.insert("albumName".into(), Value::Null);
            m.insert("durationInMillis".into(), Value::Null);
            m.insert("genreNames".into(), json!(["Mock"]));
            m.insert("trackNumber".into(), Value::Null);
            m.insert("releaseDate".into(), json!("2026-01-01"));
            m.insert(
                "playParams".into(),
                json!({"id": null, "kind": "song", "catalogId": null}),
            );
        }
        "library-albums" | "albums" => {
            m.insert("artistName".into(), Value::Null);
            m.insert("trackCount".into(), Value::Null);
            m.insert("genreNames".into(), json!(["Mock"]));
            m.insert("releaseDate".into(), json!("2026-01-01"));
        }
        "library-artists" | "artists" => {
            m.insert("genreNames".into(), json!(["Mock"]));
        }
        "library-playlists" | "playlists" => {
            m.insert("trackCount".into(), Value::Null);
            m.insert("playlistType".into(), json!("USER"));
        }
        _ => {}
    }
    m
}

impl MockKit {
    pub fn new() -> Self {
        let mut rng = StdRng::seed_from_u64(0xA4D);
        let mut st = State {
            songs: Vec::new(),
            albums: Vec::new(),
            artists: Vec::new(),
            playlists: Vec::new(),
            ratings: HashMap::new(),
            favorites: HashSet::new(),
            player: PlayState {
                queue: Vec::new(),
                qi: 0,
                is_playing: true,
                volume: 0.7,
                shuffle: "off".into(),
                repeat: 0,
                track_started: Some(Instant::now()),
                frozen_ms: 0,
            },
            events: Vec::new(),
            seq: 0,
            by_library_id: HashMap::new(),
            by_catalog_id: HashMap::new(),
        };
        let mut cid = 6_400_000i64;
        let mut lid = 1usize;
        for (ai, artist) in ARTISTS.iter().enumerate() {
            let arid = mk_id("artist", ai + 1);
            let mut aattrs = attrs("library-artists", artist);
            aattrs.insert("genreNames".into(), json!(["Mock"]));
            st.artists.push(json!({
                "id": arid, "type": "library-artists",
                "attributes": Value::Object(aattrs), "relationships": {}
            }));
            let mut picks: Vec<&str> = ALBUM_TITLES.to_vec();
            picks.shuffle(&mut rng);
            for (ti, album) in picks.into_iter().take(2).enumerate() {
                let alid = mk_id("album", ai * 2 + ti + 1);
                let n_songs = rng.gen_range(4..=6);
                let mut tracks = Vec::new();
                for si in 0..n_songs {
                    cid += 17;
                    lid += 1;
                    let word = SONG_WORDS[rng.gen_range(0..SONG_WORDS.len())];
                    let name = format!("{word} {lid}");
                    let mut a = attrs("library-songs", &name);
                    a.insert("artistName".into(), json!(artist));
                    a.insert("albumName".into(), json!(album));
                    a.insert(
                        "durationInMillis".into(),
                        json!(rng.gen_range(120000..300000)),
                    );
                    a.insert("trackNumber".into(), json!(si + 1));
                    a.insert(
                        "playParams".into(),
                        json!({"id": cid.to_string(), "kind": "song", "catalogId": cid.to_string()}),
                    );
                    a.insert("playCount".into(), json!(rng.gen_range(0..31)));
                    let song = json!({
                        "id": mk_id("song", lid),
                        "type": "library-songs",
                        "attributes": Value::Object(a)
                    });
                    tracks.push(song);
                }
                st.songs.extend(tracks.clone());
                let mut aa = attrs("library-albums", album);
                aa.insert("artistName".into(), json!(artist));
                aa.insert("trackCount".into(), json!(tracks.len()));
                st.albums.push(json!({
                    "id": alid, "type": "library-albums",
                    "attributes": Value::Object(aa),
                    "relationships": {"tracks": {"href": format!("/v1/me/library/albums/{alid}/tracks"), "data": tracks}}
                }));
            }
        }
        for (pi, pname) in ["Mock Favorites", "Deep Focus (mock)"].iter().enumerate() {
            let pid = mk_id("playlist", pi + 1);
            let n = (st.songs.len()).min(5 + pi * 3);
            let mut pa = attrs("library-playlists", pname);
            pa.insert("trackCount".into(), json!(n));
            st.playlists.push(json!({
                "id": pid, "type": "library-playlists",
                "attributes": Value::Object(pa),
                "relationships": {"tracks": {"href": format!("/v1/me/library/playlists/{pid}/tracks"), "data": st.songs[..n].to_vec()}}
            }));
        }
        for (mi, mname) in ["Favorites Mix", "New Music Mix"].iter().enumerate() {
            let pid = mk_id("playlist", 10 + mi);
            let mut pa = attrs("library-playlists", mname);
            pa.insert("trackCount".into(), json!(3));
            pa.insert("playlistType".into(), json!("M3U_STREAM"));
            st.playlists.push(json!({
                "id": pid, "type": "library-playlists",
                "attributes": Value::Object(pa),
                "relationships": {"tracks": {"href": format!("/v1/me/library/playlists/{pid}/tracks"), "data": st.songs[mi * 3..(mi * 3 + 3).min(st.songs.len())].to_vec()}}
            }));
        }
        for s in &st.songs {
            st.by_library_id
                .insert(s["id"].as_str().unwrap().into(), s.clone());
            let c = catalog_raw(s);
            st.by_catalog_id.insert(c["id"].as_str().unwrap().into(), c);
        }
        for a in &st.albums {
            st.by_library_id
                .insert(a["id"].as_str().unwrap().into(), a.clone());
            let mut c = a.clone();
            c["type"] = json!("albums");
            st.by_catalog_id.insert(c["id"].as_str().unwrap().into(), c);
        }
        for a in &st.artists {
            st.by_library_id
                .insert(a["id"].as_str().unwrap().into(), a.clone());
            let mut c = a.clone();
            c["type"] = json!("artists");
            st.by_catalog_id.insert(c["id"].as_str().unwrap().into(), c);
        }
        for p in &st.playlists {
            st.by_library_id
                .insert(p["id"].as_str().unwrap().into(), p.clone());
        }
        let favs: Vec<String> = st
            .songs
            .iter()
            .take(4)
            .filter_map(|s| {
                s["attributes"]["playParams"]["catalogId"]
                    .as_str()
                    .map(|s| s.to_string())
            })
            .collect();
        for f in favs {
            st.favorites.insert(f);
        }
        let rated: Vec<String> = st
            .songs
            .iter()
            .take(7)
            .filter_map(|s| {
                s["attributes"]["playParams"]["catalogId"]
                    .as_str()
                    .map(|s| s.to_string())
            })
            .collect();
        for r in rated {
            st.ratings.insert(r, 1);
        }
        st.player.queue = st.songs.iter().take(5).map(catalog_raw).collect();
        let mut kit = MockKit {
            state: Mutex::new(st),
            boot: now_secs(),
        };
        kit.push_event("playbackStateDidChange");
        kit
    }

    pub fn boot_time(&self) -> f64 {
        self.boot
    }

    fn current_elapsed_ms(&self, st: &State) -> i64 {
        if st.player.queue.is_empty() {
            return 0;
        }
        let dur = st.player.queue[st.player.qi]
            .get("attributes")
            .and_then(|a| a.get("durationInMillis"))
            .and_then(|x| x.as_i64())
            .unwrap_or(180000);
        if !st.player.is_playing {
            return st.player.frozen_ms.min(dur);
        }
        let elapsed = st
            .player
            .track_started
            .map(|t| t.elapsed().as_millis() as i64)
            .unwrap_or(0);
        elapsed.min(dur)
    }

    fn progress(&self, st: &State) -> f64 {
        if st.player.queue.is_empty() {
            return 0.0;
        }
        let dur = st.player.queue[st.player.qi]
            .get("attributes")
            .and_then(|a| a.get("durationInMillis"))
            .and_then(|x| x.as_i64())
            .unwrap_or(180000);
        self.current_elapsed_ms(st) as f64 / dur as f64
    }

    fn maybe_advance(&self, st: &mut State) {
        if st.player.queue.is_empty() {
            return;
        }
        let dur = st.player.queue[st.player.qi]
            .get("attributes")
            .and_then(|a| a.get("durationInMillis"))
            .and_then(|x| x.as_i64())
            .unwrap_or(180000);
        let ended = st
            .player
            .track_started
            .map(|t| t.elapsed().as_millis() as i64 >= dur)
            .unwrap_or(false);
        if st.player.is_playing && ended {
            st.player.qi = (st.player.qi + 1) % st.player.queue.len();
            st.player.track_started = Some(Instant::now());
        }
    }

    fn push_event(&mut self, ev: &str) {
        let mut st = self.state.lock().unwrap();
        Self::push_locked(&mut st, ev);
    }

    fn push_locked(st: &mut State, ev: &str) {
        st.seq += 1;
        let cur = st
            .player
            .queue
            .get(st.player.qi)
            .cloned()
            .unwrap_or(json!({}));
        let attrs = cur.get("attributes").cloned().unwrap_or(json!({}));
        let elapsed = if st.player.queue.is_empty() {
            0
        } else {
            let dur = attrs
                .get("durationInMillis")
                .and_then(|x| x.as_i64())
                .unwrap_or(180000);
            if !st.player.is_playing {
                st.player.frozen_ms.min(dur)
            } else {
                st.player
                    .track_started
                    .map(|t| (t.elapsed().as_millis() as i64).min(dur))
                    .unwrap_or(0)
            }
        };
        let dur = attrs
            .get("durationInMillis")
            .and_then(|x| x.as_i64())
            .unwrap_or(180000);
        st.events.push(json!({
            "seq": st.seq, "ev": ev, "ts": now_millis(),
            "isPlaying": st.player.is_playing,
            "state": if st.player.is_playing { 2 } else { 0 },
            "title": attrs.get("name"), "artist": attrs.get("artistName"),
            "album": attrs.get("albumName"), "id": cur.get("id"),
            "durationMs": attrs.get("durationInMillis"),
            "elapsedMs": elapsed, "progress": elapsed as f64 / dur as f64,
            "volume": st.player.volume, "shuffle": st.player.shuffle,
            "repeat": st.player.repeat, "artworkUrl": null
        }));
        if st.events.len() > 300 {
            let drop = st.events.len() - 300;
            st.events.drain(0..drop);
        }
    }

    pub fn now_playing(&self) -> Value {
        let mut st = self.state.lock().unwrap();
        self.maybe_advance(&mut st);
        if st.player.queue.is_empty() {
            return json!({
                "isPlaying": false, "state": 0, "title": null, "artist": null,
                "album": null, "durationMs": null, "artworkUrl": null,
                "progress": 0.0, "elapsedMs": 0
            });
        }
        let cur = &st.player.queue[st.player.qi];
        let a = cur.get("attributes").cloned().unwrap_or(json!({}));
        let elapsed = self.current_elapsed_ms(&st);
        json!({
            "isPlaying": st.player.is_playing,
            "state": if st.player.is_playing { 2 } else { 0 },
            "title": a.get("name"), "artist": a.get("artistName"), "album": a.get("albumName"),
            "durationMs": a.get("durationInMillis"), "artworkUrl": null,
            "progress": self.progress(&st), "elapsedMs": elapsed,
            "id": cur.get("id"), "isLibrary": false
        })
    }

    pub fn playback_settings(&self) -> Value {
        let st = self.state.lock().unwrap();
        json!({
            "shuffle": st.player.shuffle, "repeat": st.player.repeat,
            "volume": st.player.volume, "isPlaying": st.player.is_playing
        })
    }

    pub fn queue_items(&self) -> Vec<Value> {
        let mut st = self.state.lock().unwrap();
        self.maybe_advance(&mut st);
        st.player
            .queue
            .iter()
            .map(|s| {
                let a = s.get("attributes").cloned().unwrap_or(json!({}));
                json!({
                    "id": s.get("id"), "title": a.get("name"),
                    "artist": a.get("artistName"), "kind": s.get("type")
                })
            })
            .collect()
    }

    pub fn snapshot(&self) -> Value {
        let mut s = self.playback_settings();
        if let (Some(obj), Some(np)) = (s.as_object_mut(), self.now_playing().as_object()) {
            for (k, v) in np {
                obj.insert(k.clone(), v.clone());
            }
            obj.insert("queue".into(), json!(self.queue_items()));
        }
        s
    }

    pub fn play_song(&self, catalog_id: &str) -> Result<(), MockError> {
        let mut st = self.state.lock().unwrap();
        let song = st
            .by_catalog_id
            .get(catalog_id)
            .cloned()
            .ok_or_else(|| MockError(format!("no such catalog song {catalog_id}")))?;
        st.player.queue = vec![song];
        st.player.qi = 0;
        st.player.is_playing = true;
        st.player.track_started = Some(Instant::now());
        st.player.frozen_ms = 0;
        Self::push_locked(&mut st, "nowPlayingItemDidChange");
        Ok(())
    }

    pub fn play_collection(&self, _kind: &str, resource_id: &str) -> Result<(), MockError> {
        let mut st = self.state.lock().unwrap();
        let tracks = st
            .by_library_id
            .get(resource_id)
            .and_then(|x| x.get("relationships"))
            .and_then(|r| r.get("tracks"))
            .and_then(|t| t.get("data"))
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default();
        if tracks.is_empty() {
            return Err(MockError(format!("no playable tracks for {resource_id}")));
        }
        st.player.queue = tracks.iter().map(catalog_raw).collect();
        st.player.qi = 0;
        st.player.is_playing = true;
        st.player.track_started = Some(Instant::now());
        Self::push_locked(&mut st, "nowPlayingItemDidChange");
        Ok(())
    }

    pub fn queue_add(&self, catalog_id: &str, play_next: bool) -> Result<(), MockError> {
        let mut st = self.state.lock().unwrap();
        let song = st
            .by_catalog_id
            .get(catalog_id)
            .cloned()
            .ok_or_else(|| MockError(format!("no such catalog song {catalog_id}")))?;
        let idx = if play_next {
            1.min(st.player.queue.len())
        } else {
            st.player.queue.len()
        };
        st.player.queue.insert(idx, song);
        Self::push_locked(&mut st, "queueItemsDidChange");
        Ok(())
    }

    pub fn queue_reorder(&self, ids: &[String]) -> Result<(), MockError> {
        let mut st = self.state.lock().unwrap();
        let by_id: HashMap<String, Value> = st
            .player
            .queue
            .iter()
            .filter_map(|s| {
                s.get("id")
                    .and_then(|x| x.as_str())
                    .map(|id| (id.to_string(), s.clone()))
            })
            .collect();
        for id in ids {
            if !by_id.contains_key(id) {
                return Err(MockError(format!("no such queue item(s): {id}")));
            }
        }
        let cur = st
            .player
            .queue
            .get(st.player.qi)
            .and_then(|s| s.get("id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        st.player.queue = ids.iter().filter_map(|i| by_id.get(i).cloned()).collect();
        st.player.qi = cur
            .and_then(|c| ids.iter().position(|i| i == &c))
            .unwrap_or(0);
        Self::push_locked(&mut st, "queueItemsDidChange");
        Ok(())
    }

    pub fn playback_command(&self, cmd: &str) -> Result<(), MockError> {
        if !matches!(cmd, "play" | "pause" | "toggle" | "next" | "previous") {
            return Err(MockError(format!("unknown playback command {cmd:?}")));
        }
        let mut st = self.state.lock().unwrap();
        match cmd {
            "play" => {
                st.player.is_playing = true;
                let frozen = st.player.frozen_ms;
                st.player.track_started =
                    Some(Instant::now() - std::time::Duration::from_millis(frozen.max(0) as u64));
            }
            "pause" => {
                let elapsed = if st.player.queue.is_empty() {
                    0
                } else {
                    let dur = st.player.queue[st.player.qi]
                        .get("attributes")
                        .and_then(|a| a.get("durationInMillis"))
                        .and_then(|x| x.as_i64())
                        .unwrap_or(180000);
                    st.player
                        .track_started
                        .map(|t| (t.elapsed().as_millis() as i64).min(dur))
                        .unwrap_or(0)
                };
                st.player.frozen_ms = elapsed;
                st.player.is_playing = false;
            }
            "toggle" => {
                let was = st.player.is_playing;
                if was {
                    let elapsed = st
                        .player
                        .track_started
                        .map(|t| t.elapsed().as_millis() as i64)
                        .unwrap_or(0);
                    st.player.frozen_ms = elapsed;
                    st.player.is_playing = false;
                } else {
                    st.player.is_playing = true;
                    let frozen = st.player.frozen_ms;
                    st.player.track_started = Some(
                        Instant::now() - std::time::Duration::from_millis(frozen.max(0) as u64),
                    );
                }
            }
            "next" => {
                let n = st.player.queue.len().max(1);
                st.player.qi = (st.player.qi + 1) % n;
                st.player.track_started = Some(Instant::now());
                Self::push_locked(&mut st, "nowPlayingItemDidChange");
            }
            "previous" => {
                let n = st.player.queue.len().max(1);
                st.player.qi = (st.player.qi + n - 1) % n;
                st.player.track_started = Some(Instant::now());
                Self::push_locked(&mut st, "nowPlayingItemDidChange");
            }
            _ => {}
        }
        Self::push_locked(&mut st, "playbackStateDidChange");
        Ok(())
    }

    pub fn playback_property(&self, name: &str) -> Value {
        let st = self.state.lock().unwrap();
        match name {
            "volume" => json!(st.player.volume),
            "shuffle" => json!(st.player.shuffle),
            "repeat" => json!(st.player.repeat),
            "isPlaying" => json!(st.player.is_playing),
            _ => Value::Null,
        }
    }

    pub fn set_playback_property(&self, name: &str, value: &Value) {
        let mut st = self.state.lock().unwrap();
        match name {
            "volume" => {
                if let Some(v) = value.as_f64() {
                    st.player.volume = v;
                    Self::push_locked(&mut st, "volumeDidChange");
                }
            }
            "shuffle" => {
                let on = value.as_str() == Some("on")
                    || value.as_str() == Some("songs")
                    || value.as_bool() == Some(true);
                st.player.shuffle = if on { "songs".into() } else { "off".into() };
                Self::push_locked(&mut st, "shuffleModeDidChange");
            }
            "repeat" => {
                let v = value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
                    .unwrap_or(0);
                st.player.repeat = v;
                Self::push_locked(&mut st, "repeatModeDidChange");
            }
            _ => {}
        }
    }

    pub fn playback_back(&self, threshold_ms: i64) -> Value {
        let elapsed = self
            .now_playing()
            .get("elapsedMs")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        if elapsed > threshold_ms {
            let mut st = self.state.lock().unwrap();
            st.player.track_started = Some(Instant::now());
            st.player.frozen_ms = 0;
            json!({"back": "restart", "elapsed": elapsed})
        } else {
            let _ = self.playback_command("previous");
            json!({"back": "previous", "elapsed": elapsed})
        }
    }

    pub fn drain_stream(&self, after_seq: i64) -> Vec<Value> {
        let mut st = self.state.lock().unwrap();
        self.maybe_advance(&mut st);
        let should_tick = st.player.is_playing
            && st
                .events
                .last()
                .map(|e| {
                    e.get("ev").and_then(|x| x.as_str()) != Some("playbackProgressDidChange")
                        || now_millis() - e.get("ts").and_then(|x| x.as_i64()).unwrap_or(0) >= 1000
                })
                .unwrap_or(true);
        if should_tick {
            Self::push_locked(&mut st, "playbackProgressDidChange");
        }
        st.events
            .iter()
            .filter(|e| e.get("seq").and_then(|x| x.as_i64()).unwrap_or(0) > after_seq)
            .cloned()
            .collect()
    }

    // ---------------------------------------------------------- API fixtures
    fn page(items: &[Value], base: &str, offset: usize, limit: usize) -> Value {
        let page: Vec<Value> = items.iter().skip(offset).take(limit).cloned().collect();
        let mut out = json!({"data": page, "href": null});
        if offset + limit < items.len() {
            out["next"] = json!(format!("{base}?limit={limit}&offset={}", offset + limit));
        }
        out
    }

    fn term_match(item: &Value, term: &str) -> bool {
        let a = item.get("attributes").cloned().unwrap_or(json!({}));
        let hay = ["name", "artistName", "albumName"]
            .iter()
            .map(|k| a.get(*k).and_then(|x| x.as_str()).unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        hay.contains(&term.to_lowercase())
    }

    pub fn api_music(&self, path: &str) -> Result<Value, MockError> {
        let url = url::Url::parse(&format!("http://mock{path}"))
            .map_err(|e| MockError(format!("bad path: {e}")))?;
        let p = url.path().to_string();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let st = self.state.lock().unwrap();
        let me_lib = "/v1/me/library";
        let qlimit = q
            .get("limit")
            .and_then(|x| x.parse().ok())
            .unwrap_or(100usize);
        let qoffset = q
            .get("offset")
            .and_then(|x| x.parse().ok())
            .unwrap_or(0usize);

        if let Some(kind) = p.strip_prefix(&format!("{me_lib}/")) {
            if !kind.contains('/') {
                if let Some(items) = match kind {
                    "songs" => Some(&st.songs),
                    "albums" => Some(&st.albums),
                    "artists" => Some(&st.artists),
                    "playlists" => Some(&st.playlists),
                    "music-videos" => Some(&st.songs),
                    _ => None,
                } {
                    if kind == "music-videos" {
                        return Ok(Self::page(&[], &p, qoffset, qlimit));
                    }
                    let mut filtered = items.clone();
                    if let Some(term) = q.get("term") {
                        filtered.retain(|i| Self::term_match(i, term));
                    }
                    return Ok(Self::page(&filtered, &p, qoffset, qlimit));
                }
            }
        }
        if p == format!("{me_lib}/recently-added") {
            let limit = q
                .get("limit")
                .and_then(|x| x.parse().ok())
                .unwrap_or(25usize);
            let items: Vec<Value> = st.songs.iter().rev().take(limit).cloned().collect();
            return Ok(json!({"data": items}));
        }
        if p == format!("{me_lib}/search") {
            let term = q.get("term").cloned().unwrap_or_default();
            let limit = q
                .get("limit")
                .and_then(|x| x.parse().ok())
                .unwrap_or(25usize);
            let mut results = serde_json::Map::new();
            for (kind, pool) in [
                ("library-songs", &st.songs),
                ("library-albums", &st.albums),
                ("library-artists", &st.artists),
                ("library-playlists", &st.playlists),
            ] {
                let hits: Vec<Value> = pool
                    .iter()
                    .filter(|i| Self::term_match(i, &term))
                    .take(limit)
                    .cloned()
                    .collect();
                if !hits.is_empty() {
                    results.insert(kind.into(), json!({"data": hits, "href": null}));
                }
            }
            return Ok(json!({"results": results}));
        }
        if p == format!("{me_lib}/playlists/{}/tracks", "") {
            return Ok(json!({"data": []}));
        }
        if let Some(rest) = p.strip_prefix(&format!("{me_lib}/")) {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 2 {
                let item = st.by_library_id.get(parts[1]).cloned();
                return Ok(json!({"data": item.into_iter().collect::<Vec<_>>(), "href": null}));
            }
            if parts.len() == 3 {
                let item = st.by_library_id.get(parts[1]);
                if let Some(item) = item {
                    if parts[2] == "albums" && parts[0] == "artists" {
                        let aname = item["attributes"]["name"].as_str().unwrap_or("");
                        let data: Vec<Value> = st
                            .albums
                            .iter()
                            .filter(|a| a["attributes"]["artistName"].as_str() == Some(aname))
                            .cloned()
                            .collect();
                        return Ok(Self::page(&data, &p, qoffset, qlimit));
                    }
                    let data = item
                        .get("relationships")
                        .and_then(|r| r.get(parts[2]))
                        .and_then(|r| r.get("data"))
                        .and_then(|d| d.as_array())
                        .cloned()
                        .unwrap_or_default();
                    return Ok(Self::page(&data, &p, qoffset, qlimit));
                }
                return Ok(json!({"data": [], "href": null}));
            }
        }
        if p == "/v1/me/recommendations" {
            let groups: Vec<Value> = ["Made for You", "Because You Listened"]
                .iter()
                .enumerate()
                .map(|(gi, gname)| {
                    json!({
                        "id": format!("m.rec{gi}"),
                        "attributes": {"title": {"string": gname}, "reason": "mocked for the demo"},
                        "relationships": {
                            "albums": {"data": st.albums.iter().skip(gi).take(2).cloned().collect::<Vec<_>>()},
                            "playlists": {"data": st.playlists.iter().skip(gi).take(1).cloned().collect::<Vec<_>>()}
                        }
                    })
                })
                .collect();
            return Ok(json!({"data": groups}));
        }
        if p == "/v1/me/recent/played" {
            let limit = q
                .get("limit")
                .and_then(|x| x.parse().ok())
                .unwrap_or(20usize);
            let data: Vec<Value> = st.songs.iter().rev().take(limit).cloned().collect();
            return Ok(json!({"data": data}));
        }
        if p == "/v1/me/history/heavy-rotation" {
            let data: Vec<Value> = st.songs.iter().take(10).map(catalog_raw).collect();
            return Ok(json!({"data": data, "next": null}));
        }
        if p == "/v1/catalog/us/search" {
            let term = q.get("term").cloned().unwrap_or_default();
            let types: Vec<String> = q
                .get("types")
                .cloned()
                .unwrap_or_else(|| "songs".into())
                .split(',')
                .map(|s| s.to_string())
                .collect();
            let lim = q
                .get("limit")
                .and_then(|x| x.parse().ok())
                .unwrap_or(10usize);
            let mut results = serde_json::Map::new();
            for t in types {
                let pool: Vec<Value> = match t.as_str() {
                    "songs" => st.songs.iter().map(catalog_raw).collect(),
                    "albums" => st
                        .albums
                        .iter()
                        .map(|x| {
                            let mut c = x.clone();
                            c["type"] = json!("albums");
                            c
                        })
                        .collect(),
                    "artists" => st
                        .artists
                        .iter()
                        .map(|x| {
                            let mut c = x.clone();
                            c["type"] = json!("artists");
                            c
                        })
                        .collect(),
                    "playlists" => st.playlists.clone(),
                    _ => Vec::new(),
                };
                let hits: Vec<Value> = pool
                    .into_iter()
                    .filter(|i| Self::term_match(i, &term))
                    .take(lim)
                    .collect();
                if !hits.is_empty() {
                    results.insert(t, json!({"data": hits, "href": null}));
                }
            }
            return Ok(json!({"results": results}));
        }
        if p == "/v1/catalog/us/search/suggestions" {
            let term = q.get("term").cloned().unwrap_or_default();
            let suggestions: Vec<Value> = st
                .songs
                .iter()
                .map(catalog_raw)
                .filter(|s| Self::term_match(s, &term))
                .take(5)
                .map(|s| json!({"content": s}))
                .collect();
            return Ok(json!({"results": {"suggestions": suggestions}}));
        }
        if p == "/v1/catalog/us/charts" {
            let types: Vec<String> = q
                .get("types")
                .cloned()
                .unwrap_or_else(|| "songs".into())
                .split(',')
                .map(|s| s.to_string())
                .collect();
            let lim = q
                .get("limit")
                .and_then(|x| x.parse().ok())
                .unwrap_or(25usize);
            let songs: Vec<Value> = st.songs.iter().take(lim).map(catalog_raw).collect();
            let mut results = serde_json::Map::new();
            for t in types {
                results.insert(
                    t.clone(),
                    json!([{"data": songs, "name": format!("Top {t} (mock)"), "chart": t}]),
                );
            }
            return Ok(json!({"results": results}));
        }
        if let Some(rest) = p.strip_prefix("/v1/catalog/us/songs/") {
            if let Some(sid) = rest.strip_suffix("/lyrics") {
                if !st.by_catalog_id.contains_key(sid) {
                    return Err(MockError("404 — no such catalog song".into()));
                }
                return Ok(
                    json!({"data": [{"id": sid, "type": "lyrics", "attributes": {"ttml": Self::ttml()}}]}),
                );
            }
        }
        if p.starts_with("/v1/catalog/us/") {
            let parts: Vec<&str> = p.trim_start_matches("/v1/catalog/us/").split('/').collect();
            if parts.len() == 1 {
                let kind = parts[0];
                let pool: Vec<Value> = match kind {
                    "songs" => st.songs.iter().map(catalog_raw).collect(),
                    "albums" => st
                        .albums
                        .iter()
                        .map(|x| {
                            let mut c = x.clone();
                            c["type"] = json!("albums");
                            c
                        })
                        .collect(),
                    "artists" => st
                        .artists
                        .iter()
                        .map(|x| {
                            let mut c = x.clone();
                            c["type"] = json!("artists");
                            c
                        })
                        .collect(),
                    "playlists" => st.playlists.clone(),
                    _ => Vec::new(),
                };
                let ids: Vec<&str> = q
                    .get("ids")
                    .map(|s| s.split(',').collect())
                    .unwrap_or_default();
                let hits: Vec<Value> = pool
                    .into_iter()
                    .filter(|i| ids.contains(&i["id"].as_str().unwrap_or("")))
                    .collect();
                return Ok(json!({"data": hits, "href": null}));
            }
            if parts.len() == 2 {
                let item = st.by_catalog_id.get(parts[1]).cloned();
                return Ok(json!({"data": item.into_iter().collect::<Vec<_>>(), "href": null}));
            }
            if parts.len() == 3 {
                if parts[0] == "artists" && parts[2] == "albums" {
                    let artist = st
                        .artists
                        .iter()
                        .find(|a| a["id"].as_str() == Some(parts[1]));
                    let data: Vec<Value> = if let Some(artist) = artist {
                        let name = artist["attributes"]["name"].as_str().unwrap_or("");
                        st.albums
                            .iter()
                            .filter(|a| a["attributes"]["artistName"].as_str() == Some(name))
                            .cloned()
                            .collect()
                    } else {
                        Vec::new()
                    };
                    return Ok(Self::page(&data, &p, qoffset, qlimit));
                }
                let data = st
                    .by_catalog_id
                    .get(parts[1])
                    .and_then(|x| x.get("relationships"))
                    .and_then(|r| r.get(parts[2]))
                    .and_then(|r| r.get("data"))
                    .and_then(|d| d.as_array())
                    .cloned()
                    .unwrap_or_default();
                return Ok(Self::page(&data, &p, qoffset, qlimit));
            }
        }
        if let Some(sid) = p.strip_prefix("/v1/me/ratings/songs/") {
            let v = st.ratings.get(sid).copied().unwrap_or(0);
            return Ok(if v != 0 {
                json!({"data": [{"id": sid, "type": "ratings", "attributes": {"value": v}}]})
            } else {
                json!({"data": []})
            });
        }
        Err(MockError(format!("mock has no fixture for {}", p)))
    }

    pub fn raw_api(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
    ) -> Result<Value, MockError> {
        let url = url::Url::parse(&format!("http://mock{path}"))
            .map_err(|e| MockError(format!("bad path: {e}")))?;
        let p = url.path().to_string();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let mut st = self.state.lock().unwrap();
        if let Some(sid) = p.strip_prefix("/v1/me/ratings/songs/") {
            match method {
                "GET" => {
                    let v = st.ratings.get(sid).copied().unwrap_or(0);
                    return Ok(if v != 0 {
                        json!({"data": [{"id": sid, "type": "ratings", "attributes": {"value": v}}]})
                    } else {
                        json!({"data": []})
                    });
                }
                "PUT" => {
                    st.ratings.insert(sid.into(), 1);
                    return Ok(json!({}));
                }
                "DELETE" => {
                    st.ratings.insert(sid.into(), 0);
                    return Ok(json!({}));
                }
                _ => {}
            }
        }
        if p == "/v1/me/favorites" {
            let raw = q
                .get("ids[songs]")
                .or_else(|| q.get("ids[library-songs]"))
                .cloned()
                .unwrap_or_default();
            let ids: Vec<&str> = raw.split(',').filter(|s| !s.is_empty()).collect();
            if method == "POST" {
                for i in ids {
                    st.favorites.insert(i.to_string());
                }
            } else if method == "DELETE" {
                for i in ids {
                    st.favorites.remove(i);
                }
            }
            return Ok(json!({"status": 204}));
        }
        if p == "/v1/me/library" && method == "POST" {
            let ids: Vec<String> = q
                .get("ids[songs]")
                .or_else(|| q.get("ids[albums]"))
                .map(|s| s.split(',').map(|x| x.to_string()).collect())
                .unwrap_or_default();
            for cid in ids {
                if let Some(item) = st.by_catalog_id.get(&cid).cloned() {
                    if item.get("type").and_then(|x| x.as_str()) == Some("songs")
                        && !st.songs.iter().any(|s| s["id"] == item["id"])
                    {
                        st.songs.push(item);
                    }
                }
            }
            return Ok(json!({"status": 202}));
        }
        if let Some(lid) = p.strip_prefix("/v1/me/library/songs/") {
            if method == "DELETE" {
                st.songs.retain(|s| s["id"].as_str() != Some(lid));
                return Ok(json!({"status": 202}));
            }
        }
        if let Some(aid) = p.strip_prefix("/v1/me/library/albums/") {
            if method == "DELETE" && !aid.contains('/') {
                st.albums.retain(|a| a["id"].as_str() != Some(aid));
                return Ok(json!({"status": 202}));
            }
        }
        if p == "/v1/me/library/playlists" && method == "POST" {
            let name = body
                .and_then(|b| b.get("attributes"))
                .and_then(|a| a.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let pid = mk_id("playlist", st.playlists.len() + 100);
            let mut pa = attrs("library-playlists", &name);
            pa.insert("trackCount".into(), json!(0));
            let pl = json!({
                "id": pid, "type": "library-playlists",
                "attributes": Value::Object(pa),
                "relationships": {"tracks": {"data": []}}
            });
            st.playlists.push(pl.clone());
            st.by_library_id.insert(pid.clone(), pl.clone());
            return Ok(json!({"data": [pl]}));
        }
        if let Some(rest) = p.strip_prefix("/v1/me/library/playlists/") {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 1 {
                let pid = parts[0];
                if method == "PATCH" {
                    if let Some(pl) = st.by_library_id.get_mut(pid) {
                        if let Some(name) = body
                            .and_then(|b| b.get("attributes"))
                            .and_then(|a| a.get("name"))
                            .and_then(|x| x.as_str())
                        {
                            pl["attributes"]["name"] = json!(name);
                        }
                        if let Some(desc) = body
                            .and_then(|b| b.get("attributes"))
                            .and_then(|a| a.get("description"))
                            .and_then(|x| x.as_str())
                        {
                            pl["attributes"]["description"] = json!(desc);
                        }
                    }
                    return Ok(json!({}));
                }
                if method == "DELETE" {
                    if let Some(pl) = st.by_library_id.get_mut(pid) {
                        pl["attributes"]["name"] = Value::Null;
                        pl["_deleted"] = json!(true);
                    }
                    return Ok(json!({"status": 204}));
                }
            }
            if parts.len() == 2 && parts[1] == "tracks" {
                let pid = parts[0];
                let Some(pl) = st.by_library_id.get(pid).cloned() else {
                    return Err(MockError("404 — no such playlist".into()));
                };
                if method == "POST" {
                    let cids: Vec<String> = body
                        .and_then(|b| b.get("data"))
                        .and_then(|d| d.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| {
                                    x.get("id").and_then(|i| i.as_str()).map(|s| s.to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let added: Vec<Value> = cids
                        .iter()
                        .filter_map(|c| st.by_catalog_id.get(c).cloned())
                        .collect();
                    if let Some(target) = st.by_library_id.get_mut(pid) {
                        let arr = target["relationships"]["tracks"]["data"]
                            .as_array_mut()
                            .unwrap();
                        arr.extend(added);
                    }
                    st.playlists = st
                        .playlists
                        .iter()
                        .cloned()
                        .map(|p| {
                            if p["id"] == json!(pid) {
                                st.by_library_id[pid].clone()
                            } else {
                                p
                            }
                        })
                        .collect();
                    return Ok(json!({"status": 202}));
                }
                if method == "PUT" {
                    let lids: Vec<String> = body
                        .and_then(|b| b.get("data"))
                        .and_then(|d| d.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| {
                                    x.get("id").and_then(|i| i.as_str()).map(|s| s.to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let ordered: Vec<Value> = lids
                        .iter()
                        .filter_map(|l| st.by_library_id.get(l).cloned())
                        .collect();
                    if let Some(target) = st.by_library_id.get_mut(pid) {
                        target["relationships"]["tracks"]["data"] = json!(ordered);
                    }
                    st.playlists = st
                        .playlists
                        .iter()
                        .cloned()
                        .map(|p| {
                            if p["id"] == json!(pid) {
                                st.by_library_id[pid].clone()
                            } else {
                                p
                            }
                        })
                        .collect();
                    return Ok(json!({"status": 202}));
                }
                let _ = pl;
            }
        }
        Err(MockError(format!(
            "mock has no write fixture for {method} {p}"
        )))
    }

    pub fn playlist_tracks(&self, pid: &str) -> Vec<Value> {
        let st = self.state.lock().unwrap();
        st.by_library_id
            .get(pid)
            .and_then(|p| p.get("relationships"))
            .and_then(|r| r.get("tracks"))
            .and_then(|t| t.get("data"))
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default()
    }

    pub fn find_playlist(&self, name: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        st.playlists.iter().find_map(|p| {
            let n = p["attributes"]["name"].as_str().unwrap_or("");
            let deleted = p.get("_deleted").and_then(|x| x.as_bool()).unwrap_or(false);
            if !deleted && n.eq_ignore_ascii_case(name) {
                p["id"].as_str().map(|s| s.to_string())
            } else {
                None
            }
        })
    }

    pub fn catalog_item(&self, id: &str) -> Option<Value> {
        let st = self.state.lock().unwrap();
        st.by_catalog_id.get(id).cloned()
    }

    pub fn ttml() -> String {
        let mut lines = String::new();
        let mut t = 0.0;
        for i in 0..14 {
            let text = LYRIC_LINES[i % LYRIC_LINES.len()];
            lines.push_str(&format!(
                "<p begin=\"{t:.3}s\" end=\"{:.3}s\">{text}</p>",
                t + 3.2
            ));
            t += 3.2;
        }
        format!(
            "<tt:tt xmlns:tt=\"http://www.w3.org/ns/ttml\"><tt:body><tt:div>{lines}</tt:div></tt:body></tt:tt>"
        )
    }
}
