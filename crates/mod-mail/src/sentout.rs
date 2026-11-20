//! Sent Out: the read model over `mail_send` (ledger + folded-in Resend evidence) and provider verification.
//! Port of `shared/sent_out.py`.
//!
//! An ACCEPTANCE (the provider returned an id) is not a DELIVERY: a ledger row `sent` shows as `accepted`
//! until the provider's own `last_event` says more. Verification is read-only (`GET /emails/{id}`), only for
//! ids the ledger owns, bounded, paced, and stops on auth loss or rate limiting. A status merge never
//! regresses a terminal event (a late `sent` cannot erase a `delivered`; an `opened` never replaces one).

use crate::Lang;
use crate::transport::{MESSAGE_ID_RE, Transport};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tower_core::{Db, now};

pub const TERMINAL: &[&str] = &["delivered", "bounced", "failed", "complained", "suppressed", "canceled"];
pub const CATEGORIES: &[&str] = &["all", "followup", "newsletter", "custom"];
/// Display codes in legend order.
pub const CODES: &[&str] = &["delivered", "accepted", "delayed", "bounced", "failed", "complained", "suppressed", "canceled", "claimed", "unverified", "unknown"];
pub const LEGACY_SUBJECT_EN: &str = "(subject not recorded)";
pub const LEGACY_SUBJECT_DE: &str = "(Betreff nicht erfasst)";
/// Minimum gap between two provider requests, enforced even after an error.
pub const MIN_INTERVAL: Duration = Duration::from_millis(600);
/// Auto-recheck cadence and batch (as the old worker).
pub const AUTO_INTERVAL: Duration = Duration::from_secs(60);
pub const AUTO_BATCH: usize = 25;

/// Delivery class of one provider event; `None` for engagement-only (`opened`, `clicked`) or unknown events.
pub fn delivery_class(ev: Option<&str>) -> Option<&'static str> {
    Some(match ev?.trim().to_lowercase().as_str() {
        "sent" | "queued" | "scheduled" => "accepted",
        "delivered" => "delivered",
        "delivery_delayed" => "delayed",
        "bounced" => "bounced",
        "failed" => "failed",
        "complained" => "complained",
        "suppressed" => "suppressed",
        "canceled" => "canceled",
        _ => return None,
    })
}

/// Fold a newly observed event onto the previous one without regressing.
pub fn merge_event(prev: Option<&str>, new: Option<&str>) -> Option<String> {
    let Some(n) = new.filter(|s| !s.trim().is_empty()) else { return prev.map(str::to_string) };
    let nc = delivery_class(Some(n));
    let pc = delivery_class(prev);
    match nc {
        None => Some(prev.unwrap_or(n).to_string()),
        Some(nc) if pc.is_some_and(|p| TERMINAL.contains(&p)) && !TERMINAL.contains(&nc) => prev.map(str::to_string),
        _ => Some(n.to_string()),
    }
}

/// The ledger status + provider evidence → one display code.
pub fn effective_status(ledger: Option<&str>, resend_id: Option<&str>, delivery: Option<&str>) -> String {
    let ls = ledger.unwrap_or("").trim().to_lowercase();
    let has_id = resend_id.is_some_and(|s| !s.trim().is_empty());
    match ls.as_str() {
        "failed" => "failed".into(),
        "pending" => "claimed".into(),
        "sent" | "ok" if !has_id => "unverified".into(),
        "sent" | "ok" => delivery.unwrap_or("accepted").into(),
        _ => delivery.map(str::to_string).unwrap_or_else(|| if has_id { "accepted".into() } else { "unknown".into() }),
    }
}

/// (emoji, label) of a display code.
pub fn status_meta(code: &str, lang: Lang) -> (&'static str, &'static str) {
    match code {
        "delivered" => ("✅", lang.t("Zugestellt", "Delivered")),
        "accepted" => ("📮", lang.t("Angenommen (noch nicht bestätigt)", "Accepted (not yet verified)")),
        "delayed" => ("🕗", lang.t("Verzögert", "Delayed")),
        "bounced" => ("⛔", lang.t("Unzustellbar", "Bounced")),
        "failed" => ("❌", lang.t("Fehlgeschlagen", "Failed")),
        "complained" => ("🚫", lang.t("Als Spam gemeldet", "Complained (spam)")),
        "suppressed" => ("🚫", lang.t("Unterdrückt", "Suppressed")),
        "canceled" => ("⛔", lang.t("Storniert", "Canceled")),
        "claimed" => ("⏳", lang.t("Beansprucht (vom Anbieter nicht bestätigt)", "Claimed (not confirmed by provider)")),
        "unverified" => ("⚠️", lang.t("Unbestätigt (keine Anbieter-ID)", "Unverified (no provider id)")),
        _ => ("❓", lang.t("Unbekannt", "Unknown")),
    }
}

