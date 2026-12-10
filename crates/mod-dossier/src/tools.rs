//! Reads and the MCP tools (ADR 0027 §7). Tool texts are English in both instances; error messages follow the
//! instance language. `entity` accepts the dossier's slug or its integer row id everywhere.
//!
//! - reader `dossier {entity}` — the whole page: name, kind, parent, children, current facts `{section: {key: value}}`
//!   (multi keys → list), document names, note.
//! - reader `fact {entity, key}` — current value(s) + source + verified, and the previous value when it ended
//!   within the last 90 days.
//! - writer `fact_set {entity, key, value, source?, valid_from?, valid_to?, verified?, document?}` — through the
//!   WriteHook (close-on-replace in the same batch). The same value already current → no write (`unchanged`).
//! - writer `dossier_attach {entity, path, name?, fact_key?}` — tower-files (deduped by content hash), like
//!   `case_attach`; `fact_key` links the document to that key's current fact (`document` column).
//! - writer `dossier_event {entity, title, type?, at?, body?, source?, ref?}` (ADR 0031) — dated context, idempotent
//!   on dossier + `ref`; the page and the `dossier` reader carry the newest 20 events.

use crate::rules::check_secret;
use crate::{DOSSIER, DossierInstance, EVENT, EVENT_TYPES, FACT, IMPORT_ACTOR, Lang, SECTIONS, process_instance, section_label};
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use std::path::Path;
use tower_core::module::{McpTool, ToolCtx};
use tower_core::{Db, write};

/// One fact row as read for the page / tools.
#[derive(Debug, Clone)]
pub struct FactRow {
    pub id: i64,
    pub key: String,
    pub label: String,
    pub section: String,
    pub multi: bool,
    pub value: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub source: Option<String>,
    pub verified: Option<String>,
    pub document: Option<i64>,
}

impl FactRow {
    pub fn current(&self) -> bool {
        self.valid_to.as_deref().is_none_or(|s| s.is_empty())
    }
    fn json(&self) -> Value {
        json!({"id": self.id, "key": self.key, "label": self.label, "section": self.section, "multi": self.multi, "value": self.value,
               "valid_from": self.valid_from, "valid_to": self.valid_to, "source": self.source, "verified": self.verified,
               "document": self.document, "current": self.current()})
    }
}

/// Live dossier header.
#[derive(Debug, Clone)]
pub struct DossierHead {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub kind: Option<String>,
    pub parent: Option<i64>,
    pub note_md: String,
}

pub fn head(c: &Connection, id: i64) -> Result<Option<DossierHead>> {
    Ok(c
        .query_row("SELECT id, COALESCE(slug, ''), name, kind, parent_row, note_md FROM dossier WHERE id = ? AND deleted_at IS NULL", [id], |r| {
            Ok(DossierHead { id: r.get(0)?, slug: r.get(1)?, name: r.get(2)?, kind: r.get(3)?, parent: r.get(4)?, note_md: r.get(5)? })
        })
        .optional()?)
}

/// Resolve an `entity` argument — slug, or integer row id (number or numeric string) — to a live dossier.
pub fn resolve(c: &Connection, lang: Lang, entity: &Value) -> Result<DossierHead> {
    let shown = match entity {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) if n.is_i64() => n.to_string(),
        _ => String::new(),
    };
    ensure!(!shown.is_empty(), "`entity` required: the dossier slug (e.g. \"quintlabs\") or its integer row id");
    let by_slug: Option<i64> = c.query_row("SELECT id FROM dossier WHERE slug = ? AND deleted_at IS NULL", [&shown.to_lowercase()], |r| r.get(0)).optional()?;
    let id = by_slug.or_else(|| shown.parse::<i64>().ok());
    id.and_then(|i| head(c, i).ok().flatten())
        .ok_or_else(|| anyhow!("{}", lang.t("Dossier {x} nicht gefunden", "dossier {x} not found").replace("{x}", &shown)))
}

