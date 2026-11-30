//! HTTP routes, nested by the kernel at `/api/m/mail` behind login + CSRF + body limit (so the old tool's
//! same-origin / JSON-content-type guards are the kernel's job now). `routes()` runs once per process and
//! starts the background auto-recheck (every 60 s, batch 25 — only when Resend reads are allowed).
//!
//! GET  /config                      instance: lang, identities, features, send flag, remembered test address
//! GET  /custom/schema               machine-readable import contract (+ sample)
//! GET  /custom/sample.json          sample payload (download)
//! GET  /custom/queue                the queue with preview subject + confirmation digest per row
//! POST /custom/import               import JSON (≤ 2 MB) — NEVER sends
//! POST /custom/row/{id}             {action: update|ready|error|remove, …fields}
//! DELETE /custom/row/{id}           remove
//! GET  /custom/preview?id=|template= render without sending
//! GET  /custom/templates?name=      template names + one text
//! POST /custom/templates/{name}     save (previous text kept)
//! GET  /custom/status               current/last run
//! POST /custom/send                 {ids, digests} — checked now, then sent in the background
//! POST /custom/stop                 stop the running send before its next mail
//! POST /custom/test                 {to, id?|template?, name?, identity?} — one mail to `to` only
//! GET  /sent-out?category=&q=&limit=&offset=
//! POST /sent-out/refresh            {ids?, limit?} — Verify with Resend (owned ids only)
//! (feature followup) GET /followup?q= · GET /followup.csv · GET /followup/status · POST /followup/send
//!   {order_ids?, variants?} · POST /followup/stop · POST /followup/manual {order_id} · POST /followup/test
//!   {to, variant?} · GET /followup/templates?name= · POST /followup/templates/{name} · GET /followup/preview
//!   · POST /followup/repair
//! (feature overview) GET /overview
//! (feature newsletter) GET /newsletter · GET|POST /newsletter/template · POST /newsletter/generate {brief}
//!   · GET /newsletter/writer · POST /newsletter/preview {subject?, text} · POST /newsletter/subject {subject}
//!   · POST /newsletter/check {subject, text, identity?} → digest · POST /newsletter/test {to, subject, text}
//!   · POST /newsletter/send {subject, text, identity?, digest} (real send to the list, detached)
//!   · GET /newsletter/status · POST /newsletter/stop · POST /newsletter/unsub {email, remove?, note?}

use crate::followup::{self, RunReq};
use crate::newsletter;
use crate::send::{self, TestReq};
use crate::sentout::{self, RefreshOpts};
use crate::store::{self, KIND_CUSTOM};
use crate::transport::Transport;
use crate::MailInstance;
use anyhow::anyhow;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tower_core::module::Host;
use tower_core::module::web::{ApiError, User};

pub const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct St {
    pub host: Arc<Host>,
    pub inst: Arc<MailInstance>,
    pub transport: Arc<dyn Transport>,
}

type R = Result<Json<Value>, ApiError>;

fn bad(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, msg.into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, ApiError> {
    Ok(tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!("{e}"))??)
}

