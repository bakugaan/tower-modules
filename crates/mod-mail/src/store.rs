//! The store: Custom queue (import, validation, row actions), templates, the send ledger (claim / sent /
//! failed), run lock and settings. Port of `custom_mail.py` (store half) + `customer_store.py` (ledger).
//! Plain functions over a `rusqlite::Connection`, so routes, MCP tools and tests share them.

use crate::render::{self, MAX_BODY, MAX_SUBJECT, MissingPlaceholder, Rendered, Reply, TOKEN_RE};
use crate::{Lang, MailInstance};
use anyhow::{Result, anyhow, bail};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use tower_core::now;

pub const KIND_CUSTOM: &str = "custom";
pub const STATES: &[&str] = &["ready", "sent", "error"];
pub const MAX_FIELD: usize = 200;
pub const MAX_TEMPLATE_NAME: usize = 120;
pub const MAX_ATTACHMENTS: usize = 5;
pub const MAX_ATTACH_BYTES: u64 = 10 * 1024 * 1024;
pub const DEFAULT_TEMPLATE: &str = "default";
/// A run lock older than this reads as stale (a crashed run must not block forever).
pub const LOCK_STALE_S: i64 = 20 * 60;

static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:-]{1,80}$").unwrap());
static TPL_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]{1,80}$").unwrap());

/// The seeded `default` custom template, in the instance's language.
pub fn default_template_text(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "Subject: Guten Tag {first_name}\n\nHallo {first_name},\n\nIhre Gutschein-Nummer lautet {gutschein}.\n\n{logo}\n\nHerzliche Grüße\nPhilip Drozd\nZeitwerk Home\n",
        Lang::En => "Subject: Hello {first_name}\n\nHello {first_name},\n\n{message}\n\n{logo}\n\nBest regards\nPhilip Drozd\n",
    }
}

/// The sample import payload (`/sample.json`, schema).
pub fn sample(lang: Lang) -> Value {
    match lang {
        Lang::De => json!({"template": DEFAULT_TEMPLATE, "mails": [
            {"id": "invite-anna-001", "name": "Anna Müller", "to": "anna@example.com", "subject": "Ihr Zeitwerk-Gutschein", "placeholders": {"gutschein": "ZW-2026-4711"}},
            {"id": "invite-bernd-002", "name": "Bernd Schmidt", "to": "bernd@example.com", "cc": "philip@zeitwerk-home.de", "template": DEFAULT_TEMPLATE, "placeholders": {"gutschein": "ZW-2026-4712"}}]}),
        Lang::En => json!({"template": DEFAULT_TEMPLATE, "mails": [
            {"id": "hello-anna-001", "name": "Anna Miller", "to": "anna@example.com", "placeholders": {"message": "Thanks for the call today."}},
            {"id": "hello-bernd-002", "name": "Bernd Smith", "to": "bernd@example.com", "cc": "pdrozd@quintlabs.com", "placeholders": {"message": "Here is the offer we discussed."}}]}),
    }
}

/// Seed the `default` custom template once (idempotent).
pub fn seed_default_template(c: &Connection, lang: Lang) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO mail_template (kind, name, text, updated_at) VALUES ('custom', ?1, ?2, ?3)",
        params![DEFAULT_TEMPLATE, default_template_text(lang), now()],
    )?;
    Ok(())
}

// ── queue rows ──────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub filename: String,
    pub path: String,
}

/// One Custom queue row.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct QueueRow {
    pub id: String,
    pub to_email: String,
    pub cc: Option<String>,
    pub bcc: Option<String>,
    pub name: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub template: Option<String>,
    pub placeholders: BTreeMap<String, String>,
    pub r#ref: Option<String>,
    pub identity: Option<String>,
    pub attachments: Vec<Attachment>,
    pub reply: Reply,
    pub state: String,
    pub errors: Vec<String>,
    pub resend_id: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub sent_at: Option<String>,
}

const QCOLS: &str = "id, to_email, cc, bcc, name, subject, body, template, placeholders, ref, identity, attachments, reply, state, errors, resend_id, note, created_at, sent_at";

fn row_of(r: &rusqlite::Row) -> rusqlite::Result<QueueRow> {
    let js = |i: usize| -> rusqlite::Result<Option<String>> { r.get(i) };
    Ok(QueueRow {
        id: r.get(0)?,
        to_email: r.get(1)?,
        cc: r.get(2)?,
        bcc: r.get(3)?,
        name: r.get(4)?,
        subject: r.get(5)?,
        body: r.get(6)?,
        template: r.get(7)?,
        placeholders: js(8)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        r#ref: r.get(9)?,
        identity: r.get(10)?,
        attachments: js(11)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        reply: js(12)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        state: r.get(13)?,
        errors: js(14)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        resend_id: r.get(15)?,
        note: r.get(16)?,
        created_at: r.get(17)?,
        sent_at: r.get(18)?,
    })
}

pub fn list_mails(c: &Connection) -> Result<Vec<QueueRow>> {
    let mut s = c.prepare(&format!("SELECT {QCOLS} FROM mail_queue ORDER BY created_at, id"))?;
    Ok(s.query_map([], row_of)?.collect::<rusqlite::Result<_>>()?)
}

pub fn get_mail(c: &Connection, id: &str) -> Result<Option<QueueRow>> {
    Ok(c.query_row(&format!("SELECT {QCOLS} FROM mail_queue WHERE id = ?"), [id], row_of).optional()?)
}

pub fn stats(c: &Connection) -> Result<BTreeMap<String, i64>> {
    let mut out: BTreeMap<String, i64> = STATES.iter().map(|s| (s.to_string(), 0)).collect();
    let mut s = c.prepare("SELECT state, COUNT(*) FROM mail_queue GROUP BY state")?;
    for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (k, n) = r?;
        *out.entry(k).or_default() += n;
    }
    let total = out.values().sum();
    out.insert("total".into(), total);
    Ok(out)
}

pub fn set_state(c: &Connection, id: &str, state: &str, note: Option<&str>, resend_id: Option<&str>, errors: Option<&[String]>) -> Result<bool> {
    anyhow::ensure!(STATES.contains(&state), "unknown state {state:?}");
    let n = c.execute(
        "UPDATE mail_queue SET state = ?2, note = ?3, resend_id = COALESCE(?4, resend_id), errors = COALESCE(?5, errors),
                sent_at = CASE WHEN ?2 = 'sent' THEN ?6 ELSE sent_at END WHERE id = ?1",
        params![id, state, note, resend_id, errors.map(|e| serde_json::to_string(e).unwrap()), now()],
    )?;
    Ok(n > 0)
}

