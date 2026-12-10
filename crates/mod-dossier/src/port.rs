//! In and out of the app: the YAML seed import (`<app> dossier-import <yaml>`).
//!
//! Seed format (one file, any number of dossiers):
//! ```yaml
//! source: "Philip 2026-11-24"          # default source of every fact
//! dossiers:
//!   - slug: art-d-ug                   # required, immutable
//!     name: ART.D UG (haftungsbeschränkt)
//!     kind: company                    # person · company · brand · place · device · account · animal · other
//!     parent: zeitwerk-home            # slug (in this file or already in the DB)
//!     note_md: |                       # the page prose; only written while the page is empty
//!       …
//!     facts:
//!       vat_id: DE123456789            # a value …
//!       iban: [DE…, DE…]               # … or a list (multi keys)
//!       billing_address:               # … or a full entry (ended values: valid_to)
//!         - {value: "Old Str. 1", valid_from: 2020-01-01, valid_to: 2025-12-31, source: "…", verified: …}
//!     events:                          # dated context (ADR 0031), idempotent on ref
//!       - {at: 2026-10-09, type: health, title: "…", body: "…", source: "…", ref: "vault:…"}
//! ```
//! Idempotent on dossier slug + key + value: a second run writes nothing. One transaction, one audit batch (one
//! undo). Existing dossiers only get blank fields filled (name/kind/parent/note) — the app is the master.
//!
use crate::rules::{check_secret, slug_ok};
use crate::tools::{self, head};
use crate::{DOSSIER, DossierInstance, KINDS};
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use tower_core::{Db, write};

#[derive(Debug, Deserialize)]
pub struct Seed {
    #[serde(default)]
    pub source: Option<String>,
    pub dossiers: Vec<SeedDossier>,
}

#[derive(Debug, Deserialize)]
pub struct SeedDossier {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub note_md: Option<String>,
    #[serde(default)]
    pub facts: BTreeMap<String, serde_yaml::Value>,
    /// Dated context (ADR 0031): the `dossier_event` tool's args minus `entity`; idempotent on `ref`.
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
}

/// One fact entry after normalising the YAML shapes.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    value: String,
    valid_from: Option<String>,
    valid_to: Option<String>,
    source: Option<String>,
    verified: Option<String>,
}

fn scalar(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn entries(key: &str, v: &serde_yaml::Value) -> Result<Vec<Entry>> {
    let one = |x: &serde_yaml::Value| -> Result<Entry> {
        if let Some(s) = scalar(x) {
            return Ok(Entry { value: s, valid_from: None, valid_to: None, source: None, verified: None });
        }
        let m = x.as_mapping().ok_or_else(|| anyhow!("fact {key}: a value, a list, or {{value, valid_from?, valid_to?, source?, verified?}}"))?;
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into())).and_then(scalar);
        Ok(Entry { value: get("value").ok_or_else(|| anyhow!("fact {key}: entry without value"))?, valid_from: get("valid_from"), valid_to: get("valid_to"), source: get("source"), verified: get("verified") })
    };
    match v {
        serde_yaml::Value::Sequence(s) => s.iter().map(one).collect(),
        x => Ok(vec![one(x)?]),
    }
}

/// Parse a seed file (no DB access): checks shapes, slugs, kinds and secrets before anything is written.
pub fn parse(text: &str) -> Result<Seed> {
    let seed: Seed = serde_yaml::from_str(text).context("dossier seed: not the expected YAML (top-level `source`, `dossiers:` list)")?;
    for d in &seed.dossiers {
        ensure!(slug_ok(&d.slug), "dossier {:?}: invalid slug (a-z, 0-9, dashes)", d.slug);
        if let Some(k) = &d.kind {
            ensure!(KINDS.contains(&k.as_str()), "dossier {}: kind {k:?} is not one of {}", d.slug, KINDS.join(", "));
        }
        for (k, v) in &d.facts {
            for e in entries(k, v)? {
                check_secret(crate::Lang::En, &format!("{}.{k}", d.slug), &e.value)?;
            }
        }
    }
    Ok(seed)
}

