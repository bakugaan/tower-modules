//! MCP tools (both apps): draft → preview (digest) → send with digest; test mail; status; Sent Out.
//! Tool calls run synchronously without a tokio runtime. The instance and transport come from the process's
//! registered [`crate::MailModule`]. Sends obey the same gates as the HTTP routes (env flag, digest, ledger).

use crate::send::{self, TestReq};
use crate::store::{self, KIND_CUSTOM};
use crate::transport::{ResendTransport, Transport};
use crate::{MailInstance, attachments, inbox, sentout};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tower_core::Db;
use tower_core::module::{McpTool, ToolCtx};

static TRANSPORT: OnceLock<Arc<dyn Transport>> = OnceLock::new();

pub(crate) fn set_transport(t: Arc<dyn Transport>) {
    let _ = TRANSPORT.set(t);
}
fn transport() -> Arc<dyn Transport> {
    TRANSPORT.get().cloned().unwrap_or_else(|| Arc::new(ResendTransport::default()))
}

/// The MCP session's role (`<prefix>_MCP_ROLE=writer`), the same variable `tower-mcp` reads.
fn mcp_writer() -> bool {
    std::env::var(tower_core::app::env("MCP_ROLE")).map(|v| v == "writer").unwrap_or(false)
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}

fn def_draft() -> Value {
    json!({"name": "mail_draft", "description": "Import one or more mails into the Custom queue (NEVER sends). Payload {template?, mails:[{id?, to, cc?, bcc?, name?, subject?, body?, template?, placeholders?, identity?, ref?, attachments?, in_reply_to?, references?, quote_text?, quote_attribution?}]}. Without `template` (row or batch) the identity's default template is used. `subject`/`body` fill the template's {subject}/{body} slots when it has them (so the signature comes from the template), else they override it; never set them in placeholders as well. A body that repeats the template's signature block (2+ consecutive signature lines) or contains {logo} lands in error — end the body at the sign-off. Re-importing an id updates a ready/error row, never a sent one. Returns per-row state (ready/error) and errors.",
           "inputSchema": obj(json!({"template": {"type": "string"}, "mails": {"type": "array", "items": {"type": "object"}}}), &["mails"])})
}
fn def_preview() -> Value {
    json!({"name": "mail_preview", "description": "Render one queued mail without sending: subject, text, recipients, identity, state, errors and the confirmation digest mail_send needs.",
           "inputSchema": obj(json!({"id": {"type": "string"}}), &["id"])})
}
fn def_send() -> Value {
    json!({"name": "mail_send", "description": "Send queued `ready` mails for real. Needs each id's digest from mail_preview; a stale digest (content changed since) is refused. Off unless the server's send flag is on. Never retried; a second send of the same mail is refused by the ledger.",
           "inputSchema": obj(json!({"ids": {"type": "array", "items": {"type": "string"}}, "digests": {"type": "object", "additionalProperties": {"type": "string"}}}), &["ids", "digests"])})
}
fn def_test() -> Value {
    json!({"name": "mail_test", "description": "Send ONE test mail ([TEST] subject) to the given address only — a queued mail's content (id) or a template with sample values. No ledger, no state change.",
           "inputSchema": obj(json!({"to": {"type": "string"}, "id": {"type": "string"}, "template": {"type": "string"}, "name": {"type": "string"}, "identity": {"type": "string"}}), &["to"])})
}
fn def_status() -> Value {
    json!({"name": "mail_status", "description": "Mail instance status: identities, whether sending is on, Custom queue counts, the last/current Custom run.",
           "inputSchema": obj(json!({}), &[])})
}
fn def_inbox() -> Value {
    json!({"name": "mail_inbox", "description": "List synced mail (read-only copy of support@zeitwerk-home.de, newest first): id, date (UTC), account (zeitwerk/quintlabs/private), from, real_from (the author inside a forward), subject, has_attachments, unread. No `account` = every account; `account: \"zeitwerk\"` (or quintlabs/private) narrows it (/mail <account>). `since`: 7d / 24h / YYYY-MM-DD / ISO. `mailbox`: INBOX (default), \"Sent Items\" or all. Reads the local table only; call mail_inbox_sync for a fresh copy (last_sync shows its age).",
           "inputSchema": obj(json!({"account": {"type": "string"}, "since": {"type": "string"}, "limit": {"type": "integer"}, "unread_only": {"type": "boolean"}, "mailbox": {"type": "string"}}), &[])})
}
fn def_read() -> Value {
    json!({"name": "mail_read", "description": "One synced mail by its mail_inbox id: headers (from, real_from for forwards, to, cc, subject, date), Message-ID, In-Reply-To, References (for a threaded reply via mail_draft), the attachment list and the plain body trimmed to max_chars (default 20000). Never changes the mailbox.",
           "inputSchema": obj(json!({"id": {"type": "integer"}, "max_chars": {"type": "integer"}}), &["id"])})
}
fn def_brief() -> Value {
    json!({"name": "mail_brief", "description": "Review window of INBOX: every mail since the stored brief cursor (or `days` back; first run 7 days), as text blocks (ID, ACCOUNT, DATE, FROM, SUBJECT, REAL SENDER/SUBJECT for forwards, body) with bodies shrunk along 3000/2000/1500/1200/1000/800 chars to fit max_chars (default 30000). The cursor advances only on an unfiltered run with advance not false; `account` narrows without moving it. The domain-log tail is not included (read it from the vault).",
           "inputSchema": obj(json!({"account": {"type": "string"}, "days": {"type": "number"}, "max_chars": {"type": "integer"}, "advance": {"type": "boolean"}}), &[])})
}
fn def_attachments() -> Value {
    json!({"name": "mail_attachments", "description": "Attachments of one synced mail with the attachment-gate verdict (authenticated + trusted sender, not a forward, PDF/PNG/JPEG with matching magic bytes, no double extension, no PDF active content, ≤25 MB): '' = downloadable, else the reason. save:true (writer) also scans each passing file with ClamAV and stores ONLY clean, approved files in the app's file store, returning @<app>/file:<sha> tokens; scanner missing or signatures older than 3 days refuses the save.",
           "inputSchema": obj(json!({"id": {"type": "integer"}, "save": {"type": "boolean"}}), &["id"])})
}
fn def_inbox_sync() -> Value {
    json!({"name": "mail_inbox_sync", "description": "Fetch new mail now from the IMAP server into the local copy (INBOX + Sent Items), strictly read-only on the mailbox (EXAMINE + BODY.PEEK[]: no flags, moves or deletes). Idempotent; up to 600 messages per run (remaining > 0 → call again). Returns per-folder counts.",
           "inputSchema": obj(json!({}), &[])})
}
fn def_sent_out() -> Value {
    json!({"name": "mail_sent_out", "description": "The Sent Out ledger, newest first: status (claimed/accepted/delivered/bounced/failed/…), recipient, subject, kind, Resend id, sent, last check. Filter by category (all/followup/newsletter/custom) and free text.",
           "inputSchema": obj(json!({"category": {"type": "string"}, "q": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &[])})
}

pub fn draft(db: &Db, inst: &MailInstance, a: &Value) -> Result<Value> {
    let payload = if a.get("mails").is_some() { a.clone() } else { return Err(anyhow!("mails (array) required")) };
    db.write(|c| store::add_mails(c, inst, &payload))
}

pub fn preview(db: &Db, inst: &MailInstance, a: &Value) -> Result<Value> {
    let id = a["id"].as_str().ok_or_else(|| anyhow!("id (string) required"))?;
    db.read(|c| {
        let m = store::get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
        let errs = store::validate_mail(c, inst, &m);
        let r = store::render_row(c, inst, &m).ok();
        let digest = store::render_digest(c, inst, &m).ok();
        Ok(json!({"id": id, "state": m.state, "errors": if m.state == "error" && errs.is_empty() { m.errors.clone() } else { errs },
                  "to": m.to_email, "cc": m.cc, "bcc": m.bcc, "identity": inst.identity(m.identity.as_deref()).map(|i| i.key.clone()).ok(),
                  "subject": r.as_ref().map(|r| r.subject.clone()), "text": r.map(|r| r.text), "attachments": m.attachments, "digest": digest}))
    })
}

pub fn send_tool(db: &Db, inst: &MailInstance, t: &dyn Transport, a: &Value) -> Result<Value> {
    let ids: Vec<String> = a["ids"].as_array().ok_or_else(|| anyhow!("ids must be a non-empty array of mail ids"))?.iter().map(|x| x.as_str().unwrap_or("").trim().to_string()).collect();
    let digests: BTreeMap<String, String> = a["digests"].as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect()).unwrap_or_default();
    send::precheck(db, inst, &ids, &digests)?;
    send::run_custom(db, inst, t, &ids, &digests, send::PACE)
}

pub fn test_tool(db: &Db, inst: &MailInstance, t: &dyn Transport, a: &Value) -> Result<Value> {
    let s = |k: &str| a[k].as_str().map(str::to_string);
    send::send_test(db, inst, t, &TestReq { to: s("to").unwrap_or_default(), id: s("id"), template: s("template"), name: s("name"), identity: s("identity") })
}

pub fn status(db: &Db, inst: &MailInstance) -> Result<Value> {
    db.read(|c| {
        Ok(json!({"lang": inst.lang, "identities": inst.identities.iter().map(|i| json!({"key": i.key, "from": i.from})).collect::<Vec<_>>(),
                  "send_enabled": inst.send_enabled(), "send_env": inst.send_env, "queue": store::stats(c)?, "run": store::run_status(c, KIND_CUSTOM)?}))
    })
}

pub fn sent_out(db: &Db, inst: &MailInstance, a: &Value) -> Result<Value> {
    db.read(|c| sentout::history(c, inst.lang, a["category"].as_str().unwrap_or("all"), a["q"].as_str().unwrap_or(""), a["limit"].as_i64().unwrap_or(50), a["offset"].as_i64().unwrap_or(0)))
}

// ── inbox (ADR 0035): read tools query mail_inbox only; mail_inbox_sync is the one network call ───────────────────

pub fn inbox_list(db: &Db, a: &Value) -> Result<Value> {
    db.read(|c| inbox::list(c, a))
}

pub fn inbox_read(db: &Db, a: &Value) -> Result<Value> {
    db.read(|c| inbox::read(c, a))
}

pub fn inbox_brief(db: &Db, a: &Value) -> Result<Value> {
    inbox::brief(db, a)
}

/// `mail_attachments`: verdicts from the stored raw .eml; `save` runs the full gate + ClamAV and stores into
/// tower-files (needs the writer role — enforced in [`tools`] by refusing `save` for a reader call path).
pub fn inbox_attachments(db: &Db, data: &Path, a: &Value, may_save: bool) -> Result<Value> {
    let id = a["id"].as_i64().or_else(|| a["id"].as_str().and_then(|s| s.trim().parse().ok())).ok_or_else(|| anyhow!("id (mail_inbox id, integer) required"))?;
    let save = a["save"].as_bool().unwrap_or(false);
    let (row, cfg) = db.read(|c| Ok((inbox::get_row(c, id)?, attachments::gate_cfg(c)?)))?;
    let row = row.ok_or_else(|| anyhow!("no mail with id {id} (not found)"))?;
    if row.attachments.is_empty() {
        return Ok(json!({"id": id, "attachments": [], "note": "no attachments"}));
    }
    let sha = row.raw_sha.clone().ok_or_else(|| anyhow!("mail {id} has no stored raw message"))?;
    let path = tower_files::Store::new(data).original_path(&sha, "eml");
    let raw = std::fs::read(&path).map_err(|e| anyhow!("raw message of mail {id} not readable ({e})"))?;
    if !save {
        let pre = attachments::precheck(&cfg, &raw, &row.attachments);
        let list: Vec<Value> = pre.iter().map(|(x, why)| json!({"name": x.name, "mime": x.mime, "size": x.size, "inline": x.inline, "downloadable": why.is_empty(), "reason": why})).collect();
        let scanner = match attachments::scanner() { Ok(s) => json!({"ok": true, "bin": s.bin, "daemon": s.daemon}), Err(e) => json!({"ok": false, "reason": e}) };
        return Ok(json!({"id": id, "attachments": list, "scanner": scanner}));
    }
    if !may_save {
        return Err(anyhow!("save needs the writer role"));
    }
    let app = tower_core::app::get().name;
    let q = data.join("mail-quarantine");
    let r = db.write(|c| attachments::save(c, data, app, &cfg, &raw, &row.attachments, &q))?;
    Ok(json!({"id": id, "saved": r.iter().filter(|x| x["saved"] == true).count(), "attachments": r}))
}

pub fn inbox_sync(db: &Db, data: &Path) -> Result<Value> {
    inbox::sync_live(db, data)
}

fn inst() -> Result<Arc<MailInstance>> {
    crate::process_instance()
}

pub fn tools() -> Vec<McpTool> {
    vec![
        McpTool { name: "mail_draft", writer: true, def: def_draft, call: |c: &ToolCtx, a: &Value| draft(c.db, &*inst()?, a) },
        McpTool { name: "mail_preview", writer: false, def: def_preview, call: |c: &ToolCtx, a: &Value| preview(c.db, &*inst()?, a) },
        McpTool { name: "mail_send", writer: true, def: def_send, call: |c: &ToolCtx, a: &Value| send_tool(c.db, &*inst()?, transport().as_ref(), a) },
        McpTool { name: "mail_test", writer: true, def: def_test, call: |c: &ToolCtx, a: &Value| test_tool(c.db, &*inst()?, transport().as_ref(), a) },
        McpTool { name: "mail_status", writer: false, def: def_status, call: |c: &ToolCtx, _a: &Value| status(c.db, &*inst()?) },
        McpTool { name: "mail_sent_out", writer: false, def: def_sent_out, call: |c: &ToolCtx, a: &Value| sent_out(c.db, &*inst()?, a) },
        McpTool { name: "mail_inbox", writer: false, def: def_inbox, call: |c: &ToolCtx, a: &Value| inbox_list(c.db, a) },
        McpTool { name: "mail_read", writer: false, def: def_read, call: |c: &ToolCtx, a: &Value| inbox_read(c.db, a) },
        McpTool { name: "mail_brief", writer: false, def: def_brief, call: |c: &ToolCtx, a: &Value| inbox_brief(c.db, a) },
        // listing is a read; `save: true` writes files — the kernel offers writer tools to writers only, so the save
        // path is refused unless the session's role is writer (read from the same env the kernel uses)
        McpTool { name: "mail_attachments", writer: false, def: def_attachments, call: |c: &ToolCtx, a: &Value| inbox_attachments(c.db, c.data, a, mcp_writer()) },
        McpTool { name: "mail_inbox_sync", writer: true, def: def_inbox_sync, call: |c: &ToolCtx, _a: &Value| inbox_sync(c.db, c.data) },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use crate::transport::FakeTransport;

    #[test]
    fn draft_preview_send_status_sent_out_via_tool_functions() {
        let z = send::tests::live();
        let t = testutil::db();
        let f = FakeTransport::new();
        let d = draft(&t.db, &z, &json!({"mails": [{"id": "agent-1", "name": "Anna", "to": "anna@example.com", "placeholders": {"gutschein": "X"}}]})).unwrap();
        assert_eq!(d["rows"][0]["state"], "ready");
        let p = preview(&t.db, &z, &json!({"id": "agent-1"})).unwrap();
        assert_eq!(p["subject"], "Guten Tag Anna");
        let digest = p["digest"].as_str().unwrap().to_string();
        assert!(send_tool(&t.db, &z, &f, &json!({"ids": ["agent-1"], "digests": {"agent-1": "stale"}})).unwrap_err().to_string().contains("stale"));
        let r = send_tool(&t.db, &z, &f, &json!({"ids": ["agent-1"], "digests": {"agent-1": digest}})).unwrap();
        assert_eq!(r["sent"], 1);
        assert_eq!(status(&t.db, &z).unwrap()["run"]["last"]["sent"], 1);
        let so = sent_out(&t.db, &z, &json!({"category": "custom"})).unwrap();
        assert_eq!((so["total"].as_i64(), so["rows"][0]["status"].as_str()), (Some(1), Some("accepted")));
        // the second call: the row is sent, not ready → refused before any transport call
        assert!(send_tool(&t.db, &z, &f, &json!({"ids": ["agent-1"], "digests": {"agent-1": digest}})).unwrap_err().to_string().contains("not ready"));
        assert_eq!(f.sent_count(), 1);
    }
}
