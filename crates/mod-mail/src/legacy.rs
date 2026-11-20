//! `mail-import-legacy`: the one-shot, idempotent migration of the old Flask mail tool's data into ONE
//! instance (each app runs it for itself). Reads `~/.local/share/hermes/data/{customers.db (sends),
//! resend_evidence.db, custom_queue.db}` READ-ONLY, plus the follow-up templates + `followup.json` and the
//! newsletter send history. Dry-run by default (everything runs inside a transaction that is rolled back);
//! `apply` commits.
//!
//! Routing by identity (ADR 0022): `quintlabs` → TriebWerk; `zeitwerk` / `support` / every follow-up → zwerk.
//! A custom send's identity comes from its queue row (`custom:<id>`), else from an `outbound:<identity>` key,
//! else the old default `zeitwerk`. Follow-up rows map Notion ids to host ids (`client:<id>` + order id) when
//! the host knows them; an unmapped row is KEPT under its legacy key (never dropped — that would lose its
//! duplicate protection) and listed.

use crate::followup::{self, Cfg};
use crate::store::{self, KIND_CUSTOM};
use crate::{MailInstance, newsletter};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tower_core::Db;

/// Where the old tool's data lives.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub followup_dir: PathBuf,
    pub newsletter_dir: PathBuf,
}
impl Default for Paths {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/home/julian"));
        Paths {
            data_dir: home.join(".local/share/hermes/data"),
            followup_dir: home.join("cmd-center/projects/hermes/cronjobs/hermes-zeitwerk-followup"),
            newsletter_dir: home.join("projects/zeitwerk-marketing/_context/references/newsletter_subscribers"),
        }
    }
}

/// Host ids for legacy Notion ids (zwerk: `clients.notion_id`, `orders.source_product_notion_id`). Empty for
/// an instance without follow-ups.
#[derive(Debug, Clone, Default)]
pub struct HostMap {
    /// Notion page id → (client id, name).
    pub clients: HashMap<String, (i64, String)>,
    /// Legacy product page id → (order id, client id of that order).
    pub orders: HashMap<String, (i64, Option<i64>)>,
}

/// One table's tally.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Tally {
    pub source: usize,
    pub here: usize,
    pub inserted: usize,
    pub already: usize,
    pub other_app: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Report {
    pub applied: bool,
    pub sends: Tally,
    pub sends_by_kind: HashMap<String, usize>,
    pub evidence_matched: usize,
    pub evidence_rows: usize,
    pub queue: Tally,
    pub queue_states: HashMap<String, usize>,
    pub custom_templates: Tally,
    pub followup_templates: Tally,
    pub settings: Tally,
    pub newsletter_log: Tally,
    /// Rows kept under their legacy key (no host id) — printed one by one.
    pub unmapped: Vec<String>,
    /// Follow-ups whose order belongs to another client than the one mailed (kept: ref protects the order).
    pub mismatches: Vec<String>,
    /// Queue rows that landed in `error` on import (e.g. Windows-era attachment paths).
    pub queue_errors: Vec<String>,
}

fn ro(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).with_context(|| format!("open {} read-only", path.display()))
}

/// `+00:00` legacy timestamps → the app's local `YYYY-MM-DDTHH:MM:SS` (Sent Out sorts and shows one format).
pub fn local_ts(s: &str) -> String {
    followup::parse_ts(s).map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string()).unwrap_or_else(|| s.to_string())
}

/// Which identity a legacy send belongs to (None = a kind this tool never routed).
fn send_identity(kind: &str, page_id: &str, queue_ident: &HashMap<String, Option<String>>) -> Option<String> {
    match kind {
        "followup" => Some("zeitwerk".into()),
        "custom" => {
            if let Some(qid) = page_id.strip_prefix("custom:") {
                return Some(queue_ident.get(qid).cloned().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| "zeitwerk".into()));
            }
            if let Some(id) = page_id.strip_prefix("outbound:") {
                return Some(id.to_lowercase());
            }
            Some("zeitwerk".into())
        }
        _ => None,
    }
}

fn owns(inst: &MailInstance, ident: &str) -> bool {
    inst.identity_keys().contains(&ident)
}