fn json_body(h: &HeaderMap, body: &Bytes) -> Result<Value, ApiError> {
    let ct = h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json") {
        return Err(bad(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Content-Type must be application/json"));
    }
    serde_json::from_slice(body).map_err(|_| bad(StatusCode::BAD_REQUEST, "request body must be valid JSON"))
}

fn fields_doc(inst: &MailInstance) -> Value {
    json!({
        "template": "optional default template name (string); per-mail `template` wins",
        "mails": "array of mail objects (required)",
        "mails[].id": "optional stable ref, [A-Za-z0-9._:-] 1..80; a re-import of the same id updates the row (a `sent` row is never overwritten). Generated if absent",
        "mails[].to": "required recipient address",
        "mails[].cc": "optional address or comma-separated list",
        "mails[].bcc": "optional address or comma-separated list",
        "mails[].name": "optional full name; feeds {first_name}/{last_name}",
        "mails[].subject": "optional subject: fills the template's {subject} slot when it has one, else overrides the template's subject line",
        "mails[].body": "optional body text: fills the template's {body} slot when it has one (must not repeat the signature or contain {logo}), else replaces the template body",
        "mails[].template": "optional template name for this mail (default: the batch template, else the identity's default template, else `default`)",
        "mails[].placeholders": "optional object of custom {token: value} pairs",
        "mails[].identity": format!("optional sending identity (one of {:?}, default `{}`); an unknown or foreign name lands the row in `error`", inst.identity_keys(), inst.identity_keys().first().copied().unwrap_or("")),
        "mails[].ref": "optional grouping ref",
        "mails[].attachments": "optional array of files to attach (max 5, max 10 MB each); an item is a local path or {\"path\": \"...\", \"filename\": \"...\"}; a missing file, a directory or an oversized file lands the row in `error`. The digest covers each file's bytes",
        "mails[].in_reply_to": "optional <Message-ID> this mail answers (threading header)",
        "mails[].references": "optional space-separated <Message-ID>s",
        "mails[].quote_text": "optional original text, quoted below the signature",
        "mails[].quote_attribution": "optional one line above the quote",
    })
}

async fn config(State(s): State<St>) -> R {
    let st = s.clone();
    let (test_to, fu_test_to) = blocking(move || st.host.db.read(|c| Ok((store::setting_get(c, "custom_test_to")?, followup::test_to(c)?)))).await?;
    Ok(Json(json!({
        "followup_test_to": fu_test_to, "newsletter_writer": s.inst.newsletter.writer.is_some(),
        "lang": s.inst.lang, "features": s.inst.features,
        "identities": s.inst.identities.iter().map(|i| json!({"key": i.key, "from": i.from, "reply_to": i.reply_to, "logo": i.logo.is_some()})).collect::<Vec<_>>(),
        "send_enabled": s.inst.send_enabled(), "send_env": s.inst.send_env, "fake_transport": s.inst.fake_transport(), "verify_enabled": s.inst.verify_enabled(),
        "test_to": test_to,
    })))
}

async fn schema(State(s): State<St>) -> Json<Value> {
    let base = format!("/api/m/{}", crate::ID);
    Json(json!({
        "ok": true, "version": 1,
        "import_endpoint": format!("{base}/custom/import"), "method": "POST", "content_type": "application/json",
        "list_endpoint": format!("{base}/custom/queue"), "sample_endpoint": format!("{base}/custom/sample.json"),
        "mcp_tools": ["mail_draft", "mail_preview", "mail_send", "mail_test", "mail_status", "mail_sent_out"],
        "payload": {"template": "default", "mails": [{"id": "string", "to": "a@b.de", "name": "string", "placeholders": {"token": "value"}}]},
        "fields": fields_doc(&s.inst), "states": store::STATES,
        "identities": {"names": s.inst.identity_keys(), "default": s.inst.identity_keys().first(),
                       "available": s.inst.identities.iter().map(|i| (i.key.clone(), json!({"from": i.from, "reply_to": i.reply_to, "logo": i.logo.is_some()}))).collect::<serde_json::Map<_, _>>()},
        "placeholders_builtin": ["{first_name}", "{last_name}", "{email}", "{to}"],
        "notes": [
            "Importing NEVER sends. It only writes the Custom queue.",
            "Every {token} in the chosen template must resolve or the row lands in `error`.",
            "A payload may be a bare array of mail objects, or {\"mails\": [...]}.",
            "Sending needs each row's confirmation digest (GET queue / MCP mail_preview); a stale digest is refused.",
            "The test send targets ONLY the supplied test address, never cc/bcc.",
        ],
        "sample": store::sample(s.inst.lang),
    }))
}

async fn sample(State(s): State<St>) -> Response {
    let body = serde_json::to_string_pretty(&store::sample(s.inst.lang)).unwrap_or_default() + "\n";
    ([(header::CONTENT_TYPE, "application/json"), (header::CONTENT_DISPOSITION, "attachment; filename=\"custom-sample.json\"")], body).into_response()
}

async fn queue(State(s): State<St>) -> R {
    let st = s.clone();
    blocking(move || {
        st.host.db.read(|c| {
            let rows: Vec<Value> = store::list_mails(c)?
                .into_iter()
                .map(|m| {
                    let ident = st.inst.identity(m.identity.as_deref()).map(|i| i.key.clone()).unwrap_or_else(|_| m.identity.clone().unwrap_or_default());
                    let preview_subject = m.subject.clone().or_else(|| store::render_row(c, &st.inst, &m).ok().map(|r| r.subject));
                    let digest = if m.state == "ready" { store::render_digest(c, &st.inst, &m).ok() } else { None };
                    let mut v = serde_json::to_value(&m).unwrap_or(Value::Null);
                    v["identity"] = json!(ident);
                    v["preview_subject"] = json!(preview_subject);
                    v["digest"] = json!(digest);
                    v
                })
                .collect();
            let names: Vec<String> = store::list_templates(c, KIND_CUSTOM)?.into_iter().map(|t| t.name).collect();
            Ok(Json(json!({"ok": true, "count": rows.len(), "stats": store::stats(c)?, "templates": names, "rows": rows})))
        })
    })
    .await
}

async fn import(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    if body.len() > MAX_IMPORT_BYTES {
        return Err(bad(StatusCode::PAYLOAD_TOO_LARGE, format!("payload too large (> {MAX_IMPORT_BYTES} bytes)")));
    }
    let payload = json_body(&h, &body)?;
    let st = s.clone();
    let mut out = blocking(move || st.host.db.write(|c| store::add_mails(c, &st.inst, &payload))).await?;
    out["ok"] = json!(true);
    Ok(Json(out))
}

async fn row_action(State(s): State<St>, Path(id): Path<String>, h: HeaderMap, body: Bytes) -> R {
    let data = json_body(&h, &body)?;
    let action = data["action"].as_str().unwrap_or("").trim().to_string();
    let st = s.clone();
    blocking(move || {
        let db = &st.host.db;
        let exists = db.read(|c| store::get_mail(c, &id))?.is_some();
        anyhow::ensure!(exists, "no mail with id {id:?} (not found)");
        Ok(Json(match action.as_str() {
            "remove" => {
                db.write(|c| store::remove_mail(c, &id))?;
                json!({"ok": true, "removed": id, "stats": db.read(store::stats)?})
            }
            "update" => json!({"ok": true, "row": db.write(|c| store::update_row(c, &st.inst, &id, &data))?, "stats": db.read(store::stats)?}),
            "ready" => {
                db.write(|c| store::rearm(c, &st.inst, &id))?;
                json!({"ok": true, "row": db.read(|c| store::get_mail(c, &id))?})
            }
            "error" => {
                db.write(|c| store::block(c, &id))?;
                json!({"ok": true, "row": db.read(|c| store::get_mail(c, &id))?})
            }
            a => anyhow::bail!("unknown action {a:?}"),
        }))
    })
    .await
    .map_err(|e| if e.1.contains("already sent") { ApiError(StatusCode::CONFLICT, e.1) } else { e })
}

async fn row_delete(State(s): State<St>, Path(id): Path<String>) -> R {
    let st = s.clone();
    blocking(move || {
        anyhow::ensure!(st.host.db.write(|c| store::remove_mail(c, &id))?, "no mail with id {id:?} (not found)");
        Ok(Json(json!({"ok": true, "removed": id, "stats": st.host.db.read(store::stats)?})))
    })
    .await
}

#[derive(Deserialize, Default)]
struct PreviewQ {
    id: Option<String>,
    template: Option<String>,
    name: Option<String>,
    to: Option<String>,
}

async fn preview(State(s): State<St>, Query(q): Query<PreviewQ>) -> R {
    let st = s.clone();
    blocking(move || {
        st.host.db.read(|c| {
            let id = q.id.clone().filter(|s| !s.trim().is_empty());
            let m = match &id {
                Some(id) => store::get_mail(c, id)?.ok_or_else(|| anyhow!("no mail with id {id:?} (not found)"))?,
                None => {
                    let t = q.template.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| store::DEFAULT_TEMPLATE.into());
                    store::QueueRow {
                        id: "preview".into(),
                        name: Some(q.name.clone().unwrap_or_else(|| st.inst.lang.t("Anna Müller", "Anna Miller").into())),
                        to_email: q.to.clone().unwrap_or_else(|| "preview@example.com".into()),
                        placeholders: store::sample_placeholders(c, &t)?,
                        template: Some(t),
                        ..Default::default()
                    }
                }
            };
            match store::render_row(c, &st.inst, &m) {
                Ok(r) => Ok(Json(json!({"ok": true, "id": id, "to": m.to_email, "cc": m.cc, "bcc": m.bcc, "subject": r.subject, "text": r.text, "html": r.html,
                                        "attachments": m.attachments, "identity": st.inst.identity(m.identity.as_deref()).map(|i| i.from.clone()).ok()}))),
                Err(e) => Ok(Json(json!({"ok": false, "error": e.to_string()}))),
            }
        })
    })
    .await
}