pub fn legend(lang: Lang) -> Value {
    Value::Object(CODES.iter().map(|c| (c.to_string(), json!({"emoji": status_meta(c, lang).0, "label": status_meta(c, lang).1}))).collect())
}

pub fn category_of(kind: Option<&str>) -> &'static str {
    match kind.unwrap_or("").trim().to_lowercase().as_str() {
        "followup" => "followup",
        "newsletter" => "newsletter",
        "custom" => "custom",
        _ => "other",
    }
}

pub fn category_label(kind: Option<&str>, lang: Lang) -> String {
    match category_of(kind) {
        "followup" => "Follow-up".into(),
        "newsletter" => "Newsletter".into(),
        "custom" => lang.t("Eigene Mail", "Custom").into(),
        _ => {
            let k = kind.unwrap_or("").trim();
            let mut c = k.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_else(|| lang.t("Sonstige", "Other").into())
        }
    }
}

/// Record one provider observation on the ledger row(s) with this message id. `error` = a check failure, kept
/// apart from `last_event` (a network blip never erases a proven state). Subject only fills a gap.
pub fn record(c: &Connection, resend_id: &str, last_event: Option<&str>, subject: Option<&str>, error: Option<&str>) -> Result<bool> {
    let prev: Option<Option<String>> = c.query_row("SELECT last_event FROM mail_send WHERE resend_id = ? LIMIT 1", [resend_id], |r| r.get(0)).optional()?;
    let Some(prev) = prev else { return Ok(false) };
    let merged = merge_event(prev.as_deref(), last_event);
    let cls = delivery_class(merged.as_deref());
    let n = c.execute(
        "UPDATE mail_send SET last_event = ?2, delivery = ?3, checked_at = ?4, check_error = ?5,
                subject = COALESCE(NULLIF(subject, ''), ?6) WHERE resend_id = ?1",
        params![resend_id, merged, cls, now(), error, subject],
    )?;
    Ok(n > 0)
}

