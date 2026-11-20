//! Newsletter (both instances): subscriber counts from a Mailchimp export folder (instance config; TriebWerk
//! has none → empty list), the writer (spawns an external generator, e.g. `/generate-newsletter` via headless
//! Claude), the one saved template, and "Send" = a LOCAL log entry only — the old tool never had a newsletter
//! transport, so nothing leaves the machine and the open rate is always 0 %.
//!
//! Writer contract (module-contract way): the status file `<data>/mail/newsletter-writer.json` is written
//! `running` BEFORE the spawn; the child gets the brief on stdin, its stdout is the draft; API keys
//! (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`) are stripped so the run bills the subscription; hard cap 900 s.

use crate::store;
use crate::{Lang, MailInstance};
use anyhow::{Result, anyhow, bail};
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
            let idx: Vec<Option<&str>> = recs[0].iter().map(|c| header_key(c)).collect();
            let col = |k: &str| idx.iter().position(|x| *x == Some(k));
            if let Some(ei) = col("email") {
                for r in recs.iter().skip(1) {
                    if samples.len() >= SAMPLE_N {
                        break;
                    }
                    let cell = |i: Option<usize>| i.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).unwrap_or_default();
                    let email = cell(Some(ei));
                    if email.is_empty() {
                        continue;
                    }
                    let name = [cell(col("first_name")), cell(col("last_name"))].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                    samples.push(json!({"name": name, "email": email}));
                }
            }
        }
        counts.insert(st.to_string(), json!(n));
        files.insert(st.to_string(), json!(f.and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))));
        total += n;
    }
    json!({"configured": true, "dir": dir.display().to_string(), "counts": counts, "subscribed": counts["subscribed"], "total": total,
           "missing": missing, "files": files, "samples": samples, "sample_size": SAMPLE_N})
}

/// The saved template `{saved, text, saved_at, chars}`.
pub fn template(c: &Connection) -> Result<Value> {
    Ok(match store::get_template(c, KIND, TEMPLATE_NAME)? {
        Some(t) => json!({"saved": true, "text": t.text, "chars": t.text.chars().count(), "saved_at": t.updated_at, "prev_text": t.prev_text}),
        None => json!({"saved": false, "text": null}),
    })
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

/// "Send": append one entry to the local log. NOTHING is sent — no transport, no network.
pub fn log_send(c: &Connection, inst: &MailInstance, text: &str) -> Result<Value> {
    let t = clean_text(text, MAX_TEXT, "text")?;
    let subs = subscribers(inst.newsletter.subscriber_source.as_deref());
    let n = subs["subscribed"].as_i64().unwrap_or(0);
    let subject = t.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(200).collect::<String>();
    c.execute("INSERT INTO mail_newsletter_log (created_at, subject, body, recipients, transport) VALUES (?1, ?2, ?3, ?4, 'local-log-only')", params![now(), subject, t, n])?;
    let id = c.last_insert_rowid();
    Ok(json!({"ok": true, "sent": false, "id": id, "recipients": n, "chars": t.chars().count(), "open_rate_pct": 0, "transport": "local-log-only",
              "note": inst.lang.t("nur lokal protokolliert — es wurde keine Mail gesendet", "logged locally — no mail was sent")}))
}

/// `{history_count, recent[{sent_at, chars, recipients, opens}], last_send}`.
pub fn history(c: &Connection) -> Result<Value> {
    let count: i64 = c.query_row("SELECT COUNT(*) FROM mail_newsletter_log", [], |r| r.get(0))?;
    let mut s = c.prepare("SELECT id, created_at, LENGTH(body), recipients, subject FROM mail_newsletter_log ORDER BY id DESC LIMIT 10")?;
    let recent: Vec<Value> = s
        .query_map([], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "sent_at": r.get::<_, String>(1)?, "chars": r.get::<_, Option<i64>>(2)?, "recipients": r.get::<_, i64>(3)?, "subject": r.get::<_, Option<String>>(4)?, "opens": 0})))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"history_count": count, "recent": recent, "last_send": recent.first(), "open_rate_pct": 0}))
}

/// The page payload: subscribers + saved template + log + writer state.
pub fn overview(c: &Connection, inst: &MailInstance, data: &Path) -> Result<Value> {
    let mut v = history(c)?;
    v["subscribers"] = subscribers(inst.newsletter.subscriber_source.as_deref());
    v["template"] = template(c)?;
    v["writer_configured"] = json!(inst.newsletter.writer.is_some());
    v["writer"] = writer_status(data);
    v["sends_mail"] = json!(false);
    Ok(v)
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

/// Text → the e-mail typography preview (same HTML builder as a sent mail).
pub fn preview(lang: Lang, text: &str) -> Value {
    let html = crate::render::html_from_text(text, None, "");
    json!({"ok": true, "html": html, "chars": text.chars().count(), "lang": lang})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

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
    fn template_and_local_log_never_send() {
        let t = testutil::db();
        let inst = testutil::zeitwerk();
        assert_eq!(t.db.read(template).unwrap()["saved"], false);
        t.db.write(|c| save_template(c, "Liebe Freunde,\n\nneu im Laden.")).unwrap();
        t.db.write(|c| save_template(c, "Version 2")).unwrap();
        let tp = t.db.read(template).unwrap();
        assert_eq!((tp["text"].as_str(), tp["prev_text"].as_str()), (Some("Version 2"), Some("Liebe Freunde,\n\nneu im Laden.")));
        assert!(t.db.write(|c| save_template(c, "  ")).is_err());
        let r = t.db.write(|c| log_send(c, &inst, "Betreff Zeile\n\nText")).unwrap();
        assert_eq!((r["sent"].as_bool(), r["transport"].as_str(), r["open_rate_pct"].as_i64()), (Some(false), Some("local-log-only"), Some(0)));
        let h = t.db.read(history).unwrap();
        assert_eq!((h["history_count"].as_i64(), h["recent"][0]["subject"].as_str()), (Some(1), Some("Betreff Zeile")));
        let sends: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM mail_send", [], |r| r.get(0))?)).unwrap();
        assert_eq!(sends, 0, "a newsletter never touches the send ledger");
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