#[derive(Deserialize, Default)]
struct TplQ {
    name: Option<String>,
}

async fn templates(State(s): State<St>, Query(q): Query<TplQ>) -> R {
    let st = s.clone();
    blocking(move || {
        st.host.db.read(|c| {
            let names: Vec<String> = store::list_templates(c, KIND_CUSTOM)?.into_iter().map(|t| t.name).collect();
            let active = q.name.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| store::DEFAULT_TEMPLATE.into());
            let t = store::get_template(c, KIND_CUSTOM, &active)?;
            Ok(Json(json!({"ok": true, "names": names, "name": active, "text": t.as_ref().map(|t| t.text.clone()).unwrap_or_default(),
                           "prev_text": t.and_then(|t| t.prev_text), "placeholders_builtin": ["{first_name}", "{last_name}", "{email}", "{to}"]})))
        })
    })
    .await
}

async fn template_save(State(s): State<St>, Path(name): Path<String>, h: HeaderMap, body: Bytes) -> R {
    let data = json_body(&h, &body)?;
    let name = data["name"].as_str().map(str::to_string).filter(|s| !s.trim().is_empty()).unwrap_or(name);
    let text = data["text"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    blocking(move || {
        let (bytes, prev) = st.host.db.write(|c| store::save_template(c, KIND_CUSTOM, &name, &text))?;
        Ok(Json(json!({"ok": true, "name": name.trim(), "bytes": bytes, "prev_bytes": prev})))
    })
    .await
}

async fn run_status(State(s): State<St>) -> R {
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| store::run_status(c, KIND_CUSTOM))).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn send_route(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    let data = json_body(&h, &body)?;
    let ids: Vec<String> = match data["ids"].as_array() {
        Some(a) if !a.is_empty() => a.iter().map(|x| x.as_str().unwrap_or("").trim().to_string()).collect(),
        _ => return Err(bad(StatusCode::BAD_REQUEST, "ids must be a non-empty array of mail ids")),
    };
    let digests: BTreeMap<String, String> = data["digests"].as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect()).unwrap_or_default();
    let st = s.clone();
    let (i2, d2) = (ids.clone(), digests.clone());
    let recipients = blocking(move || {
        let r = st.host.db.read(|c| store::run_status(c, KIND_CUSTOM))?;
        anyhow::ensure!(r["running"] != json!(true), "a Custom run is already in progress");
        send::precheck(&st.host.db, &st.inst, &i2, &d2)
    })
    .await
    .map_err(|e| {
        let code = if e.1.contains("switched off") {
            StatusCode::FORBIDDEN
        } else if e.1.contains("stale") || e.1.contains("not ready") || e.1.contains("in progress") {
            StatusCode::CONFLICT
        } else {
            e.0
        };
        ApiError(code, e.1)
    })?;
    // detached run (the request returns at once; the page polls /custom/status)
    let st = s.clone();
    let count = ids.len();
    tokio::task::spawn_blocking(move || {
        let r = send::run_custom(&st.host.db, &st.inst, st.transport.as_ref(), &ids, &digests, send::PACE);
        if let Err(e) = &r {
            tracing::warn!("mail: custom run failed: {e:#}");
        }
        st.host.emit("mail_send", &[], crate::ID, None);
    });
    Ok(Json(json!({"ok": true, "started": true, "count": count, "recipients": recipients})))
}

async fn stop_route(State(s): State<St>) -> R {
    let st = s.clone();
    blocking(move || send::request_stop(&st.host.db)).await?;
    Ok(Json(json!({"ok": true, "stopping": true})))
}

