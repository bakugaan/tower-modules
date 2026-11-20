//! Sending Custom mails: the safety order VALIDATE → RENDER → CONFIRM (digest) → CLAIM (ledger) → SEND → RECORD,
//! and the test mail (one mail to one given address, no ledger, no state change). Port of
//! `custom_mail.send_rows` / `send_test`.
//!
//! Gates, all fail closed: live sending only with the instance's env flag `on`; only explicitly selected ids;
//! a digest per id that still matches the freshly rendered content; only identities the instance owns; one
//! ledger claim per (recipient, kind, ref) taken before the transport call. An ambiguous transport outcome
//! leaves the claim `pending` and the row `error` — it is never retried.

use crate::render::{self, Rendered};
use crate::store::{self, KIND_CUSTOM, QueueRow};
use crate::transport::{OutAttachment, OutMail, SendError, Transport};
use crate::{Identity, MailInstance};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use tower_core::Db;

/// Pause between two real sends (provider courtesy, as in the old tool).
pub const PACE: Duration = Duration::from_secs(1);
/// `mail_setting` key: `1` = stop the running Custom run before its next mail.
pub const STOP_KEY: &str = "custom_run_stop";

/// Ask the running Custom run to stop before its next mail.
pub fn request_stop(db: &Db) -> Result<()> {
    db.write(|c| store::setting_set(c, STOP_KEY, "1"))
}

/// Refuse unless the instance's live-send flag is on.
pub fn require_send_enabled(inst: &MailInstance) -> Result<()> {
    if inst.send_enabled() {
        Ok(())
    } else {
        bail!("sending is switched off on this server ({}=on is not set) - nothing was sent", inst.send_env)
    }
}

/// The identity's logo as an inline part (`content_id` = file name), or none.
pub fn logo_part(id: &Identity) -> Option<OutAttachment> {
    let p = id.logo.as_ref()?;
    let content = std::fs::read(p).ok()?;
    let name = p.file_name()?.to_string_lossy().to_string();
    Some(OutAttachment { filename: name.clone(), content, content_id: Some(name) })
}

/// The row's own files (no content_id). An unreadable file refuses the send.
pub fn attachment_parts(m: &QueueRow) -> Result<Vec<OutAttachment>> {
    m.attachments
        .iter()
        .map(|a| std::fs::read(&a.path).map(|content| OutAttachment { filename: a.filename.clone(), content, content_id: None }).map_err(|e| anyhow!("attachment unreadable: {} ({e})", a.filename)))
        .collect()
}

/// The outgoing mail for one row (own files first, then the logo).
pub fn out_mail(m: &QueueRow, r: &Rendered, id: &Identity) -> Result<OutMail> {
    let mut atts = attachment_parts(m)?;
    atts.extend(logo_part(id));
    Ok(OutMail {
        from: id.from.clone(),
        to: m.to_email.clone(),
        cc: render::split_list(m.cc.as_deref()),
        bcc: render::split_list(m.bcc.as_deref()),
        reply_to: id.reply_to.clone(),
        subject: r.subject.clone(),
        text: r.text.clone(),
        html: Some(r.html.clone()),
        attachments: atts,
        headers: render::reply_headers(&m.reply),
    })
}

/// Synchronous pre-check of a send request (the route answers 4xx from it before a run starts): flag on,
/// a non-empty unique id list, every row `ready`, every digest present and current.
pub fn precheck(db: &Db, inst: &MailInstance, ids: &[String], digests: &BTreeMap<String, String>) -> Result<Vec<String>> {
    require_send_enabled(inst)?;
    anyhow::ensure!(!ids.is_empty(), "ids must be a non-empty array of mail ids");
    anyhow::ensure!(ids.iter().all(|i| !i.trim().is_empty()), "ids must be non-empty strings");
    anyhow::ensure!(ids.iter().collect::<HashSet<_>>().len() == ids.len(), "ids must be unique");
    anyhow::ensure!(!digests.is_empty(), "confirmation required: send a digest for every id");
    db.read(|c| {
        let mut to = vec![];
        for id in ids {
            let m = store::get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
            anyhow::ensure!(m.state == "ready", "{id} is not ready (state={})", m.state);
            let want = digests.get(id).map(|s| s.trim()).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("no confirmation digest for {id}"))?;
            let got = store::render_digest(c, inst, &m).ok();
            anyhow::ensure!(got.as_deref() == Some(want), "confirmation is stale for {id}: content or recipients changed - re-confirm before sending");
            to.push(m.to_email);
        }
        Ok(to)
    })
}

