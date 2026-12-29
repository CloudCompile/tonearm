use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tonearm::bridge;
use tonearm::cache::ReadCache;
use tonearm::keys::{hash_key, KeysRegistry};
use tonearm::metrics::Metrics;
use tonearm::mock_kit::MockKit;
use tonearm::music::Music;
use tonearm::routes::library::parse_ttml;
use tonearm::smartlists;
use tonearm::store::{digest_secret, Store, StoreError};
use tonearm::util::{parse_when, percent_encode};
use tonearm::voice;
use tonearm::webhooks::{is_public_ip, make_event, normalize_events, validate_url, WebhookEngine};

fn sample_rows() -> Vec<Value> {
    vec![
        json!({
            "library_id": "i.1", "catalog_id": "c.1", "name": "Signal One",
            "artist": "Mock Artist", "album": "Synth Sessions", "duration_ms": 100000,
            "first_seen": 100.0, "attributes": {
                "name": "Signal One", "artistName": "Mock Artist", "albumName": "Synth Sessions",
                "playCount": 7, "genreNames": ["Synth"], "releaseDate": "2025-01-01"
            }
        }),
        json!({
            "library_id": "i.2", "catalog_id": "c.2", "name": "Vapor Two",
            "artist": "Other Artist", "album": "Night Bus", "duration_ms": 200000,
            "first_seen": 200.0, "attributes": {
                "name": "Vapor Two", "artistName": "Other Artist", "albumName": "Night Bus",
                "playCount": 1, "genreNames": ["Pop"], "releaseDate": "2026-02-01"
            }
        }),
        json!({
            "library_id": "i.3", "catalog_id": null, "name": "Lantern Three",
            "artist": "Mock Artist", "album": "Glass Arcade", "duration_ms": 300000,
            "first_seen": 300.0, "attributes": {
                "name": "Lantern Three", "artistName": "Mock Artist", "albumName": "Glass Arcade"
            }
        }),
    ]
}

#[test]
fn smartlist_rules_validate_and_normalize() {
    assert!(smartlists::validate_sort("added_desc").is_ok());
    assert!(smartlists::validate_sort("unknown").is_err());
    let valid = smartlists::validate_rules(&json!([
        {"field": "title", "op": "contains", "value": "signal"},
        {"field": "last_played", "op": "never"},
        {"field": "play_count", "op": "gte", "value": 2}
    ]))
    .unwrap();
    assert_eq!(valid.len(), 3);
    assert!(
        smartlists::validate_rules(&json!([{"field": "bogus", "op": "eq", "value": 1}])).is_err()
    );
    assert!(
        smartlists::validate_rules(&json!([{"field": "title", "op": "nope", "value": 1}])).is_err()
    );
    assert!(smartlists::validate_rules(&json!([{"field": "title", "op": "contains"}])).is_err());
    assert!(smartlists::validate_rules(&json!("nope")).is_err());
}