async fn test_route(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    let data = json_body(&h, &body)?;
    let g = |k: &str| data[k].as_str().map(str::to_string);
    let req = TestReq { to: g("to").unwrap_or_default(), id: g("id"), template: g("template"), name: g("name"), identity: g("identity") };
    let st = s.clone();
    blocking(move || send::send_test(&st.host.db, &st.inst, st.transport.as_ref(), &req)).await.map(Json).map_err(|e| if e.1.contains("switched off") { ApiError(StatusCode::FORBIDDEN, e.1) } else { e })
}

#[derive(Deserialize, Default)]
struct SoQ {
    category: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn sent_out(State(s): State<St>, Query(q): Query<SoQ>) -> R {
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| sentout::history(c, st.inst.lang, q.category.as_deref().unwrap_or("all"), q.q.as_deref().unwrap_or(""), q.limit.unwrap_or(50), q.offset.unwrap_or(0)))).await?;
    v["ok"] = json!(true);
    v["verify_enabled"] = json!(s.inst.verify_enabled());
    Ok(Json(v))
}

async fn sent_out_refresh(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    let data = if body.is_empty() { json!({}) } else { json_body(&h, &body)? };
    if !s.inst.verify_enabled() {
        return Err(bad(StatusCode::FORBIDDEN, format!("provider checks are off on this server ({}=on or {}=on is not set)", s.inst.send_env, s.inst.verify_env)));
    }
    let limit = data["limit"].as_u64().unwrap_or(25).clamp(1, 100) as usize;
    let ids: Vec<String> = data["ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    let st = s.clone();
    let mut sum = blocking(move || {
        let ids = st.host.db.read(|c| if ids.is_empty() { sentout::newest_ids(c, limit) } else { sentout::owned(c, &ids) })?;
        Ok(sentout::refresh(&st.host.db, st.transport.as_ref(), &ids, RefreshOpts { limit, ..Default::default() }))
    })
    .await?;
    sum["ok"] = json!(true);
    s.host.emit("mail_send", &[], crate::ID, None);
    Ok(Json(sum))
}


// ── Follow-up (feature `followup`) ─────────────────────────────────────────────────────────────

fn fu_src(s: &St) -> Result<Arc<dyn crate::FollowupSource>, ApiError> {
    if !s.inst.features.followup {
        return Err(bad(StatusCode::NOT_FOUND, "follow-up is not enabled on this instance (not found)"));
    }
    s.inst.followup_source.clone().ok_or_else(|| bad(StatusCode::NOT_FOUND, "no follow-up source configured (not found)"))
}

#[derive(Deserialize, Default)]
struct FuQ {
    q: Option<String>,
    name: Option<String>,
    template: Option<String>,
}

async fn fu_list(State(s): State<St>, Query(q): Query<FuQ>) -> R {
    let src = fu_src(&s)?;
    let st = s.clone();
    let mut v = blocking(move || followup::worklist(&st.host.db, &st.inst, src.as_ref(), q.q.as_deref().unwrap_or(""), followup::today())).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn fu_csv(State(s): State<St>) -> Result<Response, ApiError> {
    let src = fu_src(&s)?;
    let st = s.clone();
    let body = blocking(move || {
        let today = followup::today();
        let cfg = st.host.db.read(followup::load_cfg)?;
        let os = followup::orders(&st.host.db, src.as_ref(), &cfg, today)?;
        let (mut el, _) = st.host.db.read(|c| followup::select(c, &os, &cfg, today, followup::now_naive()))?;
        el.sort_by(|a, b| b.sale_date.cmp(&a.sale_date));
        Ok(followup::csv(&el, st.inst.lang))
    })
    .await?;
    let name = format!("attachment; filename=\"zeitwerk-followup-{}.csv\"", followup::today().format("%Y-%m-%d"));
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, name)], body).into_response())
}

async fn fu_status(State(s): State<St>) -> R {
    fu_src(&s)?;
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| store::run_status(c, followup::KIND))).await?;
    let st = s.clone();
    v["test_to"] = json!(blocking(move || st.host.db.read(followup::test_to)).await?);
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn fu_send(State(s): State<St>, Extension(u): Extension<User>, h: HeaderMap, body: Bytes) -> R {
    let src = fu_src(&s)?;
    let data = if body.is_empty() { json!({}) } else { json_body(&h, &body)? };
    let req: RunReq = serde_json::from_value(data).map_err(|e| bad(StatusCode::BAD_REQUEST, format!("bad request: {e}")))?;
    let st = s.clone();
    blocking(move || {
        send::require_send_enabled(&st.inst)?;
        let r = st.host.db.read(|c| store::run_status(c, followup::KIND))?;
        anyhow::ensure!(r["running"] != json!(true), "a follow-up run is already in progress");
        Ok(())
    })
    .await
    .map_err(|e| ApiError(if e.1.contains("switched off") { StatusCode::FORBIDDEN } else if e.1.contains("in progress") { StatusCode::CONFLICT } else { e.0 }, e.1))?;
    let st = s.clone();
    let actor = u.name.clone();
    tokio::task::spawn_blocking(move || {
        let r = followup::run(&st.host.db, &st.inst, src.as_ref(), st.transport.as_ref(), &req, &actor, followup::today(), send::PACE);
        if let Err(e) = &r {
            tracing::warn!("mail: follow-up run failed: {e:#}");
        }
        st.host.emit("mail_send", &[], crate::ID, None);
        st.host.emit("clients", &[], &actor, None);
    });
    Ok(Json(json!({"ok": true, "started": true})))
}

