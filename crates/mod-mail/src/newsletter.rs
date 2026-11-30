//! Newsletter (both instances): subscriber counts from a Mailchimp export folder (instance config; TriebWerk
//! has none → empty list), the writer (spawns an external generator, e.g. `/generate-newsletter` via headless
//! Claude), the one saved template, and "Send" = a LOCAL log entry only — the old tool never had a newsletter
//! transport, so nothing leaves the machine and the open rate is always 0 %.
//!
//! Writer contract (module-contract way): the status file `<data>/mail/newsletter-writer.json` is written
//! `running` BEFORE the spawn; the child gets the brief on stdin, its stdout is the draft; API keys
//! (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`) are stripped so the run bills the subscription; hard cap 900 s.

use crate::render::Rendered;
use crate::store;
use crate::transport::{OutMail, SendError, Transport};
use crate::MailInstance;
use anyhow::{Result, anyhow, bail};
use tower_core::Db;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tower_core::now;

pub const STATUSES: &[&str] = &["subscribed", "unsubscribed", "cleaned", "nonsubscribed"];
pub const SAMPLE_N: usize = 8;
pub const MAX_TEXT: usize = 200_000;
pub const MAX_BRIEF: usize = 20_000;
pub const WRITER_TIMEOUT: Duration = Duration::from_secs(900);
pub const TEMPLATE_NAME: &str = "newsletter";
pub const KIND: &str = "newsletter";
/// Env names stripped from the writer's child process (subscription billing, never the metered API).
pub const STRIPPED_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// The newest Mailchimp export for one status (`<status>_email_audience_export_*.csv`), or none.
pub fn export_file(dir: &Path, status: &str) -> Option<PathBuf> {
    let prefix = format!("{status}_email_audience_export_");
    let mut hits: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".csv")))
        .collect();
    hits.sort();
    hits.pop()
}

/// Minimal RFC 4180 reader: records (quoted fields, doubled quotes, CR/LF and newlines inside quotes).
pub fn csv_records(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = vec![];
    let mut rec: Vec<String> = vec![];
    let mut field = String::new();
    let mut q = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        any = true;
        if q {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => q = false,
                c => field.push(c),
            }
            continue;
        }
        match ch {
            '"' => q = true,
            ',' => rec.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut rec));
                any = false;
            }
            c => field.push(c),
        }
    }
    if any {
        rec.push(field);
        out.push(rec);
    }
    out
}

fn header_key(col: &str) -> Option<&'static str> {
    // Mailchimp exports are German-localised
    Some(match col.trim() {
        "Email Addresse*" | "Email Address" | "Email Adresse" => "email",
        "Vorname*" | "First Name" => "first_name",
        "Nachname*" | "Last Name" => "last_name",
        _ => return None,
    })
}

/// (address as given, display name) of every data row with an address (header row = the first record).
fn rows_of(recs: &[Vec<String>]) -> Vec<(String, String)> {
    let Some(head) = recs.first() else { return vec![] };
    let idx: Vec<Option<&str>> = head.iter().map(|c| header_key(c)).collect();
    let col = |k: &str| idx.iter().position(|x| *x == Some(k));
    let Some(ei) = col("email") else { return vec![] };
    let (fi, li) = (col("first_name"), col("last_name"));
    recs.iter()
        .skip(1)
        .filter_map(|r| {
            let cell = |i: Option<usize>| i.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).unwrap_or_default();
            let email = cell(Some(ei));
            if email.is_empty() {
                return None;
            }
            let name = [cell(fi), cell(li)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            Some((email, name))
        })
        .collect()
}

/// The rows of the newest export of one status.
pub fn export_rows(dir: &Path, status: &str) -> Vec<(String, String)> {
    let Some(f) = export_file(dir, status) else { return vec![] };
    let recs = std::fs::read_to_string(&f).ok().map(|t| csv_records(&t)).unwrap_or_default();
    rows_of(&recs)
}

/// `{dir, counts, subscribed, total, missing, files, samples, sample_size, configured}` — read-only.
pub fn subscribers(src: Option<&Path>) -> Value {
    let Some(dir) = src else {
        return json!({"configured": false, "dir": null, "counts": STATUSES.iter().map(|s| (s.to_string(), json!(0))).collect::<serde_json::Map<_, _>>(),
                      "subscribed": 0, "total": 0, "missing": [], "files": {}, "samples": [], "sample_size": SAMPLE_N});
    };
    let mut counts = serde_json::Map::new();
    let mut files = serde_json::Map::new();
    let (mut total, mut missing, mut samples) = (0, vec![], vec![]);
    for st in STATUSES {
        let f = export_file(dir, st);
        let recs = f.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| csv_records(&t)).unwrap_or_default();
        let n = recs.len().saturating_sub(1);
        if f.is_none() {
            missing.push(*st);
        }
        if *st == "subscribed" && !recs.is_empty() {
            samples = rows_of(&recs).into_iter().take(SAMPLE_N).map(|(email, name)| json!({"name": name, "email": email})).collect();
        }
        counts.insert(st.to_string(), json!(n));
        files.insert(st.to_string(), json!(f.and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))));
        total += n;
    }
    json!({"configured": true, "dir": dir.display().to_string(), "counts": counts, "subscribed": counts["subscribed"], "total": total,
           "missing": missing, "files": files, "samples": samples, "sample_size": SAMPLE_N})
}

/// `mail_setting` key of the saved newsletter subject (the template row holds the body).
pub const SUBJECT_KEY: &str = "newsletter_subject";

/// The saved template `{saved, text, subject, saved_at, chars}`.
pub fn template(c: &Connection) -> Result<Value> {
    let subject = store::setting_get(c, SUBJECT_KEY)?;
    Ok(match store::get_template(c, KIND, TEMPLATE_NAME)? {
        Some(t) => json!({"saved": true, "text": t.text, "subject": subject, "chars": t.text.chars().count(), "saved_at": t.updated_at, "prev_text": t.prev_text}),
        None => json!({"saved": false, "text": null, "subject": subject}),
    })
}

/// Save the subject line (empty = cleared).
pub fn save_subject(c: &Connection, subject: &str) -> Result<()> {
    let s = subject.trim();
    anyhow::ensure!(!s.contains('\n') && s.chars().count() <= crate::render::MAX_SUBJECT, "subject must be one line");
    store::setting_set(c, SUBJECT_KEY, s)
}