pub fn remove_mail(c: &Connection, id: &str) -> Result<bool> {
    Ok(c.execute("DELETE FROM mail_queue WHERE id = ?", [id])? > 0)
}

// ── templates ───────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Template {
    pub kind: String,
    pub name: String,
    pub text: String,
    pub prev_text: Option<String>,
    pub updated_at: Option<String>,
}

pub fn list_templates(c: &Connection, kind: &str) -> Result<Vec<Template>> {
    let mut s = c.prepare("SELECT kind, name, text, prev_text, updated_at FROM mail_template WHERE kind = ? ORDER BY name")?;
    Ok(s.query_map([kind], |r| Ok(Template { kind: r.get(0)?, name: r.get(1)?, text: r.get(2)?, prev_text: r.get(3)?, updated_at: r.get(4)? }))?.collect::<rusqlite::Result<_>>()?)
}

pub fn get_template(c: &Connection, kind: &str, name: &str) -> Result<Option<Template>> {
    Ok(c.query_row("SELECT kind, name, text, prev_text, updated_at FROM mail_template WHERE kind = ? AND name = ?", [kind, name], |r| {
        Ok(Template { kind: r.get(0)?, name: r.get(1)?, text: r.get(2)?, prev_text: r.get(3)?, updated_at: r.get(4)? })
    })
    .optional()?)
}

/// Save a template; the previous text moves to `prev_text`. Returns (bytes, previous bytes).
pub fn save_template(c: &Connection, kind: &str, name: &str, text: &str) -> Result<(usize, usize)> {
    let name = name.trim();
    if !TPL_NAME_RE.is_match(name) {
        bail!("invalid template name: {name:?}");
    }
    let errs = render::validate_template(text);
    if !errs.is_empty() {
        bail!("{}", errs.join("; "));
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let prev = get_template(c, kind, name)?.map(|t| t.text);
    c.execute(
        "INSERT INTO mail_template (kind, name, text, prev_text, updated_at) VALUES (?1, ?2, ?3, NULL, ?4)
         ON CONFLICT(kind, name) DO UPDATE SET prev_text = mail_template.text, text = excluded.text, updated_at = excluded.updated_at",
        params![kind, name, text, now()],
    )?;
    Ok((text.len(), prev.map(|p| p.len()).unwrap_or(0)))
}

// ── import + validation ─────────────────────────────────────────────────────────────────────────

/// One parsed import entry (before DB validation) or a refused entry (`{index, error}`).
#[derive(Debug, Clone)]
pub struct Parsed {
    pub row: QueueRow,
    pub errors: Vec<String>,
}

fn clean_text(v: &Value, limit: usize, field: &str, errs: &mut Vec<String>) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => {
            let s = s.replace("\r\n", "\n").replace('\r', "\n");
            if s.chars().count() > limit {
                // never truncated: the full value is stored and the row stays in `error`
                errs.push(format!("{field} too long ({} > {limit} chars)", s.chars().count()));
            }
            Some(s)
        }
        _ => {
            errs.push(format!("{field} must be text"));
            None
        }
    }
}

/// Store a recipient spec literally (newlines flattened), so a rejected address cannot be silently dropped.
fn recipients_text(v: &Value) -> Option<String> {
    let items: Vec<String> = match v {
        Value::Null => return None,
        Value::String(s) if s.is_empty() => return None,
        Value::Array(a) if a.is_empty() => return None,
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
        Value::String(s) => s.split(',').map(str::to_string).collect(),
        o => vec![o.to_string()],
    };
    let t = items.iter().map(|x| x.trim().replace(['\r', '\n'], " ")).collect::<Vec<_>>().join(", ");
    let t = t.trim_matches(|c| c == ',' || c == ' ').to_string();
    (!t.is_empty()).then_some(t)
}

fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let c = C.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{:012x}", (n as u64) ^ (c.wrapping_mul(0x9E37_79B9_7F4A_7C15)) & 0xFFFF_FFFF_FFFF)
}

