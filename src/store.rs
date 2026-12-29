use crate::error::ApiError;
use crate::keys::{hex, url_token};
use crate::util::{format_iso, now_secs};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug)]
pub enum StoreError {
    Disabled,
    Db(String),
    NotFound,
    Conflict(String),
    BadRequest(String),
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Db(e.to_string())
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Disabled => ApiError::disabled(
                "store_disabled",
                "the local store is disabled — set TONEARM_STORE=1 (data lives only on your volume either way)",
            ),
            StoreError::NotFound => ApiError::new(404, "not_found", "no such resource"),
            StoreError::Conflict(m) => ApiError::new(409, "conflict", m),
            StoreError::BadRequest(m) => ApiError::bad_request(m),
            StoreError::Db(m) => ApiError::internal(format!("store error: {m}")),
        }
    }
}

pub fn digest_secret(secret: &str) -> String {
    let mut h = Sha256::new();
    h.update(secret.as_bytes());
    hex(&h.finalize())
}

pub struct Store {
    pub enabled: bool,
    pub path: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl Store {
    pub fn new(enabled: bool, path: PathBuf) -> Self {
        Self {
            enabled,
            path,
            conn: Mutex::new(None),
        }
    }

    pub fn start(&self) -> Result<(), StoreError> {
        if !self.enabled {
            return Ok(());
        }
        let mut guard = self.conn.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        let conn = Connection::open(&self.path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=10000; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        migrate(&conn)?;
        *guard = Some(conn);
        Ok(())
    }

    pub fn close(&self) {
        if let Ok(mut g) = self.conn.lock() {
            *g = None;
        }
    }

    pub fn require(&self) -> Result<MutexGuard<'_, Option<Connection>>, StoreError> {
        if !self.enabled {
            return Err(StoreError::Disabled);
        }
        let guard = self.conn.lock().unwrap();
        if guard.is_none() {
            return Err(StoreError::Disabled);
        }
        Ok(guard)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_play(
        &self,
        track_id: &str,
        title: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
        artwork: Option<&str>,
        duration_ms: Option<i64>,
        started_at: f64,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO plays(track_id,title,artist,album,artwork,duration_ms,started_at) VALUES(?,?,?,?,?,?,?)",
            params![track_id, title, artist, album, artwork, duration_ms, started_at],
        )?;
        Ok(())
    }

    pub fn recently_played(&self, limit: i64, offset: i64) -> Result<Value, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let limit = limit.clamp(1, 500);
        let offset = offset.max(0);
        let mut stmt = conn.prepare(
            "SELECT track_id,title,artist,album,artwork,duration_ms,started_at FROM plays ORDER BY started_at DESC,id DESC LIMIT ? OFFSET ?",
        )?;
        let rows: Vec<Value> = stmt
            .query_map(params![limit, offset], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "title": r.get::<_, Option<String>>(1)?,
                    "artist": r.get::<_, Option<String>>(2)?,
                    "album": r.get::<_, Option<String>>(3)?,
                    "artwork": r.get::<_, Option<String>>(4)?,
                    "duration_ms": r.get::<_, Option<i64>>(5)?,
                    "played_at": format_iso(r.get::<_, f64>(6)?)
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0))?;
        let nxt = offset + rows.len() as i64;
        Ok(json!({
            "total": total, "count": rows.len(), "items": rows,
            "next_offset": if nxt < total && !rows.is_empty() { Some(nxt) } else { None }
        }))
    }

    pub fn trim_plays(&self, max_rows: i64) -> Result<(), StoreError> {
        if max_rows <= 0 {
            return Ok(());
        }
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        conn.execute(
            "DELETE FROM plays WHERE id NOT IN (SELECT id FROM plays ORDER BY started_at DESC,id DESC LIMIT ?)",
            params![max_rows],
        )?;
        Ok(())
    }

    pub fn upsert_library_rows(&self, rows: &[Value]) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let now = now_secs();
        for r in rows {
            let lid = r
                .get("library_id")
                .and_then(|x| x.as_str())
                .or_else(|| r.get("id").and_then(|x| x.as_str()));
            let Some(lid) = lid else { continue };
            let name = r.get("name").and_then(|x| x.as_str());
            let artist = r.get("artist").and_then(|x| x.as_str());
            let album = r.get("album").and_then(|x| x.as_str());
            let catalog = r.get("catalog_id").and_then(|x| x.as_str());
            let duration = r.get("duration_ms").and_then(|x| x.as_i64());
            let kind = r
                .get("type")
                .and_then(|x| x.as_str())
                .or_else(|| r.get("kind").and_then(|x| x.as_str()));
            let attrs = serde_json::to_string(r.get("attributes").unwrap_or(&json!({})))
                .unwrap_or_else(|_| "{}".into());
            let existing = conn
                .query_row(
                    "SELECT name,artist,album,catalog_id,duration_ms,attributes,first_seen FROM library WHERE library_id=?",
                    params![lid],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<i64>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, Option<f64>>(6)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((on, oa, oal, oc, od, oattrs, first)) = existing {
                let changed = on.as_deref() != name
                    || oa.as_deref() != artist
                    || oal.as_deref() != album
                    || oc.as_deref() != catalog
                    || od != duration
                    || oattrs.as_deref() != Some(attrs.as_str());
                conn.execute(
                    "UPDATE library SET catalog_id=?,name=?,artist=?,album=?,duration_ms=?,kind=?,attributes=?,last_seen=?,last_changed=? WHERE library_id=?",
                    params![catalog, name, artist, album, duration, kind, attrs, now, if changed { now } else { first.unwrap_or(now) }, lid],
                )?;
            } else {
                conn.execute(
                    "INSERT INTO library(library_id,catalog_id,name,artist,album,duration_ms,kind,attributes,first_seen,last_seen,last_changed) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                    params![lid, catalog, name, artist, album, duration, kind, attrs, now, now, now],
                )?;
            }
        }
        Ok(())
    }

    pub fn library_rows(&self) -> Result<Vec<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT library_id,catalog_id,name,artist,album,duration_ms,kind,attributes,first_seen,last_seen,last_changed FROM library ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| {
            let attrs: Option<String> = r.get(7)?;
            Ok(json!({
                "library_id": r.get::<_, String>(0)?,
                "catalog_id": r.get::<_, Option<String>>(1)?,
                "name": r.get::<_, Option<String>>(2)?,
                "artist": r.get::<_, Option<String>>(3)?,
                "album": r.get::<_, Option<String>>(4)?,
                "duration_ms": r.get::<_, Option<i64>>(5)?,
                "kind": r.get::<_, Option<String>>(6)?,
                "attributes": attrs.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or_else(|| json!({})),
                "first_seen": r.get::<_, Option<f64>>(8)?,
                "last_seen": r.get::<_, Option<f64>>(9)?,
                "last_changed": r.get::<_, Option<f64>>(10)?
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn library_count(&self) -> Result<i64, StoreError> {
        let g = self.require()?;
        Ok(g.as_ref()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM library", [], |r| r.get(0))?)
    }

    fn rows_where(
        &self,
        where_clause: &str,
        args: &[f64],
        limit: i64,
        offset: i64,
        order: &str,
    ) -> Result<Value, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let sql = format!(
            "SELECT library_id,catalog_id,name,artist,album,duration_ms,kind,first_seen,last_seen,last_changed FROM library WHERE {where_clause} ORDER BY {order},library_id LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut p: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        for a in args {
            p.push(Box::new(*a));
        }
        p.push(Box::new(limit));
        p.push(Box::new(offset));
        let refs: Vec<&dyn rusqlite::ToSql> = p.iter().map(|x| x.as_ref()).collect();
        let rows: Vec<Value> = stmt
            .query_map(refs.as_slice(), |r| {
                Ok(json!({
                    "library_id": r.get::<_, String>(0)?,
                    "catalog_id": r.get::<_, Option<String>>(1)?,
                    "name": r.get::<_, Option<String>>(2)?,
                    "artist": r.get::<_, Option<String>>(3)?,
                    "album": r.get::<_, Option<String>>(4)?,
                    "duration_ms": r.get::<_, Option<i64>>(5)?,
                    "kind": r.get::<_, Option<String>>(6)?,
                    "first_seen": r.get::<_, Option<f64>>(7)?,
                    "last_seen": r.get::<_, Option<f64>>(8)?,
                    "last_changed": r.get::<_, Option<f64>>(9)?
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let total: i64 = if args.len() == 1 {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM library WHERE {where_clause}"),
                params![args[0]],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM library WHERE {where_clause}"),
                params![args[0], args[1]],
                |r| r.get(0),
            )?
        };
        let nxt = offset + rows.len() as i64;
        Ok(json!({
            "total": total, "count": rows.len(), "items": rows,
            "next_offset": if nxt < total && !rows.is_empty() { Some(nxt) } else { None }
        }))
    }

    pub fn library_added_since(
        &self,
        since: f64,
        limit: i64,
        offset: i64,
    ) -> Result<Value, StoreError> {
        self.rows_where("first_seen > ?", &[since], limit, offset, "first_seen DESC")
    }

    pub fn library_updated_since(
        &self,
        since: f64,
        limit: i64,
        offset: i64,
    ) -> Result<Value, StoreError> {
        self.rows_where(
            "last_changed > ? AND first_seen <= ?",
            &[since, since],
            limit,
            offset,
            "last_changed DESC",
        )
    }

    pub fn library_removed_since(
        &self,
        since: f64,
        limit: i64,
        offset: i64,
    ) -> Result<Value, StoreError> {
        self.rows_where(
            "last_seen <= ?",
            &[since],
            limit,
            offset,
            "last_changed DESC",
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_track_metadata(
        &self,
        library_id: &str,
        source: &str,
        source_id: Option<&str>,
        genres: &Value,
        duration_ms: Option<i64>,
        path: Option<&str>,
        raw: &Value,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        conn.execute(
            "INSERT INTO track_metadata(library_id,source,source_id,genres,duration_ms,path,raw,updated_at) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(library_id) DO UPDATE SET source=excluded.source,source_id=excluded.source_id,genres=excluded.genres,duration_ms=excluded.duration_ms,path=excluded.path,raw=excluded.raw,updated_at=excluded.updated_at",
            params![library_id, source, source_id, genres.to_string(), duration_ms, path, raw.to_string(), now_secs()],
        )?;
        Ok(())
    }

    pub fn track_metadata_count(&self) -> Result<i64, StoreError> {
        let g = self.require()?;
        Ok(g.as_ref()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM track_metadata", [], |r| r.get(0))?)
    }

    pub fn library_with_metadata(&self, limit: i64, offset: i64) -> Result<Vec<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT l.library_id,l.catalog_id,l.name,l.artist,l.album,l.duration_ms,l.kind,m.source,m.genres,m.duration_ms,m.path FROM library l LEFT JOIN track_metadata m ON m.library_id=l.library_id ORDER BY l.name LIMIT ? OFFSET ?",
        )?;
        let rows = stmt
            .query_map(params![limit, offset], |r| {
                let source: Option<String> = r.get(7)?;
                let genres: Option<String> = r.get(8)?;
                let metadata = if source.is_some() {
                    Some(json!({
                        "source": source,
                        "genres": genres.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or_else(|| json!([])),
                        "duration_ms": r.get::<_, Option<i64>>(9)?,
                        "path": r.get::<_, Option<String>>(10)?
                    }))
                } else {
                    None
                };
                Ok(json!({
                    "library_id": r.get::<_, String>(0)?,
                    "catalog_id": r.get::<_, Option<String>>(1)?,
                    "name": r.get::<_, Option<String>>(2)?,
                    "artist": r.get::<_, Option<String>>(3)?,
                    "album": r.get::<_, Option<String>>(4)?,
                    "duration_ms": r.get::<_, Option<i64>>(5)?,
                    "kind": r.get::<_, Option<String>>(6)?,
                    "metadata": metadata
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn stats(&self, since: f64, limit: i64) -> Result<Value, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT track_id,title,artist,COUNT(*) AS plays FROM plays WHERE started_at >= ? GROUP BY track_id ORDER BY plays DESC,MAX(started_at) DESC LIMIT ?",
        )?;
        let tracks: Vec<Value> = stmt
            .query_map(params![since, limit], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "title": r.get::<_, Option<String>>(1)?,
                    "artist": r.get::<_, Option<String>>(2)?, "plays": r.get::<_, i64>(3)?
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = conn.prepare(
            "SELECT artist,COUNT(*) AS plays FROM plays WHERE started_at >= ? AND artist IS NOT NULL GROUP BY artist ORDER BY plays DESC LIMIT ?",
        )?;
        let artists: Vec<Value> = stmt
            .query_map(params![since, limit], |r| {
                Ok(json!({"artist": r.get::<_, String>(0)?, "plays": r.get::<_, i64>(1)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM plays WHERE started_at >= ?",
            params![since],
            |r| r.get(0),
        )?;
        Ok(json!({
            "window_since": since, "total_plays": total,
            "top_tracks": tracks, "top_artists": artists
        }))
    }

    pub fn plays_series(&self, since: f64) -> Result<Vec<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT date(started_at,'unixepoch') AS day,COUNT(*) FROM plays WHERE started_at >= ? GROUP BY day ORDER BY day",
        )?;
        let rows = stmt
            .query_map(params![since], |r| {
                Ok(json!({"day": r.get::<_, String>(0)?, "plays": r.get::<_, i64>(1)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn last_played_index(&self) -> Result<Map<String, Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt =
            conn.prepare("SELECT track_id,MAX(started_at) FROM plays GROUP BY track_id")?;
        let mut out = Map::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
        for r in rows {
            let (k, v) = r?;
            out.insert(k, json!(v));
        }
        Ok(out)
    }

    // ---------------------------------------------------------- watcher state
    pub fn watcher_artists(&self) -> Result<Vec<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT artist_id,artist_name,catalog_artist_id,catalog_artist_name,last_album_id,last_album_name,last_release_date,checked_at FROM watcher_artists ORDER BY artist_name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "artist_id": r.get::<_, String>(0)?, "artist_name": r.get::<_, Option<String>>(1)?,
                    "catalog_artist_id": r.get::<_, Option<String>>(2)?, "catalog_artist_name": r.get::<_, Option<String>>(3)?,
                    "last_album_id": r.get::<_, Option<String>>(4)?, "last_album_name": r.get::<_, Option<String>>(5)?,
                    "last_release_date": r.get::<_, Option<String>>(6)?, "checked_at": r.get::<_, Option<f64>>(7)?
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn watcher_upsert_artist(
        &self,
        artist_id: &str,
        artist_name: Option<&str>,
        catalog_artist_id: Option<&str>,
        catalog_artist_name: Option<&str>,
        last_album_id: Option<&str>,
        last_album_name: Option<&str>,
        last_release_date: Option<&str>,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let now = now_secs();
        conn.execute(
            "INSERT INTO watcher_artists(artist_id,artist_name,catalog_artist_id,catalog_artist_name,last_album_id,last_album_name,last_release_date,checked_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(artist_id) DO UPDATE SET artist_name=COALESCE(excluded.artist_name,artist_name),catalog_artist_id=COALESCE(excluded.catalog_artist_id,catalog_artist_id),catalog_artist_name=COALESCE(excluded.catalog_artist_name,catalog_artist_name),last_album_id=COALESCE(excluded.last_album_id,last_album_id),last_album_name=COALESCE(excluded.last_album_name,last_album_name),last_release_date=COALESCE(excluded.last_release_date,last_release_date),checked_at=excluded.checked_at,updated_at=excluded.updated_at",
            params![artist_id, artist_name, catalog_artist_id, catalog_artist_name, last_album_id, last_album_name, last_release_date, now, now],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------- smartlists
    #[allow(clippy::too_many_arguments)]
    pub fn smartlist_add(
        &self,
        id: &str,
        name: &str,
        description: &str,
        rules: &Value,
        sort: &str,
        limit_n: i64,
        refresh_s: i64,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let now = now_secs();
        conn.execute(
            "INSERT INTO smartlists(id,name,description,rules,sort,limit_n,refresh_s,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![id, name, description, rules.to_string(), sort, limit_n, refresh_s, now, now],
        )?;
        Ok(())
    }

    pub fn smartlist_update(
        &self,
        id: &str,
        fields: &Map<String, Value>,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut sets = Vec::new();
        let mut vals: Vec<String> = Vec::new();
        for (k, v) in fields {
            let col = match k.as_str() {
                "name" => "name",
                "description" => "description",
                "rules" => "rules",
                "sort" => "sort",
                "limit" => "limit_n",
                "limit_n" => "limit_n",
                "refresh_s" => "refresh_s",
                "playlist_id" => "playlist_id",
                "last_eval" => "last_eval",
                "last_sync" => "last_sync",
                "last_count" => "last_count",
                _ => {
                    return Err(StoreError::BadRequest(format!(
                        "unknown smartlist field {k}"
                    )))
                }
            };
            sets.push(format!("{col}=?"));
            vals.push(match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                _ => v.to_string(),
            });
        }
        if sets.is_empty() {
            return Ok(());
        }
        sets.push("updated_at=?".into());
        vals.push(now_secs().to_string());
        let sql = format!("UPDATE smartlists SET {} WHERE id=?", sets.join(","));
        let mut params_vec: Vec<&dyn rusqlite::ToSql> =
            vals.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        params_vec.push(&id);
        conn.execute(&sql, params_vec.as_slice())?;
        Ok(())
    }

    fn smartlist_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
        let rules: Option<String> = r.get(4)?;
        Ok(json!({
            "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
            "description": r.get::<_, Option<String>>(2)?,
            "rules": rules.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or_else(|| json!([])),
            "sort": r.get::<_, Option<String>>(3)?,
            "limit": r.get::<_, Option<i64>>(5)?.unwrap_or(0),
            "refresh_s": r.get::<_, Option<i64>>(6)?.unwrap_or(0),
            "playlist_id": r.get::<_, Option<String>>(7)?,
            "last_eval": r.get::<_, Option<f64>>(8)?, "last_sync": r.get::<_, Option<f64>>(9)?,
            "last_count": r.get::<_, Option<i64>>(10)?, "created_at": r.get::<_, Option<f64>>(11)?,
            "updated_at": r.get::<_, Option<f64>>(12)?
        }))
    }

    pub fn smartlist_get(&self, id: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        Ok(conn
            .query_row(
                "SELECT id,name,description,sort,rules,limit_n,refresh_s,playlist_id,last_eval,last_sync,last_count,created_at,updated_at FROM smartlists WHERE id=?",
                params![id],
                Self::smartlist_row,
            )
            .optional()?)
    }

    pub fn smartlist_rows(&self) -> Result<Vec<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id,name,description,sort,rules,limit_n,refresh_s,playlist_id,last_eval,last_sync,last_count,created_at,updated_at FROM smartlists ORDER BY created_at",
        )?;
        let rows = stmt
            .query_map([], Self::smartlist_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn smartlist_delete(&self, id: &str) -> Result<(), StoreError> {
        let g = self.require()?;
        g.as_ref()
            .unwrap()
            .execute("DELETE FROM smartlists WHERE id=?", params![id])?;
        Ok(())
    }

    // ---------------------------------------------------------- audit
    pub fn audit_append(
        &self,
        ts: f64,
        key_id: &str,
        method: &str,
        path: &str,
        status: i64,
    ) -> Result<(), StoreError> {
        let g = self.require()?;
        g.as_ref().unwrap().execute(
            "INSERT INTO audit(ts,key_id,method,path,status) VALUES(?,?,?,?,?)",
            params![ts, key_id, method, path, status],
        )?;
        Ok(())
    }

    pub fn audit_since(&self, since: f64, limit: i64, offset: i64) -> Result<Value, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let limit = limit.clamp(1, 1000);
        let offset = offset.max(0);
        let mut stmt = conn.prepare(
            "SELECT ts,key_id,method,path,status FROM audit WHERE ts>? ORDER BY ts DESC LIMIT ? OFFSET ?",
        )?;
        let rows: Vec<Value> = stmt
            .query_map(params![since, limit, offset], |r| {
                Ok(json!({
                    "ts": r.get::<_, f64>(0)?, "key_id": r.get::<_, String>(1)?,
                    "method": r.get::<_, String>(2)?, "path": r.get::<_, String>(3)?,
                    "status": r.get::<_, i64>(4)?
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM audit WHERE ts>?",
            params![since],
            |r| r.get(0),
        )?;
        let nxt = offset + rows.len() as i64;
        Ok(json!({
            "total": total, "count": rows.len(), "items": rows,
            "next_offset": if nxt < total && !rows.is_empty() { Some(nxt) } else { None }
        }))
    }

    // ---------------------------------------------------------- cursors
    pub fn set_cursor(&self, name: &str, value: &Value) -> Result<(), StoreError> {
        let g = self.require()?;
        g.as_ref().unwrap().execute(
            "INSERT INTO cursors(name,value,updated_at) VALUES(?,?,?) ON CONFLICT(name) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
            params![name, value.to_string(), now_secs()],
        )?;
        Ok(())
    }

    pub fn get_cursor(&self, name: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let s: Option<String> = conn
            .query_row(
                "SELECT value FROM cursors WHERE name=?",
                params![name],
                |r| r.get(0),
            )
            .optional()?;
        Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
    }

    // ---------------------------------------------------------- parties
    fn party_from_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
            "state": r.get::<_, String>(2)?, "current_track_id": r.get::<_, Option<String>>(3)?,
            "created_at": r.get::<_, f64>(4)?, "updated_at": r.get::<_, f64>(5)?,
            "host_key_id": r.get::<_, String>(6)?
        }))
    }

    pub fn party_create(
        &self,
        id: &str,
        invite_hash: &str,
        name: &str,
        host_key_id: &str,
    ) -> Result<Value, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM parties WHERE state='open' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(StoreError::Conflict("a party is already open".into()));
        }
        let now = now_secs();
        conn.execute(
            "INSERT INTO parties(id,invite_hash,name,created_at,updated_at,host_key_id) VALUES(?,?,?,?,?,?)",
            params![id, invite_hash, name, now, now, host_key_id],
        )?;
        drop(g);
        Ok(self.party_get(id)?.unwrap_or(Value::Null))
    }

    pub fn party_get(&self, id: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        Ok(conn
            .query_row(
                "SELECT id,name,state,current_track_id,created_at,updated_at,host_key_id FROM parties WHERE id=?",
                params![id],
                Self::party_from_row,
            )
            .optional()?)
    }

    pub fn party_by_invite(&self, invite_hash: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM parties WHERE invite_hash=? AND state='open'",
                params![invite_hash],
                |r| r.get(0),
            )
            .optional()?;
        drop(g);
        match id {
            Some(id) => self.party_get(&id),
            None => Ok(None),
        }
    }

    pub fn party_rotate_invite(&self, id: &str, invite_hash: &str) -> Result<bool, StoreError> {
        let g = self.require()?;
        let n = g.as_ref().unwrap().execute(
            "UPDATE parties SET invite_hash=?,updated_at=? WHERE id=? AND state='open'",
            params![invite_hash, now_secs(), id],
        )?;
        Ok(n > 0)
    }

    pub fn party_rotate_guest_keys(&self, id: &str) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        conn.execute(
            "UPDATE party_guests SET active=0 WHERE party_id=? AND name!='Host'",
            params![id],
        )?;
        conn.execute(
            "DELETE FROM party_votes WHERE suggestion_id IN (SELECT id FROM party_suggestions WHERE party_id=? AND state='queued')",
            params![id],
        )?;
        conn.execute(
            "UPDATE party_suggestions SET state='removed' WHERE party_id=? AND state='queued'",
            params![id],
        )?;
        Ok(())
    }

    pub fn party_host_guest_id(&self, id: &str) -> Result<Option<String>, StoreError> {
        let g = self.require()?;
        Ok(g.as_ref()
            .unwrap()
            .query_row(
                "SELECT id FROM party_guests WHERE party_id=? AND name='Host' AND active=1 ORDER BY joined_at LIMIT 1",
                params![id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn party_join(
        &self,
        party_id: &str,
        guest_id: &str,
        token_hash: &str,
        name: &str,
    ) -> Result<bool, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let open: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM parties WHERE id=? AND state='open'",
                params![party_id],
                |r| r.get(0),
            )
            .optional()?;
        if open.is_none() {
            return Ok(false);
        }
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM party_guests WHERE party_id=? AND active=1",
            params![party_id],
            |r| r.get(0),
        )?;
        if count >= 21 || (name == "Host" && count >= 1) {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO party_guests(id,party_id,token_hash,name,joined_at) VALUES(?,?,?,?,?)",
            params![guest_id, party_id, token_hash, name, now_secs()],
        )?;
        Ok(true)
    }

    pub fn party_guest_by_token(&self, token_hash: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        Ok(conn
            .query_row(
                "SELECT g.id,g.name,g.party_id,p.name FROM party_guests g JOIN parties p ON p.id=g.party_id WHERE g.token_hash=? AND g.active=1 AND p.state='open'",
                params![token_hash],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                        "party_id": r.get::<_, String>(2)?, "party_name": r.get::<_, String>(3)?
                    }))
                },
            )
            .optional()?)
    }

    pub fn party_guest_for_party(
        &self,
        party_id: &str,
        token_hash: &str,
    ) -> Result<Option<Value>, StoreError> {
        Ok(self
            .party_guest_by_token(token_hash)?
            .filter(|g| g.get("party_id").and_then(|x| x.as_str()) == Some(party_id)))
    }

    pub fn party_guest_action(&self, guest_id: &str, cooldown_s: f64) -> Result<bool, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let last: Option<f64> = conn
            .query_row(
                "SELECT last_action FROM party_guests WHERE id=? AND active=1",
                params![guest_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(last) = last else { return Ok(false) };
        if now_secs() - last < cooldown_s {
            return Ok(false);
        }
        conn.execute(
            "UPDATE party_guests SET last_action=? WHERE id=?",
            params![now_secs(), guest_id],
        )?;
        Ok(true)
    }

    pub fn party_guest_revoke(&self, party_id: &str, guest_id: &str) -> Result<bool, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let n = conn.execute(
            "UPDATE party_guests SET active=0 WHERE id=? AND party_id=? AND active=1",
            params![guest_id, party_id],
        )?;
        if n > 0 {
            conn.execute(
                "DELETE FROM party_votes WHERE guest_id=?",
                params![guest_id],
            )?;
        }
        Ok(n > 0)
    }

    pub fn party_suggest(
        &self,
        party_id: &str,
        guest_id: &str,
        catalog_id: &str,
        title: &str,
        artist: Option<&str>,
        artwork: Option<&str>,
    ) -> Result<Option<(String, bool)>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let state: Option<String> = conn
            .query_row(
                "SELECT state FROM parties WHERE id=?",
                params![party_id],
                |r| r.get(0),
            )
            .optional()?;
        if state.as_deref() != Some("open") {
            return Ok(None);
        }
        let active: Option<i64> = conn
            .query_row(
                "SELECT active FROM party_guests WHERE id=? AND party_id=?",
                params![guest_id, party_id],
                |r| r.get(0),
            )
            .optional()?;
        if active != Some(1) {
            return Ok(None);
        }
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM party_suggestions WHERE party_id=? AND catalog_id=? AND state='queued'",
                params![party_id, catalog_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(Some((id, false)));
        }
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM party_suggestions WHERE party_id=? AND state IN ('queued','scheduled')",
            params![party_id],
            |r| r.get(0),
        )?;
        if count >= 100 {
            return Err(StoreError::Conflict(
                "party queue is full (100 suggestions)".into(),
            ));
        }
        let sid = format!("ps_{}", url_token(8));
        let now = now_secs();
        conn.execute(
            "INSERT INTO party_suggestions(id,party_id,guest_id,catalog_id,title,artist,artwork,created_at) VALUES(?,?,?,?,?,?,?,?)",
            params![sid, party_id, guest_id, catalog_id, title, artist, artwork, now],
        )?;
        conn.execute(
            "INSERT INTO party_votes(suggestion_id,guest_id,created_at) VALUES(?,?,?)",
            params![sid, guest_id, now],
        )?;
        Ok(Some((sid, true)))
    }

    pub fn party_guest_vote_count(
        &self,
        party_id: &str,
        guest_id: &str,
    ) -> Result<i64, StoreError> {
        let g = self.require()?;
        Ok(g.as_ref().unwrap().query_row(
            "SELECT COUNT(*) FROM party_votes v JOIN party_suggestions s ON s.id=v.suggestion_id WHERE s.party_id=? AND s.state='queued' AND v.guest_id=?",
            params![party_id, guest_id],
            |r| r.get(0),
        )?)
    }

    pub fn party_vote(
        &self,
        party_id: &str,
        suggestion_id: &str,
        guest_id: &str,
    ) -> Result<Option<bool>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let state: Option<String> = conn
            .query_row(
                "SELECT state FROM party_suggestions WHERE id=? AND party_id=?",
                params![suggestion_id, party_id],
                |r| r.get(0),
            )
            .optional()?;
        if state.as_deref() != Some("queued") {
            return Ok(None);
        }
        let active: Option<i64> = conn
            .query_row(
                "SELECT active FROM party_guests WHERE id=? AND party_id=?",
                params![guest_id, party_id],
                |r| r.get(0),
            )
            .optional()?;
        if active != Some(1) {
            return Ok(None);
        }
        let n = conn.execute(
            "INSERT OR IGNORE INTO party_votes(suggestion_id,guest_id,created_at) VALUES(?,?,?)",
            params![suggestion_id, guest_id, now_secs()],
        )?;
        Ok(Some(n > 0))
    }

    pub fn party_unvote(
        &self,
        party_id: &str,
        suggestion_id: &str,
        guest_id: &str,
    ) -> Result<bool, StoreError> {
        let g = self.require()?;
        let n = g.as_ref().unwrap().execute(
            "DELETE FROM party_votes WHERE suggestion_id=? AND guest_id=? AND suggestion_id IN (SELECT id FROM party_suggestions WHERE party_id=? AND state='queued')",
            params![suggestion_id, guest_id, party_id],
        )?;
        Ok(n > 0)
    }

    pub fn party_public_state(
        &self,
        party_id: &str,
        guest_id: &str,
    ) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let mut stmt = conn.prepare(
            "SELECT s.id,s.catalog_id,s.title,s.artist,s.artwork,s.state,s.created_at,g.name,COUNT(v.guest_id),MAX(CASE WHEN v.guest_id=? THEN 1 ELSE 0 END) FROM party_suggestions s JOIN party_guests g ON g.id=s.guest_id LEFT JOIN party_votes v ON v.suggestion_id=s.id WHERE s.party_id=? GROUP BY s.id ORDER BY CASE s.state WHEN 'queued' THEN 0 ELSE 1 END,COUNT(v.guest_id) DESC,s.created_at",
        )?;
        let suggestions: Vec<Value> = stmt
            .query_map(params![guest_id, party_id], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "catalog_id": r.get::<_, String>(1)?,
                    "title": r.get::<_, String>(2)?, "artist": r.get::<_, Option<String>>(3)?,
                    "artwork": r.get::<_, Option<String>>(4)?, "state": r.get::<_, String>(5)?,
                    "created_at": r.get::<_, f64>(6)?, "suggested_by": r.get::<_, String>(7)?,
                    "votes": r.get::<_, i64>(8)?, "voted": r.get::<_, i64>(9)? != 0
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let party: Option<(String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT id,name,state,current_track_id FROM parties WHERE id=?",
                params![party_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, name, state, current)) = party else {
            return Ok(None);
        };
        let guests: Vec<Value> = conn
            .prepare(
                "SELECT id,name FROM party_guests WHERE party_id=? AND active=1 ORDER BY joined_at",
            )?
            .query_map(params![party_id], |r| {
                Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(json!({
            "id": id, "name": name, "state": state,
            "current_track_id": current, "suggestions": suggestions, "guests": guests
        })))
    }

    pub fn party_active(&self) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM parties WHERE state='open' ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        drop(g);
        match id {
            Some(id) => self.party_get(&id),
            None => Ok(None),
        }
    }

    pub fn party_schedule_next(&self, party_id: &str) -> Result<Option<Value>, StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let scheduled: Option<String> = conn
            .query_row(
                "SELECT catalog_id FROM party_suggestions WHERE party_id=? AND state='scheduled' LIMIT 1",
                params![party_id],
                |r| r.get(0),
            )
            .optional()?;
        if scheduled.is_some() {
            return Ok(None);
        }
        let winner: Option<(String, String)> = conn
            .query_row(
                "SELECT s.id,s.catalog_id FROM party_suggestions s LEFT JOIN party_votes v ON v.suggestion_id=s.id WHERE s.party_id=? AND s.state='queued' GROUP BY s.id ORDER BY COUNT(v.guest_id) DESC,s.created_at ASC LIMIT 1",
                params![party_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, cid)) = winner else {
            return Ok(None);
        };
        conn.execute(
            "UPDATE party_suggestions SET state='scheduled' WHERE id=?",
            params![id],
        )?;
        Ok(Some(json!({"suggestion_id": id, "catalog_id": cid})))
    }

    pub fn party_unschedule(&self, suggestion_id: &str) -> Result<(), StoreError> {
        let g = self.require()?;
        g.as_ref().unwrap().execute(
            "UPDATE party_suggestions SET state='queued' WHERE id=? AND state='scheduled'",
            params![suggestion_id],
        )?;
        Ok(())
    }

    pub fn party_track_changed(&self, party_id: &str, track_id: &str) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        let scheduled: Option<(String, String)> = conn
            .query_row(
                "SELECT id,catalog_id FROM party_suggestions WHERE party_id=? AND state='scheduled' LIMIT 1",
                params![party_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((sid, cid)) = scheduled {
            if cid == track_id {
                conn.execute(
                    "UPDATE party_suggestions SET state='played',played_at=? WHERE id=?",
                    params![now_secs(), sid],
                )?;
            } else {
                conn.execute(
                    "UPDATE party_suggestions SET state='queued' WHERE id=?",
                    params![sid],
                )?;
            }
        }
        conn.execute(
            "UPDATE parties SET current_track_id=?,updated_at=? WHERE id=?",
            params![track_id, now_secs(), party_id],
        )?;
        Ok(())
    }

    pub fn party_remove_suggestion(
        &self,
        party_id: &str,
        suggestion_id: &str,
    ) -> Result<bool, StoreError> {
        let g = self.require()?;
        let n = g.as_ref().unwrap().execute(
            "UPDATE party_suggestions SET state='removed' WHERE id=? AND party_id=? AND state='queued'",
            params![suggestion_id, party_id],
        )?;
        Ok(n > 0)
    }

    pub fn party_close(&self, party_id: &str) -> Result<bool, StoreError> {
        let g = self.require()?;
        let n = g.as_ref().unwrap().execute(
            "UPDATE parties SET state='closed',updated_at=? WHERE id=? AND state='open'",
            params![now_secs(), party_id],
        )?;
        Ok(n > 0)
    }

    pub fn reset_party(&self, party_id: &str) -> Result<(), StoreError> {
        let g = self.require()?;
        let conn = g.as_ref().unwrap();
        conn.execute(
            "DELETE FROM party_votes WHERE suggestion_id IN (SELECT id FROM party_suggestions WHERE party_id=?)",
            params![party_id],
        )?;
        conn.execute(
            "DELETE FROM party_suggestions WHERE party_id=?",
            params![party_id],
        )?;
        conn.execute(
            "DELETE FROM party_guests WHERE party_id=?",
            params![party_id],
        )?;
        conn.execute("DELETE FROM parties WHERE id=?", params![party_id])?;
        Ok(())
    }
}

fn migrate(conn: &Connection) -> Result<(), StoreError> {
    let migrations: [&str; 5] = [
        "CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE IF NOT EXISTS plays (id INTEGER PRIMARY KEY AUTOINCREMENT, track_id TEXT NOT NULL, title TEXT, artist TEXT, album TEXT, artwork TEXT, duration_ms INTEGER, started_at REAL NOT NULL, UNIQUE(track_id, started_at));
         CREATE INDEX IF NOT EXISTS idx_plays_started ON plays(started_at);
         CREATE TABLE IF NOT EXISTS scrobbles (track_id TEXT NOT NULL, started_at REAL NOT NULL, scrobbled_at REAL NOT NULL, UNIQUE(track_id, started_at));
         CREATE TABLE IF NOT EXISTS library (library_id TEXT PRIMARY KEY, catalog_id TEXT, name TEXT, artist TEXT, album TEXT, duration_ms INTEGER, kind TEXT, attributes TEXT, first_seen REAL, last_seen REAL, last_changed REAL);
         CREATE INDEX IF NOT EXISTS idx_library_last_seen ON library(last_seen);
         CREATE TABLE IF NOT EXISTS cursors (name TEXT PRIMARY KEY, value TEXT, updated_at REAL);",
        "CREATE TABLE IF NOT EXISTS watcher_artists (artist_id TEXT PRIMARY KEY, artist_name TEXT, catalog_artist_id TEXT, catalog_artist_name TEXT, last_album_id TEXT, last_album_name TEXT, last_release_date TEXT, checked_at REAL, updated_at REAL);
         CREATE TABLE IF NOT EXISTS smartlists (id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT, rules TEXT, sort TEXT, limit_n INTEGER, refresh_s INTEGER, playlist_id TEXT, last_eval REAL, last_sync REAL, last_count INTEGER, created_at REAL, updated_at REAL);",
        "CREATE TABLE IF NOT EXISTS audit (ts REAL NOT NULL, key_id TEXT NOT NULL, method TEXT NOT NULL, path TEXT NOT NULL, status INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit(ts);",
        "CREATE TABLE IF NOT EXISTS parties (id TEXT PRIMARY KEY, invite_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open', current_track_id TEXT, created_at REAL NOT NULL, updated_at REAL NOT NULL, host_key_id TEXT NOT NULL DEFAULT 'anonymous');
         CREATE TABLE IF NOT EXISTS party_guests (id TEXT PRIMARY KEY, party_id TEXT NOT NULL REFERENCES parties(id) ON DELETE CASCADE, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL, joined_at REAL NOT NULL, last_action REAL NOT NULL DEFAULT 0, active INTEGER NOT NULL DEFAULT 1);
         CREATE TABLE IF NOT EXISTS party_suggestions (id TEXT PRIMARY KEY, party_id TEXT NOT NULL REFERENCES parties(id) ON DELETE CASCADE, guest_id TEXT NOT NULL REFERENCES party_guests(id), catalog_id TEXT NOT NULL, title TEXT NOT NULL, artist TEXT, artwork TEXT, state TEXT NOT NULL DEFAULT 'queued', created_at REAL NOT NULL, played_at REAL);
         CREATE TABLE IF NOT EXISTS party_votes (suggestion_id TEXT NOT NULL REFERENCES party_suggestions(id) ON DELETE CASCADE, guest_id TEXT NOT NULL REFERENCES party_guests(id) ON DELETE CASCADE, created_at REAL NOT NULL, PRIMARY KEY(suggestion_id, guest_id));
         CREATE INDEX IF NOT EXISTS idx_party_suggestions ON party_suggestions(party_id, state, created_at);",
        "CREATE TABLE IF NOT EXISTS track_metadata (library_id TEXT PRIMARY KEY, source TEXT NOT NULL, source_id TEXT, genres TEXT, duration_ms INTEGER, path TEXT, raw TEXT, updated_at REAL);
         CREATE INDEX IF NOT EXISTS idx_track_metadata_source ON track_metadata(source);",
    ];
    let has_meta: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='_meta'",
            [],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    let mut current = 0i64;
    if has_meta {
        if let Some(v) = conn
            .query_row(
                "SELECT value FROM _meta WHERE key='schema_version'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            current = v.parse().unwrap_or(0);
        }
    }
    for (i, sql) in migrations.iter().enumerate() {
        let version = i as i64 + 1;
        if version > current {
            conn.execute_batch(sql)?;
            conn.execute(
                "INSERT INTO _meta(key,value) VALUES('schema_version',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![version.to_string()],
            )?;
            current = version;
        }
    }
    if current > 0 {
        for sql in migrations {
            conn.execute_batch(sql)?;
        }
    }
    conn.execute(
        "INSERT INTO _meta(key,value) VALUES('schema_version','5') ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    Ok(())
}

pub fn store_path_exists(p: &Path) -> bool {
    p.exists()
}