/// Upsert one template; (inserted, already).
fn put_template(c: &Connection, kind: &str, name: &str, text: &str, prev: Option<&str>, updated: Option<&str>) -> Result<bool> {
    let cur: Option<(String, Option<String>)> = c.query_row("SELECT text, prev_text FROM mail_template WHERE kind = ? AND name = ?", [kind, name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if cur.as_ref().is_some_and(|(t, p)| t == text && (prev.is_none() || p.as_deref() == prev)) {
        return Ok(false);
    }
    let prev = prev.map(str::to_string).or_else(|| cur.map(|c| c.0).filter(|t| t != text));
    c.execute(
        "INSERT INTO mail_template (kind, name, text, prev_text, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(kind, name) DO UPDATE SET text = excluded.text, prev_text = excluded.prev_text, updated_at = excluded.updated_at",
        params![kind, name, text, prev, updated.map(local_ts).unwrap_or_else(tower_core::now)],
    )?;
    Ok(true)
}

/// Run the import for `inst` into `db`. `apply = false` → dry run (rolled back).
pub fn import(db: &Db, inst: &MailInstance, p: &Paths, map: &HostMap, apply: bool) -> Result<Report> {
    let cust = ro(&p.data_dir.join("customers.db"))?;
    let evid = ro(&p.data_dir.join("resend_evidence.db"))?;
    let queue = ro(&p.data_dir.join("custom_queue.db"))?;
    let mut rep = Report { applied: apply, ..Default::default() };

    // legacy reads first (all read-only)
    let queue_ident: HashMap<String, Option<String>> = {
        let mut s = queue.prepare("SELECT id, identity FROM custom_mails")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let queue_name: HashMap<String, Option<String>> = {
        let mut s = queue.prepare("SELECT id, name FROM custom_mails")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let legacy_names: HashMap<String, Option<String>> = {
        let mut s = cust.prepare("SELECT page_id, name FROM customers")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    type Ev = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
    let evidence: HashMap<String, Ev> = {
        let mut s = evid.prepare("SELECT resend_id, last_event, delivery, subject, checked_at, error FROM resend_evidence")?;
        s.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))?.collect::<rusqlite::Result<_>>()?
    };
    rep.evidence_rows = evidence.len();
    #[allow(clippy::type_complexity)]
    let sends: Vec<(i64, String, String, String, String, Option<String>, Option<String>, Option<i64>, Option<String>, String, Option<String>, Option<String>)> = {
        let mut s = cust.prepare("SELECT id, page_id, kind, ref, status, to_email, resend_id, notion_ok, error, created_at, sent_at, subject FROM sends ORDER BY id")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?)))?.collect::<rusqlite::Result<_>>()?
    };
    #[allow(clippy::type_complexity)]
    let qrows: Vec<(String, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, String, Option<String>, Option<String>, Option<String>, String, Option<String>, Option<String>, Option<String>, Option<String>)> = {
        let mut s = queue.prepare(
            "SELECT id, to_email, cc, bcc, name, subject, body, template, placeholders, ref, state, errors, resend_id, note, created_at, sent_at, identity, attachments, reply FROM custom_mails ORDER BY created_at, id",
        )?;
        s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?, r.get(17)?, r.get(18)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let ctpl: Vec<(String, String, Option<String>, Option<String>)> = {
        let mut s = queue.prepare("SELECT name, text, prev_text, updated_at FROM custom_templates ORDER BY name")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?
    };

    db.write(|c| {
        let tx = c.transaction()?;
        // ── custom templates (before the queue: ready rows are re-validated against them)
        for (name, text, prev, upd) in &ctpl {
            rep.custom_templates.source += 1;
            // `quintlabs` → the private instance; `default` (German) + `zeitwerk` → zwerk
            let target = if name == "quintlabs" { "quintlabs" } else { "zeitwerk" };
            if !owns(inst, target) {
                rep.custom_templates.other_app += 1;
                continue;
            }
            rep.custom_templates.here += 1;
            if put_template(&tx, KIND_CUSTOM, name, text, prev.as_deref(), upd.as_deref())? { rep.custom_templates.inserted += 1 } else { rep.custom_templates.already += 1 }
        }

        // ── the send ledger + folded-in evidence
        for (_id, page_id, kind, rf, status, to, rid, notion_ok, err, created, sent_at, subject) in &sends {
            rep.sends.source += 1;
            let Some(ident) = send_identity(kind, page_id, &queue_ident) else {
                rep.unmapped.push(format!("sends: unknown kind {kind:?} key={page_id} ref={rf} — not imported anywhere"));
                continue;
            };
            if !owns(inst, &ident) {
                rep.sends.other_app += 1;
                continue;
            }
            rep.sends.here += 1;
            *rep.sends_by_kind.entry(kind.clone()).or_default() += 1;
            let (mut key, mut r#ref, mut name) = (page_id.clone(), rf.clone(), None::<String>);
            let mut writeback_ok = 1;
            if kind == "followup" {
                writeback_ok = notion_ok.unwrap_or(0).clamp(0, 1);
                match (map.clients.get(page_id), map.orders.get(rf)) {
                    (Some((cid, cname)), Some((oid, ocid))) => {
                        key = followup::client_key(*cid);
                        r#ref = oid.to_string();
                        name = Some(cname.clone());
                        if ocid.is_some_and(|x| x != *cid) {
                            rep.mismatches.push(format!("followup {to:?}: mailed client #{cid} ({cname}) for order #{oid} whose client is #{} — kept under client #{cid}, order #{oid} protected", ocid.unwrap()));
                        }
                    }
                    (c, o) => {
                        name = c.map(|x| x.1.clone()).or_else(|| legacy_names.get(page_id).cloned().flatten());
                        rep.unmapped.push(format!(
                            "followup {to:?} key={page_id} ref={rf}: client {} / order {} — kept under the legacy key",
                            if c.is_some() { "mapped" } else { "UNMAPPED" },
                            if o.is_some() { "mapped" } else { "UNMAPPED" }
                        ));
                    }
                }
            } else if let Some(qid) = page_id.strip_prefix("custom:") {
                name = queue_name.get(qid).cloned().flatten();
            }
            let ev = rid.as_deref().and_then(|r| evidence.get(r));
            if ev.is_some() {
                rep.evidence_matched += 1;
            }
            let subj = subject.clone().filter(|s| !s.is_empty()).or_else(|| ev.and_then(|e| e.2.clone()));
            let n = tx.execute(
                "INSERT OR IGNORE INTO mail_send (recipient_key, recipient_name, kind, ref, identity, status, to_email, subject, resend_id, writeback_ok, error,
                                                  created_at, sent_at, last_event, delivery, checked_at, check_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    key, name, kind, r#ref, ident, status, to, subj, rid, writeback_ok, err, local_ts(created), sent_at.as_deref().map(local_ts),
                    ev.and_then(|e| e.0.clone()), ev.and_then(|e| e.1.clone()), ev.and_then(|e| e.3.as_deref().map(local_ts)), ev.and_then(|e| e.4.clone())
                ],
            )?;
            if n > 0 { rep.sends.inserted += 1 } else { rep.sends.already += 1 }
        }

        // ── the Custom queue (states kept; a ready row is re-validated — a missing attachment → error)
        for (id, to, cc, bcc, name, subject, body, template, ph, rf, state, errors, rid, note, created, sent_at, ident, atts, reply) in &qrows {
            rep.queue.source += 1;
            let ik = ident.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "zeitwerk".into()).to_lowercase();
            if !owns(inst, &ik) {
                rep.queue.other_app += 1;
                continue;
            }
            rep.queue.here += 1;
            let exists: bool = tx.query_row("SELECT 1 FROM mail_queue WHERE id = ?", [id], |_| Ok(())).optional()?.is_some();
            if exists {
                rep.queue.already += 1;
                let st: String = tx.query_row("SELECT state FROM mail_queue WHERE id = ?", [id], |r| r.get(0))?;
                *rep.queue_states.entry(st).or_default() += 1;
                continue;
            }
            let mut st = state.clone();
            let mut errs: Vec<String> = errors.as_deref().and_then(|e| serde_json::from_str(e).ok()).unwrap_or_default();
            let mut nt = note.clone();
            let row = store::QueueRow {
                id: id.clone(),
                to_email: to.clone(),
                cc: cc.clone(),
                bcc: bcc.clone(),
                name: name.clone(),
                subject: subject.clone(),
                body: body.clone(),
                template: template.clone(),
                placeholders: ph.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default(),
                r#ref: rf.clone(),
                identity: ident.clone(),
                attachments: atts.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default(),
                reply: reply.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default(),
                ..Default::default()
            };
            if st != "sent" {
                let v = store::validate_mail(&tx, inst, &row);
                if !v.is_empty() {
                    if st == "ready" {
                        nt = Some("imported from the old tool: no longer sendable here".into());
                    }
                    st = "error".into();
                    errs = v;
                }
            }
            if st == "error" {
                rep.queue_errors.push(format!("{id}: {}", errs.join("; ")));
            }
            *rep.queue_states.entry(st.clone()).or_default() += 1;
            tx.execute(
                "INSERT INTO mail_queue (id, to_email, cc, bcc, name, subject, body, template, placeholders, ref, identity, attachments, reply, state, errors, resend_id, note, created_at, sent_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    id, to, cc, bcc, name, subject, body, template, serde_json::to_string(&row.placeholders)?, rf, ident,
                    serde_json::to_string(&row.attachments)?, (!row.reply.is_empty()).then(|| serde_json::to_string(&row.reply).unwrap()),
                    st, serde_json::to_string(&errs)?, rid, nt, local_ts(created), sent_at.as_deref().map(local_ts)
                ],
            )?;
            rep.queue.inserted += 1;
        }

        // ── follow-up templates + knobs (the instance that owns follow-ups only)
        if inst.features.followup {
            let tdir = p.followup_dir.join("templates");
            for name in followup::TEMPLATES {
                let f = tdir.join(format!("followup.{name}.txt"));
                let Ok(text) = std::fs::read_to_string(&f) else { continue };
                rep.followup_templates.source += 1;
                rep.followup_templates.here += 1;
                let prev = std::fs::read_to_string(tdir.join(format!("followup.{name}.txt.bak"))).ok();
                if put_template(&tx, followup::KIND, name, &text, prev.as_deref(), None)? { rep.followup_templates.inserted += 1 } else { rep.followup_templates.already += 1 }
            }
            if let Ok(raw) = std::fs::read_to_string(p.followup_dir.join("followup.json")) {
                let j: Value = serde_json::from_str(&raw).context("followup.json is not JSON")?;
                let d = Cfg::default();
                let s = |k: &str, dv: &str| j[k].as_str().map(str::to_string).unwrap_or_else(|| dv.to_string());
                let n = |k: &str, dv: i64| j[k].as_i64().unwrap_or(dv);
                let from = s("from", "");
                let identity = inst.identities.iter().find(|i| i.from == from).map(|i| i.key.clone()).unwrap_or(d.identity.clone());
                let cfg = Cfg {
                    discount_link: s("discount_link", &d.discount_link),
                    review_link: s("review_link", &d.review_link),
                    language: s("language", &d.language),
                    delay_days: n("delay_days", d.delay_days),
                    window_days: n("window_days", d.window_days),
                    cooldown_days: n("cooldown_days", d.cooldown_days),
                    daily_limit: n("daily_limit", d.daily_limit),
                    identity,
                };
                rep.settings.source += 2;
                rep.settings.here += 2;
                let cur = store::setting_get(&tx, followup::CFG_KEY)?;
                if cur.as_deref() == Some(serde_json::to_string(&cfg)?.as_str()) {
                    rep.settings.already += 1;
                } else {
                    followup::save_cfg(&tx, &cfg)?;
                    rep.settings.inserted += 1;
                }
                let tt = s("test_to", "");
                if !tt.is_empty() {
                    if store::setting_get(&tx, followup::TEST_TO_KEY)?.as_deref() == Some(tt.as_str()) {
                        rep.settings.already += 1;
                    } else {
                        store::setting_set(&tx, followup::TEST_TO_KEY, &tt)?;
                        rep.settings.inserted += 1;
                    }
                }
            }
        }

        // ── newsletter send history + template (the instance with a subscriber source = zwerk)
        if inst.newsletter.subscriber_source.is_some() {
            if let Ok(raw) = std::fs::read_to_string(p.newsletter_dir.join("_send_history.json")) {
                let hist: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
                for e in hist {
                    rep.newsletter_log.source += 1;
                    rep.newsletter_log.here += 1;
                    let at = e["sent_at"].as_str().map(local_ts).unwrap_or_default();
                    let dup: bool = tx.query_row("SELECT 1 FROM mail_newsletter_log WHERE created_at = ?", [&at], |_| Ok(())).optional()?.is_some();
                    if dup {
                        rep.newsletter_log.already += 1;
                        continue;
                    }
                    let text = e["text"].as_str().unwrap_or("");
                    tx.execute(
                        "INSERT INTO mail_newsletter_log (created_at, subject, body, recipients, transport) VALUES (?1, ?2, ?3, ?4, 'local-log-only')",
                        params![at, text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), text, e["recipients"].as_i64().unwrap_or(0)],
                    )?;
                    rep.newsletter_log.inserted += 1;
                }
            }
            if let Ok(raw) = std::fs::read_to_string(p.newsletter_dir.join("_newsletter_template.json"))
                && let Some(t) = serde_json::from_str::<Value>(&raw).ok().and_then(|j| j["text"].as_str().map(str::to_string))
            {
                put_template(&tx, newsletter::KIND, newsletter::TEMPLATE_NAME, &t, None, None)?;
            }
        }

        if apply {
            tx.commit()?;
        } // else: dropped → rolled back
        Ok(())
    })?;
    Ok(rep)
}