#[test]
fn smartlist_evaluate_and_sort() {
    let rows = sample_rows();
    let rules = json!([{"field": "artist", "op": "contains", "value": "mock"}]);
    let matched = smartlists::evaluate(&rows, &rules, &Map::new(), 10_000.0).unwrap();
    assert_eq!(matched.len(), 2);

    let count_rules = json!([
        {"field": "artist", "op": "contains", "value": "mock"},
        {"field": "play_count", "op": "gte", "value": 5}
    ]);
    let matched = smartlists::evaluate(&rows, &count_rules, &Map::new(), 10_000.0).unwrap();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["library_id"], "i.1");

    let genre_rules = json!([{"field": "genre", "op": "contains", "value": "pop"}]);
    assert_eq!(
        smartlists::evaluate(&rows, &genre_rules, &Map::new(), 10_000.0)
            .unwrap()
            .len(),
        1
    );

    let mut lp = Map::new();
    lp.insert("c.1".into(), json!(9_000.0));
    let played = smartlists::evaluate(
        &rows,
        &json!([{"field": "last_played", "op": "never"}]),
        &lp,
        10_000.0,
    )
    .unwrap();
    assert_eq!(played.len(), 2);
    let within = smartlists::evaluate(
        &rows,
        &json!([{"field": "last_played", "op": "within_days", "value": 1}]),
        &lp,
        10_000.0,
    )
    .unwrap();
    assert_eq!(within.len(), 1);
    let older = smartlists::evaluate(
        &rows,
        &json!([{"field": "last_played", "op": "older_than_days", "value": 1}]),
        &lp,
        10_000.0,
    )
    .unwrap();
    assert_eq!(older.len(), 2);

    let after = smartlists::evaluate(
        &rows,
        &json!([{"field": "added", "op": "after", "value": 150}]),
        &Map::new(),
        10_000.0,
    )
    .unwrap();
    assert_eq!(after.len(), 2);
    let release_after = smartlists::evaluate(
        &rows,
        &json!([{"field": "release_date", "op": "after", "value": "2025-06-01"}]),
        &Map::new(),
        10_000.0,
    )
    .unwrap();
    assert_eq!(release_after.len(), 1);

    let sorted = smartlists::sort_rows(rows.clone(), Some("name"));
    assert_eq!(sorted[0]["name"], "Lantern Three");
    let sorted = smartlists::sort_rows(rows.clone(), Some("play_count_desc"));
    assert_eq!(sorted[0]["library_id"], "i.1");
    let sorted = smartlists::sort_rows(rows.clone(), Some("added_desc"));
    assert_eq!(sorted[0]["library_id"], "i.3");
    let sorted = smartlists::sort_rows(rows.clone(), Some("added_asc"));
    assert_eq!(sorted[0]["library_id"], "i.1");
    let sorted = smartlists::sort_rows(rows.clone(), Some("release_date_desc"));
    assert_eq!(sorted[0]["library_id"], "i.2");
    let sorted = smartlists::sort_rows(rows, Some("artist"));
    assert_eq!(sorted[2]["library_id"], "i.2");
}

#[test]
fn voice_parser_maps_intents() {
    assert_eq!(voice::parse("pause")["command"], "pause");
    assert_eq!(voice::parse("stop")["command"], "pause");
    assert_eq!(voice::parse("resume")["command"], "play");
    assert_eq!(voice::parse("skip song")["command"], "next");
    assert_eq!(voice::parse("go back")["command"], "previous");
    assert_eq!(voice::parse("shuffle")["mode"], "on");
    assert_eq!(voice::parse("shuffle off")["mode"], "off");
    assert_eq!(voice::parse("repeat")["mode"], 2);
    assert_eq!(voice::parse("repeat one")["mode"], 1);
    assert_eq!(voice::parse("repeat off")["mode"], 0);
    assert_eq!(voice::parse("set the volume to 50%")["value"], 0.5);
    let q = voice::parse("play the album Glass Arcade by Somebody");
    assert_eq!(q["intent"], "play_query");
    assert_eq!(q["type"], "albums");
    assert_eq!(q["query"], "glass arcade");
    assert_eq!(q["artist"], "somebody");
    assert_eq!(
        voice::parse("hey tonearm, put on some The Weeknd")["query"],
        "the weeknd"
    );
    assert_eq!(voice::parse("make me a sandwich")["intent"], "unmatched");
    assert_eq!(voice::parse("")["intent"], "unmatched");
}

#[test]
fn ttml_parser_handles_timestamps_spans_and_entities() {
    let ttml = r#"<tt:tt><tt:body><tt:div>
      <p begin="0.000s" end="3.000s">Hello &amp; <span>world</span></p>
      <p begin="1:02.500" end="1:05.000">Line two</p>
      <p begin="00:01:05.250" end="00:01:08.000">   </p>
      <p begin="bad" end="9">Last</p>
    </tt:div></tt:body></tt:tt>"#;
    let lines = parse_ttml(ttml);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["timeMs"], 0);
    assert_eq!(lines[0]["text"], "Hello & world");
    assert_eq!(lines[1]["timeMs"], 62500);
    assert_eq!(lines[1]["text"], "Line two");
    assert_eq!(lines[2]["text"], "Last");
    assert!(lines[2]["timeMs"].is_null());
}