async fn fu_stop(State(s): State<St>) -> R {
    fu_src(&s)?;
    let st = s.clone();
    blocking(move || st.host.db.write(|c| store::setting_set(c, followup::STOP_KEY, "1"))).await?;
    Ok(Json(json!({"ok": true, "stopping": true})))
}

async fn fu_manual(State(s): State<St>, Extension(u): Extension<User>, h: HeaderMap, body: Bytes) -> R {
    let src = fu_src(&s)?;
    let data = json_body(&h, &body)?;
    let oid = data["order_id"].as_i64().ok_or_else(|| bad(StatusCode::BAD_REQUEST, "order_id (integer) required"))?;
    let st = s.clone();
    let actor = u.name.clone();
    let v = blocking(move || {
        let r = st.host.db.read(|c| store::run_status(c, followup::KIND))?;
        anyhow::ensure!(r["running"] != json!(true), "a follow-up run is in progress - wait a moment");
        followup::mark_manual(&st.host.db, src.as_ref(), oid, &actor, followup::today())
    })
    .await?;
    s.host.emit("mail_send", &[], crate::ID, None);
    Ok(Json(v))
}

async fn fu_test(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    let src = fu_src(&s)?;
    let data = json_body(&h, &body)?;
    let to = data["to"].as_str().unwrap_or("").to_string();
    let variant = data["variant"].as_str().map(str::to_string);
    let st = s.clone();
    blocking(move || followup::send_test(&st.host.db, &st.inst, src.as_ref(), st.transport.as_ref(), &to, variant.as_deref(), followup::today()))
        .await
        .map(Json)
        .map_err(|e| if e.1.contains("switched off") { ApiError(StatusCode::FORBIDDEN, e.1) } else { e })
}

async fn fu_templates(State(s): State<St>, Query(q): Query<FuQ>) -> R {
    fu_src(&s)?;
    let st = s.clone();
    blocking(move || {
        st.host.db.read(|c| {
            let name = q.name.clone().filter(|n| followup::TEMPLATES.contains(&n.as_str())).unwrap_or_else(|| "de".into());
            let t = store::get_template(c, followup::KIND, &name)?;
            Ok(Json(json!({"ok": true, "names": followup::TEMPLATES, "name": name, "text": t.as_ref().map(|t| t.text.clone()).unwrap_or_default(),
                           "prev_text": t.and_then(|t| t.prev_text), "placeholders": ["{first_name}", "{last_name}", "{discount_link}", "{review_link}", "{logo}"]})))
        })
    })
    .await
}

async fn fu_template_save(State(s): State<St>, Path(name): Path<String>, h: HeaderMap, body: Bytes) -> R {
    fu_src(&s)?;
    let data = json_body(&h, &body)?;
    let text = data["text"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    blocking(move || {
        let (bytes, prev) = st.host.db.write(|c| followup::save_template(c, &name, &text))?;
        Ok(Json(json!({"ok": true, "name": name, "bytes": bytes, "prev_bytes": prev})))
    })
    .await
}

async fn fu_preview(State(s): State<St>, Query(q): Query<FuQ>) -> R {
    fu_src(&s)?;
    let st = s.clone();
    blocking(move || followup::preview(&st.host.db, &st.inst, q.template.as_deref().unwrap_or("de"), q.name.as_deref())).await.map(Json)
}

async fn fu_repair(State(s): State<St>, Extension(u): Extension<User>) -> R {
    let src = fu_src(&s)?;
    let st = s.clone();
    let mut v = blocking(move || followup::repair(&st.host.db, src.as_ref(), &u.name)).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

// ── Overview (feature `overview`) ──────────────────────────────────────────────────────────────

async fn overview(State(s): State<St>) -> R {
    if !s.inst.features.overview {
        return Err(bad(StatusCode::NOT_FOUND, "overview is not enabled on this instance (not found)"));
    }
    let st = s.clone();
    blocking(move || {
        let customers = match &st.inst.followup_source {
            Some(src) => src.overview(&st.host.db)?,
            None => Value::Null,
        };
        let ledger = st.host.db.read(followup::ledger_counts)?;
        let queue = st.host.db.read(store::stats)?;
        Ok(Json(json!({"ok": true, "customers": customers, "ledger": ledger, "queue": queue})))
    })
    .await
}

// ── Newsletter (feature `newsletter`) ──────────────────────────────────────────────────────────

fn nl_on(s: &St) -> Result<(), ApiError> {
    if s.inst.features.newsletter { Ok(()) } else { Err(bad(StatusCode::NOT_FOUND, "newsletter is not enabled on this instance (not found)")) }
}

async fn nl_get(State(s): State<St>) -> R {
    nl_on(&s)?;
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| newsletter::overview(c, &st.inst, &st.host.data))).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn nl_template(State(s): State<St>) -> R {
    nl_on(&s)?;
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(newsletter::template)).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn nl_template_save(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let text = data["text"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    blocking(move || st.host.db.write(|c| newsletter::save_template(c, &text))).await.map(Json)
}

async fn nl_generate(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let brief = data["brief"].as_str().unwrap_or("").to_string();
    if brief.trim().is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "brief is empty"));
    }
    if brief.chars().count() > newsletter::MAX_BRIEF {
        return Err(bad(StatusCode::PAYLOAD_TOO_LARGE, format!("brief too large (> {} characters)", newsletter::MAX_BRIEF)));
    }
    if s.inst.newsletter.writer.is_none() {
        return Err(bad(StatusCode::CONFLICT, s.inst.lang.t("kein Newsletter-Schreiber für diese Instanz konfiguriert", "no newsletter writer is configured for this instance")));
    }
    if newsletter::writer_status(&s.host.data)["state"] == "running" {
        return Err(bad(StatusCode::CONFLICT, s.inst.lang.t("der Schreiber läuft bereits", "the writer is already running")));
    }
    // detached: the page polls /newsletter/writer (minute-scale run, 900 s cap)
    let st = s.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = newsletter::run_writer(&st.inst, &st.host.data, &brief, newsletter::WRITER_TIMEOUT) {
            tracing::warn!("mail: newsletter writer: {e:#}");
        }
    });
    Ok(Json(json!({"ok": true, "started": true})))
}

