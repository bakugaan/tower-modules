//! `modlab_kv`: one JSON key-value namespace per experiment — the only persistence an experiment has. A namespace
//! whose experiment folder is gone is an orphan; only an orphan may be dropped as a whole.

use anyhow::{anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tower_core::Db;

/// Largest stored value: its JSON text, in bytes.
pub const MAX_VALUE: usize = 1 << 20;

/// `^[A-Za-z0-9._-]{1,128}$`
pub fn valid_key(k: &str) -> bool {
    (1..=128).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn check_key(k: &str) -> anyhow::Result<()> {
    if !valid_key(k) {
        bail!("bad key {k:?}: must match ^[A-Za-z0-9._-]{{1,128}}$");
    }
    Ok(())
}

/// One experiment's namespace. Calls block on SQLite: from async code run them in `spawn_blocking`.
#[derive(Clone)]
pub struct Kv {
    db: Arc<Db>,
    slug: String,
}

impl Kv {
    pub fn new(db: Arc<Db>, slug: &str) -> Kv {
        Kv { db, slug: slug.to_string() }
    }

    pub fn get(&self, key: &str) -> anyhow::Result<Option<Value>> {
        check_key(key)?;
        let s: Option<String> =
            self.db.read(|c| Ok(c.query_row("SELECT value FROM modlab_kv WHERE slug = ? AND key = ?", params![self.slug, key], |r| r.get(0)).optional()?))?;
        s.map(|s| serde_json::from_str(&s).map_err(|e| anyhow!("stored value {}/{key} is not JSON: {e}", self.slug))).transpose()
    }

    /// Store `value` (any JSON, its text ≤ [`MAX_VALUE`] bytes).
    pub fn put(&self, key: &str, value: &Value) -> anyhow::Result<()> {
        check_key(key)?;
        let text = value.to_string();
        if text.len() > MAX_VALUE {
            bail!("value of {key} is {} bytes, more than the {MAX_VALUE} allowed", text.len());
        }
        self.db.write(|c| {
            c.execute(
                "INSERT INTO modlab_kv (slug, key, value) VALUES (?, ?, ?)
                 ON CONFLICT (slug, key) DO UPDATE SET value = excluded.value, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')",
                params![self.slug, key, text],
            )?;
            Ok(())
        })
    }

    /// Delete one key; false when it was not there.
    pub fn del(&self, key: &str) -> anyhow::Result<bool> {
        check_key(key)?;
        self.db.write(|c| Ok(c.execute("DELETE FROM modlab_kv WHERE slug = ? AND key = ?", params![self.slug, key])? > 0))
    }

    /// The keys, sorted: `[{key, bytes, updated_at}]` (values via [`Kv::get`]).
    pub fn list(&self) -> anyhow::Result<Vec<Value>> {
        self.db.read(|c| {
            let mut s = c.prepare("SELECT key, length(CAST(value AS BLOB)), updated_at FROM modlab_kv WHERE slug = ? ORDER BY key")?;
            let v = s
                .query_map([&self.slug], |r| Ok(json!({"key": r.get::<_, String>(0)?, "bytes": r.get::<_, i64>(1)?, "updated_at": r.get::<_, String>(2)?})))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(v)
        })
    }
}

/// Namespaces whose slug is not in `known`: `[{slug, keys, updated_at}]`, sorted by slug.
pub fn orphans(db: &Db, known: &[&str]) -> anyhow::Result<Vec<Value>> {
    db.read(|c| {
        let mut s = c.prepare("SELECT slug, COUNT(*), MAX(updated_at) FROM modlab_kv GROUP BY slug ORDER BY slug")?;
        let v = s
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v.into_iter().filter(|(s, ..)| !known.contains(&s.as_str())).map(|(slug, keys, at)| json!({"slug": slug, "keys": keys, "updated_at": at})).collect())
    })
}

/// Drop the whole namespace of an orphaned `slug` (refused for a slug in `known`); returns the number of keys removed.
pub fn drop_orphan(db: &Db, slug: &str, known: &[&str]) -> anyhow::Result<usize> {
    if known.contains(&slug) {
        bail!("experiment {slug} exists: its stored data goes with its folder, not from here");
    }
    let n = db.write(|c| Ok(c.execute("DELETE FROM modlab_kv WHERE slug = ?", [slug])?))?;
    if n == 0 {
        bail!("no stored data for {slug} (not found)");
    }
    Ok(n)
}
