//! Follow-up (Zeitwerk instance only): the post-purchase mail, port of
//! `cronjobs/hermes-zeitwerk-followup/followup.py` with the SAME rule, now over the host's own orders/clients
//! (via [`FollowupSource`]) instead of the Notion mirror. One follow-up per completed order (ledger ref = order
//! id, recipient key = `client:<id>`); legacy ledger rows keyed by Notion ids keep protecting their buyers
//! through `FollowupOrder::legacy_keys` / `legacy_refs`.
//!
//! Sending is by button only (no scheduled run in v1): run lock + Stop + last-run result, claim before send,
//! never retried, `mail_sent` writeback through the host after a send or a "sent by hand" mark.

use crate::render::{self, Rendered};
use crate::send::{logo_part, require_send_enabled};
use crate::store;
use crate::transport::{OutMail, SendError, Transport};
use crate::{FollowupOrder, FollowupSource, Identity, Lang, MailInstance};
use anyhow::{Result, anyhow, bail};
use chrono::{Duration as Days, NaiveDate, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;
use tower_core::{Db, now};

pub const KIND: &str = "followup";
pub const STOP_KEY: &str = "followup_run_stop";
pub const CFG_KEY: &str = "followup_cfg";
pub const TEST_TO_KEY: &str = "followup_test_to";
/// Template names (kind `followup`): language, plus the service variant.
pub const TEMPLATES: &[&str] = &["de", "en", "de.service"];

pub const SEED_DE: &str = include_str!("../templates/followup.de.txt");
pub const SEED_EN: &str = include_str!("../templates/followup.en.txt");
pub const SEED_DE_SERVICE: &str = include_str!("../templates/followup.de.service.txt");

/// The knobs (old `followup.json`), stored as one `mail_setting` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cfg {
    pub discount_link: String,
    pub review_link: String,
    pub language: String,
    pub delay_days: i64,
    pub window_days: i64,
    pub cooldown_days: i64,
    pub daily_limit: i64,
    /// Sending identity key (the old `from`: Philip Drozd <philip@zeitwerk-home.de> = `zeitwerk`).
    pub identity: String,
}
impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            discount_link: "https://zeitwerk-home.de/discount/Treukundenrabatt".into(),
            review_link: "https://g.page/r/CfSuL1MA7ALSEAE/review".into(),
            language: "de".into(),
            delay_days: 12,
            window_days: 90,
            cooldown_days: 60,
            daily_limit: 8,
            identity: "zeitwerk".into(),
        }
    }
}

pub fn load_cfg(c: &Connection) -> Result<Cfg> {
    Ok(store::setting_get(c, CFG_KEY)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}
pub fn save_cfg(c: &Connection, cfg: &Cfg) -> Result<()> {
    store::setting_set(c, CFG_KEY, &serde_json::to_string(cfg)?)
}

/// The rule, printed verbatim on the tab (one source: this function).
pub fn rule(cfg: &Cfg, lang: Lang) -> String {
    match lang {
        Lang::De => format!(
            "Auftrag mit Status = \"Abgeschlossen\" UND Kaufdatum zwischen heute − {w} und heute − {d} Tagen; Kunde: nicht archiviert, good_customer = 1, hat E-Mail; kein Ledger-Eintrag für (Kunde, followup, Auftrag); kein historisches mail_sent = 1 ohne Ledger-Eintrag; {c}-Tage-Pause pro Kunde; eine Mail pro Kunde und Lauf (ältester Auftrag)",
            w = cfg.window_days,
            d = cfg.delay_days,
            c = cfg.cooldown_days
        ),
        Lang::En => format!(
            "Order status = \"Abgeschlossen\" AND sale date between today − {w} and today − {d} days; client: not archived, good_customer = 1, has e-mail; no ledger row for (client, followup, order); no historical mail_sent = 1 without a ledger row; {c}-day cooldown per client; one mail per client per run (oldest order)",
            w = cfg.window_days,
            d = cfg.delay_days,
            c = cfg.cooldown_days
        ),
    }
}

/// Seed the three follow-up templates once (idempotent; the legacy import replaces them with the live text).
pub fn seed_templates(c: &Connection) -> Result<()> {
    for (n, t) in [("de", SEED_DE), ("en", SEED_EN), ("de.service", SEED_DE_SERVICE)] {
        c.execute("INSERT OR IGNORE INTO mail_template (kind, name, text, updated_at) VALUES ('followup', ?1, ?2, ?3)", params![n, t, now()])?;
    }
    Ok(())
}

/// Editor checks (old `api_template_save`): `Subject:` line, `{discount_link}`, a name token, paired review block.
pub fn validate_template(text: &str) -> Vec<String> {
    let t = text.replace("\r\n", "\n");
    let mut e = vec![];
    if t.trim().is_empty() {
        return vec!["text is empty".into()];
    }
    if !t.split('\n').next().unwrap_or("").to_lowercase().starts_with("subject:") {
        e.push("first line must start with \"Subject:\"".into());
    }
    if !t.contains("{discount_link}") {
        e.push("placeholder {discount_link} is missing".into());
    }
    if !t.contains("{first_name}") && !t.contains("{last_name}") {
        e.push("no name placeholder ({first_name} or {last_name})".into());
    }
    if t.contains("[[review]]") != t.contains("[[/review]]") {
        e.push("[[review]] and [[/review]] must come in pairs".into());
    } else if t.contains("[[review]]") && !t.contains("{review_link}") {
        e.push("review block without {review_link}".into());
    }
    e
}

pub fn save_template(c: &Connection, name: &str, text: &str) -> Result<(usize, usize)> {
    anyhow::ensure!(TEMPLATES.contains(&name), "unknown follow-up template {name:?} (one of {TEMPLATES:?})");
    let errs = validate_template(text);
    if !errs.is_empty() {
        bail!("{}", errs.join("; "));
    }
    store::save_template(c, KIND, name, text)
}

/// Strip a pasted `mailto:` (Notion e-mail cells carried one).
pub fn clean_email(raw: Option<&str>) -> String {
    let e = raw.unwrap_or("").trim();
    if e.len() >= 7 && e[..7].eq_ignore_ascii_case("mailto:") { e[7..].trim().to_string() } else { e.to_string() }
}

/// Any legacy (`+00:00`) or local timestamp → local naive time, for the cooldown comparison.
pub fn parse_ts(s: &str) -> Option<NaiveDateTime> {
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&chrono::Local).naive_local());
    }
    NaiveDateTime::parse_from_str(s.get(0..19)?, "%Y-%m-%dT%H:%M:%S").ok()
}