async fn nl_writer(State(s): State<St>) -> R {
    nl_on(&s)?;
    let mut v = newsletter::writer_status(&s.host.data);
    v["ok"] = json!(true);
    v["configured"] = json!(s.inst.newsletter.writer.is_some());
    Ok(Json(v))
}

fn nl_draft(data: &Value) -> newsletter::Draft {
    let g = |k: &str| data[k].as_str().unwrap_or("").to_string();
    newsletter::Draft { subject: g("subject"), text: g("text"), identity: data["identity"].as_str().map(str::to_string).filter(|s| !s.trim().is_empty()) }
}

fn nl_code(e: ApiError) -> ApiError {
    if e.1.contains("switched off") {
        ApiError(StatusCode::FORBIDDEN, e.1)
    } else if e.1.contains("stale") || e.1.contains("in progress") || e.1.contains("no recipients") || e.1.contains("keine Empfänger") {
        ApiError(StatusCode::CONFLICT, e.1)
    } else {
        e
    }
}

async fn nl_preview(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let d = nl_draft(&json_body(&h, &body)?);
    let st = s.clone();
    blocking(move || st.host.db.read(|c| newsletter::preview(c, &st.inst, &d))).await.map(Json)
}

async fn nl_subject_save(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let subject = data["subject"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    blocking(move || st.host.db.write(|c| newsletter::save_subject(c, &subject))).await?;
    Ok(Json(json!({"ok": true})))
}

/// The confirmation step: recipient count, exclusions, rendered mail and the digest the send must carry.
async fn nl_check(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let d = nl_draft(&json_body(&h, &body)?);
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| newsletter::check(c, &st.inst, &d))).await?;
    v["send_enabled"] = json!(s.inst.send_enabled());
    Ok(Json(v))
}

async fn nl_test(State(s): State<St>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let d = nl_draft(&data);
    let to = data["to"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    blocking(move || newsletter::send_test(&st.host.db, &st.inst, st.transport.as_ref(), &d, &to)).await.map(Json).map_err(nl_code)
}

/// Start the real send (detached; the page polls /newsletter/status). Needs the digest from /newsletter/check.
async fn nl_send(State(s): State<St>, Extension(u): Extension<User>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let d = nl_draft(&data);
    let digest = data["digest"].as_str().unwrap_or("").to_string();
    let st = s.clone();
    let (d2, g2) = (d.clone(), digest.clone());
    let ck = blocking(move || newsletter::precheck(&st.host.db, &st.inst, &d2, &g2)).await.map_err(nl_code)?;
    let st = s.clone();
    let actor = u.name.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = newsletter::run_campaign(&st.host.db, &st.inst, st.transport.as_ref(), &d, &digest, &actor, send::PACE) {
            tracing::warn!("mail: newsletter run failed: {e:#}");
        }
        st.host.emit("mail_send", &[], crate::ID, None);
    });
    Ok(Json(json!({"ok": true, "started": true, "recipients": ck["recipients"], "to_send": ck["to_send"]})))
}

