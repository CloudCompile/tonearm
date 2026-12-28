mod common;

use axum::http::Method;
use common::{base_config, get_json, json, make_app, post_json, request};
use serde_json::{json, Value};
use tempfile::TempDir;
use tonearm::config::Config;

#[test]
fn config_defaults_are_safe() {
    let c = Config::from_env();
    assert!(!c.enable_writes, "writes must default OFF");
    assert!(!c.audio_enabled, "audio must default OFF");
    assert!(!c.strict_bind, "bind guard must default to warn-only");
    assert!(!c.store_enabled, "store must default OFF");
    assert_eq!(c.export_interval, 0, "scheduled exports must default OFF");
    assert!(!c.webhooks_enabled, "webhooks must default OFF");
    assert_eq!(c.digest_interval, 0, "scheduled digests must default OFF");
    assert!(!c.watcher_enabled, "the release watcher must default OFF");
    assert_eq!(
        c.smartlist_interval, 0,
        "scheduled smartlists must default OFF"
    );
    assert_eq!(c.host, "127.0.0.1");
    assert_eq!(c.port, 8188);
    assert_eq!(c.api_key, "", "no api key may ship set");
    assert!(c.cache_enabled, "read cache defaults on");
    assert!(c.audio_join_pad);
    assert!(!c.audio_loudnorm);
}

#[tokio::test]
async fn mock_health_and_security_headers() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, headers, bytes) = request(&app, Method::GET, "/health", None, &[]).await;
    assert_eq!(status, 200);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["browser"], "mock (TONEARM_MOCK=1)");
    assert_eq!(v["surface"], "1.0");
    assert_eq!(v["session"]["state"], "mock");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert_eq!(headers["x-tonearm-surface"], "1.0");
}

#[tokio::test]
async fn mock_library_routes() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    for resource in ["songs", "albums", "artists", "playlists", "music-videos"] {
        let (status, v) = get_json(&app, &format!("/api/library/{resource}?limit=3")).await;
        assert_eq!(status, 200, "{resource}: {v}");
        assert!(v["items"].is_array());
        assert!(v["items"].as_array().unwrap().len() <= 3);
        assert_eq!(v["count"], v["items"].as_array().unwrap().len());
    }
    let (_, songs) = get_json(&app, "/api/library/songs?limit=2").await;
    assert_eq!(songs["count"], 2);
    assert!(songs["next_offset"].as_i64().unwrap() > 0);

    let song_id = songs["items"][0]["library_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, item) = get_json(&app, &format!("/api/library/songs/{song_id}")).await;
    assert_eq!(status, 200);
    assert_eq!(item["library_id"], song_id);
    assert!(item["attributes"].is_object());

    let (status, rel) = get_json(&app, "/api/library/albums/m.al1/tracks?limit=2").await;
    assert_eq!(status, 200);
    assert!(rel["items"].is_array());
    assert_eq!(rel["items"].as_array().unwrap().len(), 2);

    let (status, recent) = get_json(&app, "/api/library/recently-added?limit=2").await;
    assert_eq!(status, 200);
    assert_eq!(recent["items"].as_array().unwrap().len(), 2);

    let (status, err) = get_json(&app, "/api/library/stations").await;
    assert_eq!(status, 404);
    assert_eq!(err["error"]["code"], "not_found");
}

#[tokio::test]
async fn mock_search_lyrics_and_export() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, search) = get_json(
        &app,
        "/api/catalog/search?term=mock&types=songs,albums&limit=3",
    )
    .await;
    assert_eq!(status, 200);
    assert!(!search["songs"].as_array().unwrap().is_empty());

    let (status, hints) = get_json(&app, "/api/catalog/hints?term=signal").await;
    assert_eq!(status, 200);
    assert!(hints["hints"].is_array());

    let (status, charts) = get_json(&app, "/api/catalog/charts?types=songs&limit=2").await;
    assert_eq!(status, 200);
    assert_eq!(charts["songs"].as_array().unwrap().len(), 2);

    let (status, by_ids) = get_json(&app, "/api/catalog/songs?ids=6400017").await;
    assert_eq!(status, 200);
    assert_eq!(by_ids["items"].as_array().unwrap().len(), 1);

    let (status, bad) = get_json(&app, "/api/catalog/search?term=mock&storefront=usa").await;
    assert_eq!(status, 400);
    assert_eq!(bad["error"]["code"], "bad_request");

    let (status, lyrics) = get_json(&app, "/api/catalog/songs/6400017/lyrics").await;
    assert_eq!(status, 200);
    assert_eq!(lyrics["song_id"], "6400017");
    assert_eq!(lyrics["lines"].as_array().unwrap().len(), 14);

    let (status, _, raw) = request(
        &app,
        Method::GET,
        "/api/catalog/songs/6400017/lyrics?raw=1",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&raw).contains("<tt:tt"));

    let (status, export) = get_json(&app, "/api/library/export?limit=2").await;
    assert_eq!(status, 200);
    assert!(export["song_count"].as_u64().unwrap() > 0);
    assert!(export["playlist_count"].as_u64().unwrap() >= 2);
    assert!(export["playlists"][0]["tracks"].is_array());

    let (status, plan) = json(
        &app,
        Method::POST,
        "/api/write/restore",
        Some(export.clone()),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        plan["playlists"].as_array().unwrap().len(),
        export["playlists"].as_array().unwrap().len()
    );
    assert!(plan["totals"]["catalog"].as_i64().unwrap() > 0);
    assert_eq!(plan["totals"]["unmatched"], 0);
}