/// One worklist row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub order_id: i64,
    pub client_id: i64,
    pub name: Option<String>,
    pub email: String,
    pub kunden_nr: Option<String>,
    pub sale_date: String,
    pub days_since: i64,
    pub order_kinds: Vec<String>,
    /// Only for waiting rows: the day it becomes due.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
}

/// Ledger view the rule needs: follow-up refs already claimed (one follow-up per ORDER, whoever received it —
/// a reseller order mailed to the end customer still counts) and the last follow-up time per recipient key.
struct Ledger {
    refs: HashSet<String>,
    last: HashMap<String, NaiveDateTime>,
}

fn ledger(c: &Connection) -> Result<Ledger> {
    let mut s = c.prepare("SELECT recipient_key, ref, COALESCE(sent_at, created_at) FROM mail_send WHERE kind = 'followup' AND status IN ('pending','sent')")?;
    let mut l = Ledger { refs: HashSet::new(), last: HashMap::new() };
    for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
        let (k, rf, ts) = r?;
        if let Some(t) = parse_ts(&ts) {
            let e = l.last.entry(k.clone()).or_insert(t);
            if t > *e {
                *e = t;
            }
        }
        l.refs.insert(rf);
    }
    Ok(l)
}

pub fn client_key(id: i64) -> String {
    format!("client:{id}")
}

fn keys(o: &FollowupOrder) -> Vec<String> {
    let mut k = vec![client_key(o.client_id)];
    k.extend(o.legacy_keys.iter().cloned());
    k
}
fn refs(o: &FollowupOrder) -> Vec<String> {
    let mut r = vec![o.order_id.to_string()];
    r.extend(o.legacy_refs.iter().cloned());
    r
}

/// The selection: (eligible — oldest first, at most one per client — , waiting = completed but not yet due).
/// Exactly the old `select()`.
pub fn select(c: &Connection, orders: &[FollowupOrder], cfg: &Cfg, today: NaiveDate, now_ts: NaiveDateTime) -> Result<(Vec<Candidate>, Vec<Candidate>)> {
    let cutoff = (today - Days::days(cfg.delay_days)).format("%Y-%m-%d").to_string();
    let l = ledger(c)?;
    let floor = now_ts - Days::days(cfg.cooldown_days);
    let days = |d: &str| NaiveDate::parse_from_str(d.get(0..10).unwrap_or(""), "%Y-%m-%d").map(|x| (today - x).num_days()).unwrap_or(0);
    let mut best: BTreeMap<i64, Candidate> = BTreeMap::new();
    let mut waiting = vec![];
    for o in orders {
        let sale = o.date.get(0..10).unwrap_or("").to_string();
        let ks = keys(o);
        let any_ledger = ks.iter().any(|k| l.last.contains_key(k));
        let already = refs(o).iter().any(|r| l.refs.contains(r));
        let email = clean_email(o.email.as_deref());
        let base_skip = o.archived || !o.good_customer || email.is_empty() || already || (!any_ledger && o.mail_sent);
        let cand = |due: Option<String>| Candidate {
            order_id: o.order_id,
            client_id: o.client_id,
            name: o.client_name.clone(),
            email: email.clone(),
            kunden_nr: o.kunden_nr.clone(),
            sale_date: sale.clone(),
            days_since: days(&sale),
            order_kinds: o.order_kinds.clone(),
            due_date: due,
        };
        if sale.as_str() > cutoff.as_str() {
            // waiting: the old rule drops only archived / not good / no e-mail / already / baseline here
            if !base_skip {
                let due = NaiveDate::parse_from_str(&sale, "%Y-%m-%d").map(|d| (d + Days::days(cfg.delay_days)).format("%Y-%m-%d").to_string()).ok();
                waiting.push(cand(due));
            }
            continue;
        }
        if base_skip {
            continue;
        }
        let last = ks.iter().filter_map(|k| l.last.get(k)).max();
        if last.is_some_and(|t| *t > floor) {
            continue; // cooldown
        }
        let cnd = cand(None);
        match best.get(&o.client_id) {
            Some(cur) if cur.sale_date <= cnd.sale_date => {}
            _ => {
                best.insert(o.client_id, cnd);
            }
        }
    }
    let mut el: Vec<Candidate> = best.into_values().collect();
    el.sort_by(|a, b| a.sale_date.cmp(&b.sale_date).then(a.order_id.cmp(&b.order_id)));
    waiting.sort_by(|a, b| a.due_date.cmp(&b.due_date));
    Ok((el, waiting))
}

pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}
pub fn now_naive() -> NaiveDateTime {
    chrono::Local::now().naive_local()
}

/// Host orders for the window `[today − window, today]`.
pub fn orders(db: &Db, src: &dyn FollowupSource, cfg: &Cfg, today: NaiveDate) -> Result<Vec<FollowupOrder>> {
    let from = if cfg.window_days > 0 { (today - Days::days(cfg.window_days)).format("%Y-%m-%d").to_string() } else { "0000-01-01".into() };
    src.completed_orders(db, &from, &today.format("%Y-%m-%d").to_string())
}

/// The worklist for the tab: `{rule, cfg, total, near_miss, count, rows, waiting}`, rows newest first like the old tab.
pub fn worklist(db: &Db, inst: &MailInstance, src: &dyn FollowupSource, q: &str, today: NaiveDate) -> Result<Value> {
    let cfg = db.read(load_cfg)?;
    let os = orders(db, src, &cfg, today)?;
    let (el, waiting) = db.read(|c| select(c, &os, &cfg, today, now_naive()))?;
    let q = q.trim().to_lowercase();
    let mut rows: Vec<&Candidate> = el
        .iter()
        .filter(|r| q.is_empty() || [r.name.clone().unwrap_or_default(), r.email.clone(), r.kunden_nr.clone().unwrap_or_default()].iter().any(|s| s.to_lowercase().contains(&q)))
        .collect();
    rows.sort_by(|a, b| b.sale_date.cmp(&a.sale_date));
    Ok(json!({"rule": rule(&cfg, inst.lang), "cfg": cfg, "total": el.len(), "near_miss": waiting.len(), "count": rows.len(), "rows": rows, "waiting": waiting}))
}

/// CSV of the whole eligible list (old columns, BOM for Excel).
pub fn csv(rows: &[Candidate], lang: Lang) -> String {
    let esc = |s: &str| if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
    let head = match lang {
        Lang::De => "Name,Email,Kunden-Nr,Kaufdatum (abgeschlossen),Tage seit Kauf,Art des Auftrags,Auftrag",
        Lang::En => "Name,Email,Client no,Sale date (completed),Days since sale,Order kinds,Order",
    };
    let mut out = String::from("\u{feff}");
    out.push_str(head);
    out.push_str("\r\n");
    for r in rows {
        let line = [esc(r.name.as_deref().unwrap_or("")), esc(&r.email), esc(r.kunden_nr.as_deref().unwrap_or("")), r.sale_date.clone(), r.days_since.to_string(), esc(&r.order_kinds.join(", ")), r.order_id.to_string()];
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

/// Render one follow-up (old `render()`): template `de` / `en` / `de.service`, name-less salutation fallback,
/// `[[review]]` dropped without a review link, `{logo}` → inline image.
pub fn render_one(c: &Connection, cfg: &Cfg, ident: &Identity, name: Option<&str>, template: &str) -> Result<Rendered> {
    let t = store::get_template(c, KIND, template)?.ok_or_else(|| anyhow!("no follow-up template {template:?}"))?;
    let (subject, mut body) = render::split_template(&t.text)?;
    let (f, l) = render::name_parts(name);
    if f.is_empty() && l.is_empty() {
        body = body.replace("Guten Tag {first_name} {last_name},", "Guten Tag,").replace("Dear {first_name} {last_name},", "Hello,").replace("Dear {first_name},", "Hello,");
    } else {
        if l.is_empty() {
            body = body.replace(" {last_name}", "");
        }
        if f.is_empty() {
            body = body.replace("{first_name} ", "");
        }
    }
    let mut ph = BTreeMap::new();
    ph.insert("discount_link".to_string(), cfg.discount_link.clone());
    ph.insert("review_link".to_string(), cfg.review_link.clone());
    // the placeholder name drives make_values; an empty review link drops the [[review]] block
    let r = render::render_parts(&subject, &body, name, "", &ph, ident)?;
    Ok(r)
}

fn template_for(cfg: &Cfg, variant: Option<&str>) -> String {
    match variant.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if TEMPLATES.contains(&v) => v.to_string(),
        _ => if cfg.language.eq_ignore_ascii_case("en") { "en".into() } else { "de".into() },
    }
}

fn identity<'a>(inst: &'a MailInstance, cfg: &Cfg) -> Result<&'a Identity> {
    inst.identity(Some(&cfg.identity)).or_else(|_| inst.identity(None))
}