/// One Sent Out page: ledger rows newest first, filtered (category, free text) and paged.
pub fn history(c: &Connection, lang: Lang, category: &str, q: &str, limit: i64, offset: i64) -> Result<Value> {
    let cat = if CATEGORIES.contains(&category.trim().to_lowercase().as_str()) { category.trim().to_lowercase() } else { "all".into() };
    let q = q.trim().to_string();
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);
    let mut where_ = String::from(" WHERE 1=1");
    if cat != "all" {
        where_.push_str(" AND LOWER(TRIM(kind)) = :cat");
    }
    if !q.is_empty() {
        where_.push_str(" AND (COALESCE(recipient_name,'') LIKE :q OR COALESCE(to_email,'') LIKE :q OR ref LIKE :q OR COALESCE(subject,'') LIKE :q OR COALESCE(resend_id,'') LIKE :q OR recipient_key LIKE :q)");
    }
    let qq = format!("%{q}%");
    let mut named: Vec<(&str, &dyn rusqlite::ToSql)> = vec![];
    if cat != "all" {
        named.push((":cat", &cat));
    }
    if !q.is_empty() {
        named.push((":q", &qq));
    }
    let total: i64 = c.query_row(&format!("SELECT COUNT(*) FROM mail_send{where_}"), named.as_slice(), |r| r.get(0))?;
    let mut by_cat = serde_json::Map::new();
    {
        let mut s = c.prepare("SELECT LOWER(TRIM(kind)), COUNT(*) FROM mail_send GROUP BY 1")?;
        for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, n) = r?;
            let g = category_of(Some(&k));
            let cur = by_cat.get(g).and_then(Value::as_i64).unwrap_or(0);
            by_cat.insert(g.into(), json!(cur + n));
        }
    }
    let mut by_status = serde_json::Map::new();
    let sql = format!(
        "SELECT id, recipient_key, recipient_name, kind, ref, identity, status, to_email, subject, resend_id, writeback_ok, error,
                created_at, sent_at, last_event, delivery, checked_at, check_error
         FROM mail_send{where_} ORDER BY COALESCE(sent_at, created_at) DESC, id DESC LIMIT :lim OFFSET :off"
    );
    let mut p = named.clone();
    p.push((":lim", &limit));
    p.push((":off", &offset));
    let mut s = c.prepare(&sql)?;
    let legacy = lang.t(LEGACY_SUBJECT_DE, LEGACY_SUBJECT_EN);
    let rows: Vec<Value> = s
        .query_map(p.as_slice(), |r| {
            let g = |i| r.get::<_, Option<String>>(i);
            let (status, resend_id, delivery, kind, subject) = (g(6)?, g(9)?, g(15)?, r.get::<_, String>(3)?, g(8)?);
            let code = effective_status(status.as_deref(), resend_id.as_deref(), delivery.as_deref());
            let (emoji, label) = status_meta(&code, lang);
            let (sent_at, created_at): (Option<String>, String) = (g(13)?, r.get(12)?);
            let subject_known = subject.as_deref().is_some_and(|s| !s.is_empty());
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "recipient_key": r.get::<_, String>(1)?,
                "customer": g(2)?.unwrap_or_else(|| r.get::<_, String>(1).unwrap_or_default()),
                "kind": kind, "category": category_of(Some(&kind)), "category_label": category_label(Some(&kind), lang),
                "ref": r.get::<_, String>(4)?, "identity": g(5)?, "ledger_status": status, "to_email": g(7)?,
                "subject": if subject_known { subject.clone().unwrap() } else { legacy.to_string() }, "subject_known": subject_known,
                "resend_id": resend_id, "repair": r.get::<_, i64>(10)? == 0 && status.as_deref() == Some("sent"),
                "send_error": g(11)?, "created_at": created_at, "sent_at": sent_at, "when": sent_at.clone().unwrap_or(created_at.clone()),
                "last_event": g(14)?, "delivery": delivery, "checked_at": g(16)?, "check_error": g(17)?,
                "status": code, "emoji": emoji, "label": label,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for r in &rows {
        let k = r["status"].as_str().unwrap_or("unknown").to_string();
        let cur = by_status.get(&k).and_then(Value::as_i64).unwrap_or(0);
        by_status.insert(k, json!(cur + 1));
    }
    let count = rows.len();
    Ok(json!({"rows": rows, "total": total, "count": count, "limit": limit, "offset": offset, "category": cat, "by_category": by_cat,
              "by_status_page": by_status, "categories": CATEGORIES, "legend": legend(lang)}))
}

/// Ledger message ids not yet terminal, oldest first (the auto-recheck worklist).
pub fn unconfirmed_ids(c: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut s = c.prepare(
        "SELECT resend_id FROM mail_send WHERE resend_id IS NOT NULL AND TRIM(resend_id) <> ''
           AND (delivery IS NULL OR LOWER(delivery) NOT IN ('delivered','bounced','failed','complained','suppressed','canceled'))
         ORDER BY COALESCE(sent_at, created_at) ASC, id ASC LIMIT ?",
    )?;
    Ok(s.query_map([limit as i64], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Newest ledger message ids (the Verify button's default window).
pub fn newest_ids(c: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut s = c.prepare("SELECT resend_id FROM mail_send WHERE resend_id IS NOT NULL AND TRIM(resend_id) <> '' ORDER BY COALESCE(sent_at, created_at) DESC, id DESC LIMIT ?")?;
    Ok(s.query_map([limit as i64], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Keep only ids the ledger owns (a caller can never steer provider reads at arbitrary ids).
pub fn owned(c: &Connection, ids: &[String]) -> Result<Vec<String>> {
    let mut out = vec![];
    for id in ids {
        let id = id.trim();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM mail_send WHERE resend_id = ?", [id], |r| r.get(0))?;
        if n > 0 && !out.iter().any(|x: &String| x == id) {
            out.push(id.to_string());
        }
    }
    Ok(out)
}

fn is_unavailable(e: &str) -> bool {
    let e = e.to_lowercase();
    ["401", "403", "unauthor", "forbidden", "missing", "not found"].iter().any(|k| e.contains(k))
}
fn is_rate_limited(e: &str) -> bool {
    let e = e.to_lowercase();
    e.contains("429") || e.contains("rate limit") || e.contains("too many requests")
}

/// One refresh at a time per process (the button and the background worker never overlap).
static REFRESH: Mutex<()> = Mutex::new(());

/// Refresh options. `cooldown`: a row checked more recently is skipped.
#[derive(Debug, Clone, Copy)]
pub struct RefreshOpts {
    pub limit: usize,
    pub cooldown: Duration,
    pub budget: Duration,
    pub interval: Duration,
}
impl Default for RefreshOpts {
    fn default() -> Self {
        RefreshOpts { limit: 25, cooldown: Duration::from_secs(60), budget: Duration::from_secs(90), interval: MIN_INTERVAL }
    }
}

fn age_s(checked_at: &str) -> Option<i64> {
    let a = |s: &str| -> Option<i64> {
        let d = s.get(0..19)?;
        let n = |x: usize, y: usize| d.get(x..y)?.parse::<i64>().ok();
        Some(((n(0, 4)? * 372 + n(5, 7)? * 31 + n(8, 10)?) * 24 + n(11, 13)?) * 3600 + n(14, 16)? * 60 + n(17, 19)?)
    };
    Some(a(&now())? - a(checked_at)?)
}

/// Verify up to `limit` message ids with the provider — bounded, paced, serialized. Never fails: the summary
/// says what happened `{checked, cached, skipped, errors, invalid, unavailable, rate_limited, remaining, busy, stopped}`.
pub fn refresh(db: &Db, transport: &dyn Transport, ids: &[String], o: RefreshOpts) -> Value {
    let mut order: Vec<String> = vec![];
    let mut invalid = 0;
    for id in ids {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        if !MESSAGE_ID_RE.is_match(id) {
            invalid += 1;
            continue;
        }
        if !order.iter().any(|x| x == id) {
            order.push(id.to_string());
        }
    }
    let mut sum = json!({"checked": 0, "cached": 0, "skipped": 0, "errors": 0, "invalid": invalid, "unavailable": false, "rate_limited": false,
                         "remaining": order.len(), "busy": false, "stopped": null});
    // tests run in parallel threads of one process: they wait for the lock instead of reading "busy"
    let _g = if cfg!(test) {
        REFRESH.lock().unwrap_or_else(|e| e.into_inner())
    } else {
        match REFRESH.try_lock() {
            Ok(g) => g,
            Err(_) => {
                sum["busy"] = json!(true);
                return sum;
            }
        }
    };
    let deadline = Instant::now() + o.budget.max(Duration::from_secs(1));
    let (mut checked, mut cached, mut errors) = (0usize, 0usize, 0usize);
    let mut stopped: Option<&str> = None;
    for id in &order {
        if checked >= o.limit {
            stopped = Some("limit");
            break;
        }
        if Instant::now() > deadline {
            stopped = Some("budget");
            break;
        }
        let last: Option<String> = db.read(|c| Ok(c.query_row("SELECT checked_at FROM mail_send WHERE resend_id = ? LIMIT 1", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())).unwrap_or(None);
        if let Some(a) = last.as_deref().and_then(age_s)
            && a >= 0
            && (a as u64) < o.cooldown.as_secs()
        {
            cached += 1;
            continue;
        }
        if checked > 0 {
            std::thread::sleep(o.interval.max(if cfg!(test) { Duration::ZERO } else { MIN_INTERVAL }));
        }
        match transport.retrieve(id) {
            Ok(v) => {
                let ev = v.get("last_event").and_then(Value::as_str);
                let subj = v.get("subject").and_then(Value::as_str);
                checked += 1;
                if db.write(|c| record(c, id, ev, subj, None)).is_err() {
                    errors += 1;
                    stopped = Some("cache_error");
                    break;
                }
            }
            Err(e) => {
                checked += 1;
                errors += 1;
                let msg: String = e.chars().take(300).collect();
                let _ = db.write(|c| record(c, id, None, None, Some(&msg)));
                if is_unavailable(&msg) {
                    sum["unavailable"] = json!(true);
                    stopped = Some("unavailable");
                    break;
                }
                if is_rate_limited(&msg) {
                    sum["rate_limited"] = json!(true);
                    stopped = Some("rate_limited");
                    break;
                }
            }
        }
    }
    sum["checked"] = json!(checked);
    sum["cached"] = json!(cached);
    sum["errors"] = json!(errors);
    sum["remaining"] = json!(order.len() - checked.min(order.len()));
    sum["skipped"] = json!(order.len().saturating_sub(checked + cached));
    sum["stopped"] = json!(stopped);
    sum
}

/// One auto-recheck sweep: the oldest non-terminal ids we own, at most [`AUTO_BATCH`].
pub fn auto_sweep(db: &Db, transport: &dyn Transport) -> Value {
    let ids = db.read(|c| unconfirmed_ids(c, AUTO_BATCH)).unwrap_or_default();
    if ids.is_empty() {
        return json!({"checked": 0});
    }
    refresh(db, transport, &ids, RefreshOpts { limit: ids.len(), ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use crate::testutil;
    use crate::transport::FakeTransport;

    #[test]
    fn merge_never_regresses_terminal() {
        assert_eq!(merge_event(Some("delivered"), Some("sent")).as_deref(), Some("delivered"));
        assert_eq!(merge_event(Some("delivered"), Some("delivery_delayed")).as_deref(), Some("delivered"));
        assert_eq!(merge_event(Some("bounced"), Some("queued")).as_deref(), Some("bounced"));
        assert_eq!(merge_event(Some("delivered"), Some("opened")).as_deref(), Some("delivered"));
        assert_eq!(merge_event(Some("delivered"), Some("clicked")).as_deref(), Some("delivered"));
        assert_eq!(merge_event(None, Some("opened")).as_deref(), Some("opened"));
        assert_eq!(merge_event(Some("sent"), Some("delivered")).as_deref(), Some("delivered"));
        assert_eq!(merge_event(Some("delivered"), Some("bounced")).as_deref(), Some("bounced"), "terminal → terminal allowed");
        assert_eq!(merge_event(Some("sent"), None).as_deref(), Some("sent"));
        assert_eq!(merge_event(Some("delivery_delayed"), Some("sent")).as_deref(), Some("sent"));
    }

    #[test]
    fn effective_status_table() {
        let cases: &[(Option<&str>, Option<&str>, Option<&str>, &str)] = &[
            (Some("failed"), Some("re_1"), Some("delivered"), "failed"),
            (Some("pending"), None, None, "claimed"),
            (Some("pending"), Some("re_1"), None, "claimed"),
            (Some("sent"), None, None, "unverified"),
            (Some("sent"), Some("  "), Some("delivered"), "unverified"),
            (Some("sent"), Some("re_1"), None, "accepted"),
            (Some("sent"), Some("re_1"), Some("delivered"), "delivered"),
            (Some("sent"), Some("re_1"), Some("bounced"), "bounced"),
            (Some("ok"), Some("re_1"), None, "accepted"),
            (None, Some("re_1"), None, "accepted"),
            (None, None, None, "unknown"),
            (Some("weird"), None, Some("delayed"), "delayed"),
        ];
        for (l, r, d, want) in cases {
            assert_eq!(effective_status(*l, *r, *d), *want, "{l:?} {r:?} {d:?}");
        }
        assert_eq!(status_meta("claimed", Lang::En).1, "Claimed (not confirmed by provider)");
        assert_eq!(legend(Lang::De).as_object().unwrap().len(), CODES.len());
    }

    fn seed(t: &testutil::TempDb) {
        t.db.write(|c| {
            for (i, (kind, status, rid)) in [("custom", "sent", Some("re_a")), ("followup", "sent", Some("re_b")), ("custom", "pending", None), ("custom", "failed", None), ("legacy_x", "sent", None)].iter().enumerate() {
                let id = store::ledger_claim(c, &format!("k{i}"), Some(&format!("Name {i}")), kind, &format!("r{i}"), "zeitwerk", &format!("p{i}@x.de"), if i == 1 { "" } else { "Betreff" })?.unwrap();
                match (*status, rid) {
                    ("sent", Some(r)) => store::ledger_sent(c, id, r)?,
                    ("sent", None) => {
                        c.execute("UPDATE mail_send SET status='sent', sent_at=created_at WHERE id=?", [id])?;
                    }
                    ("failed", _) => store::ledger_failed(c, id, "HTTP 422")?,
                    _ => {}
                }
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn history_filters_counts_and_legacy_subject() {
        let t = testutil::db();
        seed(&t);
        let h = t.db.read(|c| history(c, Lang::En, "all", "", 50, 0)).unwrap();
        assert_eq!(h["total"], 5);
        assert_eq!(h["by_category"], json!({"custom": 3, "followup": 1, "other": 1}));
        let f = t.db.read(|c| history(c, Lang::En, "followup", "", 50, 0)).unwrap();
        assert_eq!(f["total"], 1);
        assert_eq!(f["rows"][0]["subject"], LEGACY_SUBJECT_EN);
        assert_eq!(f["rows"][0]["subject_known"], false);
        assert_eq!(f["rows"][0]["status"], "accepted");
        let q = t.db.read(|c| history(c, Lang::En, "bogus", "p3@", 50, 0)).unwrap();
        assert_eq!((q["category"].as_str(), q["total"].as_i64(), q["rows"][0]["status"].as_str()), (Some("all"), Some(1), Some("failed")));
        let other = t.db.read(|c| history(c, Lang::De, "all", "p4@", 50, 0)).unwrap();
        assert_eq!((other["rows"][0]["status"].as_str(), other["rows"][0]["category_label"].as_str()), (Some("unverified"), Some("Legacy_x")));
        let p = t.db.read(|c| history(c, Lang::En, "all", "", 2, 4)).unwrap();
        assert_eq!(p["count"], 1);
    }

    #[test]
    fn refresh_owned_only_merges_and_stops_on_auth_loss() {
        let t = testutil::db();
        seed(&t);
        let f = FakeTransport::new();
        f.events.lock().unwrap().insert("re_a".into(), Ok(json!({"last_event": "delivered", "subject": "From provider"})));
        f.events.lock().unwrap().insert("re_b".into(), Ok(json!({"last_event": "sent", "subject": "Follow-up subject"})));
        let ids = t.db.read(|c| owned(c, &["re_a".into(), "re_zzz".into(), "re_b".into()])).unwrap();
        assert_eq!(ids, vec!["re_a", "re_b"]);
        let o = RefreshOpts { cooldown: Duration::ZERO, interval: Duration::ZERO, ..Default::default() };
        let s = refresh(&t.db, &f, &[ids.clone(), vec!["../x".into()]].concat(), o);
        assert_eq!((s["checked"].as_i64(), s["invalid"].as_i64()), (Some(2), Some(1)));
        let h = t.db.read(|c| history(c, Lang::En, "all", "", 50, 0)).unwrap();
        let row = |rid: &str| h["rows"].as_array().unwrap().iter().find(|r| r["resend_id"] == rid).unwrap().clone();
        assert_eq!(row("re_a")["status"], "delivered");
        assert_eq!(row("re_a")["subject"], "Betreff", "ledger subject wins");
        assert_eq!(row("re_b")["subject"], "Follow-up subject", "provider fills a missing subject");
        // a later `sent` and a check error never erase `delivered`
        f.events.lock().unwrap().insert("re_a".into(), Ok(json!({"last_event": "sent"})));
        refresh(&t.db, &f, &["re_a".into()], o);
        f.events.lock().unwrap().insert("re_a".into(), Err("network: reset".into()));
        refresh(&t.db, &f, &["re_a".into()], o);
        let h = t.db.read(|c| history(c, Lang::En, "custom", "re_a", 50, 0)).unwrap();
        assert_eq!((h["rows"][0]["status"].as_str(), h["rows"][0]["check_error"].as_str()), (Some("delivered"), Some("network: reset")));
        // auth loss stops the run at once
        f.events.lock().unwrap().insert("re_b".into(), Err("HTTP 401: unauthorized".into()));
        let n = f.retrieved.lock().unwrap().len();
        let s = refresh(&t.db, &f, &["re_b".into(), "re_a".into()], o);
        assert_eq!((s["unavailable"].as_bool(), s["stopped"].as_str()), (Some(true), Some("unavailable")));
        assert_eq!(f.retrieved.lock().unwrap().len(), n + 1);
    }

    #[test]
    fn auto_sweep_skips_terminal_rows_and_respects_cooldown() {
        let t = testutil::db();
        seed(&t);
        let f = FakeTransport::new();
        f.events.lock().unwrap().insert("re_a".into(), Ok(json!({"last_event": "delivered"})));
        f.events.lock().unwrap().insert("re_b".into(), Ok(json!({"last_event": "delivery_delayed"})));
        auto_sweep(&t.db, &f);
        assert_eq!(f.retrieved.lock().unwrap().len(), 2);
        assert_eq!(t.db.read(|c| unconfirmed_ids(c, 25)).unwrap(), vec!["re_b"], "re_a is terminal now");
        // re_b was just checked: the 60 s cooldown keeps the next sweep off the provider
        let s = auto_sweep(&t.db, &f);
        assert_eq!((s["cached"].as_i64(), f.retrieved.lock().unwrap().len()), (Some(1), 2));
    }
}