#[tokio::test]
async fn mock_personal_and_library_playlist_tracks() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, recs) = get_json(&app, "/api/personal/recommendations").await;
    assert_eq!(status, 200);
    assert!(!recs["groups"].as_array().unwrap().is_empty());
    for uri in [
        "/api/personal/heavy-rotation",
        "/api/personal/recently-played",
        "/api/personal/made-for-you",
        "/api/library/search?term=mock",
    ] {
        let (status, _) = get_json(&app, uri).await;
        assert_eq!(status, 200, "{uri}");
    }
    let (status, tracks) = get_json(&app, "/api/library/playlists/m.pl1/tracks").await;
    assert_eq!(status, 200);
    assert!(!tracks["tracks"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn mock_playback_flow() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, now) = get_json(&app, "/api/playback/now-playing").await;
    assert_eq!(status, 200);
    assert!(now["isPlaying"].as_bool().unwrap());
    assert!(now["title"].is_string());
    assert!(now["elapsedMs"].as_i64().unwrap() >= 0);

    let (status, queue) = get_json(&app, "/api/playback/queue").await;
    assert_eq!(status, 200);
    let q = queue["items"].as_array().unwrap();
    assert_eq!(q.len(), 5);
    let ids: Vec<String> = q
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    let mut rev = ids.clone();
    rev.reverse();
    let (status, resp) = json(
        &app,
        Method::PUT,
        "/api/playback/queue",
        Some(json!({"ids": rev})),
        &[],
    )
    .await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["ok"], true);
    let (_, queue2) = get_json(&app, "/api/playback/queue").await;
    assert_eq!(queue2["items"][0]["id"], rev[0]);

    let (status, bad) = json(
        &app,
        Method::PUT,
        "/api/playback/queue",
        Some(json!({"ids": ["nope"]})),
        &[],
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(bad["error"]["code"], "not_found");

    for uri in [
        "/api/playback/pause",
        "/api/playback/play",
        "/api/playback/toggle",
        "/api/playback/next",
        "/api/playback/previous",
    ] {
        let (status, _) = json(&app, Method::POST, uri, None, &[]).await;
        assert_eq!(status, 200, "{uri}");
        let (_, np) = get_json(&app, "/api/playback/now-playing").await;
        assert!(np["isPlaying"].is_boolean());
    }
    let (status, _) = json(&app, Method::POST, "/api/playback/dance", None, &[]).await;
    assert_eq!(status, 404);

    let (status, vol) = json(&app, Method::POST, "/api/playback/volume/0.5", None, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(vol["volume"], 0.5);
    let (status, _bad) = json(&app, Method::POST, "/api/playback/volume/2", None, &[]).await;
    assert_eq!(status, 400);
    let (status, _) = json(&app, Method::POST, "/api/playback/shuffle/on", None, &[]).await;
    assert_eq!(status, 200);
    let (status, _) = json(&app, Method::POST, "/api/playback/shuffle/yes", None, &[]).await;
    assert_eq!(status, 400);
    let (status, rep) = json(&app, Method::POST, "/api/playback/repeat/2", None, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(rep["repeat"], 2);
    let (status, _) = json(&app, Method::POST, "/api/playback/repeat/3", None, &[]).await;
    assert_eq!(status, 400);

    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/play-song/6400017",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (_, now) = get_json(&app, "/api/playback/now-playing").await;
    assert_eq!(now["id"], "6400017");

    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/play-next?catalog_id=6400034",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/play-later?catalog_id=6400051",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/play-collection?kind=album&id=m.al1",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/back?threshold_ms=5000",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _bad) = json(
        &app,
        Method::POST,
        "/api/playback/back?threshold_ms=999999",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn mock_favorites_playlist_and_writes() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.favorites_playlist_name = "Mock Favorites".into();
    let (_state, app) = make_app(cfg);

    let (status, favs) = get_json(&app, "/api/favorites").await;
    assert_eq!(status, 200, "{favs}");
    assert_eq!(favs["playlist_id"], "m.pl1");
    assert_eq!(favs["count"], 5);

    let (status, _) = json(
        &app,
        Method::POST,
        "/api/write/favorites/6400017?library_key=false",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::DELETE,
        "/api/write/favorites/6400017",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);

    let (status, rating) = get_json(&app, "/api/write/ratings/songs/6400017").await;
    assert_eq!(status, 200);
    assert!(rating["value"].is_number() || rating["value"].is_null());
    let (status, _) = json(
        &app,
        Method::PUT,
        "/api/write/ratings/songs/6400017?rating=like",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, bad) = json(
        &app,
        Method::PUT,
        "/api/write/ratings/songs/6400017?value=like",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 400, "{bad}");
    assert!(bad["error"]["hint"].as_str().unwrap().contains("rating"));

    let (status, added) = post_json(&app, "/api/write/library/add", json!(["6400017"])).await;
    assert_eq!(status, 200);
    assert_eq!(added["status"], 202);
    let (status, _) = json(&app, Method::DELETE, "/api/write/library/i.123", None, &[]).await;
    assert_eq!(status, 200);
    let (status, albums) = post_json(&app, "/api/write/library/add-albums", json!(["m.al1"])).await;
    assert_eq!(status, 200);
    assert_eq!(albums["status"], 202);
    let (status, _) = json(
        &app,
        Method::DELETE,
        "/api/write/library/albums/m.al1",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);

    let (status, created) = json(
        &app,
        Method::POST,
        "/api/write/playlists?name=Test%20List&description=desc",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let pid = created["playlist_id"].as_str().unwrap().to_string();
    let (status, _) = post_json(
        &app,
        &format!("/api/write/playlists/{pid}/tracks"),
        json!(["6400017", "6400034"]),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::PUT,
        &format!("/api/write/playlists/{pid}/tracks"),
        Some(json!(["m.s2"])),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::PATCH,
        &format!("/api/write/playlists/{pid}?name=Renamed"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::DELETE,
        &format!("/api/write/playlists/{pid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);

    let (status, _) = json(&app, Method::POST, "/api/write/playlists", None, &[]).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn mock_sweeps_routes() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, plan) = get_json(&app, "/api/write/sweeps/dedupe").await;
    assert_eq!(status, 200, "{plan}");
    assert!(plan["library_size"].as_i64().unwrap() > 0);
    assert!(plan["groups"].is_array());

    let (status, rate) = get_json(
        &app,
        "/api/write/sweeps/rate?artist=Mock%20Artist%201&limit=2",
    )
    .await;
    assert_eq!(status, 200);
    assert!(rate["would_heart"].as_i64().unwrap() <= 2);
    assert_eq!(
        rate["songs"].as_array().unwrap().len(),
        rate["would_heart"].as_u64().unwrap() as usize
    );

    let (status, never) = get_json(&app, "/api/write/sweeps/never-played?limit=2").await;
    assert_eq!(status, 200);
    assert_eq!(never["play_count_available"], true);
    assert!(never["songs"].as_array().unwrap().len() <= 2);

    let (status, digest) = get_json(&app, "/api/write/sweeps/digest").await;
    assert_eq!(status, 200);
    assert!(digest["generated_at"].as_str().unwrap().ends_with('Z'));

    let (status, report) = json(
        &app,
        Method::POST,
        "/api/write/sweeps/dedupe?execute=1",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(report["ok"], true);
    let (status, report) = json(
        &app,
        Method::POST,
        "/api/write/sweeps/rate?execute=1&limit=2",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(report["ok"], true);
}

#[tokio::test]
async fn history_store_routes_and_diff() {
    let tmp = TempDir::new().unwrap();
    let (state, app) = make_app(base_config(&tmp));
    state
        .store
        .record_play(
            "6400017",
            Some("Signal"),
            Some("Mock Artist 1"),
            Some("Synth Sessions"),
            None,
            Some(180000),
            1_700_000_000.0,
        )
        .unwrap();
    state
        .store
        .record_play(
            "6400017",
            Some("Signal"),
            Some("Mock Artist 1"),
            Some("Synth Sessions"),
            None,
            Some(180000),
            1_700_000_000.0,
        )
        .unwrap();
    state
        .store
        .record_play(
            "6400034",
            Some("Vapor"),
            Some("Mock Artist 2"),
            Some("Night Bus"),
            None,
            Some(200000),
            1_700_003_600.0,
        )
        .unwrap();

    let (status, recent) = get_json(&app, "/api/history/recently-played").await;
    assert_eq!(status, 200);
    assert_eq!(recent["total"], 2);
    assert_eq!(recent["count"], 2);
    let (status, stats) = get_json(&app, "/api/history/stats?window=all").await;
    assert_eq!(status, 200);
    assert_eq!(stats["total_plays"], 2);
    assert_eq!(stats["top_tracks"][0]["plays"], 1);
    let (status, series) = get_json(&app, "/api/history/stats/series?days=30").await;
    assert_eq!(status, 200);
    assert!(series["series"].is_array());
    let (status, _bad) = get_json(&app, "/api/history/stats?window=year").await;
    assert_eq!(status, 400);

    let rows: Vec<Value> = state
        .store
        .library_rows()
        .unwrap()
        .into_iter()
        .take(2)
        .collect();
    state.store.upsert_library_rows(&rows).unwrap();
    state
        .store
        .set_cursor("library.walk", &json!({"ran": true, "rows": rows.len()}))
        .unwrap();
    let (status, diff) = get_json(&app, "/api/library/diff?since=0").await;
    assert_eq!(status, 200);
    assert_eq!(
        diff["added"]["total"].as_i64().unwrap() as usize,
        rows.len()
    );
    assert!(diff["walk"].is_object());
    let (status, _fut) = get_json(&app, "/api/library/diff?since=9999999999").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn store_disabled_routes_answer_501() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.store_enabled = false;
    cfg.enable_writes = false;
    cfg.webhooks_enabled = false;
    cfg.jellyfin_url.clear();
    cfg.plex_url.clear();
    let (_state, app) = make_app(cfg);
    for (method, uri, code) in [
        (
            Method::GET,
            "/api/history/recently-played",
            "store_disabled",
        ),
        (Method::GET, "/api/library/diff?since=0", "store_disabled"),
        (Method::GET, "/api/smartlists", "store_disabled"),
        (Method::GET, "/api/watcher", "store_disabled"),
        (Method::GET, "/api/webhooks", "webhooks_disabled"),
        (Method::GET, "/api/bridge/status", "bridge_disabled"),
        (
            Method::POST,
            "/api/write/favorites/6400017",
            "writes_disabled",
        ),
        (
            Method::POST,
            "/api/write/sweeps/dedupe?execute=1",
            "writes_disabled",
        ),
    ] {
        let (status, v) = json(&app, method, uri, None, &[]).await;
        assert_eq!(status, 501, "{uri}: {v}");
        assert_eq!(v["error"]["code"], code, "{uri}");
    }
    let (status, v) = json(&app, Method::POST, "/api/watcher/refresh", None, &[]).await;
    assert_eq!(status, 501);
    assert_eq!(v["error"]["code"], "watcher_disabled");
    let (status, v) = get_json(&app, "/api/write/ratings/songs/6400017").await;
    assert_eq!(status, 501);
    assert_eq!(v["error"]["code"], "writes_disabled");
}

#[tokio::test]
async fn batch_route_combines_reads_and_rejects_bad_requests() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, v) = json(
        &app,
        Method::POST,
        "/api/batch",
        Some(json!({"requests": [
            {"path": "/api/library/songs", "params": {"limit": "2"}},
            {"path": "/api/catalog/search", "params": {"term": "mock", "types": "songs", "limit": 2}},
            {"path": "/api/catalog/nope", "params": {"ids": "x"}}
        ]})),
        &[],
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["status"], 200);
    assert_eq!(arr[0]["body"]["count"], 2);
    assert_eq!(arr[1]["status"], 200);
    assert_eq!(arr[2]["status"], 404);
    assert_eq!(arr[2]["body"]["error"]["code"], "not_found");

    let (status, mutation) = json(
        &app,
        Method::POST,
        "/api/batch",
        Some(json!({"requests": [{"path": "/api/playback/play-song/1"}]})),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(mutation[0]["status"], 405);
    assert_eq!(mutation[0]["body"]["error"]["code"], "method_not_allowed");

    for body in [
        json!({"requests": [{"path": "/api/batch"}]}),
        json!({"requests": [{"path": "/api/stream"}]}),
        json!({"requests": [{"path": "/api/audio/stream.mp3"}]}),
        json!({"requests": [{"path": "/metrics"}]}),
        json!({"requests": [{"path": "/api/library/songs", "params": {"nested": {"x": 1}}}]}),
        json!({"requests": vec![json!({"path": "/api/library/songs"}); 11]}),
    ] {
        let (status, err) = json(&app, Method::POST, "/api/batch", Some(body), &[]).await;
        assert_eq!(status, 400, "{err}");
        assert_eq!(err["error"]["code"], "bad_request");
    }
}

#[tokio::test]
async fn auth_guard_bearer_query_scope_and_audit() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.api_key = "secret-master".into();
    let (state, app) = make_app(cfg);
    let (_, raw_friend) = state.keys.add("friend", &["read".into()], 0).unwrap();

    let (status, err) = get_json(&app, "/api/library/songs").await;
    assert_eq!(status, 401);
    assert_eq!(err["error"]["code"], "unauthorized");

    let (status, _) = json(
        &app,
        Method::GET,
        "/api/library/songs",
        None,
        &[("Authorization", "Bearer secret-master")],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = get_json(&app, "/api/library/songs?api_key=secret-master").await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::GET,
        "/api/library/songs",
        None,
        &[("Authorization", "Bearer wrong")],
    )
    .await;
    assert_eq!(status, 401);

    let friend_auth = format!("Bearer {raw_friend}");
    let (status, _) = json(
        &app,
        Method::GET,
        "/api/library/songs",
        None,
        &[("Authorization", &friend_auth)],
    )
    .await;
    assert_eq!(status, 200);
    let (status, err) = json(
        &app,
        Method::POST,
        "/api/playback/pause",
        None,
        &[("Authorization", &friend_auth)],
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(err["error"]["code"], "insufficient_scope");
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/pause",
        None,
        &[("Authorization", "Bearer secret-master")],
    )
    .await;
    assert_eq!(status, 200);

    let (status, audit) = json(
        &app,
        Method::GET,
        "/api/audit",
        None,
        &[("Authorization", "Bearer secret-master")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(audit["source"], "store");
    assert!(audit["total"].as_i64().unwrap() >= 1);
    assert_eq!(audit["items"][0]["key_id"], "master");
    assert_eq!(audit["items"][0]["path"], "/api/playback/pause");

    let (status, err) = json(
        &app,
        Method::GET,
        "/api/audit",
        None,
        &[("Authorization", &friend_auth)],
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(err["error"]["code"], "audit_admin_only");

    let (_, raw_limited) = state.keys.add("limited", &["read".into()], 1).unwrap();
    let hdr = format!("Bearer {raw_limited}");
    let (status, _) = json(
        &app,
        Method::GET,
        "/api/playback/now-playing",
        None,
        &[("Authorization", &hdr)],
    )
    .await;
    assert_eq!(status, 200);
    let (status, err) = json(
        &app,
        Method::GET,
        "/api/playback/now-playing",
        None,
        &[("Authorization", &hdr)],
    )
    .await;
    assert_eq!(status, 429);
    assert_eq!(err["error"]["code"], "rate_limited");

    assert!(state.keys.revoke("friend"));
    let (status, _) = json(
        &app,
        Method::GET,
        "/api/library/songs",
        None,
        &[("Authorization", &friend_auth)],
    )
    .await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn error_envelope_not_found_and_method_not_allowed() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, err) = get_json(&app, "/api/definitely-not-a-route").await;
    assert_eq!(status, 404);
    assert_eq!(err["error"]["code"], "not_found");
    assert!(err["error"]["hint"].is_string());
    let (status, err) = json(&app, Method::PUT, "/health", None, &[]).await;
    assert_eq!(status, 405);
    assert_eq!(err["error"]["code"], "method_not_allowed");
}

#[tokio::test]
async fn static_pages_and_assets_are_served_with_csp() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    for uri in [
        "/demo",
        "/party",
        "/party/join",
        "/party/abc",
        "/ledger",
        "/radar",
        "/bench",
        "/tidbyt",
        "/tidbyt-status",
        "/serial",
    ] {
        let (status, headers, bytes) = request(&app, Method::GET, uri, None, &[]).await;
        assert_eq!(status, 200, "{uri}");
        assert!(headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html"));
        assert!(headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'"));
        assert!(!bytes.is_empty());
    }
    let (status, headers, _) = request(&app, Method::GET, "/sites/common.css", None, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "text/css");
    let (status, _, _) = request(&app, Method::GET, "/sites/nope.js", None, &[]).await;
    assert_eq!(status, 404);
    let (status, _, _) = request(&app, Method::GET, "/sites/..%2F..%2Fsecret", None, &[]).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn overlay_and_metrics_routes() {
    let tmp = TempDir::new().unwrap();
    let (state, app) = make_app(base_config(&tmp));
    let snap = json!({
        "isPlaying": true, "state": 2, "title": "Song", "artist": "Artist",
        "album": "Album", "id": "1", "durationMs": 120000, "elapsedMs": 62000,
        "progress": 0.5, "volume": 0.5, "shuffle": "songs", "repeat": 2, "artworkUrl": null
    });
    state.remember_stream(&snap);
    let (status, j) = get_json(&app, "/api/overlay/now-playing.json").await;
    assert_eq!(status, 200);
    assert_eq!(j["title"], "Song");
    let (status, _, txt) =
        request(&app, Method::GET, "/api/overlay/now-playing.txt", None, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&txt), "Song — Artist\n");
    let (status, _, txt) = request(
        &app,
        Method::GET,
        "/api/overlay/now-playing.txt?format=%7Belapsed%7D%20%7Bduration%7D",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&txt), "1:02 2:00\n");

    let (status, headers, body) = request(&app, Method::GET, "/metrics", None, &[]).await;
    assert_eq!(status, 200);
    assert!(headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("tonearm_renderer_consecutive_failures"));
    assert!(text.contains("# TYPE"));
}

#[tokio::test]
async fn audio_routes_are_honest_in_mock_mode() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    for uri in [
        "/api/audio/stream.mp3",
        "/api/audio/stream.ogg",
        "/api/audio/stream.opus",
        "/api/audio/stream.pcm",
        "/api/audio/status",
    ] {
        let (status, v) = get_json(&app, uri).await;
        assert_eq!(status, 404, "{uri}");
        assert_eq!(v["error"]["code"], "not_found");
        assert!(v["error"]["hint"].as_str().unwrap().contains("mock mode"));
    }
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/playback/play-song/missing",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 502);
}

#[tokio::test]
async fn debug_passthrough_and_device_routes() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.api_key = "secret".into();
    let (_state, app) = make_app(cfg);
    let hdr = [("Authorization", "Bearer secret")];
    let (status, dbg) = get_json(&app, "/api/debug?api_key=secret").await;
    assert_eq!(status, 200);
    assert!(dbg["renderer"].is_object());
    assert!(dbg["recent_calls"].is_array());

    let (status, pass) = get_json(
        &app,
        "/api/amp-api/v1/catalog/us/search?term=mock&types=songs&limit=1&api_key=secret",
    )
    .await;
    assert_eq!(status, 200);
    assert!(pass["results"]["songs"]["data"].is_array());

    let (status, ack) = json(
        &app,
        Method::POST,
        "/api/device/tidbyt/report",
        Some(json!({"device": "tidbyt-a2dp", "version": "1.2.3", "wifi_rssi": -42})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ack["ok"], true);
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/device/tidbyt/update",
        Some(json!({"device": "tidbyt-a2dp", "version": "1.2.4"})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    let (status, cmd) = json(
        &app,
        Method::GET,
        "/api/device/tidbyt/cmd?device=tidbyt-a2dp&version=1.2.3",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(cmd["cmd"], "update");
    let (status, ack) = json(
        &app,
        Method::POST,
        "/api/device/tidbyt/report",
        Some(json!({"device": "tidbyt-a2dp", "version": "1.2.4"})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ack["ok"], true);
    let (_, cmd) = json(
        &app,
        Method::GET,
        "/api/device/tidbyt/cmd?device=tidbyt-a2dp&version=1.2.4",
        None,
        &hdr,
    )
    .await;
    assert_eq!(cmd["cmd"], "none");

    let (status, _) = json(
        &app,
        Method::POST,
        "/api/device/tidbyt/opencode",
        Some(json!({"session_id": "s1", "state": "busy", "project": "p"})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    let (status, snap) = get_json(&app, "/api/device/tidbyt/status?api_key=secret").await;
    assert_eq!(status, 200);
    assert_eq!(snap["devices"]["tidbyt-a2dp"]["version"], "1.2.4");
    assert_eq!(snap["opencode"]["s1"]["state"], "busy");

    let (status, _) = json(&app, Method::POST, "/api/device/tidbyt/logs", None, &hdr).await;
    assert_eq!(status, 200);
    let (status, _, _) = request(&app, Method::POST, "/api/device/tidbyt/logs", None, &[]).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn serial_routes_store_ops_results_and_console() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, _posted) =
        post_json(&app, "/api/device/serial/ops", json!({"op": "chip_id"})).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn serial_ops_results_console_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.api_key = "secret".into();
    let (_state, app) = make_app(cfg);
    let hdr = [("Authorization", "Bearer secret")];
    let (status, _) = json(
        &app,
        Method::POST,
        "/api/device/serial/ops",
        Some(json!({"op": "chip_id"})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    let (status, ops) = json(
        &app,
        Method::GET,
        "/api/device/serial/ops?pop=0",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ops["ops"].as_array().unwrap().len(), 1);
    let (status, ops) = json(
        &app,
        Method::GET,
        "/api/device/serial/ops?pop=1",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ops["ops"].as_array().unwrap().len(), 1);
    let (_, ops) = json(
        &app,
        Method::GET,
        "/api/device/serial/ops?pop=1",
        None,
        &hdr,
    )
    .await;
    assert_eq!(ops["ops"].as_array().unwrap().len(), 0);

    let (status, _) = json(
        &app,
        Method::POST,
        "/api/device/serial/results",
        Some(json!({"ok": true, "op": "chip_id"})),
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    let (status, results) = json(
        &app,
        Method::GET,
        "/api/device/serial/results?n=5",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(results["results"].as_array().unwrap().len(), 1);
    let (status, logs) = json(
        &app,
        Method::GET,
        "/api/device/serial/console?n=5",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert!(logs["log"].is_array());
    let (status, _) = json(
        &app,
        Method::GET,
        "/api/device/serial/file?url=http%3A%2F%2Fevil.example%2Fx",
        None,
        &hdr,
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn voice_command_dry_run_and_execute() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, dry) = post_json(
        &app,
        "/api/voice/command",
        json!({"text": "pause", "execute": false}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(dry["intent"], "transport");
    assert_eq!(dry["action"]["command"], "pause");
    assert_eq!(dry["executed"], false);

    let (status, ex) = post_json(
        &app,
        "/api/voice/command",
        json!({"text": "play some Signal", "execute": true}),
    )
    .await;
    assert_eq!(status, 200, "{ex}");
    assert_eq!(ex["intent"], "play_query");
    assert_eq!(ex["executed"], true);
    assert!(ex["action"]["id"].is_string());

    let (status, _bad) = post_json(&app, "/api/voice/command", json!({"text": "  "})).await;
    assert_eq!(status, 400);
    let (status, un) = post_json(
        &app,
        "/api/voice/command",
        json!({"text": "make me a sandwich"}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(un["intent"], "unmatched");
}

#[tokio::test]
async fn smartlists_crud_preview_and_validation() {
    let tmp = TempDir::new().unwrap();
    let (state, app) = make_app(base_config(&tmp));
    state
        .store
        .upsert_library_rows(&[json!({
            "library_id": "i.1", "catalog_id": "c.1", "name": "Signal One",
            "artist": "Mock Artist", "album": "Mock Album", "duration_ms": 100000,
            "type": "library-songs", "attributes": {"name": "Signal One", "artistName": "Mock Artist"}
        })])
        .unwrap();

    let (status, err) = post_json(
        &app,
        "/api/smartlists",
        json!({"name": "Bad", "rules": [{"field": "nope", "op": "eq", "value": 1}]}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(err["error"]["code"], "bad_rule");

    let (status, created) = post_json(
        &app,
        "/api/smartlists",
        json!({"name": "Signals", "description": "test", "rules": [{"field": "title", "op": "contains", "value": "signal"}], "sort": "name", "limit": 5}),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["name"], "Signals");
    assert_eq!(created["limit"], 5);

    let (status, listed) = get_json(&app, "/api/smartlists").await;
    assert_eq!(status, 200);
    assert_eq!(listed["enabled"], true);
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    let (status, preview) = get_json(&app, &format!("/api/smartlists/{id}/preview")).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["id"], id);
    assert!(preview["count"].as_i64().unwrap() <= 5);

    let (status, updated) = json(
        &app,
        Method::PATCH,
        &format!("/api/smartlists/{id}"),
        Some(json!({"name": "Signals 2", "sort": "added_desc"})),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(updated["name"], "Signals 2");
    let (status, _bad) = json(
        &app,
        Method::PATCH,
        &format!("/api/smartlists/{id}"),
        Some(json!({"sort": "nonsense"})),
        &[],
    )
    .await;
    assert_eq!(status, 400);

    let (status, _) = json(
        &app,
        Method::POST,
        &format!("/api/smartlists/{id}/refresh"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::DELETE,
        &format!("/api/smartlists/{id}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, err) = get_json(&app, &format!("/api/smartlists/{id}")).await;
    assert_eq!(status, 404);
    assert_eq!(err["error"]["code"], "not_found");
}

#[tokio::test]
async fn party_full_flow() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, created) = post_json(&app, "/api/party", json!({"name": "Friday Party"})).await;
    assert_eq!(status, 200, "{created}");
    let party_id = created["party_id"].as_str().unwrap().to_string();
    let invite = created["invite"].as_str().unwrap().to_string();
    assert!(created["invite_path"]
        .as_str()
        .unwrap()
        .starts_with("/party/join?invite="));
    assert_eq!(created["invite_url"], created["invite_path"]);

    let (status, active) = get_json(&app, "/api/party/active").await;
    assert_eq!(status, 200);
    assert_eq!(active["id"], party_id);
    assert_eq!(active["guests"].as_array().unwrap().len(), 1);

    let (status, guest) = post_json(
        &app,
        "/api/party/join",
        json!({"invite": invite, "name": "Alex"}),
    )
    .await;
    assert_eq!(status, 200, "{guest}");
    let party_key = guest["party_key"].as_str().unwrap().to_string();
    let guest_hdr = [("X-Party-Key", party_key.as_str())];

    let (status, st) = json(
        &app,
        Method::GET,
        &format!("/api/party/{party_id}"),
        None,
        &guest_hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(st["name"], "Friday Party");

    let (status, search) = json(
        &app,
        Method::GET,
        &format!("/api/party/{party_id}/search?term=mock"),
        None,
        &guest_hdr,
    )
    .await;
    assert_eq!(status, 200, "{search}");
    assert!(!search["items"].as_array().unwrap().is_empty());
    let catalog_id = search["items"][0]["id"].as_str().unwrap().to_string();

    let (status, suggested) = json(
        &app,
        Method::POST,
        &format!("/api/party/{party_id}/suggest"),
        Some(json!({"catalog_id": catalog_id})),
        &guest_hdr,
    )
    .await;
    assert_eq!(status, 200, "{suggested}");
    assert_eq!(suggested["ok"], true);

    let (status, st) = json(
        &app,
        Method::GET,
        &format!("/api/party/{party_id}"),
        None,
        &guest_hdr,
    )
    .await;
    assert_eq!(status, 200);
    let suggestions = st["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1);
    let suggestion_id = suggestions[0]["id"].as_str().unwrap().to_string();
    assert_eq!(suggestions[0]["voted"], true);

    let (status, guest2) = post_json(
        &app,
        "/api/party/join",
        json!({"invite": invite, "name": "Sam"}),
    )
    .await;
    assert_eq!(status, 200);
    let g2_hdr = [("X-Party-Key", guest2["party_key"].as_str().unwrap())];
    let (status, voted) = json(
        &app,
        Method::POST,
        &format!("/api/party/{party_id}/suggestions/{suggestion_id}/vote"),
        Some(json!({"vote": true})),
        &g2_hdr,
    )
    .await;
    assert_eq!(status, 200, "{voted}");
    let (status, st) = json(
        &app,
        Method::GET,
        &format!("/api/party/{party_id}"),
        None,
        &g2_hdr,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(st["suggestions"][0]["votes"], 2);

    let remove_guest_id = st["guests"][2]["id"].as_str().unwrap().to_string();
    let (status, _) = json(
        &app,
        Method::DELETE,
        &format!("/api/party/{party_id}/suggestions/{suggestion_id}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, removed) = json(
        &app,
        Method::DELETE,
        &format!("/api/party/{party_id}/guests/{remove_guest_id}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{removed}");

    let (status, rotated) = json(
        &app,
        Method::POST,
        &format!("/api/party/{party_id}/rotate-invite"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{rotated}");
    let new_invite = rotated["invite"].as_str().unwrap().to_string();
    assert_ne!(new_invite, invite);
    let (status, _) = post_json(
        &app,
        "/api/party/join",
        json!({"invite": invite, "name": "OldLink"}),
    )
    .await;
    assert_eq!(status, 404);

    let (status, _) = json(
        &app,
        Method::POST,
        &format!("/api/party/{party_id}/close"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let (status, err) = get_json(&app, "/api/party/active").await;
    assert_eq!(status, 404, "{err}");
}

#[tokio::test]
async fn party_guest_credentials_bypass_api_key_but_not_host_actions() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = base_config(&tmp);
    cfg.api_key = "secret".into();
    let (_state, app) = make_app(cfg);
    let master = [("Authorization", "Bearer secret")];
    let (status, created) = json(
        &app,
        Method::POST,
        "/api/party",
        Some(json!({"name": "Keyed Party"})),
        &master,
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let pid = created["party_id"].as_str().unwrap().to_string();
    let invite = created["invite"].as_str().unwrap().to_string();

    let (status, _) = post_json(
        &app,
        "/api/party/join",
        json!({"invite": invite, "name": "Guest"}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = json(
        &app,
        Method::DELETE,
        &format!("/api/party/{pid}/suggestions/nope"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 401);
    let (status, err) = json(
        &app,
        Method::DELETE,
        &format!("/api/party/{pid}/suggestions/nope"),
        None,
        &master,
    )
    .await;
    assert_eq!(status, 404, "{err}");
}

#[tokio::test]
async fn dev_fixtures_only_exist_in_mock_mode() {
    let tmp = TempDir::new().unwrap();
    let (_state, app) = make_app(base_config(&tmp));
    let (status, sets) = get_json(&app, "/api/dev/party-fixtures").await;
    assert_eq!(status, 200);
    assert_eq!(sets["sets"].as_array().unwrap().len(), 5);
    let (status, seeded) = json(
        &app,
        Method::POST,
        "/api/dev/party-fixtures?set=demo",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{seeded}");
    assert_eq!(seeded["guests"], 3);
    assert_eq!(seeded["suggestions"], 3);
    let (status, active) = get_json(&app, "/api/party/active").await;
    assert_eq!(status, 200);
    assert_eq!(active["id"], "party_breakui");
    assert_eq!(active["guests"].as_array().unwrap().len(), 3);
    let (status, bad) = json(
        &app,
        Method::POST,
        "/api/dev/party-fixtures?set=unknown",
        None,
        &[],
    )
    .await;
    assert_eq!(status, 400, "{bad}");
}