async fn nl_status(State(s): State<St>) -> R {
    nl_on(&s)?;
    let st = s.clone();
    let mut v = blocking(move || st.host.db.read(|c| store::run_status(c, newsletter::KIND))).await?;
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn nl_stop(State(s): State<St>) -> R {
    nl_on(&s)?;
    let st = s.clone();
    blocking(move || newsletter::request_stop(&st.host.db)).await?;
    Ok(Json(json!({"ok": true, "stopping": true})))
}

/// `{email, remove?, note?}` — add or drop a local opt-out.
async fn nl_unsub(State(s): State<St>, Extension(u): Extension<User>, h: HeaderMap, body: Bytes) -> R {
    nl_on(&s)?;
    let data = json_body(&h, &body)?;
    let email = data["email"].as_str().unwrap_or("").to_string();
    let remove = data["remove"].as_bool().unwrap_or(false);
    let note = data["note"].as_str().map(str::to_string);
    let st = s.clone();
    blocking(move || newsletter::unsubscribe(&st.host.db, &st.inst, &email, remove, &u.name, note.as_deref())).await.map(Json)
}

/// The router (relative paths; the kernel nests it at `/api/m/mail`). Starts the auto-recheck task when a
/// tokio runtime is present (always, inside the server).
pub fn routes(host: Arc<Host>, inst: Arc<MailInstance>, transport: Arc<dyn Transport>) -> Router {
    let st = St { host, inst, transport };
    start_auto_recheck(&st);
    start_inbox_sync(&st);
    router(st)
}

/// Every route: the request user must be on the instance's allow-list (403 otherwise).
async fn gate(State(s): State<St>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let user = req.extensions().get::<User>().map(|u| u.name.clone()).unwrap_or_default();
    if !s.inst.allows(&user) {
        return ApiError(StatusCode::FORBIDDEN, s.inst.lang.t("Mail ist für diesen Benutzer nicht freigegeben", "mail is not enabled for this user").into()).into_response();
    }
    next.run(req).await
}

/// The routes without the background task (tests).
pub fn router(st: St) -> Router {
    Router::new()
        .route("/config", get(config))
        .route("/custom/schema", get(schema))
        .route("/custom/sample.json", get(sample))
        .route("/custom/queue", get(queue))
        .route("/custom/import", post(import))
        .route("/custom/row/{id}", post(row_action).delete(row_delete))
        .route("/custom/preview", get(preview))
        .route("/custom/templates", get(templates))
        .route("/custom/templates/{name}", post(template_save))
        .route("/custom/status", get(run_status))
        .route("/custom/send", post(send_route))
        .route("/custom/stop", post(stop_route))
        .route("/custom/test", post(test_route))
        .route("/sent-out", get(sent_out))
        .route("/sent-out/refresh", post(sent_out_refresh))
        .route("/followup", get(fu_list))
        .route("/followup.csv", get(fu_csv))
        .route("/followup/status", get(fu_status))
        .route("/followup/send", post(fu_send))
        .route("/followup/stop", post(fu_stop))
        .route("/followup/manual", post(fu_manual))
        .route("/followup/test", post(fu_test))
        .route("/followup/templates", get(fu_templates))
        .route("/followup/templates/{name}", post(fu_template_save))
        .route("/followup/preview", get(fu_preview))
        .route("/followup/repair", post(fu_repair))
        .route("/overview", get(overview))
        .route("/newsletter", get(nl_get))
        .route("/newsletter/template", get(nl_template).post(nl_template_save))
        .route("/newsletter/generate", post(nl_generate))
        .route("/newsletter/writer", get(nl_writer))
        .route("/newsletter/preview", post(nl_preview))
        .route("/newsletter/subject", post(nl_subject_save))
        .route("/newsletter/check", post(nl_check))
        .route("/newsletter/test", post(nl_test))
        .route("/newsletter/send", post(nl_send))
        .route("/newsletter/status", get(nl_status))
        .route("/newsletter/stop", post(nl_stop))
        .route("/newsletter/unsub", post(nl_unsub))
        .route_layer(axum::middleware::from_fn_with_state(st.clone(), gate))
        .with_state(st)
}

/// Every 5 min: the read-only IMAP sync into `mail_inbox` (ADR 0035). Only when `MAIL_INBOX_SYNC=1` is set on the
/// service (TriebWerk's unit; never a dev server), so the mailbox is polled by one instance.
fn start_inbox_sync(st: &St) {
    if !crate::inbox::sync_enabled() || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let s2 = st.clone();
            match tokio::task::spawn_blocking(move || crate::inbox::sync_live(&s2.host.db, &s2.host.data)).await {
                Ok(Ok(v)) => {
                    let added = v["added"].as_u64().unwrap_or(0);
                    if added > 0 {
                        tracing::info!("mail: inbox sync added {added}");
                    }
                }
                // the error text never contains the credential (imap::Client scrubs it)
                Ok(Err(e)) => tracing::warn!("mail: inbox sync failed: {e}"),
                Err(e) => tracing::warn!("mail: inbox sync panicked: {e}"),
            }
        }
    });
}