/// Split a payload into parsed rows and refused entries. No DB, no side effects. Accepts `{template, mails}` or
/// a bare array.
pub fn import_payload(inst: &MailInstance, payload: &Value, template_default: Option<&str>) -> (Vec<Parsed>, Vec<Value>) {
    let (items, tdef) = match payload {
        Value::Array(a) => (Some(a), template_default.map(str::to_string)),
        Value::Object(o) => (o.get("mails").and_then(Value::as_array), template_default.map(str::to_string).or_else(|| o.get("template").and_then(Value::as_str).map(str::to_string))),
        _ => return (vec![], vec![json!({"index": null, "error": "payload must be an object or an array"})]),
    };
    let Some(items) = items else { return (vec![], vec![json!({"index": null, "error": "payload.mails must be an array"})]) };
    let mut rows = vec![];
    let mut invalid = vec![];
    for (idx, item) in items.iter().enumerate() {
        let Some(o) = item.as_object() else {
            invalid.push(json!({"index": idx, "error": "entry is not an object"}));
            continue;
        };
        let g = |k: &str| o.get(k).cloned().unwrap_or(Value::Null);
        let mut errs: Vec<String> = vec![];
        let to = match g("to") {
            Value::Null => String::new(),
            Value::String(s) => s.trim().to_string(),
            v => v.to_string(),
        };
        if !render::valid_addr(&to) {
            errs.push(format!("to: invalid address {to:?}"));
        }
        errs.extend(render::normalize_recipients(&g("cc"), "cc").1);
        errs.extend(render::normalize_recipients(&g("bcc"), "bcc").1);

        let mut placeholders = BTreeMap::new();
        match g("placeholders") {
            Value::Null => {}
            Value::Object(m) => {
                for (k, v) in m {
                    if !TOKEN_RE.is_match(&k) {
                        errs.push(format!("placeholder name invalid: {k:?}"));
                    } else {
                        match v {
                            Value::String(s) => {
                                placeholders.insert(k, s);
                            }
                            Value::Number(n) => {
                                placeholders.insert(k, n.to_string());
                            }
                            _ => errs.push(format!("placeholder {k:?} must be a scalar")),
                        }
                    }
                }
            }
            _ => errs.push("placeholders must be an object".into()),
        }
        for k in render::RESERVED {
            if placeholders.contains_key(*k) {
                errs.push(format!("placeholder {k:?} is reserved"));
            }
        }

        let id = match g("id") {
            Value::Null => new_id(),
            Value::String(s) if s.is_empty() => new_id(),
            v => {
                let s = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()).trim().to_string();
                if !ID_RE.is_match(&s) {
                    // the identifier is preserved literally: refuse the entry, never rename it
                    invalid.push(json!({"index": idx, "error": format!("id invalid: {s:?}")}));
                    continue;
                }
                s
            }
        };
        let subject = clean_text(&g("subject"), MAX_SUBJECT, "subject", &mut errs);
        let body = clean_text(&g("body"), MAX_BODY, "body", &mut errs);
        for (k, v) in [("subject", &subject), ("body", &body)] {
            if v.is_some() && placeholders.contains_key(k) {
                errs.push(format!("set subject/body once: {k} is given top-level and in placeholders"));
            }
        }
        let r#ref = clean_text(&g("ref"), MAX_FIELD, "ref", &mut errs);
        let name = clean_text(&g("name"), MAX_FIELD, "name", &mut errs);
        let template = clean_text(&g("template"), MAX_TEMPLATE_NAME, "template", &mut errs);

        // identity: absent → instance default; unknown OR not owned by this instance → error (never a fallback)
        let identity = match g("identity") {
            Value::Null => None,
            v => {
                let s = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()).trim().to_lowercase();
                if s.is_empty() {
                    None
                } else {
                    if let Err(e) = inst.identity(Some(&s)) {
                        errs.push(e.to_string());
                    }
                    Some(s)
                }
            }
        };

        let mut attachments = vec![];
        match g("attachments") {
            Value::Null => {}
            Value::String(s) if s.is_empty() => {}
            Value::Array(a) if a.len() > MAX_ATTACHMENTS => errs.push(format!("too many attachments ({} > {MAX_ATTACHMENTS})", a.len())),
            Value::Array(a) => {
                for (ai, it) in a.iter().enumerate() {
                    let (p, n) = match it {
                        Value::String(s) => (s.clone(), None),
                        Value::Object(m) => (m.get("path").and_then(Value::as_str).unwrap_or("").to_string(), m.get("filename").and_then(Value::as_str).map(str::to_string)),
                        _ => {
                            errs.push(format!("attachment {ai}: must be a path string or an object"));
                            continue;
                        }
                    };
                    let p = p.trim().to_string();
                    if p.is_empty() {
                        errs.push(format!("attachment {ai}: path is empty"));
                        continue;
                    }
                    let path = Path::new(&p);
                    if !path.exists() {
                        errs.push(format!("attachment not found: {p}"));
                        continue;
                    }
                    if !path.is_file() {
                        errs.push(format!("attachment is not a file: {p}"));
                        continue;
                    }
                    let size = path.metadata().map(|m| m.len()).unwrap_or(0);
                    if size > MAX_ATTACH_BYTES {
                        errs.push(format!("attachment too large: {p} ({size} bytes > {MAX_ATTACH_BYTES})"));
                        continue;
                    }
                    let base = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    let mut fname: String = n.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| base.clone());
                    fname = fname.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '-' } else { c }).collect::<String>().trim().to_string();
                    if fname.is_empty() {
                        fname = base;
                    }
                    attachments.push(Attachment { filename: fname, path: p });
                }
            }
            _ => errs.push("attachments must be an array".into()),
        }

        let mut reply = Reply::default();
        for (k, slot) in [("in_reply_to", &mut reply.in_reply_to), ("references", &mut reply.references), ("quote_text", &mut reply.quote_text), ("quote_attribution", &mut reply.quote_attribution)] {
            let limit = if k == "quote_text" { MAX_BODY } else { MAX_FIELD * 10 };
            *slot = clean_text(&g(k), limit, k, &mut errs).filter(|s| !s.is_empty());
        }
        if let Some(irt) = reply.in_reply_to.as_mut() {
            *irt = irt.trim().to_string();
            if !render::valid_msgid(irt) {
                errs.push(format!("in_reply_to: not a Message-ID {irt:?}"));
            }
        }
        if let Some(refs) = reply.references.as_mut() {
            let v: Vec<&str> = refs.split_whitespace().collect();
            if !v.iter().all(|x| render::valid_msgid(x)) {
                errs.push("references: must be space-separated <Message-ID>s".into());
            }
            *refs = v.join(" ");
        }
        if reply.quote_attribution.as_deref().is_some_and(|a| a.contains('\n')) {
            errs.push("quote_attribution must be one line".into());
        }

        // template: the row's, else the batch's, else the identity's default (host-set), else `default` at render
        let template = template.or(tdef.clone()).or_else(|| inst.identity(identity.as_deref()).ok().and_then(|i| i.default_template.clone()));
        rows.push(Parsed {
            row: QueueRow {
                id,
                to_email: to,
                cc: recipients_text(&g("cc")),
                bcc: recipients_text(&g("bcc")),
                name,
                subject,
                body,
                template,
                placeholders,
                r#ref,
                identity,
                attachments,
                reply,
                state: String::new(),
                ..Default::default()
            },
            errors: errs,
        });
    }
    (rows, invalid)
}

/// Top-level `subject` / `body` of an imported row → `placeholders.subject` / `placeholders.body` when the row's
/// template has that `{slot}` (e.g. a signature template `Subject: {subject}` / `{body}` / signature), so a plain
/// `{to, subject, body}` draft renders INSIDE the template with its signature. Against a template without the slot
/// they stay overrides (the old meaning). Unknown template → unchanged (validation reports it).
pub fn map_template_slots(c: &Connection, m: &mut QueueRow) -> Result<()> {
    if m.subject.is_none() && m.body.is_none() {
        return Ok(());
    }
    let tname = m.template.clone().unwrap_or_else(|| DEFAULT_TEMPLATE.into());
    let Some(t) = get_template(c, KIND_CUSTOM, &tname)? else { return Ok(()) };
    let tokens = render::template_tokens(&t.text);
    for (k, slot) in [("subject", &mut m.subject), ("body", &mut m.body)] {
        if tokens.iter().any(|x| x == k) && !m.placeholders.contains_key(k)
            && let Some(v) = slot.take()
        {
            m.placeholders.insert(k.to_string(), v);
        }
    }
    Ok(())
}

/// The body text a row fills into its template's `{body}` slot repeats the template's signature (or carries a
/// `{logo}`)? `Some(first repeated line)`. Only a slot body is checked — a whole-body override replaces the
/// template (signature included) and may carry its own `{logo}` line.
pub fn signature_duplicate(c: &Connection, m: &QueueRow) -> Option<String> {
    if m.body.is_some() {
        return None;
    }
    let body = m.placeholders.get("body")?;
    let tname = m.template.clone().unwrap_or_else(|| DEFAULT_TEMPLATE.into());
    let sig = get_template(c, KIND_CUSTOM, &tname).ok().flatten().map(|t| render::signature_lines(&t.text)).unwrap_or_default();
    render::duplicates_signature(body, &sig)
}