fn out_mail(ident: &Identity, to: &str, r: &Rendered) -> OutMail {
    OutMail {
        from: ident.from.clone(),
        to: to.to_string(),
        cc: vec![],
        bcc: vec![],
        reply_to: ident.reply_to.clone(),
        subject: r.subject.clone(),
        text: r.text.clone(),
        html: Some(r.html.clone()),
        attachments: logo_part(ident).into_iter().collect(),
        headers: vec![],
    }
}

fn note(res: &mut Value, counter: &str, row: Value) {
    res[counter] = json!(res[counter].as_i64().unwrap_or(0) + 1);
    res["results"].as_array_mut().unwrap().push(row);
}

/// Write back `mail_sent` for one ledger row; a failure leaves `writeback_ok = 0` (repair chip in Sent Out).
fn writeback(db: &Db, src: &dyn FollowupSource, send_id: i64, client_id: i64, actor: &str) -> Option<String> {
    match src.mark_mail_sent(db, client_id, actor) {
        Ok(()) => {
            let _ = db.write(|c| Ok(c.execute("UPDATE mail_send SET writeback_ok = 1 WHERE id = ?", [send_id])?));
            None
        }
        Err(e) => {
            let _ = db.write(|c| Ok(c.execute("UPDATE mail_send SET writeback_ok = 0 WHERE id = ?", [send_id])?));
            Some(e.to_string())
        }
    }
}

/// Request of a follow-up run: which orders (empty = the whole due list) and per-order template overrides.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RunReq {
    #[serde(default)]
    pub order_ids: Vec<i64>,
    #[serde(default)]
    pub variants: BTreeMap<String, String>,
}

/// Send up to `daily_limit` due follow-ups (oldest first). Same safety order as Custom: render → claim → send
/// (never retried) → record → writeback. `{attempted, sent, failed, skipped, unknown, queued, results}`.
pub fn send_due(db: &Db, inst: &MailInstance, src: &dyn FollowupSource, transport: &dyn Transport, req: &RunReq, actor: &str, today: NaiveDate, pace: Duration) -> Result<Value> {
    require_send_enabled(inst)?;
    let cfg = db.read(load_cfg)?;
    anyhow::ensure!(!cfg.review_link.trim().is_empty(), "review_link is empty in the follow-up settings - refusing to send the review ask without a URL");
    let ident = identity(inst, &cfg)?.clone();
    let os = orders(db, src, &cfg, today)?;
    let (el, _) = db.read(|c| select(c, &os, &cfg, today, now_naive()))?;
    let want: HashSet<i64> = req.order_ids.iter().copied().collect();
    let rows: Vec<Candidate> = el.into_iter().filter(|r| want.is_empty() || want.contains(&r.order_id)).collect();
    let limit = cfg.daily_limit.max(0) as usize;
    let mut res = json!({"attempted": 0, "sent": 0, "failed": 0, "skipped": 0, "unknown": 0, "queued": rows.len(), "results": []});
    let mut first = true;
    for r in rows.into_iter().take(limit) {
        let base = json!({"order_id": r.order_id, "client_id": r.client_id, "name": r.name, "email": r.email, "sale_date": r.sale_date});
        let with = |mut b: Value, st: &str, extra: Value| {
            b["status"] = json!(st);
            if let Some(o) = extra.as_object() {
                for (k, v) in o {
                    b[k] = v.clone();
                }
            }
            b
        };
        if db.read(|c| store::setting_get(c, STOP_KEY))?.as_deref() == Some("1") {
            res["stopped"] = json!(true);
            note(&mut res, "skipped", with(base, "skipped", json!({"error": "run stopped"})));
            continue;
        }
        if !render::valid_addr(&r.email) {
            note(&mut res, "failed", with(base, "failed", json!({"error": format!("invalid address {:?}", r.email)})));
            continue;
        }
        let tpl = template_for(&cfg, req.variants.get(&r.order_id.to_string()).map(String::as_str));
        let rendered = match db.read(|c| render_one(c, &cfg, &ident, r.name.as_deref(), &tpl)) {
            Ok(x) => x,
            Err(e) => {
                note(&mut res, "failed", with(base, "failed", json!({"error": format!("render: {e}")})));
                continue;
            }
        };
        let errs = render::check_rendered(&rendered);
        if !errs.is_empty() {
            note(&mut res, "failed", with(base, "failed", json!({"error": errs.join("; ")})));
            continue;
        }
        let key = client_key(r.client_id);
        let claim = db.write(|c| store::ledger_claim(c, &key, r.name.as_deref(), KIND, &r.order_id.to_string(), &ident.key, &r.email, &rendered.subject))?;
        let Some(claim) = claim else {
            note(&mut res, "skipped", with(base, "skipped", json!({"error": "already claimed"})));
            continue;
        };
        if !first && !pace.is_zero() {
            std::thread::sleep(pace);
        }
        first = false;
        res["attempted"] = json!(res["attempted"].as_i64().unwrap_or(0) + 1);
        match transport.send(&out_mail(&ident, &r.email, &rendered)) {
            Ok(rid) => {
                db.write(|c| store::ledger_sent(c, claim, &rid))?;
                let wb = writeback(db, src, claim, r.client_id, actor);
                note(&mut res, "sent", with(base, "sent", json!({"resend_id": rid, "template": tpl, "writeback_error": wb})));
            }
            Err(SendError::Failed(e)) => {
                db.write(|c| store::ledger_failed(c, claim, &e))?;
                note(&mut res, "failed", with(base, "failed", json!({"error": e})));
            }
            Err(SendError::Unknown(e)) => {
                db.write(|c| store::ledger_note(c, claim, &format!("outcome unknown: {e}")))?;
                note(&mut res, "unknown", with(base, "unknown", json!({"error": e})));
            }
        }
    }
    res["queued"] = json!((res["queued"].as_i64().unwrap_or(0) - res["sent"].as_i64().unwrap_or(0)).max(0));
    Ok(res)
}

