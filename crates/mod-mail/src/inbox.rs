//! Inbound mail (ADR 0035): a read-only IMAP sync of the one mailbox (`support@zeitwerk-home.de`, folders `INBOX`
//! and `Sent Items`) into `mail_inbox`, and the queries behind the MCP read tools.
//!
//! - [`parse`] turns a raw RFC 5322 message into a [`Parsed`] row: headers, plain body, attachment manifest, the
//!   account tag ([`classify`], port of `mail_accounts.py`) and — for a forward — the real sender
//!   ([`extract_forward`], port of `mail.py::_extract_forward`).
//! - [`sync`] / [`sync_live`]: `EXAMINE` each folder, `UID FETCH <last+1>:* (BODY.PEEK[])` in chunks, insert
//!   idempotently (UNIQUE mailbox+uidvalidity+uid), refresh the read flags (`UID FETCH 1:* (UID FLAGS)`).
//!   The raw `.eml` goes to tower-files. Never writes to the mailbox (see [`crate::imap`]).
//! - [`list`], [`read`], [`brief`]: the tools' queries. They read the DB only.
//!
//! The credential comes from himalaya's config (`imap.sasl.plain.password.raw` of the default account) at sync
//! time; it is never stored, logged or returned.

use crate::imap::{self, Client};
use anyhow::{Context, Result, anyhow, bail};
use mail_parser::{MessageParser, PartKind};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tower_core::Db;

/// Env flag that starts the 5-minute background sync in the server (`1` / `on`). Off by default.
pub const SYNC_ENV: &str = "MAIL_INBOX_SYNC";
/// Override of the himalaya config path (tests, another host).
pub const HIMALAYA_CONFIG_ENV: &str = "MAIL_INBOX_HIMALAYA_CONFIG";
/// The folders the sync copies.
pub const MAILBOXES: &[&str] = &["INBOX", "Sent Items"];
/// Messages fetched per `UID FETCH`.
const CHUNK: usize = 25;
/// Messages per sync run (a first sync of a big folder continues on the next run).
pub const MAX_PER_RUN: usize = 600;
/// Run-lock kind in `mail_run`.
pub const RUN_KIND: &str = "inbox_sync";

/// `mail.py` brief knobs (ported as-is).
pub const BRIEF_BUDGET: usize = 30_000;
pub const BODY_STEPS: &[usize] = &[3000, 2000, 1500, 1200, 1000, 800];
pub const DEFAULT_DAYS: i64 = 7;

/// Is the background sync switched on in this process?
pub fn sync_enabled() -> bool {
    std::env::var(SYNC_ENV).map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")).unwrap_or(false)
}

// ── accounts (port of shared/mail_accounts.py) ──────────────────────────────────────────────────────────────────

/// One of Philip's mail accounts (sensors.json `mail.accounts` shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub forwarders: Vec<String>,
}

/// The account map, in rule order (zeitwerk first = the default).
pub type Accounts = Vec<(String, Account)>;

pub const DEFAULT_ACCOUNT: &str = "zeitwerk";

/// Compiled-in defaults = `sensors.json mail.accounts` as of 2026-11-30. `mail_setting inbox_accounts` (JSON object,
/// same shape) overrides them.
pub fn default_accounts() -> Accounts {
    let a = |label: &str, addresses: &[&str], forwarders: &[&str]| Account { label: label.into(), addresses: addresses.iter().map(|s| s.to_string()).collect(), forwarders: forwarders.iter().map(|s| s.to_string()).collect() };
    vec![
        ("zeitwerk".into(), a("Zeitwerk", &["support@zeitwerk-home.de", "mail@zeitwerk-home.de", "philip@zeitwerk-home.de"], &["mail@zeitwerk-home.de"])),
        ("quintlabs".into(), a("Quintlabs", &["pdrozd@quintlabs.com", "client@quintlabs.com", "junto@quintlabs.com", "support@quintlabs.com"], &["pdrozd@quintlabs.com", "client@quintlabs.com", "junto@quintlabs.com", "support@quintlabs.com"])),
        ("private".into(), a("Private", &["me@philipdrozd.com", "signup@philipdrozd.com"], &["me@philipdrozd.com", "signup@philipdrozd.com"])),
    ]
}

/// The instance's account map: the `inbox_accounts` setting when present and valid, else the defaults.
pub fn accounts(c: &Connection) -> Result<Accounts> {
    if let Some(s) = crate::store::setting_get(c, "inbox_accounts")? {
        let v: serde_json::Map<String, Value> = serde_json::from_str(&s).context("mail_setting inbox_accounts is not a JSON object")?;
        let mut out: Accounts = Vec::new();
        for (k, spec) in v {
            if k.starts_with('_') || !spec.is_object() {
                continue;
            }
            out.push((k, serde_json::from_value(spec)?));
        }
        // the default account leads (rule 3 falls back to it)
        out.sort_by_key(|(k, _)| k != DEFAULT_ACCOUNT);
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Ok(default_accounts())
}

pub fn account_label(accts: &Accounts, key: &str) -> String {
    accts.iter().find(|(k, _)| k == key).map(|(_, a)| a.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| {
        let mut c = key.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    })
}

static ADDR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\w.+-]+@[\w.-]+").unwrap());

/// `_norm`: the first address in `s`, lower case ("" when none).
pub fn norm(s: &str) -> String {
    ADDR.find(s).map(|m| m.as_str().to_lowercase()).unwrap_or_default()
}

/// Every address in `s`.
pub fn all_addrs(s: &str) -> Vec<String> {
    ADDR.find_iter(s).map(|m| m.as_str().to_string()).collect()
}

pub fn is_forwarder(accts: &Accounts, addr: &str) -> bool {
    let f = norm(addr);
    !f.is_empty() && accts.iter().any(|(_, a)| a.forwarders.iter().any(|x| x.eq_ignore_ascii_case(&f)))
}