/// (subject, text, html) for one row. Subject and body overrides are independent; the rest comes from the
/// row's template (default `default`). The logo comes from the row's identity.
pub fn render_row(c: &Connection, inst: &MailInstance, m: &QueueRow) -> Result<Rendered> {
    let ident = inst.identity(m.identity.as_deref())?;
    let (mut s_src, mut b_src) = (m.subject.clone(), m.body.clone());
    if s_src.is_none() || b_src.is_none() {
        let tname = m.template.clone().unwrap_or_else(|| DEFAULT_TEMPLATE.into());
        let t = get_template(c, KIND_CUSTOM, &tname)?.ok_or_else(|| anyhow!("template not found: {tname:?}"))?;
        let (ts, tb) = render::split_template(&t.text)?;
        s_src.get_or_insert(ts);
        b_src.get_or_insert(tb);
    }
    let r = render::render_parts(s_src.as_deref().unwrap_or(""), b_src.as_deref().unwrap_or(""), m.name.as_deref(), &m.to_email, &m.placeholders, ident)?;
    let (text, html) = render::append_quote(r.text, r.html, &m.reply);
    Ok(Rendered { subject: r.subject, text, html })
}

/// Complete pre-send validation: `[]` = sendable. One function for import, re-arm, preview, test and send.
pub fn validate_mail(c: &Connection, inst: &MailInstance, m: &QueueRow) -> Vec<String> {
    let mut e = vec![];
    if !render::valid_addr(&m.to_email) {
        e.push(format!("to: invalid address {:?}", m.to_email));
    }
    for (f, v) in [("cc", &m.cc), ("bcc", &m.bcc)] {
        e.extend(render::normalize_recipients(&v.clone().map(Value::String).unwrap_or(Value::Null), f).1);
    }
    if let Err(x) = inst.identity(m.identity.as_deref()) {
        e.push(x.to_string());
    }
    for (f, v, lim) in [("subject", &m.subject, MAX_SUBJECT), ("body", &m.body, MAX_BODY)] {
        if let Some(s) = v
            && s.chars().count() > lim
        {
            e.push(format!("{f} too long ({} > {lim} chars)", s.chars().count()));
        }
    }
    for a in &m.attachments {
        if !Path::new(&a.path).is_file() {
            e.push(format!("attachment missing on disk: {:?}", a.path));
        }
    }
    if let Some(dup) = signature_duplicate(c, m) {
        e.push(format!("body repeats the signature ({dup}), end the body at the sign-off"));
    }
    if !e.is_empty() {
        return e;
    }
    match render_row(c, inst, m) {
        Ok(r) => render::check_rendered(&r),
        Err(x) => match x.downcast_ref::<MissingPlaceholder>() {
            Some(mp) => vec![mp.to_string()],
            None => vec![format!("render: {x}")],
        },
    }
}

/// The digest binding a send approval to this row's exact recipients + rendered content + attachment bytes.
pub fn render_digest(c: &Connection, inst: &MailInstance, m: &QueueRow) -> Result<String> {
    let r = render_row(c, inst, m)?;
    let ident = inst.identity(m.identity.as_deref())?;
    Ok(render::digest(&m.id, &m.to_email, &render::split_list(m.cc.as_deref()), &render::split_list(m.bcc.as_deref()), &r, ident, &m.attachments, &m.reply))
}

/// Import a payload into the queue. NEVER sends. Re-import of an id updates a `ready`/`error` row (re-validated);
/// a `sent` row is never overwritten. Runs in one transaction.
pub fn add_mails(c: &mut Connection, inst: &MailInstance, payload: &Value) -> Result<Value> {
    let (rows, invalid) = import_payload(inst, payload, None);
    let tx = c.transaction()?;
    let (mut imported, mut updated, mut skipped) = (0, 0, 0);
    let mut results = vec![];
    for p in rows {
        let mut r = p.row;
        if p.errors.is_empty() {
            map_template_slots(&tx, &mut r)?;
        }
        let exists: Option<String> = tx.query_row("SELECT state FROM mail_queue WHERE id = ?", [&r.id], |x| x.get(0)).optional()?;
        if exists.as_deref() == Some("sent") {
            skipped += 1;
            results.push(json!({"id": r.id, "state": "sent", "errors": [], "note": "already sent - not overwritten"}));
            continue;
        }
        let mut errs = p.errors;
        if errs.is_empty() {
            errs = validate_mail(&tx, inst, &r);
        }
        let state = if errs.is_empty() { "ready" } else { "error" };
        let a = (
            &r.to_email,
            &r.cc,
            &r.bcc,
            &r.name,
            &r.subject,
            &r.body,
            &r.template,
            serde_json::to_string(&r.placeholders)?,
            &r.r#ref,
            &r.identity,
            serde_json::to_string(&r.attachments)?,
            (!r.reply.is_empty()).then(|| serde_json::to_string(&r.reply).unwrap()),
        );
        let errs_js = serde_json::to_string(&errs)?;
        if exists.is_some() {
            tx.execute(
                "UPDATE mail_queue SET to_email=?2, cc=?3, bcc=?4, name=?5, subject=?6, body=?7, template=?8, placeholders=?9, ref=?10,
                        identity=?11, attachments=?12, reply=?13, state=?14, errors=?15, note=NULL WHERE id=?1",
                params![r.id, a.0, a.1, a.2, a.3, a.4, a.5, a.6, a.7, a.8, a.9, a.10, a.11, state, errs_js],
            )?;
            updated += 1;
            results.push(json!({"id": r.id, "state": state, "errors": errs, "note": "updated"}));
        } else {
            tx.execute(
                "INSERT INTO mail_queue (id, to_email, cc, bcc, name, subject, body, template, placeholders, ref, identity, attachments, reply, state, errors, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![r.id, a.0, a.1, a.2, a.3, a.4, a.5, a.6, a.7, a.8, a.9, a.10, a.11, state, errs_js, now()],
            )?;
            imported += 1;
            results.push(json!({"id": r.id, "state": state, "errors": errs}));
        }
    }
    let st = stats(&tx)?;
    tx.commit()?;
    Ok(json!({"imported": imported, "updated": updated, "skipped_duplicates": skipped, "invalid": invalid, "rows": results, "stats": st}))
}