/// Human-readable report (what the CLI prints).
pub fn print(rep: &Report, app: &str) -> String {
    let t = |n: &str, x: &Tally| format!("  {n:<20} source {:>4} · this app {:>4} · new {:>4} · already {:>4} · other app {:>4}\n", x.source, x.here, x.inserted, x.already, x.other_app);
    let mut s = format!("mail-import-legacy → {app} ({})\n", if rep.applied { "APPLIED" } else { "dry run — nothing written; add --apply" });
    s += &t("sends (mail_send)", &rep.sends);
    s += &format!("    by kind: {:?} · evidence folded in: {} of {} cached rows\n", rep.sends_by_kind, rep.evidence_matched, rep.evidence_rows);
    s += &t("queue (mail_queue)", &rep.queue);
    s += &format!("    states after import: {:?}\n", rep.queue_states);
    s += &t("custom templates", &rep.custom_templates);
    s += &t("follow-up templates", &rep.followup_templates);
    s += &t("settings", &rep.settings);
    s += &t("newsletter log", &rep.newsletter_log);
    s += &format!("unmapped rows (kept under their legacy key): {}\n", rep.unmapped.len());
    for u in &rep.unmapped {
        s += &format!("  - {u}\n");
    }
    s += &format!("follow-up client/order mismatches: {}\n", rep.mismatches.len());
    for u in &rep.mismatches {
        s += &format!("  - {u}\n");
    }
    s += &format!("queue rows in error: {}\n", rep.queue_errors.len());
    for u in &rep.queue_errors {
        s += &format!("  - {u}\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn legacy_fixture(dir: &Path) -> Paths {
        let d = dir.join("legacy");
        std::fs::create_dir_all(d.join("fu/templates")).unwrap();
        std::fs::create_dir_all(d.join("nl")).unwrap();
        let c = Connection::open(d.join("customers.db")).unwrap();
        c.execute_batch(
            "CREATE TABLE customers (page_id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO customers VALUES ('n-gone', 'Gone Kunde');
             CREATE TABLE sends (id INTEGER PRIMARY KEY, page_id TEXT, kind TEXT, ref TEXT, status TEXT, to_email TEXT, resend_id TEXT, notion_ok INTEGER, error TEXT, created_at TEXT, sent_at TEXT, subject TEXT);
             INSERT INTO sends VALUES (1, 'n-anna', 'followup', 'p-1', 'sent', 'anna@x.de', 're_1', 1, NULL, '2026-09-25T22:40:29+00:00', '2026-09-25T22:40:29+00:00', NULL);
             INSERT INTO sends VALUES (2, 'n-gone', 'followup', 'p-9', 'sent', 'gone@x.de', 're_2', 1, NULL, '2026-09-25T22:41:00+00:00', '2026-09-25T22:41:00+00:00', NULL);
             INSERT INTO sends VALUES (3, 'custom:z1', 'custom', 'z1', 'sent', 'k@x.de', 're_3', 0, NULL, '2026-10-01T10:00:00+00:00', '2026-10-01T10:00:00+00:00', 'Hallo');
             INSERT INTO sends VALUES (4, 'custom:q1', 'custom', 'q1', 'failed', 'e@esa.int', NULL, 0, 'HTTP 403', '2026-10-30T10:00:00+00:00', NULL, NULL);
             INSERT INTO sends VALUES (5, 'outbound:quintlabs', 'custom', 'ext-1', 'sent', 'f@esa.int', NULL, 0, NULL, '2026-11-12T10:00:00+00:00', '2026-11-12T10:00:00+00:00', 'MoM');",
        )
        .unwrap();
        let e = Connection::open(d.join("resend_evidence.db")).unwrap();
        e.execute_batch(
            "CREATE TABLE resend_evidence (resend_id TEXT PRIMARY KEY, last_event TEXT, delivery TEXT, subject TEXT, kind TEXT, checked_at TEXT, error TEXT, updated_at TEXT);
             INSERT INTO resend_evidence VALUES ('re_1', 'delivered', 'delivered', '(Zeitwerk Home) Ihr Einkauf', NULL, '2026-09-26T18:23:40+00:00', NULL, NULL);",
        )
        .unwrap();
        let q = Connection::open(d.join("custom_queue.db")).unwrap();
        q.execute_batch(
            "CREATE TABLE custom_mails (id TEXT PRIMARY KEY, to_email TEXT, cc TEXT, bcc TEXT, name TEXT, subject TEXT, body TEXT, template TEXT, placeholders TEXT, ref TEXT, state TEXT, errors TEXT, resend_id TEXT, note TEXT, created_at TEXT, sent_at TEXT, identity TEXT, attachments TEXT, reply TEXT);
             CREATE TABLE custom_templates (name TEXT PRIMARY KEY, text TEXT, prev_text TEXT, updated_at TEXT);
             INSERT INTO custom_templates VALUES ('default', 'Subject: Hallo {first_name}\nText {gutschein}', NULL, NULL), ('zeitwerk', 'Subject: {subject}\n{body}', NULL, NULL), ('quintlabs', 'Subject: {subject}\n{body}', NULL, NULL);
             INSERT INTO custom_mails VALUES ('z1', 'k@x.de', NULL, NULL, 'Kai', NULL, NULL, 'zeitwerk', '{\"subject\":\"Hallo\",\"body\":\"B\"}', NULL, 'sent', '[]', 're_3', NULL, '2026-10-01T09:59:00+00:00', '2026-10-01T10:00:00+00:00', 'zeitwerk', '[]', NULL);
             INSERT INTO custom_mails VALUES ('z2', 'k@x.de', NULL, NULL, 'Kai', NULL, NULL, 'zeitwerk', '{\"subject\":\"S\",\"body\":\"B\"}', NULL, 'ready', '[]', NULL, NULL, '2026-10-02T09:59:00+00:00', NULL, 'zeitwerk', '[{\"filename\":\"a.pdf\",\"path\":\"C:/Users/Julian/cmd-center/_assets/a.pdf\"}]', NULL);
             INSERT INTO custom_mails VALUES ('z3', 'k@x.de', NULL, NULL, 'Kai', NULL, NULL, 'zeitwerk', '{\"subject\":\"S\",\"body\":\"B\"}', NULL, 'ready', '[]', NULL, NULL, '2026-10-03T09:59:00+00:00', NULL, 'zeitwerk', '[]', NULL);
             INSERT INTO custom_mails VALUES ('q1', 'e@esa.int', NULL, NULL, 'E', NULL, NULL, 'quintlabs', '{\"subject\":\"S\",\"body\":\"B\"}', NULL, 'error', '[\"send failed\"]', NULL, NULL, '2026-10-30T09:00:00+00:00', NULL, 'quintlabs', '[]', NULL);",
        )
        .unwrap();
        std::fs::write(d.join("fu/templates/followup.de.txt"), followup::SEED_DE).unwrap();
        std::fs::write(d.join("fu/templates/followup.de.txt.bak"), "Subject: alt\n{first_name} {discount_link}").unwrap();
        std::fs::write(d.join("fu/followup.json"), r#"{"from": "Philip Drozd <philip@zeitwerk-home.de>", "review_link": "https://r", "discount_link": "https://d", "test_to": "me@x.de", "delay_days": 12, "window_days": 90, "cooldown_days": 60, "daily_limit": 8, "language": "de"}"#).unwrap();
        std::fs::write(d.join("nl/_send_history.json"), "[]").unwrap();
        Paths { data_dir: d.clone(), followup_dir: d.join("fu"), newsletter_dir: d.join("nl") }
    }

    #[test]
    fn dry_run_writes_nothing_apply_splits_by_identity_and_is_idempotent() {
        let t = testutil::db();
        let p = legacy_fixture(&t.dir);
        let mut z = testutil::zeitwerk();
        z.newsletter.subscriber_source = Some(p.newsletter_dir.clone());
        let map = HostMap { clients: HashMap::from([("n-anna".into(), (7, "Anna".into()))]), orders: HashMap::from([("p-1".into(), (70, Some(8)))]) };
        let dry = import(&t.db, &z, &p, &map, false).unwrap();
        assert_eq!((dry.sends.here, dry.sends.inserted, dry.sends.other_app), (3, 3, 2));
        let n: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM mail_send", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 0, "dry run rolled back");
        let rep = import(&t.db, &z, &p, &map, true).unwrap();
        assert_eq!((rep.sends.inserted, rep.queue.here, rep.queue.other_app, rep.custom_templates.here), (3, 3, 1, 2));
        assert_eq!(rep.unmapped.len(), 1, "{:?}", rep.unmapped);
        assert!(rep.unmapped[0].contains("n-gone"));
        assert_eq!(rep.mismatches.len(), 1);
        assert_eq!(rep.queue_errors.len(), 1, "Windows path → error, kept");
        assert!(rep.queue_errors[0].starts_with("z2:"));
        let rows: Vec<(String, String, Option<String>, Option<String>, Option<String>)> = t
            .db
            .read(|c| {
                let mut s = c.prepare("SELECT recipient_key, ref, delivery, subject, sent_at FROM mail_send ORDER BY id")?;
                Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert_eq!((rows[0].0.as_str(), rows[0].1.as_str(), rows[0].2.as_deref()), ("client:7", "70", Some("delivered")));
        assert_eq!(rows[0].3.as_deref(), Some("(Zeitwerk Home) Ihr Einkauf"), "subject from the evidence cache");
        assert!(!rows[0].4.as_deref().unwrap().contains('+'), "local timestamp");
        assert_eq!((rows[1].0.as_str(), rows[1].1.as_str()), ("n-gone", "p-9"), "legacy key kept");
        assert_eq!(rows[2].0, "custom:z1");
        // the migrated custom id is protected: a re-send claim on it is refused by the ledger
        assert!(t.db.write(|c| store::ledger_claim(c, "custom:z1", None, KIND_CUSTOM, "z1", "zeitwerk", "k@x.de", "x")).unwrap().is_none());
        let fu = t.db.read(followup::load_cfg).unwrap();
        assert_eq!((fu.review_link.as_str(), fu.identity.as_str()), ("https://r", "zeitwerk"));
        assert_eq!(t.db.read(|c| store::get_template(c, followup::KIND, "de")).unwrap().unwrap().prev_text.as_deref(), Some("Subject: alt\n{first_name} {discount_link}"));
        assert_eq!(t.db.read(|c| store::get_mail(c, "z3")).unwrap().unwrap().state, "ready");
        // second apply: nothing new
        let again = import(&t.db, &z, &p, &map, true).unwrap();
        assert_eq!((again.sends.inserted, again.sends.already, again.queue.inserted, again.queue.already, again.custom_templates.inserted, again.settings.inserted), (0, 3, 0, 3, 0, 0));
        // the private instance takes the quintlabs rows only
        let t2 = testutil::db();
        let pr = import(&t2.db, &MailInstance::private(), &p, &HostMap::default(), true).unwrap();
        assert_eq!((pr.sends.here, pr.queue.here, pr.custom_templates.here, pr.followup_templates.here), (2, 1, 1, 0));
        assert!(print(&pr, "triebwerk").contains("other app"));
    }
}
