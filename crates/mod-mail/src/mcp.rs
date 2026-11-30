//! MCP tools (both apps): draft → preview (digest) → send with digest; test mail; status; Sent Out.
//! Tool calls run synchronously without a tokio runtime. The instance and transport come from the process's
//! registered [`crate::MailModule`]. Sends obey the same gates as the HTTP routes (env flag, digest, ledger).

use crate::send::{self, TestReq};
use crate::store::{self, KIND_CUSTOM};
use crate::transport::{ResendTransport, Transport};
use crate::{MailInstance, sentout};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