/// Import a seed file. Returns counts; `dry` parses + resolves inside a rolled-back transaction.
pub fn import(db: &Db, inst: &DossierInstance, actor: &str, text: &str, dry: bool) -> Result<Value> {
    let seed = parse(text)?;
    db.write(|c| {
        let tx = c.transaction()?;
        let mut batch: Option<i64> = None;
        let new_batch = |tx: &rusqlite::Transaction, batch: &mut Option<i64>| -> Result<i64> {
            Ok(match *batch {
                Some(b) => b,
                None => *batch.insert(write::new_batch(tx, actor, "dossier import")?),
            })
        };
        let (mut created, mut filled, mut facts_new, mut facts_same, mut facts_refreshed) = (0, 0, 0, 0, 0);
        // pass 1: every dossier exists (without parents)
        for d in &seed.dossiers {
            let id: Option<i64> = tx.query_row("SELECT id FROM dossier WHERE slug = ?", [&d.slug], |r| r.get(0)).optional()?;
            match id {
                None => {
                    let b = new_batch(&tx, &mut batch)?;
                    let mut v = Map::new();
                    v.insert("name".into(), json!(d.name.trim()));
                    v.insert("slug".into(), json!(d.slug));
                    if let Some(k) = &d.kind {
                        v.insert("kind".into(), json!(k));
                    }
                    if let Some(n) = d.note_md.as_deref().map(str::trim_end).filter(|s| !s.is_empty()) {
                        v.insert("_note".into(), json!(n));
                    }
                    write::create_in(&tx, b, actor, DOSSIER, &v).with_context(|| format!("dossier {}", d.slug))?;
                    created += 1;
                }
                Some(id) => {
                    let (name, kind, note, deleted): (String, Option<String>, String, Option<String>) =
                        tx.query_row("SELECT name, kind, note_md, deleted_at FROM dossier WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                    ensure!(deleted.is_none(), "dossier {} is in the trash — restore it first", d.slug);
                    let mut ch = Map::new();
                    if name.trim().is_empty() {
                        ch.insert("name".into(), json!(d.name.trim()));
                    }
                    if kind.as_deref().is_none_or(str::is_empty)
                        && let Some(k) = &d.kind {
                            ch.insert("kind".into(), json!(k));
                        }
                    if note.trim().is_empty()
                        && let Some(n) = d.note_md.as_deref().map(str::trim_end).filter(|s| !s.is_empty()) {
                            ch.insert("_note".into(), json!(n));
                        }
                    if !ch.is_empty() {
                        let b = new_batch(&tx, &mut batch)?;
                        write::update_in(&tx, b, actor, DOSSIER, id, None, &ch).with_context(|| format!("dossier {}", d.slug))?;
                        filled += 1;
                    }
                }
            }
        }
        // pass 2: parents (only where none is set yet)
        for d in &seed.dossiers {
            let Some(ps) = &d.parent else { continue };
            let (id, cur): (i64, Option<i64>) = tx.query_row("SELECT id, parent_row FROM dossier WHERE slug = ?", [&d.slug], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let pid: i64 = tx
                .query_row("SELECT id FROM dossier WHERE slug = ? AND deleted_at IS NULL", [ps], |r| r.get(0))
                .optional()?
                .ok_or_else(|| anyhow!("dossier {}: parent {ps:?} not found (neither in the file nor in the app)", d.slug))?;
            if cur.is_none() {
                let b = new_batch(&tx, &mut batch)?;
                let mut ch = Map::new();
                ch.insert("parent".into(), json!([pid]));
                write::update_in(&tx, b, actor, DOSSIER, id, None, &ch)?;
            }
        }
        // pass 3: facts (ended entries first so a current one is never closed by an older import line)
        for d in &seed.dossiers {
            let mut all: Vec<(String, Entry)> = vec![];
            for (k, v) in &d.facts {
                for e in entries(k, v)? {
                    all.push((k.clone(), e));
                }
            }
            all.sort_by_key(|(_, e)| e.valid_to.is_none());
            for (k, e) in all {
                let mut a = json!({"entity": d.slug, "key": k, "value": e.value});
                for (f, x) in [("valid_from", &e.valid_from), ("valid_to", &e.valid_to), ("verified", &e.verified)] {
                    if let Some(x) = x {
                        a[f] = json!(x);
                    }
                }
                if let Some(s) = e.source.clone().or_else(|| seed.source.clone()) {
                    a["source"] = json!(s);
                }
                let r = tools::fact_set_in(&tx, inst.lang, actor, &mut batch, &a).with_context(|| format!("{}.{k}", d.slug))?;
                if r["unchanged"] == true {
                    facts_same += 1;
                } else if r["verified_refreshed"] == true {
                    facts_refreshed += 1;
                } else {
                    facts_new += 1;
                }
            }
        }
        // pass 4: events (idempotent on dossier + ref)
        let (mut events_new, mut events_same) = (0, 0);
        for d in &seed.dossiers {
            if d.events.is_empty() {
                continue;
            }
            let id: i64 = tx.query_row("SELECT id FROM dossier WHERE slug = ? AND deleted_at IS NULL", [&d.slug], |r| r.get(0))?;
            let h = head(&tx, id)?.ok_or_else(|| anyhow!("dossier {} not found", d.slug))?;
            for ev in &d.events {
                let mut ev = ev.clone();
                if ev.get("source").is_none_or(Value::is_null)
                    && let Some(s) = &seed.source {
                        ev["source"] = json!(s);
                    }
                let (_, dup) = tools::event_in(&tx, inst.lang, actor, &mut batch, &h, &ev).with_context(|| format!("{} event", d.slug))?;
                if dup {
                    events_same += 1;
                } else {
                    events_new += 1;
                }
            }
        }
        let out = json!({"dossiers": seed.dossiers.len(), "created": created, "filled": filled, "facts_new": facts_new, "facts_unchanged": facts_same,
                         "facts_refreshed": facts_refreshed, "events_new": events_new, "events_unchanged": events_same, "batch": batch, "dry": dry});
        if dry || batch.is_none() {
            drop(tx);
        } else {
            tx.commit()?;
        }
        Ok(out)
    })
}

/// CLI glue shared by both apps' server binaries: `dossier-import <yaml> [--dry]`.
pub fn cli(db: &Db, inst: &DossierInstance, cmd: &str, args: &[String]) -> Result<Value> {
    let pos = args.iter().find(|a| !a.starts_with("--")).cloned();
    match cmd {
        "dossier-import" => {
            let p = pos.ok_or_else(|| anyhow!("usage: dossier-import <seed.yaml> [--dry]"))?;
            let text = std::fs::read_to_string(&p).with_context(|| format!("read {p}"))?;
            import(db, inst, crate::IMPORT_ACTOR, &text, args.iter().any(|a| a == "--dry"))
        }
        _ => bail!("unknown dossier command {cmd}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    const SEED: &str = r#"
source: "Test 2026-11-24"
dossiers:
  - slug: acme-brand
    name: Acme Brand
    kind: brand
    note_md: |
      The brand.
    facts:
      email: shop@example.com
  - slug: acme-gmbh
    name: Acme GmbH
    kind: company
    parent: acme-brand
    facts:
      vat_id: DE000000001
      tax_id: "123456789"
      iban: [DE00 0000 0000 0000 0000 01, DE00 0000 0000 0000 0000 02]
      phone: 030 000 000
      billing_address:
        - {value: "Old Str. 1, 10000 Berlin", valid_to: 2025-12-31}
        - {value: "New Str. 2, 10000 Berlin", valid_from: 2026-01-01}
"#;

    fn counts(db: &Db) -> (i64, i64, i64) {
        db.read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM dossier", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM dossier_fact", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM batches", [], |r| r.get(0))?,
            ))
        })
        .unwrap()
    }

    #[test]
    fn import_is_idempotent_and_keeps_history() {
        let t = testutil::db();
        let inst = DossierInstance::private();
        let r1 = import(&t.db, &inst, "dossier:import", SEED, false).unwrap();
        assert_eq!((r1["created"].as_i64(), r1["facts_new"].as_i64()), (Some(2), Some(8)));
        let c1 = counts(&t.db);
        let r2 = import(&t.db, &inst, "dossier:import", SEED, false).unwrap();
        assert_eq!((r2["created"].as_i64(), r2["facts_new"].as_i64(), r2["facts_unchanged"].as_i64(), r2["batch"].is_null()), (Some(0), Some(0), Some(8), true));
        assert_eq!(counts(&t.db), c1, "second run writes nothing");
        let f = t.db.read(|c| tools::fact(c, &inst, &json!({"entity": "acme-gmbh", "key": "billing_address"}))).unwrap();
        assert_eq!(f["value"], "New Str. 2, 10000 Berlin");
        assert_eq!(f["current"][0]["source"], "Test 2026-11-24");
        let d = t.db.read(|c| tools::dossier(c, &inst, &json!({"entity": "acme-gmbh"}))).unwrap();
        assert_eq!(d["parent"]["slug"], "acme-brand");
        assert_eq!(d["facts"]["banking"]["iban"].as_array().unwrap().len(), 2);
        // dry run of a file with a new value writes nothing
        let dry = import(&t.db, &inst, "dossier:import", &SEED.replace("030 000 000", "030 111 111"), true).unwrap();
        assert_eq!(dry["facts_new"], 1);
        assert_eq!(counts(&t.db), c1);
        // a secret in the file: refused before any write
        let bad = SEED.replace("030 000 000", "4111 1111 1111 1111");
        assert!(import(&t.db, &inst, "dossier:import", &bad, false).unwrap_err().to_string().contains("card number"));
        assert!(parse("dossiers:\n  - {slug: Bad Slug, name: x}\n").is_err());
    }

    #[test]
    fn import_accepts_animal_and_events_idempotently() {
        let t = crate::testutil::db();
        let y = "source: test\ndossiers:\n  - slug: blue\n    name: Blue\n    kind: animal\n    events:\n      - {at: 2026-10-09, type: health, title: Effusion, ref: \"vault:x\"}\n";
        let r1 = import(&t.db, &DossierInstance::private(), "test", y, false).unwrap();
        let r2 = import(&t.db, &DossierInstance::private(), "test", y, false).unwrap();
        assert_eq!(r1["events_new"], json!(1));
        assert_eq!(r2["events_new"], json!(0));
    }
}