#[test]
fn time_and_encoding_helpers() {
    assert_eq!(parse_when(&json!(42)).unwrap(), 42.0);
    assert_eq!(parse_when(&json!("42")).unwrap(), 42.0);
    let end = parse_when(&json!("2026-01-01")).unwrap();
    assert_eq!(end as i64, 1_767_311_999);
    let dt = parse_when(&json!("2026-01-01T00:00:00")).unwrap();
    assert_eq!(dt as i64, 1_767_225_600);
    assert!(parse_when(&json!("nonsense")).is_err());
    assert_eq!(percent_encode("a b&c"), "a%20b%26c");
}

#[test]
fn webhook_signing_matches_known_vector_and_validation() {
    let sig = WebhookEngine::sign("key", b"The quick brown fox jumps over the lazy dog", None);
    assert_eq!(
        sig,
        "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
    );
    let ts_sig = WebhookEngine::sign("key", b"payload", Some("123"));
    assert_ne!(ts_sig, WebhookEngine::sign("key", b"payload", None));

    assert!(validate_url("https://example.com/hook").is_ok());
    assert!(validate_url("http://127.0.0.1:9/hook").is_ok());
    assert!(validate_url("ftp://example.com").is_err());
    assert!(validate_url("not a url").is_err());
    assert!(validate_url("").is_err());
    assert!(validate_url(&format!("https://example.com/{}", "a".repeat(2050))).is_err());

    assert_eq!(normalize_events(None).unwrap(), Vec::<String>::new());
    assert_eq!(
        normalize_events(Some(vec!["*".into()])).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        normalize_events(Some(vec!["track.change".into(), "track.change".into()])).unwrap(),
        vec!["track.change".to_string()]
    );
    assert!(normalize_events(Some(vec!["nope".into()])).is_err());

    assert!(is_public_ip("8.8.8.8".parse().unwrap()));
    assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
    assert!(!is_public_ip("10.0.0.1".parse().unwrap()));
    assert!(!is_public_ip("192.168.1.1".parse().unwrap()));
    assert!(!is_public_ip("100.64.0.1".parse().unwrap()));
    assert!(!is_public_ip("fe80::1".parse().unwrap()));
    assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));

    let ev = make_event("track.change", &json!({"id": "1"}));
    assert!(ev["id"].as_str().unwrap().starts_with("evt_"));
    assert_eq!(ev["type"], "track.change");
    assert_eq!(ev["tonearm_version"], "1.0.0-rc.1");
    assert!(ev["created_at"].as_str().unwrap().ends_with('Z'));
}