/// `classify(frm, recipients)`: (1) envelope From is an account's forwarder → that account; (2) a recipient is
/// one of a non-default account's addresses → that account; (3) else the default (zeitwerk).
pub fn classify(accts: &Accounts, from: &str, recipients: &[String]) -> String {
    let f = norm(from);
    if !f.is_empty() {
        for (k, a) in accts {
            if a.forwarders.iter().any(|x| x.eq_ignore_ascii_case(&f)) {
                return k.clone();
            }
        }
    }
    let rcpt: Vec<String> = recipients.iter().map(|r| norm(r)).filter(|r| !r.is_empty()).collect();
    for (k, a) in accts {
        if k != DEFAULT_ACCOUNT && a.addresses.iter().any(|x| rcpt.iter().any(|r| r.eq_ignore_ascii_case(x))) {
            return k.clone();
        }
    }
    DEFAULT_ACCOUNT.to_string()
}

// ── forward unwrapping (port of mail.py::_extract_forward) ──────────────────────────────────────────────────────

static DE_VON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*Von:\s*(\S.*)$").unwrap());
static DE_BETREFF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*Betreff:\s*(\S.*)$").unwrap());
static EN_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)forwarded message").unwrap());
static EN_FROM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*From:\s*(\S.*)$").unwrap());
static EN_SUBJECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*Subject:\s*(\S.*)$").unwrap());