/// Every 60 s: verify the oldest ≤ 25 non-terminal ledger ids. Only when Resend reads are allowed (send flag
/// or verify flag on), so a dev server on a DB copy never calls the provider.
fn start_auto_recheck(st: &St) {
    if !st.inst.verify_enabled() || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(sentout::AUTO_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let s2 = st.clone();
            match tokio::task::spawn_blocking(move || sentout::auto_sweep(&s2.host.db, s2.transport.as_ref())).await {
                Ok(v) if v["checked"].as_i64().unwrap_or(0) > 0 => st.host.emit("mail_send", &[], crate::ID, None),
                Ok(_) => {}
                Err(e) => tracing::warn!("mail: auto-recheck sweep panicked: {e}"), // the worker never dies on one bad sweep
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use crate::transport::FakeTransport;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn app(inst: MailInstance, t: &testutil::TempDb, f: Arc<FakeTransport>) -> Router {
        let db = tower_core::Db::open(&t.dir.join("t.db")).unwrap();
        let host = Arc::new(Host { db: Arc::new(db), data: t.dir.clone(), events: tokio::sync::broadcast::channel(8).0 });
        router(St { host, inst: Arc::new(inst), transport: f })
    }
    async fn call(r: &Router, m: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut b = Request::builder().method(m).uri(uri).extension(User { name: "philip".into(), csrf: String::new() });
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        let req = b.body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty)).unwrap();
        let res = r.clone().oneshot(req).await.unwrap();
        let st = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 4 << 20).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn import_queue_send_sent_out_over_http() {
        let t = testutil::db();
        let f = Arc::new(FakeTransport::new());
        let r = app(send::tests::live(), &t, f.clone());
        let (s, v) = call(&r, "GET", "/custom/schema", None).await;
        assert_eq!((s, v["identities"]["names"].clone()), (StatusCode::OK, json!(["zeitwerk", "support"])));
        let (s, _) = call(&r, "POST", "/custom/import", None).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let (s, v) = call(&r, "POST", "/custom/import", Some(json!({"mails": [{"id": "h1", "name": "Anna", "to": "anna@example.com", "placeholders": {"gutschein": "1"}}]}))).await;
        assert_eq!((s, v["imported"].as_i64()), (StatusCode::OK, Some(1)));
        let (_, q) = call(&r, "GET", "/custom/queue", None).await;
        let digest = q["rows"][0]["digest"].as_str().unwrap().to_string();
        let (s, v) = call(&r, "POST", "/custom/send", Some(json!({"ids": ["h1"], "digests": {"h1": "0000"}}))).await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        let (s, v) = call(&r, "POST", "/custom/send", Some(json!({"ids": ["h1"], "digests": {"h1": digest}}))).await;
        assert_eq!((s, v["started"].as_bool()), (StatusCode::OK, Some(true)));
        for _ in 0..100 {
            if f.sent_count() == 1 && call(&r, "GET", "/custom/status", None).await.1["running"] == false {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (_, so) = call(&r, "GET", "/sent-out?category=custom", None).await;
        assert_eq!((so["total"].as_i64(), so["rows"][0]["status"].as_str()), (Some(1), Some("accepted")));
        let (s, _) = call(&r, "POST", "/custom/send", Some(json!({"ids": ["h1"], "digests": {"h1": digest}}))).await;
        assert_eq!(s, StatusCode::CONFLICT, "sent row is not ready any more");
        let (s, _) = call(&r, "POST", "/custom/row/h1", Some(json!({"action": "update", "to": "x@y.de"}))).await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(f.sent_count(), 1);
    }

    #[tokio::test]
    async fn send_and_verify_forbidden_when_flag_off() {
        let t = testutil::db();
        let f = Arc::new(FakeTransport::new());
        let mut z = testutil::zeitwerk();
        z.send_env = "MOD_MAIL_TEST_HTTP_NEVER_SET";
        z.verify_env = "MOD_MAIL_TEST_HTTP_NEVER_SET_V";
        let r = app(z, &t, f.clone());
        call(&r, "POST", "/custom/import", Some(json!([{"id": "h1", "to": "anna@example.com", "placeholders": {"gutschein": "1"}}]))).await;
        let (_, q) = call(&r, "GET", "/custom/queue", None).await;
        let d = q["rows"][0]["digest"].as_str().unwrap().to_string();
        let (s, v) = call(&r, "POST", "/custom/send", Some(json!({"ids": ["h1"], "digests": {"h1": d}}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
        let (s, _) = call(&r, "POST", "/custom/test", Some(json!({"to": "me@example.com"}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = call(&r, "POST", "/sent-out/refresh", Some(json!({}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (_, c) = call(&r, "GET", "/config", None).await;
        assert_eq!(c["send_enabled"], false);
        assert_eq!(f.sent_count(), 0);
    }

    #[tokio::test]
    async fn followup_newsletter_overview_over_http() {
        let t = testutil::db();
        t.db.write(|c| followup::seed_templates(c)).unwrap();
        let f = Arc::new(FakeTransport::new());
        let mut z = send::tests::live();
        let host = Arc::new(followup::tests::Host {
            orders: vec![followup::tests::order(1, &(followup::today() - chrono::Duration::days(20)).format("%Y-%m-%d").to_string(), 1, "a@x.de")],
            ..Default::default()
        });
        z.followup_source = Some(host.clone());
        let r = app(z, &t, f.clone());
        let (s, v) = call(&r, "GET", "/followup", None).await;
        assert_eq!((s, v["total"].as_i64(), v["near_miss"].as_i64()), (StatusCode::OK, Some(1), Some(0)), "{v}");
        assert!(v["rule"].as_str().unwrap().contains("Abgeschlossen"));
        let (s, _) = call(&r, "POST", "/followup/test", Some(json!({"to": "me@example.com"}))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(f.sent.lock().unwrap()[0].subject, "[TEST] (Zeitwerk Home) Ihr Einkauf");
        let (s, _) = call(&r, "POST", "/followup/send", Some(json!({}))).await;
        assert_eq!(s, StatusCode::OK);
        for _ in 0..100 {
            if call(&r, "GET", "/followup/status", None).await.1["last"]["sent"] == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(host.marked.lock().unwrap().clone(), vec![(1, "philip".to_string())], "writeback with the request user as actor");
        let (_, so) = call(&r, "GET", "/sent-out?category=followup", None).await;
        assert_eq!(so["total"], 1);
        let (_, v) = call(&r, "GET", "/followup", None).await;
        assert_eq!(v["total"], 0, "sent → off the worklist");
        let (s, ov) = call(&r, "GET", "/overview", None).await;
        assert_eq!((s, ov["ledger"]["total"].as_i64()), (StatusCode::OK, Some(1)));
        let (_, nl) = call(&r, "GET", "/newsletter", None).await;
        assert_eq!((nl["subscribers"]["configured"].as_bool(), nl["writer_configured"].as_bool()), (Some(false), Some(false)));
        let (s, _) = call(&r, "POST", "/newsletter/generate", Some(json!({"brief": "x"}))).await;
        assert_eq!(s, StatusCode::CONFLICT, "no writer configured");
        let (s, _) = call(&r, "POST", "/newsletter/send", Some(json!({"subject": "Hallo", "text": "Hallo", "digest": "x"}))).await;
        assert_eq!(s, StatusCode::CONFLICT, "no recipient list configured → nothing to send");
        assert_eq!(f.sent_count(), 2);
        // allow-list: the Zeitwerk instance is Philip's only
        let req = Request::builder().uri("/config").extension(User { name: "artur".into(), csrf: String::new() }).body(Body::empty()).unwrap();
        assert_eq!(r.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
        // the private instance has no follow-up / overview
        let t2 = testutil::db();
        let p = app(MailInstance::private(), &t2, f.clone());
        assert_eq!(call(&p, "GET", "/followup", None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&p, "GET", "/overview", None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&p, "GET", "/newsletter", None).await.0, StatusCode::OK);
    }
}