#[test]
fn read_cache_ttl_grace_and_single_flight() {
    let cache = ReadCache::new(30.0, true);
    cache.put("k", json!({"v": 1}));
    assert_eq!(cache.get("k").unwrap()["v"], 1);
    cache.after_mutation();
    assert!(cache.blocked());
    assert!(cache.get("k").is_none());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let cache = Arc::new(ReadCache::new(30.0, true));
    let calls = Arc::new(AtomicUsize::new(0));
    rt.block_on(async {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            handles.push(tokio::spawn(async move {
                cache
                    .coalesce(
                        "same",
                        false,
                        || async {
                            calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                            json!({"status": 200})
                        },
                        |_| true,
                    )
                    .await
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap()["status"], 200);
        }
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(cache.get("same").unwrap()["status"], 200);
}

#[test]
fn metrics_registry_renders_all_types() {
    let m = Metrics::new();
    m.inc("c_total", &[("label", "x".into())], "a counter");
    m.inc("c_total", &[("label", "x".into())], "a counter");
    m.gauge("g_value", 3.0, &[], "a gauge");
    m.observe("h_seconds", 0.2, "a histogram");
    m.observe("h_seconds", 10.0, "a histogram");
    let text = m.render();
    assert!(text.contains("# TYPE c_total counter"));
    assert!(text.contains("c_total{label=\"x\"} 2"));
    assert!(text.contains("g_value 3"));
    assert!(text.contains("h_seconds_count 2"));
    assert!(text.contains("h_seconds_bucket{le=\"+Inf\"} 2"));
}

#[test]
fn music_normalizers_shape_rows() {
    let raw = json!({
        "id": "i.10", "type": "library-songs",
        "attributes": {
            "name": "Track", "artistName": "Artist", "albumName": "Album",
            "durationInMillis": 123456, "trackNumber": 2, "playCount": 9,
            "releaseDate": "2026-01-01", "genreNames": ["Rock"],
            "artwork": {"url": "https://img/{w}x{h}bb.jpg"},
            "playParams": {"catalogId": "999", "id": "999", "kind": "song"}
        }
    });
    let song = Music::song_row(&raw);
    assert_eq!(song["id"], "999");
    assert_eq!(song["library_id"], "i.10");
    assert_eq!(song["catalog_id"], "999");
    assert_eq!(song["name"], "Track");
    assert_eq!(song["artwork"], "https://img/600x600bb.jpg");
    assert_eq!(song["duration_ms"], 123456);
    let item = Music::item_row(&raw);
    assert_eq!(item["type"], "library-songs");
    assert_eq!(item["track_number"], 2);
    assert_eq!(item["play_count"], 9);
    assert_eq!(item["release_date"], "2026-01-01");
    assert_eq!(item["genres"][0], "Rock");
    assert_eq!(item["attributes"]["name"], "Track");
}

#[test]
fn key_registry_hashes_creates_lists_and_revokes() {
    assert_eq!(
        hash_key("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(digest_secret("abc"), hash_key("abc"));
    let tmp = TempDir::new().unwrap();
    let reg = KeysRegistry::new(tmp.path().join("keys.json"));
    assert!(!reg.has_keys());
    let (kid, raw) = reg.add("friend", &["read".into()], 12).unwrap();
    assert!(raw.starts_with("toneark_"));
    assert!(reg.has_keys());
    assert!(reg.add("friend", &["read".into()], 0).is_err());
    assert!(reg.add("bad", &["admin".into()], 0).is_err());
    let resolved = reg.resolve(&raw, "").unwrap();
    assert_eq!(resolved.key_id, kid);
    assert_eq!(resolved.rate, 12);
    assert!(!resolved.can_write());
    let list = reg.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "friend");
    assert!(list[0].get("key_hash").is_none());
    assert!(reg.revoke("friend"));
    assert!(!reg.revoke("friend"));
    assert!(reg.resolve(&raw, "").is_none());
    let master = reg.resolve("master", "master").unwrap();
    assert!(master.is_master);
    assert!(master.can_write());
}

#[test]
fn store_plays_library_diff_metadata_smartlists_and_audit() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(true, tmp.path().join("store.db"));
    store.start().unwrap();
    store
        .record_play(
            "t1",
            Some("Title"),
            Some("Artist"),
            Some("Album"),
            None,
            Some(1000),
            100.0,
        )
        .unwrap();
    store
        .record_play(
            "t1",
            Some("Title"),
            Some("Artist"),
            Some("Album"),
            None,
            Some(1000),
            100.0,
        )
        .unwrap();
    store
        .record_play(
            "t2",
            Some("Title 2"),
            Some("Artist"),
            Some("Album"),
            None,
            Some(1000),
            200.0,
        )
        .unwrap();
    let recent = store.recently_played(10, 0).unwrap();
    assert_eq!(recent["total"], 2);
    assert_eq!(recent["items"][0]["id"], "t2");
    assert!(recent["items"][0]["played_at"]
        .as_str()
        .unwrap()
        .ends_with('Z'));
    let stats = store.stats(0.0, 10).unwrap();
    assert_eq!(stats["total_plays"], 2);
    assert_eq!(stats["top_artists"][0]["artist"], "Artist");
    let series = store.plays_series(0.0).unwrap();
    assert!(!series.is_empty());

    let row = json!({
        "library_id": "i.1", "catalog_id": "c.1", "name": "One", "artist": "A",
        "album": "Al", "duration_ms": 100, "type": "library-songs",
        "attributes": {"name": "One"}
    });
    store
        .upsert_library_rows(std::slice::from_ref(&row))
        .unwrap();
    let first = store.library_added_since(0.0, 10, 0).unwrap();
    assert_eq!(first["total"], 1);
    let before = first["items"][0]["last_changed"].as_f64().unwrap();
    let mut changed = row.clone();
    changed["name"] = json!("One Renamed");
    store.upsert_library_rows(&[changed]).unwrap();
    let updated = store.library_updated_since(before, 10, 0).unwrap();
    assert_eq!(updated["total"], 1);
    assert_eq!(
        store.library_removed_since(1.0e18, 10, 0).unwrap()["total"],
        1
    );
    assert_eq!(store.library_count().unwrap(), 1);

    store
        .upsert_track_metadata(
            "i.1",
            "jellyfin",
            Some("jf1"),
            &json!(["Rock"]),
            Some(123),
            Some("/music/x.flac"),
            &json!({"x": 1}),
        )
        .unwrap();
    assert_eq!(store.track_metadata_count().unwrap(), 1);
    let with_md = store.library_with_metadata(10, 0).unwrap();
    assert_eq!(with_md[0]["metadata"]["source"], "jellyfin");
    assert_eq!(with_md[0]["metadata"]["genres"][0], "Rock");

    store
        .smartlist_add(
            "sl-1",
            "List",
            "desc",
            &json!([{"field": "title", "op": "contains", "value": "one"}]),
            "name",
            3,
            60,
        )
        .unwrap();
    let sl = store.smartlist_get("sl-1").unwrap().unwrap();
    assert_eq!(sl["name"], "List");
    assert_eq!(sl["limit"], 3);
    let mut fields = Map::new();
    fields.insert("name".into(), json!("Renamed"));
    store.smartlist_update("sl-1", &fields).unwrap();
    assert_eq!(
        store.smartlist_get("sl-1").unwrap().unwrap()["name"],
        "Renamed"
    );
    assert_eq!(store.smartlist_rows().unwrap().len(), 1);
    store.smartlist_delete("sl-1").unwrap();
    assert!(store.smartlist_get("sl-1").unwrap().is_none());

    store
        .audit_append(1.0, "master", "POST", "/api/x", 200)
        .unwrap();
    let audit = store.audit_since(0.0, 10, 0).unwrap();
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["path"], "/api/x");

    store.set_cursor("c", &json!({"v": 1})).unwrap();
    assert_eq!(store.get_cursor("c").unwrap().unwrap()["v"], 1);
    store.close();

    let disabled = Store::new(false, tmp.path().join("off.db"));
    assert!(matches!(
        disabled.recently_played(1, 0),
        Err(StoreError::Disabled)
    ));
}

#[test]
fn store_party_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(true, tmp.path().join("party.db"));
    store.start().unwrap();
    store
        .party_create("p1", "invitehash", "Party", "master")
        .unwrap();
    assert!(store
        .party_create("p2", "other", "Other", "master")
        .is_err());
    assert!(store.party_join("p1", "host", "hosthash", "Host").unwrap());
    assert!(!store
        .party_join("p1", "host2", "hosthash2", "Host")
        .unwrap());
    assert!(store.party_join("p1", "g1", "g1hash", "Alex").unwrap());
    let guest = store.party_guest_by_token("g1hash").unwrap().unwrap();
    assert_eq!(guest["id"], "g1");
    let (sid, created) = store
        .party_suggest("p1", "g1", "cat1", "Song", Some("Artist"), None)
        .unwrap()
        .unwrap();
    assert!(created);
    let again = store
        .party_suggest("p1", "g1", "cat1", "Song", Some("Artist"), None)
        .unwrap()
        .unwrap();
    assert!(!again.1);
    assert_eq!(again.0, sid);
    assert_eq!(store.party_vote("p1", &sid, "g1").unwrap(), Some(false));
    let state = store.party_public_state("p1", "g1").unwrap().unwrap();
    assert_eq!(state["suggestions"].as_array().unwrap().len(), 1);
    assert_eq!(state["suggestions"][0]["votes"], 1);
    assert_eq!(state["suggestions"][0]["voted"], true);

    let scheduled = store.party_schedule_next("p1").unwrap().unwrap();
    assert_eq!(scheduled["catalog_id"], "cat1");
    assert!(store.party_schedule_next("p1").unwrap().is_none());
    store.party_unschedule(&sid).unwrap();
    store.party_track_changed("p1", "cat1").unwrap();
    let state = store.party_public_state("p1", "g1").unwrap().unwrap();
    assert_eq!(state["current_track_id"], "cat1");
    assert!(store.party_remove_suggestion("p1", &sid).unwrap());
    assert!(!store.party_remove_suggestion("p1", &sid).unwrap());

    let invite = store.party_by_invite("invitehash").unwrap().unwrap();
    assert_eq!(invite["id"], "p1");
    assert!(store.party_rotate_invite("p1", "newhash").unwrap());
    assert!(store.party_by_invite("invitehash").unwrap().is_none());
    store.party_rotate_guest_keys("p1").unwrap();
    assert!(store.party_guest_by_token("g1hash").unwrap().is_none());
    assert!(store.party_guest_revoke("p1", "host").unwrap());
    assert!(store.party_close("p1").unwrap());
    assert!(store.party_active().unwrap().is_none());
}

#[test]
fn bridge_enrich_matches_normalized_artist_and_title() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(true, tmp.path().join("bridge.db"));
    store.start().unwrap();
    store
        .upsert_library_rows(&[
            json!({"library_id": "i.1", "name": "Hello, World!", "artist": "The Artist", "attributes": {}}),
            json!({"library_id": "i.2", "name": "Unmatched", "artist": "Nobody", "attributes": {}}),
        ])
        .unwrap();
    let rows = vec![
        json!({"source": "jellyfin", "source_id": "j1", "title": "hello world", "artist": "the artist", "album": "Alb", "genres": ["Rock"], "duration_ms": 500, "path": "/x", "raw": {}}),
        json!({"source": "plex", "source_id": "p1", "title": "Hello, World!", "artist": "Different", "album": "Alb", "genres": [], "duration_ms": 500, "path": null, "raw": {}}),
    ];
    let report = bridge::enrich(&store, &rows).unwrap();
    assert_eq!(report["matched"], 1);
    assert_eq!(report["fetched"], 2);
    assert_eq!(report["unmatched_count"], 1);
    assert_eq!(report["sources"], json!(["jellyfin", "plex"]));
    assert_eq!(store.track_metadata_count().unwrap(), 1);
}