/// Python's `str.splitlines()` boundaries.
fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0;
    while i < b.len() {
        let (pos, ch) = b[i];
        let is_break = matches!(ch, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if is_break {
            out.push(&s[start..pos]);
            let mut next = pos + ch.len_utf8();
            if ch == '\r' && i + 1 < b.len() && b[i + 1].1 == '\n' {
                next += 1;
                i += 1;
            }
            start = next;
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// (real sender, real subject) from a forward block, or (None, None). German block (Apple Mail: `Von:` anywhere,
/// `Betreff:` within the next 11 lines) first; the English one only after a `forwarded message` line.
pub fn extract_forward(body: &str) -> (Option<String>, Option<String>) {
    let lines: Vec<&str> = py_splitlines(body).into_iter().map(|l| l.trim_end()).collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some(m) = DE_VON.captures(line) {
            let sender = m[1].trim().to_string();
            let subject = lines.iter().skip(i + 1).take(11).find_map(|n| DE_BETREFF.captures(n).map(|c| c[1].trim().to_string()));
            return (Some(sender), subject);
        }
    }
    for (i, line) in lines.iter().enumerate() {
        if EN_MARK.is_match(line) {
            let (mut sender, mut subject) = (None, None);
            for n in lines.iter().skip(i + 1).take(15) {
                if sender.is_none()
                    && let Some(c) = EN_FROM.captures(n)
                {
                    sender = Some(c[1].trim().to_string());
                }
                if subject.is_none()
                    && let Some(c) = EN_SUBJECT.captures(n)
                {
                    subject = Some(c[1].trim().to_string());
                }
            }
            if sender.is_some() || subject.is_some() {
                return (sender, subject);
            }
        }
    }
    (None, None)
}

// ── parsing ─────────────────────────────────────────────────────────────────────────────────────────────────────

/// One attachment of the manifest. `index` = mail-parser part id (stable for the same raw bytes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub index: u32,
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub inline: bool,
}

/// A parsed message, ready for `mail_inbox`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Parsed {
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub refs: Option<String>,
    /// UTC `YYYY-MM-DDTHH:MM:SSZ`, `None` when the Date header is missing/invalid.
    pub date: Option<String>,
    pub from_addr: String,
    pub to_addr: String,
    pub cc_addr: String,
    pub subject: String,
    pub account: String,
    pub is_forward: bool,
    pub real_from: Option<String>,
    pub real_subject: Option<String>,
    pub body_text: String,
    pub attachments: Vec<AttachmentInfo>,
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

fn header_raw(msg: &mail_parser::Message, name: &str) -> Vec<String> {
    msg.root().headers().iter().filter(|h| h.raw_name().eq_ignore_ascii_case(name)).map(|h| unfold(&String::from_utf8_lossy(h.raw_value()))).collect()
}

/// Collapse folded header whitespace to single spaces.
fn unfold(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fmt_addrs(l: Option<mail_parser::AddressList>) -> String {
    let Some(l) = l else { return String::new() };
    l.mailboxes()
        .map(|m| match (m.name().filter(|n| !n.trim().is_empty()), m.address()) {
            (Some(n), Some(a)) => format!("{n} <{a}>"),
            (None, Some(a)) => a.to_string(),
            (Some(n), None) => n.to_string(),
            (None, None) => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `mail.py::_plain_body`: the first text/plain body part, else the first HTML part with tags stripped; CRLF → LF,
/// trimmed.
pub fn plain_body(msg: &mail_parser::Message) -> String {
    let parts: Vec<_> = msg.text_body().collect();
    let pick = parts.iter().find(|p| matches!(p.kind(), PartKind::Text)).or_else(|| parts.iter().find(|p| matches!(p.kind(), PartKind::Html)));
    let Some(p) = pick else { return String::new() };
    let mut t = p.text().map(|c| c.into_owned()).unwrap_or_default();
    if matches!(p.kind(), PartKind::Html) {
        t = TAG.replace_all(&t, "").into_owned();
    }
    t.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

/// Every named attachment part (inline ones included, flagged): Apple Mail sends PDFs `inline` inside
/// multipart/alternative, which `email.iter_attachments()` in Python never sees.
pub fn attachment_manifest(msg: &mail_parser::Message) -> Vec<AttachmentInfo> {
    msg.attachments()
        .filter_map(|p| {
            let name = p.attachment_name()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let mime = p.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")).to_lowercase()).unwrap_or_else(|| "application/octet-stream".into());
            Some(AttachmentInfo { index: p.id(), name, mime, size: p.decoded_len(), inline: p.is_inline() })
        })
        .collect()
}

/// The bytes of attachment `index`.
pub fn attachment_bytes(msg: &mail_parser::Message, index: u32) -> Option<Vec<u8>> {
    msg.part(index).map(|p| p.decoded().into_owned())
}

fn utc(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

/// IMAP INTERNALDATE (`30-Nov-2026 15:10:11 +0000`) → UTC.
pub fn internal_date_utc(s: &str) -> Option<String> {
    chrono::DateTime::parse_from_str(s.trim(), "%d-%b-%Y %H:%M:%S %z").ok().map(|d| utc(d.timestamp()))
}

pub fn now_utc() -> String {
    utc(chrono::Utc::now().timestamp())
}

/// Parse a raw message and tag it with `accts`.
pub fn parse(raw: &[u8], accts: &Accounts) -> Result<Parsed> {
    let msg = MessageParser::default().parse(raw).ok_or_else(|| anyhow!("not an RFC 5322 message"))?;
    let from_raw = header_raw(&msg, "From").into_iter().next().unwrap_or_default();
    let mut rcpt = Vec::new();
    for h in ["To", "Cc", "Delivered-To", "X-Original-To", "X-Envelope-To"] {
        for v in header_raw(&msg, h) {
            rcpt.extend(all_addrs(&v));
        }
    }
    let subject = msg.subject().unwrap_or("").to_string();
    let body = plain_body(&msg);
    let is_forward = subject.to_lowercase().starts_with("fwd:") || is_forwarder(accts, &from_raw);
    let (real_from, real_subject) = if is_forward { extract_forward(&body) } else { (None, None) };
    let ids = |l: Option<mail_parser::TextList>| l.map(|l| l.iter().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
    Ok(Parsed {
        message_id: msg.message_id().map(str::to_string),
        in_reply_to: ids(msg.in_reply_to()),
        refs: ids(msg.references()),
        date: msg.date().filter(|d| d.is_valid()).map(|d| utc(d.to_timestamp())),
        from_addr: { let f = fmt_addrs(msg.from()); if f.is_empty() { from_raw.clone() } else { f } },
        to_addr: fmt_addrs(msg.to()),
        cc_addr: fmt_addrs(msg.cc()),
        account: classify(accts, &from_raw, &rcpt),
        subject,
        is_forward,
        real_from,
        real_subject,
        body_text: body,
        attachments: attachment_manifest(&msg),
    })
}

// ── store ───────────────────────────────────────────────────────────────────────────────────────────────────────

/// Where a folder stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderState {
    pub uidvalidity: Option<u64>,
    pub last_uid: u64,
}

pub fn folder_state(c: &Connection, mailbox: &str) -> Result<FolderState> {
    Ok(c.query_row("SELECT uidvalidity, last_uid FROM mail_inbox_state WHERE mailbox = ?", [mailbox], |r| Ok(FolderState { uidvalidity: r.get::<_, Option<i64>>(0)?.map(|v| v as u64), last_uid: r.get::<_, i64>(1)? as u64 }))
        .optional()?
        .unwrap_or_default())
}

fn set_folder_state(c: &Connection, mailbox: &str, uidvalidity: u64, last_uid: u64) -> Result<()> {
    c.execute(
        "INSERT INTO mail_inbox_state (mailbox, uidvalidity, last_uid, synced_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(mailbox) DO UPDATE SET uidvalidity = excluded.uidvalidity, last_uid = excluded.last_uid, synced_at = excluded.synced_at",
        params![mailbox, uidvalidity as i64, last_uid as i64, now_utc()],
    )?;
    Ok(())
}

/// Insert one fetched message (idempotent). The raw bytes go to tower-files under `data`. Returns the row id when
/// a NEW row was written.
pub fn insert(c: &Connection, data: &Path, accts: &Accounts, mailbox: &str, uidvalidity: u64, f: &imap::Fetched) -> Result<Option<i64>> {
    let exists: bool = c.query_row("SELECT COUNT(*) > 0 FROM mail_inbox WHERE mailbox = ? AND uidvalidity = ? AND uid = ?", params![mailbox, uidvalidity as i64, f.uid as i64], |r| r.get(0))?;
    if exists {
        return Ok(None);
    }
    let p = match parse(&f.raw, accts) {
        Ok(p) => p,
        Err(e) => Parsed { subject: format!("(unparseable message: {e})"), account: DEFAULT_ACCOUNT.into(), ..Default::default() },
    };
    let stored = tower_files::Store::new(data).put_document(c, &f.raw, Some(&format!("mail-{}-{}.eml", mailbox.replace(' ', "_"), f.uid))).ok();
    let date = p.date.clone().or_else(|| f.internal_date.as_deref().and_then(internal_date_utc)).unwrap_or_else(now_utc);
    c.execute(
        "INSERT OR IGNORE INTO mail_inbox (mailbox, uidvalidity, uid, message_id, in_reply_to, refs, date, from_addr, real_from, real_subject, is_forward,
            to_addr, cc_addr, subject, account, body_text, attachments_json, raw_size, raw_sha, flags, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            mailbox, uidvalidity as i64, f.uid as i64, p.message_id, p.in_reply_to, p.refs, date, p.from_addr, p.real_from, p.real_subject, p.is_forward as i64,
            p.to_addr, p.cc_addr, p.subject, p.account, p.body_text, serde_json::to_string(&p.attachments)?, f.size.unwrap_or(f.raw.len() as u64) as i64,
            stored.map(|s| s.sha), f.flags.join(" "), now_utc()
        ],
    )?;
    Ok(Some(c.last_insert_rowid()))
}

// ── sync ────────────────────────────────────────────────────────────────────────────────────────────────────────

/// IMAP account read from himalaya's config. `Debug` never prints the password.
pub struct Creds {
    pub host: String,
    pub port: u16,
    pub user: String,
    pass: String,
}
impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Creds").field("host", &self.host).field("port", &self.port).field("user", &self.user).field("pass", &"***").finish()
    }
}

fn himalaya_config_path() -> PathBuf {
    std::env::var_os(HIMALAYA_CONFIG_ENV).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/julian".into())).join(".config/himalaya/config.toml"))
}

/// A TOML basic (`"…"`, escapes) or literal (`'…'`) string value.
fn toml_str(v: &str) -> Option<String> {
    let v = v.trim();
    if let Some(r) = v.strip_prefix('\'') {
        return r.find('\'').map(|i| r[..i].to_string());
    }
    let r = v.strip_prefix('"')?;
    let mut out = String::new();
    let mut it = r.chars();
    while let Some(ch) = it.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match it.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'u' => {
                    let h: String = it.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// Read the default account's IMAP server, user and password (`imap.sasl.plain.password.raw`) from himalaya's
/// config. Errors name the key, never the value.
pub fn himalaya_creds(text: &str) -> Result<Creds> {
    // sections: [accounts.<name>]; pick the one with `default = true`, else the first
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.starts_with('[') {
            sections.push((l.trim_matches(|c| c == '[' || c == ']').trim().to_string(), Vec::new()));
            continue;
        }
        if let (Some((k, v)), Some(s)) = (l.split_once('='), sections.last_mut()) {
            s.1.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let accts: Vec<_> = sections.iter().filter(|(n, _)| n.starts_with("accounts.")).collect();
    let acct = accts.iter().find(|(_, kv)| kv.iter().any(|(k, v)| k == "default" && v == "true")).or(accts.first()).ok_or_else(|| anyhow!("himalaya config: no [accounts.*] section"))?;
    let get = |key: &str| acct.1.iter().find(|(k, _)| k == key).and_then(|(_, v)| toml_str(v));
    let server = get("imap.server").ok_or_else(|| anyhow!("himalaya config: imap.server missing in [{}]", acct.0))?;
    let hp = server.trim_start_matches("imaps://");
    if hp.starts_with("imap://") {
        bail!("himalaya config: imap.server is not imaps:// (implicit TLS) — refused");
    }
    let (host, port) = hp.split_once(':').map(|(h, p)| (h.to_string(), p.trim_end_matches('/').parse().unwrap_or(993))).unwrap_or((hp.trim_end_matches('/').to_string(), 993));
    let user = get("imap.sasl.plain.username").or_else(|| get("email")).ok_or_else(|| anyhow!("himalaya config: imap.sasl.plain.username missing"))?;
    let pass = get("imap.sasl.plain.password.raw").ok_or_else(|| anyhow!("himalaya config: imap.sasl.plain.password.raw missing (only the raw password source is supported)"))?;
    Ok(Creds { host, port, user, pass })
}

/// Copy new messages of `mailboxes` from an open, logged-in client. Idempotent; at most `max` messages.
pub fn sync_with<S: Read + Write>(db: &Db, data: &Path, client: &mut Client<S>, mailboxes: &[&str], max: usize) -> Result<Value> {
    let accts = db.read(accounts)?;
    let mut per = Vec::new();
    let mut budget = max;
    for &mb in mailboxes {
        let ex = client.examine(mb)?;
        let st = db.read(|c| folder_state(c, mb))?;
        let last = if st.uidvalidity == Some(ex.uidvalidity) { st.last_uid } else { 0 };
        // all UIDs + flags (read-only FETCH of FLAGS): new UIDs to copy, current \Seen state for every row
        let all = if ex.exists == 0 { vec![] } else { client.uid_flags(1)? };
        let new: Vec<u64> = all.iter().map(|(u, _)| *u).filter(|u| *u > last).collect();
        let take: Vec<u64> = new.iter().copied().take(budget).collect();
        let mut added = 0usize;
        let mut max_uid = last;
        for chunk in take.chunks(CHUNK) {
            let fetched = client.fetch_peek(chunk)?;
            let (n, hi) = db.write(|c| {
                let tx = c.transaction()?;
                let mut n = 0;
                for f in &fetched {
                    if insert(&tx, data, &accts, mb, ex.uidvalidity, f)?.is_some() {
                        n += 1;
                    }
                }
                let hi = chunk.iter().copied().max().unwrap_or(0);
                set_folder_state(&tx, mb, ex.uidvalidity, hi.max(last))?;
                tx.commit()?;
                Ok((n, hi))
            })?;
            added += n;
            max_uid = max_uid.max(hi);
        }
        budget -= take.len();
        // refresh the stored flags (informational; drives unread_only)
        let flags_changed = db.write(|c| {
            let tx = c.transaction()?;
            let mut n = 0;
            {
                let mut up = tx.prepare("UPDATE mail_inbox SET flags = ?1 WHERE mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4 AND COALESCE(flags, '') <> ?1")?;
                for (u, fl) in &all {
                    n += up.execute(params![fl.join(" "), mb, ex.uidvalidity as i64, *u as i64])?;
                }
            }
            if take.is_empty() {
                set_folder_state(&tx, mb, ex.uidvalidity, last)?;
            }
            tx.commit()?;
            Ok(n)
        })?;
        let r = json!({"mailbox": mb, "uidvalidity": ex.uidvalidity, "exists": ex.exists, "new_on_server": new.len(), "added": added, "remaining": new.len() - take.len(), "last_uid": max_uid, "flags_updated": flags_changed, "resync": st.uidvalidity.is_some() && st.uidvalidity != Some(ex.uidvalidity)});
        db.write(|c| {
            c.execute("UPDATE mail_inbox_state SET last_result = ?2 WHERE mailbox = ?1", params![mb, r.to_string()])?;
            Ok(())
        })?;
        per.push(r);
    }
    Ok(json!({"mailboxes": per, "added": per.iter().map(|r| r["added"].as_u64().unwrap_or(0)).sum::<u64>(), "remaining": per.iter().map(|r| r["remaining"].as_u64().unwrap_or(0)).sum::<u64>()}))
}

/// The real thing: credential from himalaya's config → TLS → LOGIN → [`sync_with`] → LOGOUT. Guarded by the run
/// lock (one sync at a time per DB, server job and MCP tool alike).
pub fn sync_live(db: &Db, data: &Path) -> Result<Value> {
    let run_id = format!("inbox-{}", chrono::Utc::now().timestamp_millis());
    if !db.write(|c| crate::store::run_acquire(c, RUN_KIND, &run_id))? {
        return Ok(json!({"skipped": "another inbox sync is running"}));
    }
    let r = (|| -> Result<Value> {
        let path = himalaya_config_path();
        let text = std::fs::read_to_string(&path).with_context(|| format!("read himalaya config {}", path.display()))?;
        let cr = himalaya_creds(&text)?;
        let mut cl = imap::connect(&cr.host, cr.port)?;
        cl.login(&cr.user, &cr.pass)?;
        let out = sync_with(db, data, &mut cl, MAILBOXES, MAX_PER_RUN);
        let _ = cl.logout();
        out
    })();
    let res = match &r {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| crate::store::run_finish(c, RUN_KIND, &run_id, &res))?;
    r
}

// ── queries (the MCP read tools) ────────────────────────────────────────────────────────────────────────────────

/// `since`: `7d` · `24h` · `30m` · `YYYY-MM-DD` · an ISO timestamp → UTC `YYYY-MM-DDTHH:MM:SSZ`.
pub fn parse_since(s: &str) -> Result<String> {
    let s = s.trim();
    let rel = |n: &str, unit: i64| -> Result<String> { Ok(utc(chrono::Utc::now().timestamp() - n.trim().parse::<i64>().context("since: bad number")? * unit)) };
    if let Some(n) = s.strip_suffix('d') {
        return rel(n, 86_400);
    }
    if let Some(n) = s.strip_suffix('h') {
        return rel(n, 3600);
    }
    if let Some(n) = s.strip_suffix('m') {
        return rel(n, 60);
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(utc(d.timestamp()));
    }
    if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
        return Ok(utc(d.and_local_timezone(chrono::Local).single().map(|d| d.timestamp()).unwrap_or(d.and_utc().timestamp())));
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let dt = d.and_hms_opt(0, 0, 0).unwrap();
        return Ok(utc(dt.and_local_timezone(chrono::Local).single().map(|d| d.timestamp()).unwrap_or(dt.and_utc().timestamp())));
    }
    bail!("since: use 7d / 24h / 30m / YYYY-MM-DD / an ISO timestamp, not {s:?}")
}

/// A row as the tools see it.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub id: i64,
    pub mailbox: String,
    pub uid: i64,
    pub date: String,
    pub account: String,
    pub from: String,
    pub real_from: Option<String>,
    pub subject: String,
    pub real_subject: Option<String>,
    pub is_forward: bool,
    pub to: String,
    pub cc: String,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub body: String,
    pub attachments: Vec<AttachmentInfo>,
    pub raw_sha: Option<String>,
    pub raw_size: i64,
    pub unread: bool,
}

const ROW_SQL: &str = "SELECT id, mailbox, uid, date, account, from_addr, real_from, subject, real_subject, is_forward, to_addr, cc_addr, message_id, in_reply_to, refs,
    body_text, attachments_json, raw_sha, raw_size, flags FROM mail_inbox";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let flags: Option<String> = r.get(19)?;
    Ok(Row {
        id: r.get(0)?,
        mailbox: r.get(1)?,
        uid: r.get(2)?,
        date: r.get(3)?,
        account: r.get(4)?,
        from: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        real_from: r.get(6)?,
        subject: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        real_subject: r.get(8)?,
        is_forward: r.get::<_, i64>(9)? != 0,
        to: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
        cc: r.get::<_, Option<String>>(11)?.unwrap_or_default(),
        message_id: r.get(12)?,
        in_reply_to: r.get(13)?,
        references: r.get(14)?,
        body: r.get::<_, Option<String>>(15)?.unwrap_or_default(),
        attachments: serde_json::from_str(&r.get::<_, String>(16)?).unwrap_or_default(),
        raw_sha: r.get(17)?,
        raw_size: r.get(18)?,
        unread: !flags.unwrap_or_default().split_whitespace().any(|f| f.eq_ignore_ascii_case("\\Seen")),
    })
}

pub fn get_row(c: &Connection, id: i64) -> Result<Option<Row>> {
    Ok(c.query_row(&format!("{ROW_SQL} WHERE id = ?"), [id], row).optional()?)
}

fn check_account(accts: &Accounts, a: Option<&str>) -> Result<Option<String>> {
    match a.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty() && s != "all") {
        None => Ok(None),
        Some(k) if accts.iter().any(|(x, _)| *x == k) => Ok(Some(k)),
        Some(k) => bail!("account: {k:?} is not one of {} (or all)", accts.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")),
    }
}

/// `mail_inbox`: envelopes newest first.
pub fn list(c: &Connection, a: &Value) -> Result<Value> {
    let accts = accounts(c)?;
    let account = check_account(&accts, a["account"].as_str())?;
    let since = a["since"].as_str().map(parse_since).transpose()?;
    let limit = a["limit"].as_i64().unwrap_or(50).clamp(1, 500);
    let unread_only = a["unread_only"].as_bool().unwrap_or(false);
    let mailbox = a["mailbox"].as_str().unwrap_or("INBOX").to_string();
    let mut sql = format!("{ROW_SQL} WHERE 1=1");
    let mut args: Vec<String> = Vec::new();
    if !mailbox.eq_ignore_ascii_case("all") {
        sql.push_str(" AND mailbox = ?");
        args.push(mailbox.clone());
    }
    if let Some(k) = &account {
        sql.push_str(" AND account = ?");
        args.push(k.clone());
    }
    if let Some(s) = &since {
        sql.push_str(" AND date >= ?");
        args.push(s.clone());
    }
    if unread_only {
        sql.push_str(" AND ' ' || COALESCE(flags, '') || ' ' NOT LIKE '% \\Seen %'");
    }
    sql.push_str(" ORDER BY date DESC, id DESC");
    let mut st = c.prepare(&sql)?;
    let rows: Vec<Row> = st.query_map(rusqlite::params_from_iter(args.iter()), row)?.collect::<rusqlite::Result<_>>()?;
    let total = rows.len();
    let out: Vec<Value> = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            json!({"id": r.id, "mailbox": r.mailbox, "date": r.date, "account": r.account, "account_label": account_label(&accts, &r.account),
                   "from": r.from, "real_from": r.real_from, "subject": r.subject, "real_subject": r.real_subject,
                   "has_attachments": !r.attachments.is_empty(), "unread": r.unread, "message_id": r.message_id})
        })
        .collect();
    let synced: Option<String> = c.query_row("SELECT MAX(synced_at) FROM mail_inbox_state", [], |r| r.get(0)).optional()?.flatten();
    Ok(json!({"total": total, "returned": out.len(), "mailbox": mailbox, "account": account.unwrap_or_else(|| "all".into()), "since": since, "unread_only": unread_only, "last_sync": synced, "mails": out}))
}

/// Cut `s` to at most `n` chars (char-safe). Returns (text, truncated?).
pub fn cut(s: &str, n: usize) -> (&str, bool) {
    match s.char_indices().nth(n) {
        Some((i, _)) => (&s[..i], true),
        None => (s, false),
    }
}

/// `mail_read`: headers + body trimmed to `max_chars` (default 20,000).
pub fn read(c: &Connection, a: &Value) -> Result<Value> {
    let id = a["id"].as_i64().or_else(|| a["id"].as_str().and_then(|s| s.trim().parse().ok())).ok_or_else(|| anyhow!("id (mail_inbox id, integer) required"))?;
    let max = a["max_chars"].as_u64().unwrap_or(20_000).max(200) as usize;
    let r = get_row(c, id)?.ok_or_else(|| anyhow!("no mail with id {id} (not found)"))?;
    let accts = accounts(c)?;
    let (body, truncated) = cut(&r.body, max);
    Ok(json!({"id": r.id, "mailbox": r.mailbox, "date": r.date, "account": r.account, "account_label": account_label(&accts, &r.account),
              "from": r.from, "real_from": r.real_from, "to": r.to, "cc": r.cc, "subject": r.subject, "real_subject": r.real_subject, "is_forward": r.is_forward,
              "message_id": r.message_id, "in_reply_to": r.in_reply_to, "references": r.references, "unread": r.unread,
              "attachments": r.attachments.iter().map(|x| json!({"index": x.index, "name": x.name, "mime": x.mime, "size": x.size, "inline": x.inline})).collect::<Vec<_>>(),
              "body": body, "body_chars": r.body.chars().count(), "truncated": truncated}))
}

fn render_blocks(rows: &[Row], accts: &Accounts, cap: usize) -> String {
    let mut blocks = Vec::new();
    for r in rows {
        let mut lines = vec![format!("ID: {}", r.id), format!("ACCOUNT: {}", account_label(accts, &r.account)), format!("DATE: {}", r.date), format!("FROM: {}", r.from), format!("SUBJECT: {}", r.subject)];
        if r.is_forward {
            lines.push(match &r.real_from {
                Some(s) => format!("REAL SENDER: {s}"),
                None => "REAL SENDER: (forward block not found)".into(),
            });
            if let Some(s) = &r.real_subject {
                lines.push(format!("REAL SUBJECT: {s}"));
            }
        }
        if !r.attachments.is_empty() {
            lines.push(format!("ATTACHMENTS: {}", r.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")));
        }
        lines.push("-".repeat(60));
        let (b, t) = cut(&r.body, cap);
        lines.push(if t { format!("{b}\n[truncated]") } else { b.to_string() });
        blocks.push(lines.join("\n"));
    }
    if blocks.is_empty() { String::new() } else { blocks.join("\n\n") + "\n" }
}

/// `mail_brief`: every INBOX mail since the cursor (or `days` back), bodies shrunk along [`BODY_STEPS`] to fit
/// `max_chars`. The cursor advances only on an unfiltered run with `advance` not false (the only write).
pub fn brief(db: &Db, a: &Value) -> Result<Value> {
    let (accts, account) = db.read(|c| {
        let accts = accounts(c)?;
        let acc = check_account(&accts, a["account"].as_str())?;
        Ok((accts, acc))
    })?;
    let max_chars = a["max_chars"].as_u64().map(|v| v as usize).unwrap_or(BRIEF_BUDGET).max(1000);
    let advance = a["advance"].as_bool().unwrap_or(true);
    let (start, source) = match a["days"].as_f64() {
        Some(d) => (utc(chrono::Utc::now().timestamp() - (d * 86_400.0) as i64), "days"),
        None => match db.read(|c| Ok(c.query_row("SELECT brief_cursor_at FROM mail_inbox_state WHERE mailbox = 'INBOX'", [], |r| r.get::<_, Option<String>>(0)).optional()?.flatten()))? {
            Some(cur) => (cur, "cursor"),
            None => (utc(chrono::Utc::now().timestamp() - DEFAULT_DAYS * 86_400), "default"),
        },
    };
    let rows: Vec<Row> = db.read(|c| {
        let mut sql = format!("{ROW_SQL} WHERE mailbox = 'INBOX' AND date >= ?1");
        if account.is_some() {
            sql.push_str(" AND account = ?2");
        }
        sql.push_str(" ORDER BY date DESC, id DESC");
        let mut st = c.prepare(&sql)?;
        let v = match &account {
            Some(k) => st.query_map(params![start, k], row)?.collect::<rusqlite::Result<Vec<_>>>()?,
            None => st.query_map(params![start], row)?.collect::<rusqlite::Result<Vec<_>>>()?,
        };
        Ok(v)
    })?;
    let budget = max_chars.saturating_sub(200);
    let mut cap = BODY_STEPS[0];
    let mut text = render_blocks(&rows, &accts, cap);
    for &step in &BODY_STEPS[1..] {
        if text.chars().count() <= budget {
            break;
        }
        cap = step;
        text = render_blocks(&rows, &accts, cap);
    }
    let now = now_utc();
    let advanced = advance && account.is_none();
    if advanced {
        let hi = rows.iter().map(|r| r.id).max();
        db.write(|c| {
            c.execute(
                "INSERT INTO mail_inbox_state (mailbox, brief_cursor_at, brief_cursor_id) VALUES ('INBOX', ?1, ?2)
                 ON CONFLICT(mailbox) DO UPDATE SET brief_cursor_at = excluded.brief_cursor_at, brief_cursor_id = COALESCE(excluded.brief_cursor_id, brief_cursor_id)",
                params![now, hi],
            )?;
            Ok(())
        })?;
    }
    let synced: Option<String> = db.read(|c| Ok(c.query_row("SELECT MAX(synced_at) FROM mail_inbox_state", [], |r| r.get(0)).optional()?.flatten()))?;
    Ok(json!({"window_start": start, "window_source": source, "window_end": now, "account": account.unwrap_or_else(|| "all".into()), "mails": rows.len(),
              "ids": rows.iter().map(|r| r.id).collect::<Vec<_>>(), "body_cap": cap, "chars": text.chars().count(), "cursor_advanced": advanced, "last_sync": synced,
              "text": text}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil;
    use std::collections::BTreeMap;

    pub fn fixtures() -> Vec<(String, Vec<u8>)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox");
        let mut v: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "eml")).collect();
        v.sort();
        v.into_iter().map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap())).collect()
    }

    pub fn expected() -> BTreeMap<String, Value> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox/expected.json");
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    /// Golden: account tag, forward detection, real sender/subject and the plain body match the Python originals
    /// (`mail_accounts.classify_message`, `mail.py::_extract_forward` / `_plain_body`) on every fixture.
    #[test]
    fn golden_parse_matches_python() {
        let exp = expected();
        let accts = default_accounts();
        let fx = fixtures();
        assert!(fx.len() >= 5, "fixtures missing");
        for (name, raw) in fx {
            let e = &exp[&name];
            let p = parse(&raw, &accts).unwrap();
            assert_eq!(p.account, e["account"].as_str().unwrap(), "{name}: account");
            assert_eq!(p.is_forward, e["is_forward"].as_bool().unwrap(), "{name}: is_forward");
            assert_eq!(p.real_from.as_deref(), e["real_from"].as_str(), "{name}: real_from");
            assert_eq!(p.real_subject.as_deref(), e["real_subject"].as_str(), "{name}: real_subject");
            assert_eq!(p.body_text.chars().count() as u64, e["body_len"].as_u64().unwrap(), "{name}: body length");
            assert!(p.body_text.starts_with(e["body_prefix"].as_str().unwrap()), "{name}: body prefix\n{:?}", &p.body_text.chars().take(200).collect::<String>());
            assert!(p.message_id.as_deref().unwrap().starts_with("fixture-"), "{name}: message id");
            assert!(p.date.is_some(), "{name}: date");
        }
    }

    #[test]
    fn nested_inline_pdf_is_in_the_manifest() {
        // Apple Mail: the PDF sits `inline` inside multipart/alternative → Python's iter_attachments misses it
        let raw = fixtures().into_iter().find(|(n, _)| n.starts_with("03-")).unwrap().1;
        let p = parse(&raw, &default_accounts()).unwrap();
        assert!(p.attachments.iter().any(|a| a.mime == "application/pdf" && a.name.ends_with(".pdf")), "{:?}", p.attachments);
        let raw = fixtures().into_iter().find(|(n, _)| n.starts_with("07-")).unwrap().1;
        let p = parse(&raw, &default_accounts()).unwrap();
        assert_eq!(p.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["JUMiNGO-Reklamation-Anleitung.pdf"]);
    }

    #[test]
    fn classify_rules_in_order() {
        let a = default_accounts();
        // rule 1: forwarder From wins even when addressed To support@
        assert_eq!(classify(&a, "Philip <pdrozd@quintlabs.com>", &["support@zeitwerk-home.de".into()]), "quintlabs");
        // rule 2: a redirect keeps the original From; To names the account
        assert_eq!(classify(&a, "x@y.de", &["signup@philipdrozd.com".into()]), "private");
        // rule 3: anything else
        assert_eq!(classify(&a, "kunde@example.com", &["support@zeitwerk-home.de".into()]), "zeitwerk");
        assert_eq!(classify(&a, "", &[]), "zeitwerk");
    }

    #[test]
    fn extract_forward_cases() {
        assert_eq!(extract_forward("Hi\n\nVon: Anna <a@b.de>\nDatum: x\nBetreff: Tisch\n"), (Some("Anna <a@b.de>".into()), Some("Tisch".into())));
        assert_eq!(extract_forward("---------- Forwarded message ---------\nFrom: Bob <b@c.com>\nDate: x\nSubject: Chair\n"), (Some("Bob <b@c.com>".into()), Some("Chair".into())));
        // English From: without the marker line is NOT trusted
        assert_eq!(extract_forward("From: Bob <b@c.com>\nSubject: Chair\n"), (None, None));
        // a quoted Apple block (`> Von:`) is not matched (same as mail.py)
        assert_eq!(extract_forward("> Von: Anna <a@b.de>\n> Betreff: Tisch\n"), (None, None));
    }

    #[test]
    fn himalaya_config_parsing_never_leaks_the_password() {
        let cfg = "# c\n[accounts.other]\nimap.server = \"imaps://x:993\"\n[accounts.support]\ndefault = true\nemail = \"s@z.de\"\nimap.server = \"imaps://imap.strato.de:993\"\nimap.sasl.plain.username = \"s@z.de\"\nimap.sasl.plain.password.raw = \"p\\\"w\\\\d\"\n";
        let c = himalaya_creds(cfg).unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str(), c.pass.as_str()), ("imap.strato.de", 993, "s@z.de", "p\"w\\d"));
        assert!(!format!("{c:?}").contains("p\\\"w") && format!("{c:?}").contains("***"));
        let err = himalaya_creds("[accounts.a]\nimap.server = \"imaps://h\"\nimap.sasl.plain.username = \"u\"\n").unwrap_err().to_string();
        assert!(err.contains("password.raw missing"));
    }

    #[test]
    fn since_forms() {
        assert!(parse_since("7d").unwrap() < now_utc());
        assert_eq!(parse_since("2026-11-30T10:00:00Z").unwrap(), "2026-11-30T10:00:00Z");
        assert!(parse_since("2026-11-30").unwrap().starts_with("2026-11-2") || parse_since("2026-11-30").unwrap().starts_with("2026-11-30"));
        assert!(parse_since("yesterday").is_err());
    }

    /// A scripted IMAP server holding the fixtures as INBOX (uids 1..n): the sync copies them, a second sync adds 0,
    /// the wire shows only read-only commands, and the tools read the rows.
    pub fn scripted_sync(t: &testutil::TempDb, uidvalidity: u64, already: u64) -> (Value, Vec<String>) {
        let fx = fixtures();
        let n = fx.len() as u64;
        let mut s = Vec::new();
        s.extend_from_slice(b"* OK ready\r\n");
        s.extend_from_slice(format!("* {n} EXISTS\r\n* OK [UIDVALIDITY {uidvalidity}]\r\nm1 OK [READ-ONLY] EXAMINE done\r\n").as_bytes());
        for i in 1..=n {
            let fl = if i == 1 { "\\Seen" } else { "" };
            s.extend_from_slice(format!("* {i} FETCH (UID {i} FLAGS ({fl}))\r\n").as_bytes());
        }
        s.extend_from_slice(b"m2 OK done\r\n");
        let mut tag = 3;
        let todo: Vec<u64> = (already + 1..=n).collect();
        for chunk in todo.chunks(CHUNK) {
            for &i in chunk {
                let raw = &fx[(i - 1) as usize].1;
                s.extend_from_slice(format!("* {i} FETCH (UID {i} FLAGS () INTERNALDATE \"30-Nov-2026 10:00:00 +0000\" RFC822.SIZE {} BODY[] {{{}}}\r\n", raw.len(), raw.len()).as_bytes());
                s.extend_from_slice(raw);
                s.extend_from_slice(b")\r\n");
            }
            s.extend_from_slice(format!("m{tag} OK done\r\n").as_bytes());
            tag += 1;
        }
        let mut cl = Client::new(crate::imap::tests::Fake { rx: std::io::Cursor::new(s), tx: vec![] }).unwrap();
        let r = sync_with(&t.db, &t.dir, &mut cl, &["INBOX"], MAX_PER_RUN).unwrap();
        (r, cl.sent.clone())
    }

    #[test]
    fn sync_is_read_only_idempotent_and_feeds_the_tools() {
        let t = testutil::db();
        let n = fixtures().len() as u64;
        let (r, sent) = scripted_sync(&t, 77, 0);
        assert_eq!(r["added"].as_u64(), Some(n), "{r}");
        assert!(sent.iter().all(|c| c.starts_with("EXAMINE") || c.starts_with("UID FETCH")), "{sent:?}");
        assert!(sent.iter().filter(|c| c.contains("BODY")).all(|c| c.contains("BODY.PEEK[]")));
        // second run: nothing new on the server → 0 rows, no body fetch at all
        let (r2, sent2) = scripted_sync(&t, 77, n);
        assert_eq!(r2["added"].as_u64(), Some(0), "{r2}");
        assert!(!sent2.iter().any(|c| c.contains("BODY")));
        let count: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM mail_inbox", [], |r| r.get(0))?)).unwrap();
        assert_eq!(count as u64, n);
        // raw .eml stored in tower-files
        let sha: String = t.db.read(|c| Ok(c.query_row("SELECT raw_sha FROM mail_inbox WHERE uid = 1", [], |r| r.get(0))?)).unwrap();
        assert!(t.dir.join("files").join(&sha[..2]).join(format!("{sha}.eml")).exists());
        // a UIDVALIDITY change re-syncs into NEW rows (never onto the old ones)
        let (r3, _) = scripted_sync(&t, 78, 0);
        assert_eq!((r3["added"].as_u64(), r3["mailboxes"][0]["resync"].as_bool()), (Some(n), Some(true)));

        // the tools: list (every account / one), unread_only, read, brief + cursor
        let l = t.db.read(|c| list(c, &json!({"limit": 100}))).unwrap();
        assert_eq!(l["total"].as_u64(), Some(2 * n));
        let q = t.db.read(|c| list(c, &json!({"account": "quintlabs"}))).unwrap();
        assert!(q["mails"].as_array().unwrap().iter().all(|m| m["account"] == "quintlabs") && q["total"].as_u64().unwrap() >= 2);
        assert!(t.db.read(|c| list(c, &json!({"account": "nope"}))).is_err());
        let un = t.db.read(|c| list(c, &json!({"unread_only": true, "limit": 500}))).unwrap();
        assert_eq!(un["total"].as_u64(), Some(2 * n - 2), "uid 1 is \\Seen in both uidvalidities");
        let id = l["mails"][0]["id"].as_i64().unwrap();
        let rd = t.db.read(|c| read(c, &json!({"id": id, "max_chars": 300}))).unwrap();
        assert!(rd["body"].as_str().unwrap().chars().count() <= 300 && rd["message_id"].as_str().unwrap().starts_with("fixture-"));
        let b = brief(&t.db, &json!({"days": 36500, "max_chars": 6000, "advance": false})).unwrap();
        assert_eq!(b["mails"].as_u64(), Some(2 * n));
        assert!(b["chars"].as_u64().unwrap() > 0 && b["cursor_advanced"] == false);
        let b2 = brief(&t.db, &json!({"days": 36500, "account": "private"})).unwrap();
        assert_eq!(b2["cursor_advanced"], false, "a filtered run never moves the cursor");
        let b3 = brief(&t.db, &json!({"days": 36500})).unwrap();
        assert_eq!(b3["cursor_advanced"], true);
        let b4 = brief(&t.db, &json!({})).unwrap();
        assert_eq!((b4["window_source"].as_str(), b4["mails"].as_u64()), (Some("cursor"), Some(0)));
    }
}