/// Row action `update`: merge the given fields into the row and route it back through the importer.
pub fn update_row(c: &mut Connection, inst: &MailInstance, id: &str, fields: &Value) -> Result<QueueRow> {
    let m = get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
    anyhow::ensure!(m.state != "sent", "this mail is already sent - cannot edit a sent row");
    // an existing row keeps the template it rendered with (no identity default re-applied on edit)
    let mut merged = json!({"id": id, "to": m.to_email, "cc": m.cc, "bcc": m.bcc, "name": m.name, "subject": m.subject, "body": m.body,
        "template": m.template.clone().unwrap_or_else(|| DEFAULT_TEMPLATE.into()), "ref": m.r#ref, "identity": m.identity, "placeholders": m.placeholders,
        "attachments": m.attachments.iter().map(|a| json!({"path": a.path, "filename": a.filename})).collect::<Vec<_>>()});
    for (k, v) in serde_json::to_value(&m.reply)?.as_object().cloned().unwrap_or_default() {
        merged[k] = v;
    }
    if let Some(o) = fields.as_object() {
        // a top-level subject/body edit of a row whose text sits in the template slot replaces that slot value
        if !o.contains_key("placeholders") {
            for k in ["subject", "body"] {
                if o.get(k).is_some_and(|v| !v.is_null())
                    && let Some(ph) = merged["placeholders"].as_object_mut()
                {
                    ph.remove(k);
                }
            }
        }
        for k in ["to", "cc", "bcc", "name", "subject", "body", "template", "ref", "identity", "placeholders", "attachments"] {
            if let Some(v) = o.get(k) {
                if k == "placeholders" && !(v.is_object() || v.is_null()) {
                    bail!("placeholders must be an object");
                }
                merged[k] = v.clone();
            }
        }
    }
    let out = add_mails(c, inst, &json!({"mails": [merged]}))?;
    if let Some(inv) = out["invalid"].as_array().and_then(|a| a.first()) {
        bail!("{}", inv["error"].as_str().unwrap_or("invalid"));
    }
    get_mail(c, id)?.ok_or_else(|| anyhow!("row vanished"))
}

/// Row action `ready`: re-arm after a fix (never a sent row; must validate clean).
pub fn rearm(c: &Connection, inst: &MailInstance, id: &str) -> Result<()> {
    let m = get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
    anyhow::ensure!(m.state != "sent", "this mail is already sent - cannot re-arm a sent row");
    let e = validate_mail(c, inst, &m);
    anyhow::ensure!(e.is_empty(), "still not sendable: {}", e.join("; "));
    set_state(c, id, "ready", None, None, Some(&[]))?;
    Ok(())
}

/// Row action `error`: block by hand (never a sent row).
pub fn block(c: &Connection, id: &str) -> Result<()> {
    let m = get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
    anyhow::ensure!(m.state != "sent", "this mail is already sent - cannot relabel a sent row");
    set_state(c, id, "error", Some("blocked manually"), None, None)?;
    Ok(())
}

/// Sample values for a template's custom tokens (`[token]`), for a template test without a row.
pub fn sample_placeholders(c: &Connection, template: &str) -> Result<BTreeMap<String, String>> {
    let Some(t) = get_template(c, KIND_CUSTOM, template)? else { return Ok(BTreeMap::new()) };
    Ok(render::template_tokens(&t.text).into_iter().filter(|k| !render::RESERVED.contains(&k.as_str()) && k != "logo").map(|k| (k.clone(), format!("[{k}]"))).collect())
}

// ── the send ledger (mail_send) ─────────────────────────────────────────────────────────────────