fn clean_text(text: &str, max: usize, what: &str) -> Result<String> {
    let t = text.replace("\r\n", "\n");
    if t.trim().is_empty() {
        bail!("{what} is empty");
    }
    if t.chars().count() > max {
        bail!("{what} too large (> {max} characters)");
    }
    Ok(t)
}

/// Overwrite the one newsletter template (previous text kept in `prev_text`).
pub fn save_template(c: &Connection, text: &str) -> Result<Value> {
    let t = clean_text(text, MAX_TEXT, "text")?;
    c.execute(
        "INSERT INTO mail_template (kind, name, text, prev_text, updated_at) VALUES ('newsletter', ?1, ?2, NULL, ?3)
         ON CONFLICT(kind, name) DO UPDATE SET prev_text = mail_template.text, text = excluded.text, updated_at = excluded.updated_at",
        params![TEMPLATE_NAME, t, now()],
    )?;
    Ok(json!({"ok": true, "chars": t.chars().count(), "saved_at": now()}))
}

/// Campaign history `{history_count, recent[…], last_send, open_rate_pct, legacy_log}`. Opens/clicks come from
/// the provider events Sent Out already verifies (`last_event` of the campaign's ledger rows).
pub fn history(c: &Connection) -> Result<Value> {
    let count: i64 = c.query_row("SELECT COUNT(*) FROM mail_nl_campaign", [], |r| r.get(0))?;
    let legacy: i64 = c.query_row("SELECT COUNT(*) FROM mail_newsletter_log", [], |r| r.get(0))?;
    let mut s = c.prepare(
        "SELECT k.id, k.created_at, k.subject, k.identity, k.recipients, k.sent, k.failed, k.skipped, k.unknown, k.state, k.finished_at, k.note,
                (SELECT COUNT(*) FROM mail_send m WHERE m.kind = 'newsletter' AND m.ref = 'nl-' || k.content_key AND m.last_event IN ('opened', 'clicked'))
         FROM mail_nl_campaign k ORDER BY k.id DESC LIMIT 20",
    )?;
    let recent: Vec<Value> = s
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "sent_at": r.get::<_, String>(1)?, "subject": r.get::<_, String>(2)?, "identity": r.get::<_, String>(3)?,
                      "recipients": r.get::<_, i64>(4)?, "sent": r.get::<_, i64>(5)?, "failed": r.get::<_, i64>(6)?, "skipped": r.get::<_, i64>(7)?,
                      "unknown": r.get::<_, i64>(8)?, "state": r.get::<_, String>(9)?, "finished_at": r.get::<_, Option<String>>(10)?,
                      "note": r.get::<_, Option<String>>(11)?, "opens": r.get::<_, i64>(12)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (sent, opened): (i64, i64) = c.query_row(
        "SELECT COUNT(*), COALESCE(SUM(last_event IN ('opened', 'clicked')), 0) FROM mail_send WHERE kind = 'newsletter' AND status = 'sent'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let rate = if sent > 0 { (opened * 1000 / sent) as f64 / 10.0 } else { 0.0 };
    Ok(json!({"history_count": count, "recent": recent, "last_send": recent.first(), "open_rate_pct": rate, "sent_total": sent, "opened_total": opened, "legacy_log": legacy}))
}

/// The subscriber panel of a host list (ADR 0034): same shape as [`subscribers`], counts from the host.
pub fn host_subscribers(c: &Connection, src: &dyn crate::NewsletterSource) -> Result<Value> {
    let all = src.recipients(c)?;
    let counts: serde_json::Map<String, Value> = src.counts(c)?.into_iter().map(|(k, n)| (k, json!(n))).collect();
    let total: i64 = counts.values().filter_map(Value::as_i64).sum();
    let samples: Vec<Value> = all.iter().take(SAMPLE_N).map(|r| json!({"name": r.name, "email": r.email})).collect();
    Ok(json!({"configured": true, "host": true, "dir": null, "source": src.label(), "counts": counts, "subscribed": all.len(), "total": total,
              "missing": [], "files": {}, "samples": samples, "sample_size": SAMPLE_N}))
}

/// The page payload: subscribers + recipient list + saved template + campaigns + run + writer state.
pub fn overview(c: &Connection, inst: &MailInstance, data: &Path) -> Result<Value> {
    let mut v = history(c)?;
    v["subscribers"] = match &inst.newsletter_source {
        Some(src) => host_subscribers(c, src.as_ref())?,
        None => subscribers(inst.newsletter.subscriber_source.as_deref()),
    };
    let rl = recipients(c, inst)?;
    v["recipients"] = json!({"count": rl.list.len(), "excluded": rl.excluded});
    v["unsubs"] = json!(unsub_list(c)?);
    v["template"] = template(c)?;
    v["writer_configured"] = json!(inst.newsletter.writer.is_some());
    v["writer"] = writer_status(data);
    v["run"] = store::run_status(c, KIND)?;
    v["sends_mail"] = json!(true);
    v["identities"] = json!(inst.identity_keys());
    Ok(v)
}

// ── real sending (migration 002) ────────────────────────────────────────────────────────────────

/// `mail_setting` key: `1` = stop the running newsletter run before its next mail.
pub const STOP_KEY: &str = "newsletter_run_stop";
/// Most recipients one campaign may have (a guard against a wrong export folder, not a quota).
pub const MAX_RECIPIENTS: usize = 5_000;
/// Mailchimp statuses whose addresses are never mailed, even when also listed as `subscribed`.
pub const BLOCK_STATUSES: &[&str] = &["unsubscribed", "cleaned"];

/// The recipient list of the moment, lower-cased + de-duplicated + valid only, minus local opt-outs. Source: the host's
/// [`crate::NewsletterSource`] when the instance has one (ADR 0034), else the `subscribed` export minus every address of
/// the `unsubscribed`/`cleaned` exports. Sorted (stable digest).
pub struct RecipientList {
    pub list: Vec<(String, String)>,
    pub excluded: Value,
}

pub fn recipients(c: &Connection, inst: &MailInstance) -> Result<RecipientList> {
    let (rows, blocked): (Vec<(String, String)>, std::collections::HashSet<String>) = match (&inst.newsletter_source, inst.newsletter.subscriber_source.as_deref()) {
        (Some(src), _) => (src.recipients(c)?.into_iter().map(|r| (r.email, r.name)).collect(), Default::default()),
        (None, Some(dir)) => (export_rows(dir, "subscribed"), BLOCK_STATUSES.iter().flat_map(|s| export_rows(dir, s)).map(|(e, _)| e.to_lowercase()).collect()),
        (None, None) => return Ok(RecipientList { list: vec![], excluded: json!({"invalid": 0, "duplicate": 0, "opted_out": 0, "blocked": 0}) }),
    };
    let unsub: std::collections::HashSet<String> = unsub_list(c)?.into_iter().map(|u| u["email"].as_str().unwrap_or("").to_string()).collect();
    let (mut invalid, mut dup, mut opted, mut blk) = (0, 0, 0, 0);
    let mut seen = std::collections::BTreeMap::new();
    for (email, name) in rows {
        let e = email.trim().to_lowercase();
        if !crate::render::valid_addr(&e) {
            invalid += 1;
        } else if unsub.contains(&e) {
            opted += 1;
        } else if blocked.contains(&e) {
            blk += 1;
        } else if seen.contains_key(&e) {
            dup += 1;
        } else {
            seen.insert(e, name);
        }
    }
    Ok(RecipientList { list: seen.into_iter().collect(), excluded: json!({"invalid": invalid, "duplicate": dup, "opted_out": opted, "blocked": blk}) })
}

/// Local opt-outs, newest first.
pub fn unsub_list(c: &Connection) -> Result<Vec<Value>> {
    let mut s = c.prepare("SELECT email, created_at, created_by, note FROM mail_nl_unsub ORDER BY created_at DESC, email")?;
    let v = s
        .query_map([], |r| Ok(json!({"email": r.get::<_, String>(0)?, "created_at": r.get::<_, String>(1)?, "created_by": r.get::<_, Option<String>>(2)?, "note": r.get::<_, Option<String>>(3)?})))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

/// Add (`remove=false`) or drop one opt-out.
pub fn unsub_set(c: &Connection, email: &str, remove: bool, actor: &str, note: Option<&str>) -> Result<Value> {
    let e = email.trim().to_lowercase();
    anyhow::ensure!(crate::render::valid_addr(&e), "invalid address: {email:?}");
    let n = if remove {
        c.execute("DELETE FROM mail_nl_unsub WHERE email = ?", [&e])?
    } else {
        c.execute("INSERT OR IGNORE INTO mail_nl_unsub (email, created_at, created_by, note) VALUES (?1, ?2, ?3, ?4)", params![e, now(), actor, note])?
    };
    Ok(json!({"ok": true, "email": e, "changed": n > 0}))
}

/// The tab's "Abmelden" (ADR 0034): with a host list the opt-out goes to the host (zwerk: the Kunde becomes
/// `Abgemeldet`, audited); an address the host does not know — or an instance without a host list — gets a local
/// `mail_nl_unsub` row instead, so it is blocked either way. `remove` only drops a local opt-out.
pub fn unsubscribe(db: &Db, inst: &MailInstance, email: &str, remove: bool, actor: &str, note: Option<&str>) -> Result<Value> {
    let e = email.trim().to_lowercase();
    anyhow::ensure!(crate::render::valid_addr(&e), "invalid address: {email:?}");
    if !remove && let Some(src) = &inst.newsletter_source {
        let n = src.unsubscribe(db, &e, actor)?;
        if n > 0 {
            return Ok(json!({"ok": true, "email": e, "changed": true, "host": n}));
        }
    }
    let mut v = db.write(|c| unsub_set(c, &e, remove, actor, note))?;
    v["host"] = json!(0);
    Ok(v)
}

/// One newsletter as the operator wrote it.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub subject: String,
    pub text: String,
    pub identity: Option<String>,
}

fn sha(s: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Validated (identity key, subject, body). Subject: one line, ≤ MAX_SUBJECT; body: the text, ≤ MAX_TEXT.
fn clean_draft_parts<'a>(inst: &'a MailInstance, d: &Draft) -> Result<(&'a crate::Identity, String, String)> {
    let ident = inst.identity(d.identity.as_deref())?;
    let subject = d.subject.trim().to_string();
    anyhow::ensure!(!subject.is_empty(), "{}", inst.lang.t("Betreff fehlt", "subject is empty"));
    anyhow::ensure!(!subject.contains('\n') && !subject.contains('\r'), "subject must be one line");
    anyhow::ensure!(subject.chars().count() <= crate::render::MAX_SUBJECT, "subject too long");
    let body = clean_text(&d.text, MAX_TEXT, "text")?.trim().to_string();
    Ok((ident, subject, body))
}

/// The content key: identity + subject + body. The ledger ref of a campaign is `nl-<key[..16]>`.
pub fn content_key(ident: &str, subject: &str, body: &str) -> String {
    sha(&json!({"identity": ident, "subject": subject, "body": body}).to_string())[..16].to_string()
}

/// The opt-out footer (text) — every newsletter carries it (UWG §7 (3) Nr. 4: the reader must be told he can
/// object at any time).
pub fn footer(inst: &MailInstance, reply: &str) -> String {
    match inst.lang {
        crate::Lang::De => format!("—\nSie erhalten diesen Newsletter, weil Sie sich bei uns angemeldet haben oder bei uns gekauft haben. Abmelden: antworten Sie einfach mit „Abmelden“ an {reply}."),
        crate::Lang::En => format!("—\nYou receive this newsletter because you signed up or bought from us. To unsubscribe, reply \"unsubscribe\" to {reply}."),
    }
}

/// Render one newsletter for one recipient: the identity's custom template (e.g. `zeitwerk`: body, logo,
/// address block) if it exists with `{subject}`/`{body}`, else `{body}` + `{logo}`; then the opt-out footer.
/// Subject and body go in as placeholder VALUES, so a `{` in the copy is never read as a token.
pub fn render_for(c: &Connection, inst: &MailInstance, d: &Draft, to: &str, name: &str) -> Result<(crate::Identity, Rendered)> {
    let (ident, subject, body) = clean_draft_parts(inst, d)?;
    let reply = ident.reply_to.clone().unwrap_or_else(|| ident.from.clone());
    let tpl = store::get_template(c, store::KIND_CUSTOM, &ident.key)?.map(|t| t.text).filter(|t| t.contains("{body}"));
    let (s_src, b_src) = match tpl {
        Some(t) => crate::render::split_template(&t)?,
        None => ("{subject}".to_string(), "{body}\n\n{logo}".to_string()),
    };
    let b_src = format!("{}\n\n{{nl_footer}}", b_src.trim_end());
    let mut ph = std::collections::BTreeMap::new();
    ph.insert("subject".to_string(), subject);
    ph.insert("body".to_string(), body);
    ph.insert("nl_footer".to_string(), footer(inst, &reply));
    let nm = (!name.trim().is_empty()).then_some(name);
    let r = crate::render::render_parts(&s_src, &b_src, nm, to, &ph, ident)?;
    let errs = crate::render::check_rendered(&r);
    anyhow::ensure!(errs.is_empty(), "render: {}", errs.join("; "));
    Ok((ident.clone(), r))
}

/// `List-Unsubscribe` (mailto) for one mail.
pub fn unsub_headers(inst: &MailInstance, ident: &crate::Identity) -> Vec<(String, String)> {
    let reply = ident.reply_to.clone().unwrap_or_default();
    if reply.is_empty() {
        return vec![];
    }
    let word = inst.lang.t("Abmelden", "unsubscribe");
    vec![("List-Unsubscribe".into(), format!("<mailto:{reply}?subject={word}>"))]
}

fn out_mail(inst: &MailInstance, ident: &crate::Identity, to: &str, r: &Rendered) -> OutMail {
    OutMail {
        from: ident.from.clone(),
        to: to.to_string(),
        reply_to: ident.reply_to.clone(),
        subject: r.subject.clone(),
        text: r.text.clone(),
        html: Some(r.html.clone()),
        attachments: crate::send::logo_part(ident).into_iter().collect(),
        headers: unsub_headers(inst, ident),
        ..Default::default()
    }
}

/// The send check the operator confirms: recipient count + digest over content, identity and the exact list;
/// `already_sent` = addresses that got this very newsletter before (they are skipped).
pub fn check(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<Value> {
    let (ident, subject, body) = clean_draft_parts(inst, d)?;
    let rl = recipients(c, inst)?;
    anyhow::ensure!(rl.list.len() <= MAX_RECIPIENTS, "recipient list too large ({} > {MAX_RECIPIENTS})", rl.list.len());
    let key = content_key(&ident.key, &subject, &body);
    let (_, sample) = render_for(c, inst, d, "vorschau@example.com", "")?;
    let addrs: Vec<&str> = rl.list.iter().map(|(e, _)| e.as_str()).collect();
    let digest = sha(&json!({"key": key, "identity": ident.key, "from": ident.from, "text": sample.text, "subject": sample.subject, "to": addrs}).to_string());
    let reff = format!("nl-{key}");
    let done: std::collections::HashSet<String> = c
        .prepare("SELECT recipient_key FROM mail_send WHERE kind = 'newsletter' AND ref = ?")?
        .query_map([&reff], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    // only addresses still on the list count (an address that opted out after its mail is not "to skip")
    let already = addrs.iter().filter(|a| done.contains(&format!("nl:{a}"))).count() as i64;
    Ok(json!({"ok": true, "digest": digest, "content_key": key, "recipients": addrs.len(), "already_sent": already, "to_send": (addrs.len() as i64 - already).max(0),
              "excluded": rl.excluded, "identity": ident.key, "from": ident.from, "subject": sample.subject, "html": sample.html,
              "first": addrs.iter().take(5).collect::<Vec<_>>()}))
}

/// One `[TEST]` newsletter to one address. No ledger, no campaign.
pub fn send_test(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, to: &str) -> Result<Value> {
    let to = to.trim().to_string();
    anyhow::ensure!(crate::render::valid_addr(&to), "invalid test address: {to:?}");
    crate::send::require_send_enabled(inst)?;
    let (ident, r) = db.read(|c| render_for(c, inst, d, &to, ""))?;
    let mut mail = out_mail(inst, &ident, &to, &r);
    mail.subject = format!("[TEST] {}", r.subject);
    db.write(|c| store::setting_set(c, "newsletter_test_to", &to))?;
    match transport.send(&mail) {
        Ok(rid) => Ok(json!({"ok": true, "to": to, "resend_id": rid})),
        Err(SendError::Unknown(e)) => Ok(json!({"ok": false, "unknown": true, "to": to, "error": format!("outcome unknown: {e}")})),
        Err(SendError::Failed(e)) => Ok(json!({"ok": false, "to": to, "error": e})),
    }
}

/// Synchronous pre-check of a send (the route answers 4xx from it): flag on, no run going, list not empty,
/// digest current. Returns the fresh check.
pub fn precheck(db: &Db, inst: &MailInstance, d: &Draft, digest: &str) -> Result<Value> {
    crate::send::require_send_enabled(inst)?;
    db.read(|c| {
        anyhow::ensure!(store::run_status(c, KIND)?["running"] != json!(true), "a newsletter run is already in progress");
        let ck = check(c, inst, d)?;
        anyhow::ensure!(ck["recipients"].as_i64().unwrap_or(0) > 0, "{}", inst.lang.t("keine Empfänger", "no recipients"));
        anyhow::ensure!(!digest.trim().is_empty() && ck["digest"].as_str() == Some(digest.trim()), "confirmation is stale: text, sender or recipient list changed - check again before sending");
        Ok(ck)
    })
}

/// Send one newsletter to the current list under the `newsletter` run lock: VALIDATE → CONFIRM (digest) →
/// per recipient CLAIM (`nl:<addr>`, `newsletter`, `nl-<content key>`) → SEND → RECORD. Never retried; an
/// ambiguous outcome leaves its claim pending and STOPS the run (it is usually a quota/rate 429).
pub fn run_campaign(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, digest: &str, actor: &str, pace: Duration) -> Result<Value> {
    let ck = precheck(db, inst, d, digest)?;
    let run_id = format!("newsletter-{}-{}", std::process::id(), now());
    anyhow::ensure!(db.write(|c| store::run_acquire(c, KIND, &run_id))?, "a newsletter run is already in progress");
    db.write(|c| store::setting_set(c, STOP_KEY, "0"))?;
    let res = campaign_inner(db, inst, transport, d, &ck, actor, pace);
    let stored = match &res {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| store::run_finish(c, KIND, &run_id, &stored))?;
    res
}

fn campaign_inner(db: &Db, inst: &MailInstance, transport: &dyn Transport, d: &Draft, ck: &Value, actor: &str, pace: Duration) -> Result<Value> {
    let (ident, subject, body) = clean_draft_parts(inst, d)?;
    let ident = ident.clone();
    let key = ck["content_key"].as_str().unwrap_or_default().to_string();
    let reff = format!("nl-{key}");
    let list = db.read(|c| recipients(c, inst))?.list;
    let cid = db.write(|c| {
        c.execute(
            "INSERT INTO mail_nl_campaign (created_at, created_by, identity, content_key, subject, body, digest, recipients, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running')",
            params![now(), actor, ident.key, key, subject, body, ck["digest"].as_str().unwrap_or(""), list.len() as i64],
        )?;
        Ok(c.last_insert_rowid())
    })?;
    let (mut sent, mut failed, mut skipped, mut unknown) = (0i64, 0i64, 0i64, 0i64);
    let mut state = "done";
    let mut note: Option<String> = None;
    let mut first = true;
    let save = |sent: i64, failed: i64, skipped: i64, unknown: i64, state: &str, note: Option<&str>, fin: bool| {
        db.write(|c| {
            c.execute(
                "UPDATE mail_nl_campaign SET sent = ?2, failed = ?3, skipped = ?4, unknown = ?5, state = ?6, note = ?7, finished_at = CASE WHEN ?8 THEN ?9 ELSE finished_at END WHERE id = ?1",
                params![cid, sent, failed, skipped, unknown, state, note, fin, now()],
            )?;
            Ok(())
        })
    };
    for (i, (to, name)) in list.iter().enumerate() {
        if db.read(|c| store::setting_get(c, STOP_KEY))?.as_deref() == Some("1") {
            state = "stopped";
            note = Some(format!("stopped before {} of {}", i + 1, list.len()));
            break;
        }
        let r = match db.read(|c| render_for(c, inst, d, to, name)) {
            Ok((_, r)) => r,
            Err(e) => {
                failed += 1;
                tracing::warn!("mail: newsletter render for {to}: {e:#}");
                continue;
            }
        };
        let claim = db.write(|c| store::ledger_claim(c, &format!("nl:{to}"), (!name.is_empty()).then_some(name.as_str()), KIND, &reff, &ident.key, to, &r.subject))?;
        let Some(claim) = claim else {
            skipped += 1;
            continue;
        };
        if !first && !pace.is_zero() {
            std::thread::sleep(pace);
        }
        first = false;
        match transport.send(&out_mail(inst, &ident, to, &r)) {
            Ok(rid) => {
                db.write(|c| store::ledger_sent(c, claim, &rid))?;
                sent += 1;
            }
            // Resend documents a quota/rate 429 as "not sent, not queued": release the claim so a later run (after
            // the reset) mails this address, and stop — every further call would hit the same wall.
            Err(SendError::Failed(e) | SendError::Unknown(e)) if is_quota(&e) => {
                db.write(|c| Ok(c.execute("DELETE FROM mail_send WHERE id = ? AND status = 'pending'", [claim])?))?;
                state = "stopped";
                note = Some(format!("provider limit reached after {sent} mails ({}) - start the same newsletter again after the reset; only the rest get it", e.chars().take(160).collect::<String>()));
                break;
            }
            Err(SendError::Failed(e)) => {
                db.write(|c| store::ledger_failed(c, claim, &e))?;
                failed += 1;
            }
            Err(SendError::Unknown(e)) => {
                db.write(|c| store::ledger_note(c, claim, &format!("outcome unknown: {e}")))?;
                unknown += 1;
                state = "error";
                note = Some(format!("stopped: outcome unknown for {to} ({e}) - the claim stays pending, nothing is retried"));
                break;
            }
        }
        if (sent + failed) % 10 == 0 {
            save(sent, failed, skipped, unknown, "running", None, false)?;
        }
    }
    save(sent, failed, skipped, unknown, state, note.as_deref(), true)?;
    Ok(json!({"campaign": cid, "state": state, "recipients": list.len(), "sent": sent, "failed": failed, "skipped": skipped, "unknown": unknown, "note": note}))
}

/// A provider answer that documents "quota / rate limit, nothing sent" (Resend 429 names).
pub fn is_quota(e: &str) -> bool {
    e.starts_with("HTTP 429") && (e.contains("quota_exceeded") || e.contains("rate_limit_exceeded"))
}

/// Ask the running newsletter run to stop before its next mail.
pub fn request_stop(db: &Db) -> Result<()> {
    db.write(|c| store::setting_set(c, STOP_KEY, "1"))
}

// ── the writer ──────────────────────────────────────────────────────────────────────────────────

pub fn status_path(data: &Path) -> PathBuf {
    data.join("mail").join("newsletter-writer.json")
}

fn write_status(data: &Path, v: &Value) -> Result<()> {
    let p = status_path(data);
    std::fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

/// The writer's status file (`{state: idle|running|done|error, …}`); a `running` older than the cap reads as error.
pub fn writer_status(data: &Path) -> Value {
    let v: Value = std::fs::read(status_path(data)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({"state": "idle"}));
    if v["state"] == "running" {
        let started = v["started_epoch"].as_u64().unwrap_or(0);
        let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if now_s.saturating_sub(started) > WRITER_TIMEOUT.as_secs() + 60 {
            let mut x = v.clone();
            x["state"] = json!("error");
            x["error"] = json!("writer did not finish (stale running status)");
            return x;
        }
    }
    v
}

/// The `claude` binary for a skill writer: `CLAUDE_BIN`, else `~/.local/bin/claude` (Arch install), else PATH.
pub fn claude_bin() -> String {
    if let Some(b) = std::env::var_os("CLAUDE_BIN").filter(|b| !b.is_empty()) {
        return b.to_string_lossy().into();
    }
    let local = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/claude"));
    match local {
        Some(p) if p.is_file() => p.display().to_string(),
        _ => "claude".into(),
    }
}

/// The prompt for a skill writer (verbatim intent of `nl_generate.build_prompt`).
pub fn skill_prompt(skill: &Path, brief: &str) -> String {
    format!(
        "Run the /generate-newsletter skill defined in this file:\n{}\n\nRead that file and follow it exactly, including the brand context it tells you to load.\n\nReturn ONLY the finished newsletter text as plain text: no preamble, no commentary, no markdown fences, no headings, no explanation of what you did.\n\nBRIEF:\n{}\n",
        skill.display(),
        brief.trim()
    )
}

/// The child process + its stdin for a writer spec. A `.md` spec is a Claude Code skill: `claude -p
/// --dangerously-skip-permissions`, the prompt on stdin, run where the skill's `.claude` tree lives. Anything
/// else is `<program> [args…]` with the brief on stdin. Both strip the API keys.
pub fn writer_command(spec: &str, brief: &str) -> Result<(Command, String)> {
    let spec = spec.trim();
    let (mut cmd, input) = if spec.ends_with(".md") {
        let skill = PathBuf::from(spec);
        anyhow::ensure!(skill.is_file(), "newsletter skill not found: {spec}");
        let mut c = Command::new(claude_bin());
        c.args(["-p", "--dangerously-skip-permissions"]);
        if let Some(root) = skill.ancestors().find(|a| a.join(".claude").is_dir()) {
            c.current_dir(root);
        }
        (c, skill_prompt(&skill, brief))
    } else {
        let mut parts = spec.split_whitespace();
        let prog = parts.next().ok_or_else(|| anyhow!("writer command is empty"))?;
        let mut c = Command::new(prog);
        c.args(parts);
        (c, brief.to_string())
    };
    for k in STRIPPED_ENV {
        cmd.env_remove(k);
    }
    cmd.env("PYTHONIOENCODING", "utf-8");
    Ok((cmd, input))
}

/// Strip a wrapping markdown fence (as `nl_generate.clean`).
pub fn clean_draft(t: &str) -> String {
    let t = t.trim();
    if !t.starts_with("```") {
        return t.to_string();
    }
    let mut lines: Vec<&str> = t.lines().collect();
    if lines.first().is_some_and(|l| l.starts_with("```")) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim().starts_with("```")) {
        lines.pop();
    }
    lines.join("\n").trim().to_string()
}

/// Run the writer to completion (blocking): status `running` BEFORE the spawn, then `done` (with the draft) or
/// `error`. Killed at `timeout`.
pub fn run_writer(inst: &MailInstance, data: &Path, brief: &str, timeout: Duration) -> Result<Value> {
    let brief = clean_text(brief, MAX_BRIEF, "brief")?;
    let Some(spec) = inst.newsletter.writer.clone() else {
        bail!("{}", inst.lang.t("kein Newsletter-Schreiber für diese Instanz konfiguriert", "no newsletter writer is configured for this instance"));
    };
    if writer_status(data)["state"] == "running" {
        bail!("{}", inst.lang.t("der Schreiber läuft bereits", "the writer is already running"));
    }
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    write_status(data, &json!({"state": "running", "started_at": now(), "started_epoch": epoch, "brief_chars": brief.chars().count()}))?;
    let finish = |v: Value| -> Result<Value> {
        write_status(data, &v)?;
        Ok(v)
    };
    let (mut cmd, input) = match writer_command(&spec, &brief) {
        Ok(c) => c,
        Err(e) => return finish(json!({"state": "error", "error": e.to_string(), "finished_at": now()})),
    };
    let mut child = match cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return finish(json!({"state": "error", "error": format!("could not start the writer: {e}"), "finished_at": now()})),
    };
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(input.as_bytes());
    }
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(s) => break Some(s),
            None if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let out = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    let Some(status) = status else {
        return finish(json!({"state": "error", "error": format!("writer timed out after {}s", timeout.as_secs()), "finished_at": now()}));
    };
    let text = clean_draft(&out);
    if !status.success() || text.is_empty() {
        let tail = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
        let msg = if tail.is_empty() { format!("writer exited {} with no output", status.code().unwrap_or(-1)) } else { tail };
        return finish(json!({"state": "error", "error": msg, "finished_at": now()}));
    }
    finish(json!({"state": "done", "text": text, "chars": text.chars().count(), "finished_at": now(), "seconds": start.elapsed().as_secs()}))
}

/// Text → the e-mail typography preview (same HTML builder as a sent mail). With a subject, the preview is the
/// real mail (sender template, address block, opt-out footer) minus the inline logo.
pub fn preview(c: &Connection, inst: &MailInstance, d: &Draft) -> Result<Value> {
    if d.subject.trim().is_empty() {
        let html = crate::render::html_from_text(&d.text, None, "");
        return Ok(json!({"ok": true, "html": html, "chars": d.text.chars().count(), "lang": inst.lang, "full": false}));
    }
    let (ident, r) = render_for(c, inst, d, "vorschau@example.com", "")?;
    let html = crate::render::html_from_text(&r.text, None, "");
    Ok(json!({"ok": true, "html": html, "subject": r.subject, "from": ident.from, "chars": d.text.chars().count(), "lang": inst.lang, "full": true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use std::sync::Arc;

    #[test]
    fn csv_reader_and_counts_from_an_export_folder() {
        let t = testutil::db();
        let dir = t.dir.join("nl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("subscribed_email_audience_export_a1.csv"), "\u{feff}\"Email Addresse*\",Vorname*,Nachname*,TAGS\r\nfenke@gmx.de,,,\r\nanna@x.de,Anna,\"Müller, geb. \"\"X\"\"\",\"a\nb\"\r\n").unwrap();
        std::fs::write(dir.join("cleaned_email_audience_export_a1.csv"), "\"Email Addresse*\"\r\nx@y.de\r\n").unwrap();
        let s = subscribers(Some(&dir));
        assert_eq!((s["subscribed"].as_i64(), s["counts"]["cleaned"].as_i64(), s["total"].as_i64()), (Some(2), Some(1), Some(3)));
        assert_eq!(s["missing"], json!(["unsubscribed", "nonsubscribed"]));
        assert_eq!(s["samples"][1], json!({"name": "Anna Müller, geb. \"X\"", "email": "anna@x.de"}));
        assert_eq!(s["samples"][0]["name"], "");
        let none = subscribers(None);
        assert_eq!((none["configured"].as_bool(), none["subscribed"].as_i64()), (Some(false), Some(0)));
    }

    #[test]
    fn template_and_subject_are_saved() {
        let t = testutil::db();
        assert_eq!(t.db.read(template).unwrap()["saved"], false);
        t.db.write(|c| save_template(c, "Liebe Freunde,\n\nneu im Laden.")).unwrap();
        t.db.write(|c| save_template(c, "Version 2")).unwrap();
        t.db.write(|c| save_subject(c, "Herbst bei Zeitwerk")).unwrap();
        let tp = t.db.read(template).unwrap();
        assert_eq!((tp["text"].as_str(), tp["prev_text"].as_str(), tp["subject"].as_str()), (Some("Version 2"), Some("Liebe Freunde,\n\nneu im Laden."), Some("Herbst bei Zeitwerk")));
        assert!(t.db.write(|c| save_template(c, "  ")).is_err());
        assert!(t.db.write(|c| save_subject(c, "a\nb")).is_err());
    }

    fn list_dir(t: &testutil::TempDb) -> PathBuf {
        let dir = t.dir.join("nl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("subscribed_email_audience_export_a1.csv"),
            "\"Email Addresse*\",Vorname*,Nachname*\r\nAnna@X.de,Anna,Müller\r\nanna@x.de,,\r\nbob@y.de,,\r\nkaputt,,\r\ngone@z.de,,\r\ncarl@w.de,Carl,\r\n",
        )
        .unwrap();
        std::fs::write(dir.join("unsubscribed_email_audience_export_a1.csv"), "\"Email Addresse*\"\r\nGONE@z.de\r\n").unwrap();
        dir
    }

    fn draft() -> Draft {
        Draft { subject: "Herbst {neu}".into(), text: "Liebe Freunde,\n\nneu im Laden: {nichts}.\n\nHerzliche Grüße aus Berlin\nPhilip Drozd".into(), identity: None }
    }

    #[test]
    fn recipient_list_filters_and_dedupes() {
        let t = testutil::db();
        let mut inst = testutil::zeitwerk();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        t.db.write(|c| unsub_set(c, "Carl@W.de", false, "philip", Some("Antwort Abmelden"))).unwrap();
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert_eq!(rl.list.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["anna@x.de", "bob@y.de"]);
        assert_eq!(rl.excluded, json!({"invalid": 1, "duplicate": 1, "opted_out": 1, "blocked": 1}));
        t.db.write(|c| unsub_set(c, "carl@w.de", true, "philip", None)).unwrap();
        assert_eq!(t.db.read(|c| recipients(c, &inst)).unwrap().list.len(), 3);
        assert!(t.db.write(|c| unsub_set(c, "nope", false, "philip", None)).is_err());
    }

    #[test]
    fn campaign_sends_once_per_address_with_footer_and_digest() {
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let f = crate::transport::FakeTransport::new();
        let d = draft();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!((ck["recipients"].as_i64(), ck["to_send"].as_i64()), (Some(3), Some(3)), "{ck}");
        let dg = ck["digest"].as_str().unwrap().to_string();
        // a stale or missing digest is refused before anything is sent
        assert!(run_campaign(&t.db, &inst, &f, &d, "nope", "philip", Duration::ZERO).unwrap_err().to_string().contains("stale"));
        let changed = Draft { text: format!("{} ", d.text) + "x", ..d.clone() };
        assert!(run_campaign(&t.db, &inst, &f, &changed, &dg, "philip", Duration::ZERO).is_err());
        assert_eq!(f.sent_count(), 0);
        let r = run_campaign(&t.db, &inst, &f, &d, &dg, "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str()), (Some(3), Some("done")), "{r}");
        let sent = f.sent.lock().unwrap().clone();
        assert_eq!(sent[0].to, "anna@x.de");
        assert_eq!(sent[0].subject, "Herbst {neu}", "copy braces are values, never tokens");
        assert!(sent[0].text.contains("neu im Laden: {nichts}.") && sent[0].text.contains("Abmelden"), "{}", sent[0].text);
        assert!(sent[0].headers.iter().any(|(k, v)| k == "List-Unsubscribe" && v.contains("mailto:philip@zeitwerk-home.de")));
        assert!(sent.iter().all(|m| m.cc.is_empty() && m.bcc.is_empty()), "one recipient per mail, never a shared list");
        // the same newsletter again: the ledger skips everyone
        let ck2 = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!(ck2["to_send"].as_i64(), Some(0));
        let r2 = run_campaign(&t.db, &inst, &f, &d, ck2["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!((r2["sent"].as_i64(), r2["skipped"].as_i64()), (Some(0), Some(3)));
        assert_eq!(f.sent_count(), 3);
        let h = t.db.read(history).unwrap();
        assert_eq!((h["history_count"].as_i64(), h["sent_total"].as_i64()), (Some(2), Some(3)));
        let so: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM mail_send WHERE kind = 'newsletter' AND status = 'sent'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(so, 3, "every newsletter mail is a Sent Out row");
    }

    /// A host list (ADR 0034): two mailable contacts (one duplicated, one invalid) + an unsubscribe that knows `bob`.
    struct Host {
        unsubbed: std::sync::Mutex<Vec<(String, String)>>,
    }
    impl crate::NewsletterSource for Host {
        fn recipients(&self, _c: &Connection) -> Result<Vec<crate::NewsletterRecipient>> {
            let gone = self.unsubbed.lock().unwrap().iter().map(|x| x.0.clone()).collect::<Vec<_>>();
            Ok([("Anna@X.de", "Anna"), ("anna@x.de", ""), ("bob@y.de", "Bob"), ("kaputt", "")]
                .into_iter()
                .filter(|(e, _)| !gone.contains(&e.to_lowercase()))
                .map(|(e, n)| crate::NewsletterRecipient { email: e.into(), name: n.into() })
                .collect())
        }
        fn unsubscribe(&self, _db: &Db, email: &str, actor: &str) -> Result<usize> {
            if email != "bob@y.de" {
                return Ok(0);
            }
            self.unsubbed.lock().unwrap().push((email.into(), actor.into()));
            Ok(1)
        }
        fn counts(&self, _c: &Connection) -> Result<Vec<(String, i64)>> {
            Ok(vec![("Abonniert".into(), 2), ("Abgemeldet".into(), 1)])
        }
        fn label(&self) -> String {
            "Kunden".into()
        }
    }

    #[test]
    fn host_source_replaces_the_csv_and_takes_the_unsubscribe() {
        let t = testutil::db();
        let host = Arc::new(Host { unsubbed: Default::default() });
        let mut inst = crate::send::tests::live().with_newsletter_source(host.clone());
        // a CSV folder is configured too: the host list wins, the CSV is never read
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert_eq!(rl.list, vec![("anna@x.de".to_string(), "Anna".to_string()), ("bob@y.de".to_string(), "Bob".to_string())]);
        assert_eq!(rl.excluded, json!({"invalid": 1, "duplicate": 1, "opted_out": 0, "blocked": 0}));
        let ov = t.db.read(|c| overview(c, &inst, &t.dir)).unwrap();
        assert_eq!((ov["subscribers"]["host"].as_bool(), ov["subscribers"]["subscribed"].as_i64(), ov["recipients"]["count"].as_i64()), (Some(true), Some(4), Some(2)), "raw host rows vs. the cleaned list");
        assert_eq!(ov["subscribers"]["counts"], json!({"Abonniert": 2, "Abgemeldet": 1}));
        // Abmelden of a known contact goes to the host, not to the local list
        let r = unsubscribe(&t.db, &inst, " Bob@Y.de ", false, "philip", None).unwrap();
        assert_eq!((r["host"].as_i64(), r["changed"].as_bool()), (Some(1), Some(true)));
        assert_eq!(host.unsubbed.lock().unwrap().clone(), vec![("bob@y.de".to_string(), "philip".to_string())]);
        assert!(t.db.read(unsub_list).unwrap().is_empty());
        // an address the host does not know is blocked locally — and a local opt-out also removes a host recipient
        let r = unsubscribe(&t.db, &inst, "anna@x.de", false, "philip", Some("Antwort")).unwrap();
        assert_eq!((r["host"].as_i64(), r["changed"].as_bool()), (Some(0), Some(true)));
        let rl = t.db.read(|c| recipients(c, &inst)).unwrap();
        assert!(rl.list.is_empty(), "{:?}", rl.list);
        assert_eq!(rl.excluded["opted_out"].as_i64(), Some(2), "both anna rows (the duplicate too) are opted out");
        // a campaign over a host list mails only host recipients
        unsubscribe(&t.db, &inst, "anna@x.de", true, "philip", None).unwrap();
        let f = crate::transport::FakeTransport::new();
        let d = draft();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        let r = run_campaign(&t.db, &inst, &f, &d, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!(r["sent"].as_i64(), Some(1));
        assert_eq!(f.sent.lock().unwrap()[0].to, "anna@x.de");
        // an instance without a host list keeps the old local behaviour
        let plain = crate::send::tests::live();
        let r = unsubscribe(&t.db, &plain, "carl@w.de", false, "philip", None).unwrap();
        assert_eq!(r["host"].as_i64(), Some(0));
        assert_eq!(t.db.read(unsub_list).unwrap().len(), 1);
    }

    #[test]
    fn quota_stops_and_releases_unknown_stops_and_keeps() {
        use crate::transport::{FakeTransport, SendError};
        let t = testutil::db();
        let mut inst = crate::send::tests::live();
        inst.newsletter.subscriber_source = Some(list_dir(&t));
        let d = draft();
        let f = FakeTransport::new();
        f.then(Ok("r1".into())).then(Err(SendError::Unknown("HTTP 429: {\"name\":\"daily_quota_exceeded\"}".into())));
        let dg = t.db.read(|c| check(c, &inst, &d)).unwrap()["digest"].as_str().unwrap().to_string();
        let r = run_campaign(&t.db, &inst, &f, &d, &dg, "philip", Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["state"].as_str()), (Some(1), Some("stopped")), "{r}");
        // the quota-refused address was released: the next run mails it and the rest, never anna again
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!(ck["to_send"].as_i64(), Some(2));
        let f2 = FakeTransport::new();
        f2.then(Err(SendError::Unknown("network: timeout".into())));
        let r = run_campaign(&t.db, &inst, &f2, &d, ck["digest"].as_str().unwrap(), "philip", Duration::ZERO).unwrap();
        assert_eq!((r["unknown"].as_i64(), r["state"].as_str(), r["skipped"].as_i64()), (Some(1), Some("error"), Some(1)), "{r}");
        assert_eq!(t.db.read(|c| check(c, &inst, &d)).unwrap()["to_send"].as_i64(), Some(1), "an unknown outcome keeps its claim (no second mail)");
        // an address that opts out after its mail leaves the list and the skip count alike
        t.db.write(|c| unsub_set(c, "anna@x.de", false, "philip", None)).unwrap();
        let ck = t.db.read(|c| check(c, &inst, &d)).unwrap();
        assert_eq!((ck["recipients"].as_i64(), ck["already_sent"].as_i64(), ck["to_send"].as_i64()), (Some(2), Some(1), Some(1)), "{ck}");
        // sending off → refused, nothing sent
        let off = testutil::zeitwerk();
        assert!(send_test(&t.db, &off, &f2, &d, "me@example.com").unwrap_err().to_string().contains("switched off"));
    }

    #[test]
    fn writer_strips_keys_writes_running_first_and_times_out() {
        let t = testutil::db();
        let mut inst = testutil::zeitwerk();
        // no writer configured → says so instead of failing obscurely
        assert!(run_writer(&inst, &t.dir, "brief", Duration::from_secs(5)).unwrap_err().to_string().contains("kein Newsletter-Schreiber"));
        let script = t.dir.join("w.sh");
        // the fake writer: echoes the brief, reports whether the API keys leaked, and that the status said running
        std::fs::write(&script, format!("#!/bin/sh\nread b\necho \"DRAFT:$b key=${{ANTHROPIC_API_KEY:-none}} tok=${{ANTHROPIC_AUTH_TOKEN:-none}}\"\ngrep -q running {}\n", status_path(&t.dir).display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(script.display().to_string());
        // SAFETY: test-only vars; the writer must never see them
        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
            std::env::set_var("ANTHROPIC_AUTH_TOKEN", "tok-test");
        }
        let r = run_writer(&inst, &t.dir, "Herbst-Auktion", Duration::from_secs(20)).unwrap();
        assert_eq!(r["state"], "done", "{r}");
        assert_eq!(r["text"], "DRAFT:Herbst-Auktion key=none tok=none");
        assert_eq!(writer_status(&t.dir)["state"], "done");
        let slow = t.dir.join("slow.sh");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\necho late\n").unwrap();
        std::fs::set_permissions(&slow, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        inst.newsletter.writer = Some(slow.display().to_string());
        let r = run_writer(&inst, &t.dir, "x", Duration::from_millis(300)).unwrap();
        assert!(r["error"].as_str().unwrap().contains("timed out"), "{r}");
        assert_eq!(clean_draft("```text\nHallo\n```"), "Hallo");
        // a skill writer: claude -p with the prompt on stdin, run in the skill's project root
        std::fs::create_dir_all(t.dir.join("proj/.claude/skills/gn")).unwrap();
        let skill = t.dir.join("proj/.claude/skills/gn/SKILL.md");
        std::fs::write(&skill, "x").unwrap();
        let (c, input) = writer_command(&skill.display().to_string(), "Herbst").unwrap();
        assert!(c.get_program().to_string_lossy().ends_with("claude"));
        assert_eq!(c.get_args().collect::<Vec<_>>(), vec!["-p", "--dangerously-skip-permissions"]);
        assert_eq!(c.get_current_dir(), Some(t.dir.join("proj").as_path()));
        assert!(input.contains("SKILL.md") && input.ends_with("BRIEF:\nHerbst\n"));
        assert!(c.get_envs().any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.is_none()), "key removed from the child env");
        assert!(writer_command("/nope/SKILL.md", "b").is_err());
    }
}