fn note(res: &mut Value, counter: &str, row: Value) {
    res[counter] = json!(res[counter].as_i64().unwrap_or(0) + 1);
    res["results"].as_array_mut().unwrap().push(row);
}

fn row_error(db: &Db, id: &str, msg: &str, errors: Option<&[String]>) -> Result<()> {
    db.write(|c| store::set_state(c, id, "error", Some(msg), None, errors).map(|_| ()))
}

/// Send the selected `ready` rows. One durable outcome per row. Returns
/// `{attempted, sent, failed, skipped, unknown, blocked, results}`.
pub fn send_custom(db: &Db, inst: &MailInstance, transport: &dyn Transport, ids: &[String], digests: &BTreeMap<String, String>, pace: Duration) -> Result<Value> {
    require_send_enabled(inst)?;
    anyhow::ensure!(!ids.is_empty(), "ids must be a non-empty array of mail ids");
    let want: HashSet<&String> = ids.iter().collect();
    let rows: Vec<QueueRow> = db.read(store::list_mails)?.into_iter().filter(|r| r.state == "ready" && want.contains(&r.id)).collect();
    let mut res = json!({"attempted": rows.len(), "sent": 0, "failed": 0, "skipped": 0, "unknown": 0, "blocked": 0, "results": []});
    let mut first = true;
    for r in rows {
        // Stop (the UI's Send button turns into Stop while a run is going): checked before every row, so the
        // run halts between mails — never between a claim and its transport call.
        if db.read(|c| store::setting_get(c, STOP_KEY))?.as_deref() == Some("1") {
            res["stopped"] = json!(true);
            note(&mut res, "skipped", json!({"id": r.id, "to": r.to_email, "status": "skipped", "error": "run stopped"}));
            continue;
        }
        // VALIDATE (the same check import / re-arm use)
        let verrs = db.read(|c| Ok(store::validate_mail(c, inst, &r)))?;
        if !verrs.is_empty() {
            let msg: String = verrs.join("; ").chars().take(300).collect();
            row_error(db, &r.id, &msg, Some(&verrs))?;
            note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": msg}));
            continue;
        }
        // RENDER + CONFIRM
        let (rendered, digest) = match db.read(|c| Ok((store::render_row(c, inst, &r)?, store::render_digest(c, inst, &r)?))) {
            Ok(x) => x,
            Err(e) => {
                let msg = format!("render: {e}");
                row_error(db, &r.id, &msg, None)?;
                note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": msg}));
                continue;
            }
        };
        match digests.get(&r.id).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            None => {
                row_error(db, &r.id, "not confirmed - this content was never approved", None)?;
                note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": "not confirmed"}));
                continue;
            }
            Some(w) if w != digest => {
                row_error(db, &r.id, "confirmation stale - content changed since approval, not sent", None)?;
                note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": "stale confirmation"}));
                continue;
            }
            _ => {}
        }
        let ident = inst.identity(r.identity.as_deref())?.clone();
        // the outgoing mail is built (attachments read) BEFORE the claim: an unreadable file never burns a claim
        let mail = match out_mail(&r, &rendered, &ident) {
            Ok(m) => m,
            Err(e) => {
                row_error(db, &r.id, &e.to_string(), None)?;
                note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": e.to_string()}));
                continue;
            }
        };
        // CLAIM — keyed on the immutable mail id, so a changed ref/recipient can never open a second claim
        let key = format!("custom:{}", r.id);
        let claim = db.write(|c| store::ledger_claim(c, &key, r.name.as_deref(), KIND_CUSTOM, &r.id, &ident.key, &r.to_email, &rendered.subject))?;
        let Some(claim) = claim else {
            let led = db.read(|c| store::ledger_row(c, &key, KIND_CUSTOM, &r.id))?;
            match led {
                Some((s, rid)) if s == "sent" => {
                    db.write(|c| store::set_state(c, &r.id, "sent", None, rid.as_deref(), None))?;
                    note(&mut res, "skipped", json!({"id": r.id, "to": r.to_email, "status": "skipped", "resend_id": rid, "error": "already sent (ledger)"}));
                }
                other => {
                    let s = other.map(|o| o.0).unwrap_or_default();
                    let msg = format!("already claimed but not sent (ledger status={s}) - blocked, resolve the ledger entry before rearming");
                    row_error(db, &r.id, &msg, None)?;
                    note(&mut res, "blocked", json!({"id": r.id, "to": r.to_email, "status": "blocked", "error": msg}));
                }
            }
            continue;
        };
        if !first && !pace.is_zero() {
            std::thread::sleep(pace);
        }
        first = false;
        // SEND (never retried) → RECORD
        match transport.send(&mail) {
            Ok(rid) => {
                db.write(|c| {
                    store::ledger_sent(c, claim, &rid)?;
                    store::set_state(c, &r.id, "sent", None, Some(&rid), None)
                })?;
                note(&mut res, "sent", json!({"id": r.id, "to": r.to_email, "status": "sent", "resend_id": rid}));
            }
            Err(SendError::Failed(e)) => {
                db.write(|c| {
                    store::ledger_failed(c, claim, &e)?;
                    store::set_state(c, &r.id, "error", Some(&format!("send failed: {e}")), None, None)
                })?;
                note(&mut res, "failed", json!({"id": r.id, "to": r.to_email, "status": "failed", "error": e}));
            }
            Err(SendError::Unknown(e)) => {
                // MAY have gone out: the claim stays pending, the row is blocked, nothing retries it
                db.write(|c| {
                    store::ledger_note(c, claim, &format!("outcome unknown: {e}"))?;
                    store::set_state(c, &r.id, "error", Some(&format!("transport outcome unknown - ledger pending, not retried: {e}")), None, None)
                })?;
                note(&mut res, "unknown", json!({"id": r.id, "to": r.to_email, "status": "unknown", "error": e}));
            }
        }
    }
    Ok(res)
}