/// Claim the right to send (status `pending`) BEFORE the transport call. `None` = this (recipient, kind, ref)
/// was claimed before — the anti-duplicate gate. A crash between claim and send costs one missing mail; the
/// reverse would cost a second mail to a real person.
#[allow(clippy::too_many_arguments)]
pub fn ledger_claim(c: &Connection, recipient_key: &str, recipient_name: Option<&str>, kind: &str, r#ref: &str, identity: &str, to: &str, subject: &str) -> Result<Option<i64>> {
    match c.execute(
        "INSERT INTO mail_send (recipient_key, recipient_name, kind, ref, identity, status, to_email, subject, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7, ?8)",
        params![recipient_key, recipient_name, kind, r#ref, identity, to, subject, now()],
    ) {
        Ok(_) => Ok(Some(c.last_insert_rowid())),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn ledger_sent(c: &Connection, send_id: i64, resend_id: &str) -> Result<()> {
    c.execute("UPDATE mail_send SET status = 'sent', resend_id = ?2, sent_at = ?3 WHERE id = ?1", params![send_id, resend_id, now()])?;
    Ok(())
}

pub fn ledger_failed(c: &Connection, send_id: i64, error: &str) -> Result<()> {
    let e: String = error.chars().take(500).collect();
    c.execute("UPDATE mail_send SET status = 'failed', error = ?2 WHERE id = ?1", params![send_id, e])?;
    Ok(())
}

/// Note on a still-pending claim (ambiguous outcome) — status stays `pending`.
pub fn ledger_note(c: &Connection, send_id: i64, error: &str) -> Result<()> {
    let e: String = error.chars().take(500).collect();
    c.execute("UPDATE mail_send SET error = ?2 WHERE id = ?1 AND status = 'pending'", params![send_id, e])?;
    Ok(())
}

/// (status, resend_id) of the ledger row for one key.
pub fn ledger_row(c: &Connection, recipient_key: &str, kind: &str, r#ref: &str) -> Result<Option<(String, Option<String>)>> {
    Ok(c.query_row("SELECT status, resend_id FROM mail_send WHERE recipient_key = ? AND kind = ? AND ref = ?", [recipient_key, kind, r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
}

// ── run lock + settings ─────────────────────────────────────────────────────────────────────────

fn ts_secs(ts: &str) -> Option<i64> {
    // `YYYY-MM-DDTHH:MM:SS` local; compare as naive seconds (both sides come from tower_core::now()).
    let d = ts.get(0..19)?;
    let p = |a: usize, b: usize| d.get(a..b)?.parse::<i64>().ok();
    let (y, mo, da, h, mi, s) = (p(0, 4)?, p(5, 7)?, p(8, 10)?, p(11, 13)?, p(14, 16)?, p(17, 19)?);
    // days from civil (Howard Hinnant)
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + s)
}

/// Take the run lock of `kind` (false = a live run holds it; a lock older than 20 min is stale and taken over).
pub fn run_acquire(c: &Connection, kind: &str, run_id: &str) -> Result<bool> {
    let cur: Option<(i64, Option<String>)> = c.query_row("SELECT running, started_at FROM mail_run WHERE kind = ?", [kind], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if let Some((1, Some(st))) = &cur {
        let age = ts_secs(&now()).zip(ts_secs(st)).map(|(a, b)| a - b).unwrap_or(i64::MAX);
        if age < LOCK_STALE_S {
            return Ok(false);
        }
    }
    c.execute(
        "INSERT INTO mail_run (kind, running, run_id, started_at) VALUES (?1, 1, ?2, ?3)
         ON CONFLICT(kind) DO UPDATE SET running = 1, run_id = excluded.run_id, started_at = excluded.started_at",
        params![kind, run_id, now()],
    )?;
    Ok(true)
}

/// Release the lock and store the run's result.
pub fn run_finish(c: &Connection, kind: &str, run_id: &str, result: &Value) -> Result<()> {
    c.execute("UPDATE mail_run SET running = 0, finished_at = ?3, result = ?4 WHERE kind = ?1 AND run_id = ?2", params![kind, run_id, now(), result.to_string()])?;
    Ok(())
}

/// `{running, started_at, finished_at, last}` of one run kind.
pub fn run_status(c: &Connection, kind: &str) -> Result<Value> {
    let r: Option<(i64, Option<String>, Option<String>, Option<String>)> =
        c.query_row("SELECT running, started_at, finished_at, result FROM mail_run WHERE kind = ?", [kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
    Ok(match r {
        None => json!({"running": false, "last": null}),
        Some((run, st, fin, res)) => {
            let stale = run == 1 && st.as_deref().and_then(ts_secs).zip(ts_secs(&now())).map(|(b, a)| a - b >= LOCK_STALE_S).unwrap_or(true);
            json!({"running": run == 1 && !stale, "started_at": st, "finished_at": fin, "last": res.and_then(|s| serde_json::from_str::<Value>(&s).ok())})
        }
    })
}

pub fn setting_get(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT value FROM mail_setting WHERE key = ?", [key], |r| r.get(0)).optional()?)
}

pub fn setting_set(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO mail_setting (key, value, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![key, value, now()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn import(t: &testutil::TempDb, inst: &MailInstance, p: Value) -> Value {
        t.db.write(|c| add_mails(c, inst, &p)).unwrap()
    }

    #[test]
    fn import_validates_and_unresolved_token_is_error() {
        let t = testutil::db();
        let z = testutil::zeitwerk();
        let out = import(&t, &z, json!({"template": "default", "mails": [
            {"id": "ok-1", "name": "Anna Müller", "to": "anna@example.com", "placeholders": {"gutschein": "ZW-1"}},
            {"id": "miss-1", "name": "Bernd", "to": "bernd@example.com"},
            {"id": "bad-to", "to": "x@y.de\r\nBcc: evil@z.de", "placeholders": {"gutschein": "1"}},
            {"id": "bad id!", "to": "a@b.de"},
            {"id": "res-1", "to": "a@b.de", "placeholders": {"first_name": "X", "gutschein": "1"}},
            {"id": "foreign", "to": "a@b.de", "identity": "quintlabs", "placeholders": {"gutschein": "1"}},
            {"id": "inj", "to": "a@b.de", "subject": "Hi {x}", "placeholders": {"x": "a\nBcc: e@v.il", "gutschein": "1"}},
            "not an object"
        ]}));
        let st = |id: &str| t.db.read(|c| get_mail(c, id)).unwrap().map(|m| (m.state, m.errors));
        assert_eq!(st("ok-1").unwrap().0, "ready");
        let (s, e) = st("miss-1").unwrap();
        assert_eq!(s, "error");
        assert_eq!(e, vec!["unresolved placeholder: {gutschein}".to_string()]);
        assert!(st("bad-to").unwrap().1[0].starts_with("to: invalid address"));
        assert!(st("res-1").unwrap().1[0].contains("reserved"));
        assert!(st("foreign").unwrap().1[0].contains("not sent from this instance"));
        assert!(st("inj").unwrap().1.iter().any(|e| e.contains("header injection")));
        assert_eq!(out["imported"], 6);
        assert_eq!(out["invalid"].as_array().unwrap().len(), 2); // bad id + non-object
        assert!(st("bad id!").is_none());
    }

    #[test]
    fn reimport_updates_ready_and_error_never_sent() {
        let t = testutil::db();
        let z = testutil::zeitwerk();
        import(&t, &z, json!([{"id": "a", "to": "a@b.de"}, {"id": "b", "to": "b@b.de", "placeholders": {"gutschein": "1"}}, {"id": "c", "to": "c@b.de", "placeholders": {"gutschein": "1"}}]));
        assert_eq!(t.db.read(|c| get_mail(c, "a")).unwrap().unwrap().state, "error");
        t.db.write(|c| set_state(c, "c", "sent", None, Some("re_1"), None)).unwrap();
        let out = import(&t, &z, json!([
            {"id": "a", "to": "a@b.de", "placeholders": {"gutschein": "fixed"}},
            {"id": "b", "to": "b2@b.de", "placeholders": {"gutschein": "2"}},
            {"id": "c", "to": "other@b.de", "placeholders": {"gutschein": "9"}}]));
        assert_eq!((out["updated"].as_i64(), out["skipped_duplicates"].as_i64()), (Some(2), Some(1)));
        let g = |id: &str| t.db.read(|c| get_mail(c, id)).unwrap().unwrap();
        assert_eq!(g("a").state, "ready");
        assert_eq!(g("b").to_email, "b2@b.de");
        let c = g("c");
        assert_eq!((c.state.as_str(), c.to_email.as_str(), c.placeholders["gutschein"].as_str()), ("sent", "c@b.de", "1"));
        // row actions refuse a sent row
        assert!(t.db.write(|c| update_row(c, &z, "c", &json!({"to": "x@y.de"}))).unwrap_err().to_string().contains("already sent"));
        assert!(t.db.write(|c| rearm(c, &z, "c")).is_err());
        assert!(t.db.write(|c| block(c, "c")).is_err());
    }

    #[test]
    fn digest_changes_on_any_recipient_content_or_attachment_edit() {
        let t = testutil::db();
        let z = testutil::zeitwerk();
        let f = t.dir.join("offer.pdf");
        std::fs::write(&f, b"v1").unwrap();
        import(&t, &z, json!([{"id": "d", "name": "Anna", "to": "a@b.de", "placeholders": {"gutschein": "1"}, "attachments": [f.to_string_lossy()]}]));
        let dg = |t: &testutil::TempDb| t.db.read(|c| render_digest(c, &z, &get_mail(c, "d")?.unwrap())).unwrap();
        let base = dg(&t);
        assert_eq!(base, dg(&t), "stable");
        let mut seen = vec![base.clone()];
        let mut check = |label: &str, t: &testutil::TempDb| {
            let d = dg(t);
            assert!(!seen.contains(&d), "digest unchanged after {label}");
            seen.push(d);
        };
        for (label, edit) in [
            ("to", json!({"to": "a2@b.de"})),
            ("cc", json!({"cc": "c@b.de"})),
            ("bcc", json!({"bcc": "d@b.de"})),
            ("placeholder", json!({"placeholders": {"gutschein": "2"}})),
            ("name", json!({"name": "Bernd"})),
            ("subject", json!({"subject": "Neu"})),
            ("identity", json!({"identity": "support"})),
        ] {
            t.db.write(|c| update_row(c, &z, "d", &edit)).unwrap();
            check(label, &t);
        }
        std::fs::write(&f, b"v2 changed bytes").unwrap();
        check("attachment bytes", &t);
        t.db.write(|c| save_template(c, KIND_CUSTOM, "default", "Subject: x\nAnders {first_name}")).unwrap();
        t.db.write(|c| update_row(c, &z, "d", &json!({"subject": null}))).unwrap();
        check("template", &t);
    }

    #[test]
    fn attachments_missing_or_too_many_are_errors() {
        let t = testutil::db();
        let z = testutil::zeitwerk();
        import(&t, &z, json!([
            {"id": "m", "to": "a@b.de", "placeholders": {"gutschein": "1"}, "attachments": ["C:/Users/x/missing.pdf"]},
            {"id": "n", "to": "a@b.de", "placeholders": {"gutschein": "1"}, "attachments": ["a", "b", "c", "d", "e", "f"]},
            {"id": "o", "to": "a@b.de", "placeholders": {"gutschein": "1"}, "attachments": [t.dir.to_string_lossy()]}]));
        let e = |id: &str| t.db.read(|c| get_mail(c, id)).unwrap().unwrap().errors;
        assert!(e("m")[0].contains("attachment not found"));
        assert!(e("n")[0].contains("too many attachments"));
        assert!(e("o")[0].contains("not a file"));
    }

    #[test]
    fn template_save_keeps_prev_text() {
        let t = testutil::db();
        t.db.write(|c| save_template(c, KIND_CUSTOM, "quintlabs", "Subject: A\nBody A")).unwrap();
        t.db.write(|c| save_template(c, KIND_CUSTOM, "quintlabs", "Subject: B\nBody B")).unwrap();
        let tp = t.db.read(|c| get_template(c, KIND_CUSTOM, "quintlabs")).unwrap().unwrap();
        assert_eq!((tp.text.as_str(), tp.prev_text.as_deref()), ("Subject: B\nBody B", Some("Subject: A\nBody A")));
        assert!(t.db.write(|c| save_template(c, KIND_CUSTOM, "x", "no subject\nbody")).is_err());
        assert!(t.db.write(|c| save_template(c, KIND_CUSTOM, "bad name", "Subject: a\nb")).is_err());
    }

    const ZW_TPL: &str = "Subject: {subject}\n\n{body}\n\n{logo}\n\nSuarezstr. 61\n14057 Berlin\n\n0172 52 52 531\nmail@zeitwerk-home.de\nhttps://zeitwerk-home.de/\n";

    /// An instance like the hosts': zeitwerk + support default to template `zeitwerk`.
    fn host_like(t: &testutil::TempDb) -> MailInstance {
        t.db.write(|c| save_template(c, KIND_CUSTOM, "zeitwerk", ZW_TPL)).unwrap();
        t.db.write(|c| save_template(c, KIND_CUSTOM, "quintlabs", "Subject: {subject}\n\n{body}\n")).unwrap();
        testutil::zeitwerk().with_default_template("zeitwerk", "zeitwerk").with_default_template("support", "zeitwerk")
    }

    #[test]
    fn signature_guard_refuses_a_pasted_block_not_an_address() {
        let t = testutil::db();
        let z = host_like(&t);
        let pamono = "Hallo,\n\nbitte stellen Sie die Rechnungsadresse um auf:\n\nArtur Drozd Einzelunternehmen\nSuarezstraße 61\n14057 Berlin\n\nViele Grüße\nPhilip Drozd";
        let pasted = "Danke!\n\nViele Grüße\nPhilip Drozd\n\nSuarezstr. 61\n14057 Berlin\n\n0172 52 52 531\nmail@zeitwerk-home.de";
        let out = import(&t, &z, json!({"mails": [
            {"id": "pamono", "to": "a@b.de", "subject": "Rechnungsadresse", "body": pamono},
            {"id": "pasted", "to": "a@b.de", "subject": "S", "body": pasted},
            {"id": "logo", "to": "a@b.de", "subject": "S", "body": "Grüße\n\n{logo}"},
            {"id": "both", "to": "a@b.de", "subject": "S", "body": "B", "placeholders": {"subject": "S2"}},
            {"id": "ph-pasted", "to": "a@b.de", "placeholders": {"subject": "S", "body": pasted}}
        ]}));
        let g = |id: &str| t.db.read(|c| get_mail(c, id)).unwrap().unwrap();
        // (a) Pamono billing address in the body → ready, signature rendered once
        let a = g("pamono");
        assert_eq!((a.state.as_str(), a.errors.len()), ("ready", 0), "{:?}", a.errors);
        let r = t.db.read(|c| render_row(c, &z, &a)).unwrap();
        assert_eq!(r.subject, "Rechnungsadresse");
        assert_eq!(r.text.matches("0172 52 52 531").count(), 1);
        assert!(r.text.contains("Suarezstraße 61\n14057 Berlin\n\nViele Grüße\nPhilip Drozd"), "{}", r.text);
        // (b) pasted signature block → error with the stated text
        assert_eq!(g("pasted").state, "error");
        assert_eq!(g("pasted").errors, vec!["body repeats the signature (Suarezstr. 61), end the body at the sign-off".to_string()]);
        assert_eq!(g("ph-pasted").state, "error", "the old placeholders form is checked too");
        // (c) {logo} in the body → error
        assert!(g("logo").errors[0].starts_with("body repeats the signature ({logo})"), "{:?}", g("logo").errors);
        // both forms at once → error
        assert!(g("both").errors[0].contains("set subject/body once"), "{:?}", g("both").errors);
        assert_eq!(out["imported"], 5);
        // preview/send share the check: a later template edit that makes the body a duplicate is caught there
        assert!(t.db.read(|c| Ok(validate_mail(c, &z, &g("pamono")))).unwrap().is_empty());
    }

    #[test]
    fn template_defaults_from_the_identity() {
        let t = testutil::db();
        let z = host_like(&t);
        let p = MailInstance::private().with_default_template("quintlabs", "quintlabs");
        import(&t, &z, json!({"mails": [
            {"id": "z1", "to": "a@b.de", "subject": "Hallo", "body": "Text"},
            {"id": "s1", "to": "a@b.de", "identity": "support", "subject": "Hallo", "body": "Text"},
            {"id": "x1", "to": "a@b.de", "template": "default", "placeholders": {"gutschein": "1"}}
        ]}));
        import(&t, &p, json!({"mails": [{"id": "q1", "to": "a@b.de", "subject": "Hello", "body": "Text\n\nBest regards\nPhilip"}]}));
        let g = |id: &str| t.db.read(|c| get_mail(c, id)).unwrap().unwrap();
        // (d) no template + identity zeitwerk (default and explicit support) → template `zeitwerk`
        assert_eq!((g("z1").template.as_deref(), g("z1").state.as_str()), (Some("zeitwerk"), "ready"));
        assert_eq!(g("z1").placeholders.get("body").map(String::as_str), Some("Text"));
        assert_eq!(g("s1").template.as_deref(), Some("zeitwerk"));
        assert_eq!(g("x1").template.as_deref(), Some("default"), "an explicit template wins");
        // (e) quintlabs identity → `quintlabs`, no Zeitwerk signature
        let q = g("q1");
        assert_eq!((q.template.as_deref(), q.state.as_str()), (Some("quintlabs"), "ready"));
        let r = t.db.read(|c| render_row(c, &p, &q)).unwrap();
        assert_eq!(r.text, "Text\n\nBest regards\nPhilip");
        // a batch template still wins over the identity default; no default set → unchanged (`default` at render)
        import(&t, &z, json!({"template": "default", "mails": [{"id": "b1", "to": "a@b.de", "placeholders": {"gutschein": "1"}}]}));
        assert_eq!(g("b1").template.as_deref(), Some("default"));
        import(&t, &testutil::zeitwerk(), json!([{"id": "n1", "to": "a@b.de", "placeholders": {"gutschein": "1"}}]));
        assert_eq!((g("n1").template, g("n1").state.as_str()), (None, "ready"));
        // an edit of the body keeps the template and re-checks the guard
        t.db.write(|c| update_row(c, &z, "z1", &json!({"body": "Neu\n\n0172 52 52 531\nmail@zeitwerk-home.de"}))).unwrap();
        assert_eq!((g("z1").template.as_deref(), g("z1").state.as_str()), (Some("zeitwerk"), "error"));
        t.db.write(|c| update_row(c, &z, "z1", &json!({"body": "Neu"}))).unwrap();
        assert_eq!((g("z1").state.as_str(), g("z1").placeholders.get("body").map(String::as_str)), ("ready", Some("Neu")));
    }

    #[test]
    fn digest_of_an_existing_placeholders_row_is_unchanged() {
        // (f) the wrapper's old form (template + placeholders {subject, body}) renders and digests exactly as the
        // new top-level form, so rows queued before the change keep their approval digest
        let t = testutil::db();
        let z = host_like(&t);
        import(&t, &z, json!({"mails": [
            {"id": "old", "to": "a@b.de", "template": "zeitwerk", "identity": "zeitwerk", "placeholders": {"subject": "Hallo", "body": "Text"}},
        ]}));
        let row = t.db.read(|c| get_mail(c, "old")).unwrap().unwrap();
        let before = t.db.read(|c| render_digest(c, &z, &row)).unwrap();
        // the same row through the new path (top-level subject/body, template from the identity)
        let mut new_form = row.clone();
        new_form.placeholders.clear();
        new_form.subject = Some("Hallo".into());
        new_form.body = Some("Text".into());
        new_form.template = z.identity(None).unwrap().default_template.clone();
        t.db.read(|c| map_template_slots(c, &mut new_form)).unwrap();
        assert_eq!(new_form.placeholders, row.placeholders);
        assert_eq!(t.db.read(|c| render_digest(c, &z, &new_form)).unwrap(), before);
        // a row with a whole-body override against the signature template keeps its meaning (no slot fill at render)
        let mut ov = row.clone();
        ov.placeholders.clear();
        ov.subject = Some("S".into());
        ov.body = Some("Ganzer Text\n\n{logo}\n\nGruß".into());
        assert!(t.db.read(|c| Ok(validate_mail(c, &z, &ov))).unwrap().is_empty(), "an override body may carry its own {{logo}}");
    }

    #[test]
    fn claim_is_unique_per_recipient_kind_ref() {
        let t = testutil::db();
        let a = t.db.write(|c| ledger_claim(c, "custom:x", None, "custom", "x", "zeitwerk", "a@b.de", "S")).unwrap();
        assert!(a.is_some());
        assert_eq!(t.db.write(|c| ledger_claim(c, "custom:x", None, "custom", "x", "zeitwerk", "a@b.de", "S")).unwrap(), None);
        assert!(t.db.write(|c| ledger_claim(c, "custom:x", None, "followup", "x", "zeitwerk", "a@b.de", "S")).unwrap().is_some());
    }

    #[test]
    fn run_lock_blocks_second_run_and_releases() {
        let t = testutil::db();
        assert!(t.db.write(|c| run_acquire(c, "custom", "r1")).unwrap());
        assert!(!t.db.write(|c| run_acquire(c, "custom", "r2")).unwrap());
        assert_eq!(t.db.read(|c| run_status(c, "custom")).unwrap()["running"], true);
        t.db.write(|c| run_finish(c, "custom", "r1", &json!({"sent": 1}))).unwrap();
        let s = t.db.read(|c| run_status(c, "custom")).unwrap();
        assert_eq!((s["running"].as_bool(), s["last"]["sent"].as_i64()), (Some(false), Some(1)));
        // stale lock (older than 20 min) is taken over
        t.db.write(|c| Ok(c.execute("UPDATE mail_run SET running = 1, started_at = '2020-01-01T00:00:00'", [])?)).unwrap();
        assert!(t.db.write(|c| run_acquire(c, "custom", "r3")).unwrap());
        assert_eq!(ts_secs("1970-01-02T00:00:01"), Some(86_401));
    }
}