/// [`send_due`] under the `followup` run lock; the result is the stored last run.
#[allow(clippy::too_many_arguments)]
pub fn run(db: &Db, inst: &MailInstance, src: &dyn FollowupSource, transport: &dyn Transport, req: &RunReq, actor: &str, today: NaiveDate, pace: Duration) -> Result<Value> {
    let run_id = format!("followup-{}-{}", std::process::id(), now());
    anyhow::ensure!(db.write(|c| store::run_acquire(c, KIND, &run_id))?, "a follow-up run is already in progress");
    db.write(|c| store::setting_set(c, STOP_KEY, "0"))?;
    let res = send_due(db, inst, src, transport, req, actor, today, pace);
    let stored = match &res {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| store::run_finish(c, KIND, &run_id, &stored))?;
    res
}

/// "Sent by hand" (old `--mark-manual`): a ledger row `sent` without a provider id (error = `manual`) so the
/// client is never mailed again for this order and the cooldown starts; then the `mail_sent` writeback.
pub fn mark_manual(db: &Db, src: &dyn FollowupSource, order_id: i64, actor: &str, today: NaiveDate) -> Result<Value> {
    let cfg = db.read(load_cfg)?;
    // the order must be one the host knows as completed (any date — a hand-sent mail may be outside the window)
    let os = src.completed_orders(db, "0000-01-01", &today.format("%Y-%m-%d").to_string())?;
    let o = os.into_iter().find(|o| o.order_id == order_id).ok_or_else(|| anyhow!("order {order_id} is not a completed order (not found)"))?;
    let _ = cfg;
    let key = client_key(o.client_id);
    let email = clean_email(o.email.as_deref());
    let claim = db.write(|c| store::ledger_claim(c, &key, o.client_name.as_deref(), KIND, &order_id.to_string(), "manual", &email, ""))?;
    let Some(id) = claim else {
        return Ok(json!({"ok": true, "already": true, "message": format!("{}: already recorded as sent", o.client_name.unwrap_or_default())}));
    };
    db.write(|c| Ok(c.execute("UPDATE mail_send SET status = 'sent', sent_at = ?2, error = 'manual', subject = NULL WHERE id = ?1", params![id, now()])?))?;
    let wb = writeback(db, src, id, o.client_id, actor);
    Ok(json!({"ok": true, "already": false, "send_id": id, "writeback_error": wb,
              "message": format!("{}: recorded as sent by hand{}", o.client_name.unwrap_or_default(), if wb.is_some() { " (mail_sent writeback pending)" } else { "" })}))
}

/// Retry failed `mail_sent` writebacks of follow-up rows keyed `client:<id>`.
pub fn repair(db: &Db, src: &dyn FollowupSource, actor: &str) -> Result<Value> {
    let rows: Vec<(i64, String)> = db.read(|c| {
        let mut s = c.prepare("SELECT id, recipient_key FROM mail_send WHERE kind = 'followup' AND status = 'sent' AND writeback_ok = 0")?;
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    })?;
    let (mut ok, mut failed, mut skipped) = (0, 0, 0);
    for (id, key) in rows {
        let Some(cid) = key.strip_prefix("client:").and_then(|s| s.parse::<i64>().ok()) else {
            skipped += 1;
            continue;
        };
        if writeback(db, src, id, cid, actor).is_none() { ok += 1 } else { failed += 1 }
    }
    Ok(json!({"repaired": ok, "failed": failed, "skipped_legacy": skipped}))
}

/// Test mail: the exact mail the NEXT due client would get, to `to` instead. `[TEST]` subject, no ledger, no
/// writeback; the address is remembered. Nobody due → a sample with the name "Mustermann".
pub fn send_test(db: &Db, inst: &MailInstance, src: &dyn FollowupSource, transport: &dyn Transport, to: &str, variant: Option<&str>, today: NaiveDate) -> Result<Value> {
    let to = to.trim().to_string();
    anyhow::ensure!(render::valid_addr(&to), "invalid test address: {to:?}");
    require_send_enabled(inst)?;
    let cfg = db.read(load_cfg)?;
    let ident = identity(inst, &cfg)?.clone();
    let os = orders(db, src, &cfg, today)?;
    let (el, _) = db.read(|c| select(c, &os, &cfg, today, now_naive()))?;
    let model = el.first().cloned();
    let name = model.as_ref().and_then(|m| m.name.clone()).unwrap_or_else(|| "Mustermann".into());
    let tpl = template_for(&cfg, variant);
    let r = db.read(|c| render_one(c, &cfg, &ident, Some(&name), &tpl))?;
    let mut m = out_mail(&ident, &to, &r);
    m.subject = format!("[TEST] {}", r.subject);
    db.write(|c| store::setting_set(c, TEST_TO_KEY, &to))?;
    let model_note = model.map(|m| json!({"name": m.name, "order_id": m.order_id, "sale_date": m.sale_date}));
    match transport.send(&m) {
        Ok(rid) => Ok(json!({"ok": true, "to": to, "resend_id": rid, "model": model_note, "template": tpl, "message": format!("test mail sent to {to}")})),
        Err(SendError::Unknown(e)) => Ok(json!({"ok": false, "unknown": true, "to": to, "error": format!("outcome unknown: {e}")})),
        Err(SendError::Failed(e)) => Ok(json!({"ok": false, "to": to, "error": e})),
    }
}