/// [`send_custom`] under the `custom` run lock (one run at a time across the server and the MCP binary); the
/// result is stored as the last run. `Err` when a run is already in progress.
pub fn run_custom(db: &Db, inst: &MailInstance, transport: &dyn Transport, ids: &[String], digests: &BTreeMap<String, String>, pace: Duration) -> Result<Value> {
    let run_id = format!("custom-{}-{}", std::process::id(), tower_core::now());
    anyhow::ensure!(db.write(|c| store::run_acquire(c, KIND_CUSTOM, &run_id))?, "a Custom run is already in progress");
    db.write(|c| store::setting_set(c, STOP_KEY, "0"))?;
    let res = send_custom(db, inst, transport, ids, digests, pace);
    let stored = match &res {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": e.to_string()}),
    };
    db.write(|c| store::run_finish(c, KIND_CUSTOM, &run_id, &stored))?;
    res
}

/// What a test mail renders: a queue row (its content, never its recipients), or a template with sample values.
#[derive(Debug, Clone, Default)]
pub struct TestReq {
    pub to: String,
    pub id: Option<String>,
    pub template: Option<String>,
    pub name: Option<String>,
    pub identity: Option<String>,
}

/// Send exactly ONE mail to `to` — never to a row's real to/cc/bcc. `[TEST]` subject, no ledger, no state
/// change. The address is remembered as the next default.
pub fn send_test(db: &Db, inst: &MailInstance, transport: &dyn Transport, req: &TestReq) -> Result<Value> {
    let to = req.to.trim().to_string();
    anyhow::ensure!(render::valid_addr(&to), "invalid test address: {to:?}");
    require_send_enabled(inst)?;
    let mut m = match req.id.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(id) => {
            let mut m = db.read(|c| store::get_mail(c, id))?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?;
            m.cc = None;
            m.bcc = None;
            m.attachments.clear();
            m
        }
        None => {
            let tname = req.template.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| store::DEFAULT_TEMPLATE.into());
            let ph = db.read(|c| store::sample_placeholders(c, &tname))?;
            QueueRow { id: "test".into(), template: Some(tname), placeholders: ph, identity: req.identity.clone(), ..Default::default() }
        }
    };
    m.to_email = to.clone();
    if req.name.is_some() {
        m.name = req.name.clone();
    }
    let ident = inst.identity(m.identity.as_deref())?.clone();
    let errs = db.read(|c| Ok(store::validate_mail(c, inst, &m)))?;
    anyhow::ensure!(errs.is_empty(), "render: {}", errs.join("; "));
    let r = db.read(|c| store::render_row(c, inst, &m))?;
    let mut mail = out_mail(&m, &r, &ident)?;
    mail.subject = format!("[TEST] {}", r.subject);
    mail.headers.clear();
    db.write(|c| store::setting_set(c, "custom_test_to", &to))?;
    match transport.send(&mail) {
        Ok(rid) => Ok(json!({"ok": true, "to": to, "resend_id": rid, "message": format!("test mail sent to {to}")})),
        Err(SendError::Unknown(e)) => Ok(json!({"ok": false, "unknown": true, "to": to, "error": format!("outcome unknown - the transport gave no answer: {e}")})),
        Err(SendError::Failed(e)) => Ok(json!({"ok": false, "to": to, "error": e})),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil;
    use crate::transport::FakeTransport;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static N: AtomicUsize = AtomicUsize::new(0);

    /// An instance whose send flag is a unique env var set to `on` (tests run in parallel threads).
    pub fn live() -> MailInstance {
        let mut i = testutil::zeitwerk();
        let name: &'static str = Box::leak(format!("MOD_MAIL_TEST_SEND_{}", N.fetch_add(1, Ordering::Relaxed)).into_boxed_str());
        // SAFETY: a fresh, unique variable no other thread reads before this returns
        unsafe { std::env::set_var(name, "on") };
        i.send_env = name;
        i
    }

    fn setup(z: &MailInstance) -> testutil::TempDb {
        let t = testutil::db();
        t.db.write(|c| store::add_mails(c, z, &json!([{"id": "m1", "name": "Anna Müller", "to": "anna@example.com", "cc": "c@example.com", "placeholders": {"gutschein": "ZW-1"}}]))).unwrap();
        t
    }
    fn dg(t: &testutil::TempDb, z: &MailInstance, id: &str) -> BTreeMap<String, String> {
        let d = t.db.read(|c| store::render_digest(c, z, &store::get_mail(c, id)?.unwrap())).unwrap();
        BTreeMap::from([(id.to_string(), d)])
    }
    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn led(t: &testutil::TempDb) -> Vec<(String, Option<String>, Option<String>)> {
        t.db.read(|c| {
            let mut s = c.prepare("SELECT status, resend_id, error FROM mail_send ORDER BY id")?;
            Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap()
    }

    #[test]
    fn send_ok_then_second_send_of_same_ref_refused_by_ledger() {
        let z = live();
        let t = setup(&z);
        let f = FakeTransport::new();
        let d = dg(&t, &z, "m1");
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &d, Duration::ZERO).unwrap();
        assert_eq!(r["sent"], 1);
        let m = f.sent.lock().unwrap()[0].clone();
        assert_eq!((m.to.as_str(), m.cc.clone(), m.from.as_str()), ("anna@example.com", vec!["c@example.com".to_string()], "Philip Drozd <philip@zeitwerk-home.de>"));
        assert_eq!(m.subject, "Guten Tag Anna");
        assert_eq!(led(&t), vec![("sent".into(), Some("fake-1".into()), None)]);
        // the row is sent now; force it back to ready (as a buggy re-arm would) → the ledger still refuses
        t.db.write(|c| store::set_state(c, "m1", "ready", None, None, None)).unwrap();
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &dg(&t, &z, "m1"), Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["skipped"].as_i64()), (Some(0), Some(1)));
        assert_eq!(f.sent_count(), 1, "transport called once only");
        assert_eq!(t.db.read(|c| store::get_mail(c, "m1")).unwrap().unwrap().state, "sent");
    }

    #[test]
    fn ambiguous_outcome_stays_claimed_and_is_not_retried() {
        let z = live();
        let t = setup(&z);
        let f = FakeTransport::new();
        f.then(Err(SendError::Unknown("timeout".into())));
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &dg(&t, &z, "m1"), Duration::ZERO).unwrap();
        assert_eq!(r["unknown"], 1);
        let l = led(&t);
        assert_eq!(l[0].0, "pending");
        assert!(l[0].2.as_deref().unwrap().contains("timeout"));
        let m = t.db.read(|c| store::get_mail(c, "m1")).unwrap().unwrap();
        assert_eq!(m.state, "error");
        assert!(m.note.unwrap().contains("not retried"));
        // the operator re-arms and sends again: blocked by the pending claim, transport never called again
        t.db.write(|c| store::rearm(c, &z, "m1")).unwrap();
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &dg(&t, &z, "m1"), Duration::ZERO).unwrap();
        assert_eq!(r["blocked"], 1);
        assert_eq!(f.sent_count(), 1);
        assert_eq!(led(&t)[0].0, "pending");
    }

    #[test]
    fn stop_halts_before_the_next_mail() {
        let z = live();
        let t = setup(&z);
        t.db.write(|c| store::add_mails(c, &z, &json!([{"id": "m2", "to": "b@example.com", "placeholders": {"gutschein": "2"}}]))).unwrap();
        let f = FakeTransport::new();
        let mut d = dg(&t, &z, "m1");
        d.extend(dg(&t, &z, "m2"));
        request_stop(&t.db).unwrap();
        // a stop left over from an earlier run is cleared when a new run starts
        let r = run_custom(&t.db, &z, &f, &ids(&["m1"]), &dg(&t, &z, "m1"), Duration::ZERO).unwrap();
        assert_eq!(r["sent"], 1);
        // a stop during a run skips every remaining row, claims nothing for them
        request_stop(&t.db).unwrap();
        let r = send_custom(&t.db, &z, &f, &ids(&["m2"]), &d, Duration::ZERO).unwrap();
        assert_eq!((r["sent"].as_i64(), r["skipped"].as_i64(), r["stopped"].as_bool()), (Some(0), Some(1), Some(true)));
        assert_eq!(f.sent_count(), 1);
        assert_eq!(led(&t).len(), 1);
        assert_eq!(t.db.read(|c| store::get_mail(c, "m2")).unwrap().unwrap().state, "ready");
    }

    #[test]
    fn definitive_4xx_is_failed() {
        let z = live();
        let t = setup(&z);
        let f = FakeTransport::new();
        f.then(Err(SendError::Failed("HTTP 422: invalid to".into())));
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &dg(&t, &z, "m1"), Duration::ZERO).unwrap();
        assert_eq!(r["failed"], 1);
        let l = led(&t);
        assert_eq!((l[0].0.as_str(), l[0].2.as_deref()), ("failed", Some("HTTP 422: invalid to")));
        assert_eq!(t.db.read(|c| store::get_mail(c, "m1")).unwrap().unwrap().state, "error");
    }

    #[test]
    fn stale_or_missing_digest_refused_at_send() {
        let z = live();
        let t = setup(&z);
        let f = FakeTransport::new();
        let old = dg(&t, &z, "m1");
        t.db.write(|c| store::update_row(c, &z, "m1", &json!({"placeholders": {"gutschein": "ZW-2"}}))).unwrap();
        assert!(precheck(&t.db, &z, &ids(&["m1"]), &old).unwrap_err().to_string().contains("stale"));
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &old, Duration::ZERO).unwrap();
        assert_eq!(r["results"][0]["error"], "stale confirmation");
        assert_eq!(f.sent_count(), 0);
        assert!(led(&t).is_empty(), "no claim for a refused row");
        t.db.write(|c| store::rearm(c, &z, "m1")).unwrap();
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &BTreeMap::new(), Duration::ZERO).unwrap();
        assert_eq!(r["results"][0]["error"], "not confirmed");
        assert!(precheck(&t.db, &z, &ids(&[]), &old).is_err());
        assert!(precheck(&t.db, &z, &ids(&["m1", "m1"]), &old).unwrap_err().to_string().contains("unique"));
        assert_eq!(f.sent_count(), 0);
    }

    #[test]
    fn send_refused_when_env_flag_off() {
        let mut z = testutil::zeitwerk();
        z.send_env = "MOD_MAIL_TEST_FLAG_NEVER_SET";
        let t = setup(&z);
        let f = FakeTransport::new();
        let d = dg(&t, &z, "m1");
        for e in [
            precheck(&t.db, &z, &ids(&["m1"]), &d).unwrap_err(),
            send_custom(&t.db, &z, &f, &ids(&["m1"]), &d, Duration::ZERO).unwrap_err(),
            send_test(&t.db, &z, &f, &TestReq { to: "me@example.com".into(), ..Default::default() }).unwrap_err(),
        ] {
            assert!(e.to_string().contains("MOD_MAIL_TEST_FLAG_NEVER_SET=on"), "{e}");
        }
        assert_eq!(f.sent_count(), 0);
        assert!(led(&t).is_empty());
        assert_eq!(t.db.read(|c| store::get_mail(c, "m1")).unwrap().unwrap().state, "ready");
    }

    #[test]
    fn send_refused_for_foreign_identity() {
        let z = live();
        let t = setup(&z);
        // a row that claims the TriebWerk identity (e.g. written straight into the table) is never sent here
        t.db.write(|c| Ok(c.execute("UPDATE mail_queue SET identity = 'quintlabs' WHERE id = 'm1'", [])?)).unwrap();
        let f = FakeTransport::new();
        assert!(t.db.read(|c| store::render_digest(c, &z, &store::get_mail(c, "m1")?.unwrap())).is_err());
        let r = send_custom(&t.db, &z, &f, &ids(&["m1"]), &BTreeMap::from([("m1".to_string(), "x".to_string())]), Duration::ZERO).unwrap();
        assert_eq!(r["failed"], 1);
        assert!(r["results"][0]["error"].as_str().unwrap().contains("not sent from this instance"));
        let e = send_test(&t.db, &z, &f, &TestReq { to: "me@example.com".into(), identity: Some("quintlabs".into()), ..Default::default() }).unwrap_err();
        assert!(e.to_string().contains("not sent from this instance"));
        assert_eq!(f.sent_count(), 0);
    }

    #[test]
    fn test_mail_goes_only_to_the_given_address() {
        let z = live();
        let t = setup(&z);
        let f = FakeTransport::new();
        let r = send_test(&t.db, &z, &f, &TestReq { to: "me@example.com".into(), id: Some("m1".into()), ..Default::default() }).unwrap();
        assert_eq!(r["ok"], true);
        let m = f.sent.lock().unwrap()[0].clone();
        assert_eq!((m.to.as_str(), m.cc.len(), m.bcc.len()), ("me@example.com", 0, 0));
        assert_eq!(m.subject, "[TEST] Guten Tag Anna");
        assert!(led(&t).is_empty(), "no ledger row");
        assert_eq!(t.db.read(|c| store::get_mail(c, "m1")).unwrap().unwrap().state, "ready");
        assert_eq!(t.db.read(|c| store::setting_get(c, "custom_test_to")).unwrap().as_deref(), Some("me@example.com"));
        // template test without a row: sample values fill the custom tokens
        send_test(&t.db, &z, &f, &TestReq { to: "me@example.com".into(), template: Some("default".into()), ..Default::default() }).unwrap();
        assert!(f.sent.lock().unwrap()[1].text.contains("[gutschein]"));
        assert!(send_test(&t.db, &z, &f, &TestReq { to: "me@example.com\r\nBcc: x@y.de".into(), ..Default::default() }).is_err());
    }

    #[test]
    fn reply_row_sends_threading_headers_and_logo_inline() {
        let mut z = live();
        let t = setup(&z);
        let logo = t.dir.join("red-signature.png");
        std::fs::write(&logo, b"PNG").unwrap();
        z.identities[0].logo = Some(logo);
        t.db.write(|c| store::add_mails(c, &z, &json!([{"id": "r1", "to": "a@b.de", "subject": "Re: Frage", "body": "Antwort\n\n{logo}\n\nGruß",
            "in_reply_to": "<m1@mail.x>", "references": "<m0@mail.x>", "quote_text": "Frage?", "quote_attribution": "Anna schrieb:"}]))).unwrap();
        let f = FakeTransport::new();
        send_custom(&t.db, &z, &f, &ids(&["r1"]), &dg(&t, &z, "r1"), Duration::ZERO).unwrap();
        let m = f.sent.lock().unwrap()[0].clone();
        assert_eq!(m.headers, vec![("In-Reply-To".to_string(), "<m1@mail.x>".to_string()), ("References".to_string(), "<m0@mail.x> <m1@mail.x>".to_string())]);
        assert!(m.text.ends_with("Anna schrieb:\n> Frage?"));
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].content_id.as_deref(), Some("red-signature.png"));
        assert!(m.html.unwrap().contains("cid:red-signature.png"));
    }
}