#[test]
fn mock_kit_is_deterministic_and_stateful() {
    let a = MockKit::new();
    let b = MockKit::new();
    let pa = a.api_music("/v1/me/library/songs?limit=5").unwrap();
    let pb = b.api_music("/v1/me/library/songs?limit=5").unwrap();
    assert_eq!(pa, pb);
    assert_eq!(pa["data"].as_array().unwrap().len(), 5);
    assert!(a.api_music("/v1/catalog/us/songs/6400017/lyrics").is_ok());
    assert!(a
        .api_music("/v1/catalog/us/songs/does-not-exist/lyrics")
        .is_err());
    let before = a.now_playing();
    a.playback_command("pause").unwrap();
    let paused = a.now_playing();
    assert_eq!(paused["isPlaying"], false);
    let before_elapsed = before["elapsedMs"].as_i64().unwrap();
    let paused_elapsed = paused["elapsedMs"].as_i64().unwrap();
    assert!(paused_elapsed >= before_elapsed - 2000);
    a.playback_command("play").unwrap();
    assert_eq!(a.now_playing()["isPlaying"], true);

    let queue = a.queue_items();
    let ids: Vec<String> = queue
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    let mut rev = ids.clone();
    rev.reverse();
    a.queue_reorder(&rev).unwrap();
    let ids2: Vec<String> = a
        .queue_items()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids2, rev);
    assert!(a.queue_reorder(&["missing".into()]).is_err());
    assert!(a.play_song("nope").is_err());
    let created = a
        .raw_api(
            "/v1/me/library/playlists",
            "POST",
            Some(&json!({"attributes": {"name": "New List"}})),
        )
        .unwrap();
    assert_eq!(created["data"][0]["attributes"]["name"], "New List");
}