/// Preview of one template with a sample (or the next due client's) name — no send.
pub fn preview(db: &Db, inst: &MailInstance, template: &str, name: Option<&str>) -> Result<Value> {
    let cfg = db.read(load_cfg)?;
    let ident = identity(inst, &cfg)?.clone();
    let r = db.read(|c| render_one(c, &cfg, &ident, name.or(Some("Erika Mustermann")), template))?;
    Ok(json!({"ok": true, "template": template, "subject": r.subject, "text": r.text, "html": r.html, "from": ident.from}))
}

pub fn test_to(c: &Connection) -> Result<Option<String>> {
    store::setting_get(c, TEST_TO_KEY)
}

/// Ledger counts for the Overview cards.
pub fn ledger_counts(c: &Connection) -> Result<Value> {
    let mut by = serde_json::Map::new();
    let mut s = c.prepare("SELECT kind, status, COUNT(*) FROM mail_send GROUP BY 1, 2")?;
    let mut total = 0;
    for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
        let (k, st, n) = r?;
        total += n;
        by.insert(format!("{k}/{st}"), json!(n));
    }
    let repairs: i64 = c.query_row("SELECT COUNT(*) FROM mail_send WHERE status = 'sent' AND writeback_ok = 0", [], |r| r.get(0))?;
    let last: Option<String> = c.query_row("SELECT MAX(COALESCE(sent_at, created_at)) FROM mail_send", [], |r| r.get(0)).optional()?.flatten();
    Ok(json!({"total": total, "by_kind_status": by, "pending_repairs": repairs, "last_send": last}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil;
    use crate::transport::FakeTransport;
    use std::sync::Mutex;

    pub fn order(order_id: i64, date: &str, client_id: i64, email: &str) -> FollowupOrder {
        o(order_id, date, client_id, true, false, email)
    }

    /// An in-memory host: orders + clients, records writebacks.
    #[derive(Default)]
    pub struct Host {
        pub orders: Vec<FollowupOrder>,
        pub marked: Mutex<Vec<(i64, String)>>,
        pub fail_writeback: bool,
    }
    impl FollowupSource for Host {
        fn completed_orders(&self, _db: &Db, from: &str, to: &str) -> Result<Vec<FollowupOrder>> {
            Ok(self.orders.iter().filter(|o| o.date.as_str() >= from && o.date.as_str() <= to).cloned().collect())
        }
        fn mark_mail_sent(&self, _db: &Db, client_id: i64, actor: &str) -> Result<()> {
            if self.fail_writeback {
                bail!("write door closed");
            }
            self.marked.lock().unwrap().push((client_id, actor.into()));
            Ok(())
        }
    }

    fn o(order_id: i64, date: &str, client_id: i64, gc: bool, ms: bool, email: &str) -> FollowupOrder {
        FollowupOrder {
            order_id,
            date: date.into(),
            client_id,
            client_name: Some(format!("Anna Kunde{client_id}")),
            email: Some(email.into()),
            kunden_nr: None,
            good_customer: gc,
            mail_sent: ms,
            archived: false,
            order_kinds: vec!["Verkauf".into()],
            legacy_refs: vec![],
            legacy_keys: vec![],
        }
    }
    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn setup() -> testutil::TempDb {
        let t = testutil::db();
        t.db.write(|c| seed_templates(c)).unwrap();
        t
    }

    #[test]
    fn rule_exactly_as_the_old_select() {
        let t = setup();
        let today = d("2026-11-21");
        let now_ts = today.and_hms_opt(12, 0, 0).unwrap();
        let cfg = Cfg::default();
        let mut archived = o(9, "2026-10-01", 9, true, false, "z@x.de");
        archived.archived = true;
        let mut legacy = o(10, "2026-10-01", 10, true, true, "l@x.de");
        legacy.legacy_keys = vec!["notion-10".into()];
        legacy.legacy_refs = vec!["prod-10".into()];
        let orders = vec![
            o(1, "2026-10-01", 1, true, false, "mailto:a@x.de"), // eligible (mailto stripped)
            o(2, "2026-09-01", 1, true, false, "a@x.de"),        // same client, older → this one wins
            o(3, "2026-10-01", 3, false, false, "b@x.de"),       // good_customer = 0
            o(4, "2026-10-01", 4, true, false, ""),              // no e-mail
            o(5, "2026-10-01", 5, true, true, "c@x.de"),         // baseline: mail_sent without ledger
            o(6, "2026-11-15", 6, true, false, "w@x.de"),        // waiting (inside the 12-day delay)
            o(7, "2026-10-02", 7, true, false, "cool@x.de"),     // cooldown (followup 20 days ago, another order)
            o(8, "2026-10-03", 8, true, false, "done@x.de"),     // already mailed for this order
            archived,
            legacy, // ledger row under legacy key + legacy ref → already
        ];
        t.db.write(|c| {
            let a = store::ledger_claim(c, "client:7", None, KIND, "70", "zeitwerk", "cool@x.de", "")?.unwrap();
            c.execute("UPDATE mail_send SET status='sent', sent_at='2026-11-01T10:00:00+00:00' WHERE id=?", [a])?;
            let b = store::ledger_claim(c, "client:8", None, KIND, "8", "zeitwerk", "done@x.de", "")?.unwrap();
            c.execute("UPDATE mail_send SET status='sent', sent_at='2025-01-01T10:00:00+00:00' WHERE id=?", [b])?;
            let l = store::ledger_claim(c, "notion-10", None, KIND, "prod-10", "zeitwerk", "l@x.de", "")?.unwrap();
            c.execute("UPDATE mail_send SET status='sent', sent_at='2025-01-01T10:00:00+00:00' WHERE id=?", [l])?;
            Ok(())
        })
        .unwrap();
        let (el, wait) = t.db.read(|c| select(c, &orders, &cfg, today, now_ts)).unwrap();
        assert_eq!(el.iter().map(|c| c.order_id).collect::<Vec<_>>(), vec![2], "{el:?}");
        assert_eq!(el[0].email, "a@x.de");
        assert_eq!(wait.iter().map(|c| (c.order_id, c.due_date.clone().unwrap())).collect::<Vec<_>>(), vec![(6, "2026-11-27".to_string())]);
        // cooldown over → client 7 eligible; a failed ledger row does not count as sent
        let later = d("2027-02-01");
        let (el, _) = t.db.read(|c| select(c, &[o(7, "2027-01-02", 7, true, false, "cool@x.de")], &cfg, later, later.and_hms_opt(9, 0, 0).unwrap())).unwrap();
        assert_eq!(el.len(), 1);
        assert!(rule(&cfg, Lang::De).contains("zwischen heute − 90 und heute − 12 Tagen"));
    }

    #[test]
    fn run_sends_claims_writes_back_and_never_twice() {
        let z = crate::send::tests::live();
        let t = setup();
        let today = d("2026-11-21");
        let host = Host { orders: vec![o(1, "2026-10-01", 1, true, false, "a@x.de"), o(2, "2026-10-05", 2, true, false, "b@x.de")], ..Default::default() };
        let f = FakeTransport::new();
        let r = run(&t.db, &z, &host, &f, &RunReq::default(), "philip", today, Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["queued"].as_i64()), (Some(2), Some(0)));
        let m = f.sent.lock().unwrap()[0].clone();
        assert_eq!((m.to.as_str(), m.subject.as_str(), m.from.as_str()), ("a@x.de", "(Zeitwerk Home) Ihr Einkauf", "Philip Drozd <philip@zeitwerk-home.de>"));
        assert!(m.text.starts_with("Guten Tag Anna Kunde1,"), "{}", m.text);
        assert!(m.text.contains("https://g.page/r/CfSuL1MA7ALSEAE/review") && m.text.contains("Treukundenrabatt"));
        assert_eq!(host.marked.lock().unwrap().clone(), vec![(1, "philip".to_string()), (2, "philip".to_string())]);
        assert_eq!(t.db.read(|c| store::run_status(c, KIND)).unwrap()["last"]["sent"], 2);
        // second run: nothing due any more (ledger), transport not called again
        let r = run(&t.db, &z, &host, &f, &RunReq::default(), "philip", today, Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["attempted"].as_i64()), (Some(0), Some(0)));
        assert_eq!(f.sent_count(), 2);
    }

    #[test]
    fn daily_limit_subset_variant_stop_and_failed_writeback() {
        let z = crate::send::tests::live();
        let t = setup();
        let today = d("2026-11-21");
        t.db.write(|c| save_cfg(c, &Cfg { daily_limit: 1, ..Default::default() })).unwrap();
        let host = Host { orders: (1..=3).map(|i| o(i, &format!("2026-10-0{i}"), i, true, false, &format!("k{i}@x.de"))).collect(), fail_writeback: true, ..Default::default() };
        let f = FakeTransport::new();
        let req = RunReq { order_ids: vec![3], variants: BTreeMap::from([("3".into(), "de.service".into())]) };
        let r = run(&t.db, &z, &host, &f, &req, "philip", today, Duration::ZERO).unwrap();
        assert_eq!(r["sent"], 1);
        assert_eq!(f.sent.lock().unwrap()[0].subject, "(Zeitwerk Home) Ihr Auftrag", "service variant");
        assert!(r["results"][0]["writeback_error"].as_str().unwrap().contains("write door"));
        let wb: i64 = t.db.read(|c| Ok(c.query_row("SELECT writeback_ok FROM mail_send", [], |r| r.get(0))?)).unwrap();
        assert_eq!(wb, 0, "repair chip");
        // limit 1: the oldest of the rest only
        let r = run(&t.db, &z, &host, &f, &RunReq::default(), "philip", today, Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["results"][0]["order_id"].as_i64()), (Some(1), Some(1)));
        // repair with the door open again
        let ok = Host { orders: host.orders.clone(), ..Default::default() };
        assert_eq!(repair(&t.db, &ok, "philip").unwrap()["repaired"], 2);
        // stop: halts before the next mail
        t.db.write(|c| save_cfg(c, &Cfg::default())).unwrap();
        t.db.write(|c| store::setting_set(c, STOP_KEY, "1")).unwrap();
        let r = send_due(&t.db, &z, &ok, &f, &RunReq::default(), "philip", today, Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["stopped"].as_bool()), (Some(0), Some(true)));
    }

    #[test]
    fn manual_mark_test_mail_and_send_flag() {
        let z = crate::send::tests::live();
        let t = setup();
        let today = d("2026-11-21");
        let host = Host { orders: vec![o(1, "2026-10-01", 1, true, false, "a@x.de")], ..Default::default() };
        let f = FakeTransport::new();
        // test: next due client's mail, to the given address only, no ledger
        let r = send_test(&t.db, &z, &host, &f, "me@example.com", None, today).unwrap();
        assert_eq!(r["ok"], true);
        let m = f.sent.lock().unwrap()[0].clone();
        assert_eq!((m.to.as_str(), m.subject.as_str()), ("me@example.com", "[TEST] (Zeitwerk Home) Ihr Einkauf"));
        assert!(m.text.starts_with("Guten Tag Anna Kunde1,"));
        assert_eq!(t.db.read(|c| test_to(c)).unwrap().as_deref(), Some("me@example.com"));
        assert_eq!(t.db.read(|c| ledger_counts(c)).unwrap()["total"], 0);
        assert!(host.marked.lock().unwrap().is_empty());
        // sent by hand: ledger row + writeback, the order leaves the worklist
        let r = mark_manual(&t.db, &host, 1, "philip", today).unwrap();
        assert_eq!(r["already"], false);
        assert_eq!(host.marked.lock().unwrap().len(), 1);
        assert_eq!(worklist(&t.db, &z, &host, "", today).unwrap()["total"], 0);
        assert_eq!(mark_manual(&t.db, &host, 1, "philip", today).unwrap()["already"], true);
        // flag off: no run, no test
        let mut off = testutil::zeitwerk();
        off.send_env = "MOD_MAIL_TEST_FU_NEVER_SET";
        assert!(send_due(&t.db, &off, &host, &f, &RunReq::default(), "p", today, Duration::ZERO).unwrap_err().to_string().contains("switched off"));
        assert!(send_test(&t.db, &off, &host, &f, "me@example.com", None, today).is_err());
    }

    #[test]
    fn nameless_salutation_template_checks_and_csv() {
        let t = setup();
        let cfg = Cfg::default();
        let id = testutil::zeitwerk().identities[0].clone();
        let r = t.db.read(|c| render_one(c, &cfg, &id, None, "de")).unwrap();
        assert!(r.text.starts_with("Guten Tag,"), "{}", r.text);
        let r = t.db.read(|c| render_one(c, &cfg, &id, Some("Familie Müller"), "de")).unwrap();
        assert!(r.text.starts_with("Guten Tag Müller,"), "{}", r.text);
        let no_review = Cfg { review_link: String::new(), ..Cfg::default() };
        let r = t.db.read(|c| render_one(c, &no_review, &id, Some("A B"), "de")).unwrap();
        assert!(!r.text.contains("Rezension"));
        assert!(validate_template("Subject: x\nHallo {first_name}").iter().any(|e| e.contains("discount_link")));
        assert!(validate_template("Subject: x\n{first_name} {discount_link} [[review]]x").iter().any(|e| e.contains("pairs")));
        assert!(validate_template(SEED_DE).is_empty() && validate_template(SEED_EN).is_empty() && validate_template(SEED_DE_SERVICE).is_empty());
        t.db.write(|c| save_template(c, "de", "Subject: Neu\nHallo {first_name} {discount_link}").map(|_| ())).unwrap();
        let tp = t.db.read(|c| store::get_template(c, KIND, "de")).unwrap().unwrap();
        assert_eq!(tp.prev_text.as_deref(), Some(SEED_DE));
        assert!(t.db.write(|c| save_template(c, "fr", "Subject: x\n{first_name} {discount_link}").map(|_| ())).is_err());
        let rows = vec![Candidate { order_id: 5, client_id: 1, name: Some("Müller, Anna".into()), email: "a@x.de".into(), kunden_nr: Some("12".into()), sale_date: "2026-10-01".into(), days_since: 51, order_kinds: vec!["Verkauf".into()], due_date: None }];
        let s = csv(&rows, Lang::De);
        assert!(s.starts_with("\u{feff}Name,Email,Kunden-Nr"));
        assert!(s.contains("\"Müller, Anna\",a@x.de,12,2026-10-01,51,Verkauf,5"));
        assert_eq!(parse_ts("2026-09-25T22:40:29+00:00").map(|t| t.and_utc().timestamp() != 0), Some(true));
    }
}