/// Every live fact of a dossier (current first, then by section, key sort, valid_from).
pub fn facts(c: &Connection, dossier: i64, history: bool) -> Result<Vec<FactRow>> {
    let sec_order = SECTIONS.iter().enumerate().map(|(i, s)| format!("WHEN '{}' THEN {i}", s.0)).collect::<Vec<_>>().join(" ");
    let sql = format!(
        "SELECT f.id, k.key, COALESCE(k.label, k.key), COALESCE(k.section, 'other'), k.multi, f.value, f.valid_from, f.valid_to, f.source, f.verified, f.document \
         FROM dossier_fact f JOIN dossier_key k ON k.id = f.key_row \
         WHERE f.dossier_row = ? AND f.deleted_at IS NULL {} \
         ORDER BY (f.valid_to IS NOT NULL AND f.valid_to <> ''), CASE k.section {sec_order} ELSE 99 END, k.sort, k.key, f.valid_from, f.id",
        if history { "" } else { "AND (f.valid_to IS NULL OR f.valid_to = '')" }
    );
    let mut st = c.prepare(&sql)?;
    let rows = st
        .query_map([dossier], |r| {
            Ok(FactRow {
                id: r.get(0)?,
                key: r.get(1)?,
                label: r.get(2)?,
                section: r.get(3)?,
                multi: r.get::<_, i64>(4)? != 0,
                value: r.get(5)?,
                valid_from: r.get(6)?,
                valid_to: r.get(7)?,
                source: r.get(8)?,
                verified: r.get(9)?,
                document: r.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Live document names of a dossier: (doc id, name, file sha, ext).
pub fn documents(c: &Connection, dossier: i64) -> Result<Vec<(i64, String, String, String)>> {
    let mut st = c.prepare(
        "SELECT d.id, d.name, f.sha256, f.ext FROM documents d JOIN files f ON f.id = d.file_id \
         WHERE d.entity = ? AND d.row_id = ? AND d.deleted_at IS NULL ORDER BY d.position, d.id",
    )?;
    let v = st.query_map(params![DOSSIER, dossier], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(v)
}

/// Live children (slug, name) of a dossier, by name.
pub fn children(c: &Connection, dossier: i64) -> Result<Vec<(i64, String, String)>> {
    let mut st = c.prepare("SELECT id, COALESCE(slug, ''), name FROM dossier WHERE parent_row = ? AND deleted_at IS NULL ORDER BY name")?;
    let v = st.query_map([dossier], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(v)
}

fn ref_of(c: &Connection, id: Option<i64>) -> Result<Value> {
    Ok(match id.map(|i| head(c, i)).transpose()?.flatten() {
        Some(h) => json!({"slug": h.slug, "name": h.name, "id": h.id}),
        None => Value::Null,
    })
}

/// `dossier {entity}` — the whole page as agents read it.
pub fn dossier(c: &Connection, inst: &DossierInstance, a: &Value) -> Result<Value> {
    let h = resolve(c, inst.lang, &a["entity"])?;
    let mut by_sec: Map<String, Value> = Map::new();
    for f in facts(c, h.id, false)? {
        let sec = by_sec.entry(f.section.clone()).or_insert_with(|| json!({}));
        let slot = &mut sec[&f.key];
        if f.multi {
            if slot.is_null() {
                *slot = json!([]);
            }
            slot.as_array_mut().unwrap().push(json!(f.value));
        } else {
            *slot = json!(f.value);
        }
    }
    let ch: Vec<Value> = children(c, h.id)?.into_iter().map(|(id, slug, name)| json!({"slug": slug, "name": name, "id": id})).collect();
    let docs: Vec<Value> = documents(c, h.id)?.into_iter().map(|(id, name, _, _)| json!({"id": id, "name": name})).collect();
    Ok(json!({"id": h.id, "slug": h.slug, "name": h.name, "kind": h.kind, "parent": ref_of(c, h.parent)?, "children": ch,
              "facts": by_sec, "documents": docs, "note": h.note_md, "events": events(c, h.id, 20)?}))
}

/// The newest `limit` events of a dossier (page + MCP reader).
pub fn events(c: &Connection, dossier: i64, limit: i64) -> Result<Vec<Value>> {
    let mut st = c.prepare("SELECT id, at, type, title, source FROM dossier_event WHERE dossier_row = ? AND deleted_at IS NULL ORDER BY at DESC, id DESC LIMIT ?")?;
    let rows = st.query_map(params![dossier, limit], |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "at": r.get::<_, Option<String>>(1)?, "type": r.get::<_, Option<String>>(2)?,
            "title": r.get::<_, String>(3)?, "source": r.get::<_, Option<String>>(4)?}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One event inside an open transaction (MCP tool + seed import). Idempotent on dossier + ref.
/// Returns (event id, duplicate).
pub fn event_in(tx: &Transaction, lang: Lang, actor: &str, batch: &mut Option<i64>, dossier: &DossierHead, a: &Value) -> Result<(i64, bool)> {
    let s = |k: &str| a[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    let title = s("title").ok_or_else(|| anyhow!("title (non-empty) required"))?;
    let ty = s("type").unwrap_or("note");
    ensure!(EVENT_TYPES.contains(&ty), "type must be one of {}", EVENT_TYPES.join(", "));
    check_secret(lang, "title", title)?;
    if let Some(b) = s("body") {
        check_secret(lang, "body", b)?;
    }
    if let Some(r) = s("ref")
        && let Some(id) = tx
            .query_row("SELECT id FROM dossier_event WHERE dossier_row = ? AND ref = ? AND deleted_at IS NULL", params![dossier.id, r], |r| r.get::<_, i64>(0))
            .optional()?
    {
        return Ok((id, true));
    }
    let mut v = Map::new();
    v.insert("title".into(), json!(title));
    v.insert("dossier".into(), json!([dossier.id]));
    v.insert("type".into(), json!(ty));
    for k in ["at", "source", "ref"] {
        if let Some(x) = s(k) {
            v.insert(k.into(), json!(x));
        }
    }
    if let Some(b) = s("body") {
        v.insert("_note".into(), json!(b));
    }
    let b = match *batch {
        Some(b) => b,
        None => *batch.insert(write::new_batch(tx, actor, &format!("dossier event {}", dossier.slug))?),
    };
    Ok((write::create_in(tx, b, actor, EVENT, &v)?, false))
}

/// `dossier_event {entity, title, type?, at?, body?, source?, ref?}`.
pub fn event(db: &Db, inst: &DossierInstance, actor: &str, a: &Value) -> Result<Value> {
    db.write(|c| {
        let tx = c.transaction()?;
        let h = resolve(&tx, inst.lang, &a["entity"])?;
        let mut batch = None;
        let (id, dup) = event_in(&tx, inst.lang, actor, &mut batch, &h, a)?;
        if dup {
            drop(tx);
        } else {
            tx.commit()?;
        }
        Ok(json!({"entity": h.slug, "event": id, "duplicate": dup, "batch": batch}))
    })
}

/// The key row: (id, key, label, multi). Unknown/trashed → error naming the vocabulary.
fn key_row(c: &Connection, lang: Lang, key: &str) -> Result<(i64, String, String, bool)> {
    let k = key.trim().to_lowercase();
    c.query_row("SELECT id, key, COALESCE(label, key), multi FROM dossier_key WHERE key = ? AND deleted_at IS NULL", [&k], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
    })
    .optional()?
    .ok_or_else(|| {
        let all: Vec<String> = c
            .prepare("SELECT key FROM dossier_key WHERE deleted_at IS NULL ORDER BY sort")
            .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        anyhow!("{} {}", lang.t("Unbekannter Schlüssel {k} — erlaubt:", "unknown key {k} — allowed:").replace("{k}", &k), all.join(", "))
    })
}

/// `fact {entity, key}`.
pub fn fact(c: &Connection, inst: &DossierInstance, a: &Value) -> Result<Value> {
    let h = resolve(c, inst.lang, &a["entity"])?;
    let key = a["key"].as_str().ok_or_else(|| anyhow!("key (string) required"))?;
    let (kid, key, label, multi) = key_row(c, inst.lang, key)?;
    let all: Vec<FactRow> = facts(c, h.id, true)?.into_iter().filter(|f| f.key == key).collect();
    let cur: Vec<&FactRow> = all.iter().filter(|f| f.current()).collect();
    let cutoff = (chrono::Local::now().date_naive() - chrono::Duration::days(90)).to_string();
    let prev = all
        .iter()
        .filter(|f| !f.current() && f.valid_to.as_deref().is_some_and(|t| t >= cutoff.as_str()))
        .max_by(|a, b| a.valid_to.cmp(&b.valid_to).then(a.id.cmp(&b.id)));
    let item = |f: &FactRow| json!({"value": f.value, "source": f.source, "verified": f.verified, "valid_from": f.valid_from, "document": f.document});
    let value = if multi { json!(cur.iter().map(|f| f.value.clone()).collect::<Vec<_>>()) } else { cur.first().map(|f| json!(f.value)).unwrap_or(Value::Null) };
    let _ = kid;
    Ok(json!({"entity": h.slug, "name": h.name, "key": key, "label": label, "multi": multi, "value": value,
              "current": cur.iter().map(|f| item(f)).collect::<Vec<_>>(),
              "previous": prev.map(|p| json!({"value": p.value, "valid_from": p.valid_from, "valid_to": p.valid_to, "source": p.source})) }))
}

/// `fact_set` inside an open transaction (shared by the tool and the seed import). Returns the result JSON;
/// `batch` is created lazily (a no-op leaves no batch).
pub fn fact_set_in(tx: &Transaction, lang: Lang, actor: &str, batch: &mut Option<i64>, a: &Value) -> Result<Value> {
    let h = resolve(tx, lang, &a["entity"])?;
    let key = a["key"].as_str().ok_or_else(|| anyhow!("key (string) required"))?;
    let (kid, key, _, multi) = key_row(tx, lang, key)?;
    let value = a["value"].as_str().map(|s| s.trim().replace("\r\n", "\n")).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("value (non-empty string) required"))?;
    let opt = |k: &str| a[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (source, valid_from, valid_to, verified) = (opt("source"), opt("valid_from"), opt("valid_to"), opt("verified"));
    // idempotent: the same value already stored for this dossier + key (current, or the same ended period)
    let same: Option<(i64, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT id, verified, source FROM dossier_fact WHERE dossier_row = ? AND key_row = ? AND value = ? AND deleted_at IS NULL \
             AND COALESCE(valid_to, '') = COALESCE(?, '') ORDER BY id DESC LIMIT 1",
            params![h.id, kid, value, valid_to],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((fid, old_ver, old_src)) = same {
        // only a newer `verified` refreshes the row (with its source); anything else is a no-op
        if let Some(v) = verified.as_deref().filter(|v| old_ver.as_deref().is_none_or(|o| *v > o)) {
            let b = match *batch {
                Some(b) => b,
                None => *batch.insert(write::new_batch(tx, actor, &format!("fact verified {}.{key}", h.slug))?),
            };
            let mut ch = Map::new();
            ch.insert("verified".into(), json!(v));
            if source.is_some() && source != old_src {
                ch.insert("source".into(), json!(source));
            }
            write::update_in(tx, b, actor, FACT, fid, None, &ch)?;
            return Ok(json!({"entity": h.slug, "key": key, "fact": fid, "unchanged": false, "verified_refreshed": true, "batch": b}));
        }
        return Ok(json!({"entity": h.slug, "key": key, "fact": fid, "unchanged": true}));
    }
    let b = match *batch {
        Some(b) => b,
        None => *batch.insert(write::new_batch(tx, actor, &format!("fact {}.{key}", h.slug))?),
    };
    let mut v = Map::new();
    v.insert("value".into(), json!(value));
    v.insert("dossier".into(), json!([h.id]));
    v.insert("key".into(), json!([kid]));
    for (k, x) in [("source", &source), ("valid_from", &valid_from), ("valid_to", &valid_to), ("verified", &verified)] {
        if let Some(x) = x {
            v.insert(k.into(), json!(x));
        }
    }
    if let Some(d) = a["document"].as_i64() {
        v.insert("document".into(), json!(d));
    }
    let id = write::create_in(tx, b, actor, FACT, &v)?;
    let closed: Vec<i64> = {
        let mut st = tx.prepare("SELECT DISTINCT row_id FROM audit_log WHERE batch_id = ? AND entity = ? AND field = 'valid_to' AND row_id <> ?")?;
        st.query_map(params![b, FACT, id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    Ok(json!({"entity": h.slug, "key": key, "fact": id, "multi": multi, "unchanged": false, "closed": closed, "batch": b}))
}

pub fn fact_set(db: &Db, inst: &DossierInstance, actor: &str, a: &Value) -> Result<Value> {
    db.write(|c| {
        let tx = c.transaction()?;
        let mut batch = None;
        let r = fact_set_in(&tx, inst.lang, actor, &mut batch, a)?;
        if batch.is_some() {
            tx.commit()?;
        }
        Ok(r)
    })
}

/// `dossier_attach {entity, path, name?, fact_key?}`.
pub fn attach(db: &Db, data: &Path, inst: &DossierInstance, actor: &str, a: &Value) -> Result<Value> {
    let path = a["path"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("path required (absolute path of the file to attach)"))?;
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {path}"))?;
    ensure!(!bytes.is_empty(), "file is empty (0 bytes): {path}");
    let name = a["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Path::new(path).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string()));
    let fact_key = a["fact_key"].as_str().map(str::trim).filter(|s| !s.is_empty());
    db.write(|c| {
        let tx = c.transaction()?;
        let h = resolve(&tx, inst.lang, &a["entity"])?;
        // the fact to link: the key's current row (single) — multi keys need an unambiguous single current row
        let fact_id = match fact_key {
            None => None,
            Some(k) => {
                let (kid, key, _, _) = key_row(&tx, inst.lang, k)?;
                let ids: Vec<i64> = {
                    let mut st = tx.prepare("SELECT id FROM dossier_fact WHERE dossier_row = ? AND key_row = ? AND deleted_at IS NULL AND (valid_to IS NULL OR valid_to = '')")?;
                    st.query_map(params![h.id, kid], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
                };
                match ids.as_slice() {
                    [one] => Some(*one),
                    [] => bail!("{} has no current {key} fact to link the document to", h.slug),
                    _ => bail!("{} has several current {key} facts — set the fact's document field directly", h.slug),
                }
            }
        };
        let stored = tower_files::Store::new(data).put_document(&tx, &bytes, Some(&name))?;
        let existing: Option<i64> = tx
            .query_row("SELECT id FROM documents WHERE entity = ? AND row_id = ? AND file_id = ? AND deleted_at IS NULL", params![DOSSIER, h.id, stored.id], |r| r.get(0))
            .optional()?;
        let linked_already = match (existing, fact_id) {
            (Some(d), Some(f)) => tx.query_row("SELECT document FROM dossier_fact WHERE id = ?", [f], |r| r.get::<_, Option<i64>>(0))? == Some(d),
            (Some(_), None) => true,
            _ => false,
        };
        if let (Some(doc), true) = (existing, linked_already) {
            drop(tx); // a no-op leaves no batch (and rolls the store row back)
            return Ok(json!({"entity": h.slug, "document": doc, "deduped": true, "fact": fact_id}));
        }
        let batch = write::new_batch(&tx, actor, &format!("dossier attach {}", h.slug))?;
        let doc = match existing {
            Some(d) => d,
            None => write::add_document(&tx, batch, actor, DOSSIER, h.id, stored.id, &name)?,
        };
        if let Some(f) = fact_id {
            let mut ch = Map::new();
            ch.insert("document".into(), json!(doc));
            write::update_in(&tx, batch, actor, FACT, f, None, &ch)?;
        }
        tx.commit()?;
        Ok(json!({"entity": h.slug, "document": doc, "file": stored.sha, "deduped": existing.is_some(), "fact": fact_id, "batch": batch}))
    })
}

/// The grouped page for the UI (`GET /api/m/dossier/page/{id}`): sections in page order with their facts
/// (current only, or with ended rows when `history`), the number of ended rows, the section labels.
pub fn page(c: &Connection, inst: &DossierInstance, id: i64, history: bool) -> Result<Value> {
    let h = head(c, id)?.ok_or_else(|| anyhow!("dossier {id} not found"))?;
    let rows = facts(c, h.id, history)?;
    let ended: i64 = c.query_row(
        "SELECT COUNT(*) FROM dossier_fact WHERE dossier_row = ? AND deleted_at IS NULL AND valid_to IS NOT NULL AND valid_to <> ''",
        [h.id],
        |r| r.get(0),
    )?;
    let mut secs = vec![];
    for (key, _, _) in SECTIONS {
        let fs: Vec<Value> = rows.iter().filter(|f| f.section == *key).map(FactRow::json).collect();
        if !fs.is_empty() {
            secs.push(json!({"key": key, "label": section_label(inst.lang, key), "facts": fs}));
        }
    }
    let docs: Vec<Value> = documents(c, h.id)?.into_iter().map(|(id, name, sha, ext)| json!({"id": id, "name": name, "file": format!("{sha}.{ext}"), "ext": ext})).collect();
    Ok(json!({"id": h.id, "slug": h.slug, "lang": inst.lang, "sections": secs, "ended": ended, "history": history, "documents": docs, "events": events(c, h.id, 20)?}))
}

fn def_dossier() -> Value {
    json!({"name": "dossier",
        "description": "The whole dossier page of one entity (master data): {slug, name, kind, parent, children, facts: {section: {key: value}} (current values; multi keys as lists), documents, note, events (newest 20 dated context entries)}. `entity` = the slug (e.g. \"quintlabs\") or the row id. Use this before grepping notes for addresses, tax or bank data.",
        "inputSchema": {"type": "object", "properties": {"entity": {"type": ["string", "integer"], "description": "dossier slug or integer row id"}}, "required": ["entity"]}})
}
fn def_fact() -> Value {
    json!({"name": "fact",
        "description": "One master-data fact: the current value(s) of `key` on a dossier with source + verified date, plus the previous value if it ended within the last 90 days. Keys are a fixed vocabulary (legal_form, register_number, tax_number, tax_id, vat_id, eori, registered_address, billing_address, shipping_address, iban, bank, email, phone, website, …); an unknown key lists the allowed ones.",
        "inputSchema": {"type": "object", "properties": {
            "entity": {"type": ["string", "integer"], "description": "dossier slug or integer row id"},
            "key": {"type": "string", "description": "a key from the vocabulary, e.g. billing_address"}}, "required": ["entity", "key"]}})
}
fn def_fact_set() -> Value {
    json!({"name": "fact_set",
        "description": "Record a master-data value. A new value of a single-value key ends the current one (valid_to = valid_from - 1 day) in the same undo batch — history, never deletion; multi keys (iban, email, phone, card_last4, contract_number) keep several current values. The same value again is a no-op (a newer `verified` refreshes it). Rejects unknown keys and secrets (card numbers, passwords, PINs — those stay in _context/credentials.md).",
        "inputSchema": {"type": "object", "properties": {
            "entity": {"type": ["string", "integer"], "description": "dossier slug or integer row id"},
            "key": {"type": "string"},
            "value": {"type": "string"},
            "source": {"type": "string", "description": "where the value comes from, e.g. \"Philip 2026-11-24\" or a document name"},
            "valid_from": {"type": "string", "description": "YYYY-MM-DD; default today"},
            "valid_to": {"type": "string", "description": "YYYY-MM-DD — only to record an already ended value"},
            "verified": {"type": "string", "description": "YYYY-MM-DD the value was last confirmed"},
            "document": {"type": "integer", "description": "documents id of the file backing this value"}},
        "required": ["entity", "key", "value"]}})
}
fn def_attach() -> Value {
    json!({"name": "dossier_attach",
        "description": "Attach a local file (document or image) to a dossier — stored once by content hash; the same file again is a no-op. `fact_key` also links it as the document backing that key's current fact.",
        "inputSchema": {"type": "object", "properties": {
            "entity": {"type": ["string", "integer"], "description": "dossier slug or integer row id"},
            "path": {"type": "string", "description": "absolute path of the file"},
            "name": {"type": "string", "description": "display name; defaults to the file name"},
            "fact_key": {"type": "string", "description": "optional: the key whose current fact this document backs"}},
        "required": ["entity", "path"]}})
}

fn def_event() -> Value {
    json!({"name": "dossier_event",
        "description": "Record dated context on a dossier (a person, place, animal, company, account): something that happened — a visit, call, mail, health finding, purchase, or a plain note. Facts stay for values with one current truth (use fact_set); this is the timeline. Idempotent on ref. `entity` is the dossier slug or row id.",
        "inputSchema": {"type": "object", "properties": {
            "entity": {"type": ["string", "integer"], "description": "dossier slug (e.g. blue) or row id"},
            "title": {"type": "string", "description": "one-line summary"},
            "type": {"type": "string", "enum": EVENT_TYPES, "description": "default note"},
            "at": {"type": "string", "description": "\"YYYY-MM-DD\" or \"YYYY-MM-DD HH:MM\"; defaults to today"},
            "body": {"type": "string", "description": "markdown detail (becomes the event's page)"},
            "source": {"type": "string", "description": "where this comes from (document, mail, conversation)"},
            "ref": {"type": "string", "description": "stable external id (e.g. vault path, Message-ID); same dossier+ref is stored once"}},
        "required": ["entity", "title"]}})
}

pub fn mcp_tools() -> Vec<McpTool> {
    vec![
        McpTool { name: "dossier", writer: false, def: def_dossier, call: |x: &ToolCtx, a: &Value| x.db.read(|c| dossier(c, &process_instance(), a)) },
        McpTool { name: "fact", writer: false, def: def_fact, call: |x: &ToolCtx, a: &Value| x.db.read(|c| fact(c, &process_instance(), a)) },
        McpTool { name: "fact_set", writer: true, def: def_fact_set, call: |x: &ToolCtx, a: &Value| fact_set(x.db, &process_instance(), x.actor, a) },
        McpTool { name: "dossier_attach", writer: true, def: def_attach, call: |x: &ToolCtx, a: &Value| attach(x.db, x.data, &process_instance(), x.actor, a) },
        McpTool { name: "dossier_event", writer: true, def: def_event, call: |x: &ToolCtx, a: &Value| event(x.db, &process_instance(), x.actor, a) },
    ]
}

/// Used by the seed import: the actor when none is given.
pub fn import_actor() -> &'static str {
    IMPORT_ACTOR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn mk(db: &Db, name: &str, slug: &str, parent: Option<i64>) -> i64 {
        let mut v = Map::new();
        v.insert("name".into(), json!(name));
        v.insert("slug".into(), json!(slug));
        v.insert("kind".into(), json!("company"));
        if let Some(p) = parent {
            v.insert("parent".into(), json!([p]));
        }
        db.write(|c| write::create(c, "test", DOSSIER, &v)).unwrap().0
    }
    fn set(db: &Db, a: Value) -> Result<Value> {
        fact_set(db, &DossierInstance::private(), "mcp:test", &a)
    }

    #[test]
    fn close_on_replace_in_one_batch_and_undo_reverts_both() {
        let t = testutil::db();
        mk(&t.db, "Quintlabs", "quintlabs", None);
        let r1 = set(&t.db, json!({"entity": "quintlabs", "key": "website", "value": "https://a.example", "valid_from": "2026-01-01"})).unwrap();
        let r2 = set(&t.db, json!({"entity": "quintlabs", "key": "website", "value": "https://b.example", "valid_from": "2026-11-24"})).unwrap();
        assert_eq!(r2["closed"], json!([r1["fact"]]));
        let batch = r2["batch"].as_i64().unwrap();
        let (vt, ab): (Option<String>, i64) = t
            .db
            .read(|c| {
                Ok((
                    c.query_row("SELECT valid_to FROM dossier_fact WHERE id = ?", [r1["fact"].as_i64().unwrap()], |r| r.get(0))?,
                    c.query_row("SELECT batch_id FROM audit_log WHERE entity = 'dossier_fact' AND row_id = ? AND field = 'valid_to'", [r1["fact"].as_i64().unwrap()], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!((vt.as_deref(), ab), (Some("2026-11-23"), batch), "closed the day before, in the same batch");
        let f = t.db.read(|c| fact(c, &DossierInstance::private(), &json!({"entity": "quintlabs", "key": "website"}))).unwrap();
        assert_eq!(f["value"], "https://b.example");
        assert_eq!(f["previous"]["value"], "https://a.example");
        // same value again: no write, no batch
        let r3 = set(&t.db, json!({"entity": "quintlabs", "key": "website", "value": "https://b.example"})).unwrap();
        assert_eq!((r3["unchanged"].as_bool(), r3["batch"].is_null()), (Some(true), true));
        // one undo reverts the new row AND the close
        t.db.write(|c| write::undo(c, "test", batch)).unwrap();
        let cur = t.db.read(|c| fact(c, &DossierInstance::private(), &json!({"entity": "quintlabs", "key": "website"}))).unwrap();
        assert_eq!(cur["value"], "https://a.example");
        // same-day replace never ends a row before it started
        set(&t.db, json!({"entity": "quintlabs", "key": "tax_office", "value": "FA 1", "valid_from": "2026-11-24"})).unwrap();
        set(&t.db, json!({"entity": "quintlabs", "key": "tax_office", "value": "FA 2", "valid_from": "2026-11-24"})).unwrap();
        let ok: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM dossier_fact WHERE value = 'FA 1' AND valid_to = '2026-11-24'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(ok, 1);
    }

    #[test]
    fn multi_keys_stay_open_unknown_key_and_secrets_rejected() {
        let t = testutil::db();
        mk(&t.db, "Quintlabs", "quintlabs", None);
        set(&t.db, json!({"entity": "quintlabs", "key": "phone", "value": "+49 30 1111"})).unwrap();
        let r = set(&t.db, json!({"entity": "quintlabs", "key": "phone", "value": "+49 30 2222"})).unwrap();
        assert_eq!(r["closed"], json!([]));
        let f = t.db.read(|c| fact(c, &DossierInstance::private(), &json!({"entity": "quintlabs", "key": "phone"}))).unwrap();
        assert_eq!(f["value"], json!(["+49 30 1111", "+49 30 2222"]));
        let e = set(&t.db, json!({"entity": "quintlabs", "key": "invoice_address", "value": "x"})).unwrap_err().to_string();
        assert!(e.contains("unknown key invoice_address") && e.contains("billing_address"), "{e}");
        let e = set(&t.db, json!({"entity": "quintlabs", "key": "card_last4", "value": "4111 1111 1111 1111"})).unwrap_err().to_string();
        assert!(e.contains("card number") && e.contains("credentials.md"), "{e}");
        let e = set(&t.db, json!({"entity": "quintlabs", "key": "contract_number", "value": "PIN 1234"})).unwrap_err().to_string();
        assert!(e.contains("PIN"), "{e}");
        assert!(set(&t.db, json!({"entity": "quintlabs", "key": "card_last4", "value": "1234 · 05/29"})).is_ok());
        assert!(set(&t.db, json!({"entity": "quintlabs", "key": "iban", "value": "DE89 3704 0044 0532 0130 00"})).is_ok());
        // the generic write door obeys the same rules (a direct create with a key that is not in the table)
        let mut v = Map::new();
        v.insert("value".into(), json!("x"));
        v.insert("dossier".into(), json!([1]));
        assert!(t.db.write(|c| write::create(c, "test", FACT, &v)).unwrap_err().to_string().contains("key"));
        // valid_to before valid_from
        let e = set(&t.db, json!({"entity": "quintlabs", "key": "bank", "value": "N26", "valid_from": "2026-05-01", "valid_to": "2026-04-01"})).unwrap_err().to_string();
        assert!(e.contains("valid_to"), "{e}");
        // nothing half-written by the refused calls
        let n: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM dossier_fact", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 4);
    }

    #[test]
    fn slug_immutable_parent_cycle_rejected_and_dossier_page() {
        let t = testutil::db();
        let p = mk(&t.db, "Philip", "philip", None);
        let q = mk(&t.db, "Quintlabs", "quintlabs", Some(p));
        let mut ch = Map::new();
        ch.insert("slug".into(), json!("ql"));
        let e = t.db.write(|c| write::update(c, "test", DOSSIER, q, None, &ch)).unwrap_err().to_string();
        assert!(e.contains("slug is fixed after create (quintlabs)"), "{e}");
        let mut ch = Map::new();
        ch.insert("parent".into(), json!([q]));
        let e = t.db.write(|c| write::update(c, "test", DOSSIER, p, None, &ch)).unwrap_err().to_string();
        assert!(e.contains("cycle"), "{e}");
        // slug derived from the name when not given
        let mut v = Map::new();
        v.insert("name".into(), json!("Studio Stieffring"));
        let (s, _) = t.db.write(|c| write::create(c, "test", DOSSIER, &v)).unwrap();
        assert_eq!(t.db.read(|c| Ok(head(c, s)?.unwrap().slug)).unwrap(), "studio-stieffring");
        set(&t.db, json!({"entity": "quintlabs", "key": "billing_address", "value": "Friedrich-Olbricht-Damm 62, 13627 Berlin", "source": "Philip 2026-11-21"})).unwrap();
        set(&t.db, json!({"entity": q, "key": "email", "value": "a@example.com"})).unwrap();
        let d = t.db.read(|c| dossier(c, &DossierInstance::private(), &json!("x"))).unwrap_err().to_string();
        assert!(d.contains("required") || d.contains("not found"));
        let d = t.db.read(|c| dossier(c, &DossierInstance::private(), &json!({"entity": "quintlabs"}))).unwrap();
        assert_eq!(d["facts"]["address"]["billing_address"], "Friedrich-Olbricht-Damm 62, 13627 Berlin");
        assert_eq!(d["facts"]["contact"]["email"], json!(["a@example.com"]));
        assert_eq!(d["parent"]["slug"], "philip");
        let pd = t.db.read(|c| dossier(c, &DossierInstance::private(), &json!({"entity": "philip"}))).unwrap();
        assert_eq!(pd["children"][0]["slug"], "quintlabs");
        let pg = t.db.read(|c| page(c, &DossierInstance::private(), q, false)).unwrap();
        assert_eq!(pg["sections"][0]["key"], "address");
        assert_eq!(pg["sections"][0]["label"], "Addresses");
    }

    #[test]
    fn attach_dedups_and_links_a_fact() {
        let t = testutil::db();
        mk(&t.db, "ART.D UG", "art-d-ug", None);
        set(&t.db, json!({"entity": "art-d-ug", "key": "register_number", "value": "HRB 1"})).unwrap();
        let f = t.dir.join("hr-auszug.pdf");
        std::fs::write(&f, b"%PDF-1.4 fake register extract").unwrap();
        let r1 = attach(&t.db, &t.dir, &DossierInstance::private(), "mcp:test", &json!({"entity": "art-d-ug", "path": f.to_str().unwrap()})).unwrap();
        assert_eq!(r1["deduped"], false);
        let r2 = attach(&t.db, &t.dir, &DossierInstance::private(), "mcp:test", &json!({"entity": "art-d-ug", "path": f.to_str().unwrap()})).unwrap();
        assert_eq!((r2["deduped"].as_bool(), r2["batch"].is_null(), &r2["document"]), (Some(true), true, &r1["document"]));
        // the same file again, now as the document backing register_number: no second documents row, fact linked
        let r3 = attach(&t.db, &t.dir, &DossierInstance::private(), "mcp:test", &json!({"entity": "art-d-ug", "path": f.to_str().unwrap(), "fact_key": "register_number"})).unwrap();
        assert_eq!(r3["document"], r1["document"]);
        let fr = t.db.read(|c| fact(c, &DossierInstance::private(), &json!({"entity": "art-d-ug", "key": "register_number"}))).unwrap();
        assert_eq!(fr["current"][0]["document"], r1["document"]);
        let n: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM documents WHERE entity = 'dossier' AND deleted_at IS NULL", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 1);
        let d = t.db.read(|c| dossier(c, &DossierInstance::private(), &json!({"entity": "art-d-ug"}))).unwrap();
        assert_eq!(d["documents"][0]["name"], "hr-auszug.pdf");
    }

    fn ev(db: &Db, a: Value) -> Result<Value> {
        event(db, &DossierInstance::private(), "test", &a)
    }

    #[test]
    fn event_is_idempotent_on_ref_and_shows_newest_first_on_page() {
        let t = testutil::db();
        let b = mk(&t.db, "Blue", "blue", None);
        let r1 = ev(&t.db, json!({"entity": "blue", "type": "health", "title": "Pericardial effusion", "at": "2026-10-09", "ref": "vault:blue-1"})).unwrap();
        assert_eq!(r1["duplicate"], json!(false));
        let r2 = ev(&t.db, json!({"entity": "blue", "type": "health", "title": "again", "ref": "vault:blue-1"})).unwrap();
        assert_eq!(r2["duplicate"], json!(true));
        assert_eq!(r2["event"], r1["event"]);
        ev(&t.db, json!({"entity": "blue", "title": "Walk at Kladow", "at": "2026-11-01"})).unwrap();
        let p = t.db.read(|c| page(c, &DossierInstance::private(), b, false)).unwrap();
        let titles: Vec<&str> = p["events"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Walk at Kladow", "Pericardial effusion"]);
        let d = t.db.read(|c| dossier(c, &DossierInstance::private(), &json!({"entity": "blue"}))).unwrap();
        assert_eq!(d["events"].as_array().unwrap().len(), 2, "the MCP reader carries the events");
        let n: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM audit_log WHERE entity = 'dossier_event'", [], |r| r.get(0))?)).unwrap();
        assert!(n > 0, "event writes are audited");
    }

    #[test]
    fn event_rejects_unknown_type_empty_title_and_secrets() {
        let t = testutil::db();
        mk(&t.db, "Blue", "blue", None);
        let e = ev(&t.db, json!({"entity": "blue", "type": "party", "title": "x"})).unwrap_err().to_string();
        assert!(e.contains("type must be one of"), "{e}");
        let e = ev(&t.db, json!({"entity": "blue", "title": "  "})).unwrap_err().to_string();
        assert!(e.contains("title"), "{e}");
        let e = ev(&t.db, json!({"entity": "blue", "title": "card 4111 1111 1111 1111"})).unwrap_err().to_string();
        assert!(e.contains("credentials.md"), "{e}");
    }
}
