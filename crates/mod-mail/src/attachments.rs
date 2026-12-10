//! The attachment gate (ADR 0035 §10) — port of `projects/hermes/shared/attachment_gate.py`, with ClamAV in place
//! of Windows Defender. An attachment is saved only when EVERY check passes:
//!
//! 1. Sender authenticated — the topmost `Authentication-Results` (written by our receiving server, `strato.com`)
//!    shows `dmarc=pass` for the From domain, or `dkim=pass` with a signing domain aligned to it.
//! 2. Sender trusted — the From domain (or a parent) is in the trusted list.
//! 3. Not a forward — mail from our own addresses has no verifiable origin.
//! 4. File type — extension in [`SAFE_TYPES`] AND the leading bytes match, no double extension, ≤ 25 MB.
//! 5. PDF content — no active content (`/JavaScript /JS /Launch /EmbeddedFile(s) /RichMedia /XFA`).
//! 6. ClamAV scan (`clamdscan` when the daemon socket is up, else `clamscan`) of the file in a quarantine dir;
//!    scanner missing, signatures older than 3 days or any scan error → refused with that reason. Never skipped.
//!
//! [`precheck`] = checks 1–4 by name only (no disk); [`save`] runs all six and stores passing files in tower-files.

use crate::inbox::{self, AttachmentInfo};
use anyhow::Result;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

pub const AUTHSERV: &str = "strato.com";
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
/// Signatures older than this refuse every save.
pub const MAX_SIG_AGE: Duration = Duration::from_secs(3 * 86_400);
/// Where ClamAV keeps its databases (Arch default).
pub const CLAM_DB_DIR: &str = "/var/lib/clamav";

/// (extension, magic prefixes).
pub const SAFE_TYPES: &[(&str, &[&[u8]])] = &[(".pdf", &[b"%PDF-"]), (".png", &[b"\x89PNG\r\n\x1a\n"]), (".jpg", &[b"\xff\xd8\xff"]), (".jpeg", &[b"\xff\xd8\xff"])];

static PDF_ACTIVE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| regex::bytes::Regex::new(r"/(JavaScript|JS|Launch|EmbeddedFiles?|RichMedia|XFA)\b").unwrap());
static RISKY_EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(exe|com|bat|cmd|scr|pif|js|jse|vbs|vbe|wsf|hta|msi|ps1|lnk|iso|img|zip|rar|7z|docm|xlsm|pptm|html?)\b").unwrap());
static DMARC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)dmarc=pass\b[^;]*header\.from="?([\w.-]+)"#).unwrap());
static DKIM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)dkim=pass\b[^;]*header\.d="?([\w.-]+)"#).unwrap());
static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Gate config: own addresses (forwards) and trusted sender domains. Defaults = `sensors.json mail` as of
/// 2026-11-30; `mail_setting inbox_own_addresses` / `inbox_attachment_trusted_domains` (JSON arrays) override.
#[derive(Debug, Clone)]
pub struct GateCfg {
    pub own: Vec<String>,
    pub trusted: Vec<String>,
}

impl Default for GateCfg {
    fn default() -> Self {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
        GateCfg {
            own: v(&["support@zeitwerk-home.de", "mail@zeitwerk-home.de", "philip@zeitwerk-home.de", "pdrozd@quintlabs.com", "client@quintlabs.com", "junto@quintlabs.com", "support@quintlabs.com", "me@philipdrozd.com", "signup@philipdrozd.com"]),
            // attachment_trusted_domains ∪ allow_domains
            trusted: v(&["jumingo.com", "pamono.com", "selency.com", "selency.fr", "dhl.com", "dhl.de", "ups.com", "fedex.com", "dpd.de", "gls-group.eu", "ebay.com", "ebay.de", "shopify.com"]),
        }
    }
}

pub fn gate_cfg(c: &Connection) -> Result<GateCfg> {
    let mut g = GateCfg::default();
    let arr = |k: &str| -> Result<Option<Vec<String>>> { Ok(crate::store::setting_get(c, k)?.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())) };
    if let Some(v) = arr("inbox_own_addresses")? {
        g.own = v;
    }
    if let Some(v) = arr("inbox_attachment_trusted_domains")? {
        g.trusted = v;
    }
    g.own = g.own.iter().map(|s| s.to_lowercase()).collect();
    g.trusted = g.trusted.iter().map(|s| s.to_lowercase()).collect();
    Ok(g)
}

fn aligned(d: &str, dom: &str) -> bool {
    let (d, dom) = (d.trim_matches('"').to_lowercase(), dom.to_lowercase());
    d == dom || dom.ends_with(&format!(".{d}")) || d.ends_with(&format!(".{dom}"))
}

/// `''` when the sender passes checks 1–3, else the reason. `from` = the From header, `auth_results` = every
/// `Authentication-Results` header top-first.
pub fn sender_verdict(cfg: &GateCfg, from: &str, auth_results: &[String]) -> String {
    let frm = from_addr(from);
    let dom = frm.rsplit('@').next().unwrap_or("").to_string();
    if dom.is_empty() || !frm.contains('@') {
        return "no sender address".into();
    }
    let own_domains: Vec<&str> = cfg.own.iter().filter_map(|a| a.rsplit('@').next()).collect();
    if cfg.own.iter().any(|a| *a == frm) || own_domains.contains(&dom.as_str()) {
        return "forwarded/own mail: origin unverifiable".into();
    }
    let ar = WS.replace_all(auth_results.first().map(String::as_str).unwrap_or(""), " ").into_owned();
    if !ar.to_lowercase().starts_with(AUTHSERV) {
        return "no authentication result from our mail server".into();
    }
    let dmarc_ok = DMARC.captures(&ar).is_some_and(|c| aligned(&c[1], &dom));
    let dkim_ok = DKIM.captures_iter(&ar).any(|c| aligned(&c[1], &dom));
    if !(dmarc_ok || dkim_ok) {
        return format!("sender {dom} not authenticated (no aligned DMARC/DKIM pass)");
    }
    if !cfg.trusted.iter().any(|t| aligned(t, &dom) && dom.ends_with(t.as_str())) {
        return format!("sender {dom} not in attachment_trusted_domains");
    }
    String::new()
}

/// `email.utils.parseaddr(From)[1].lower()`: the address in `<…>`, else the bare address.
fn from_addr(from: &str) -> String {
    if let (Some(a), Some(b)) = (from.rfind('<'), from.rfind('>'))
        && a < b
    {
        return from[a + 1..b].trim().to_lowercase();
    }
    inbox::norm(from)
}

fn ext_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_lowercase(),
        _ => String::new(),
    }
}

fn stem_of(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[..i],
        _ => base,
    }
}

/// `''` when the file passes checks 4–5 (`data = None`: name only), else the reason.
pub fn file_verdict(name: &str, data: Option<&[u8]>) -> String {
    let ext = ext_of(name);
    let Some((_, magic)) = SAFE_TYPES.iter().find(|(e, _)| *e == ext) else {
        return format!("type {} not allowed (only {})", if ext.is_empty() { "(none)" } else { &ext }, SAFE_TYPES.iter().map(|(e, _)| *e).collect::<Vec<_>>().join(", "));
    };
    if RISKY_EXT.is_match(stem_of(name)) {
        return "double extension".into();
    }
    let Some(d) = data else { return String::new() };
    if d.len() > MAX_BYTES {
        return format!("larger than {} MB", MAX_BYTES / 1_048_576);
    }
    if !magic.iter().any(|m| d.starts_with(m)) {
        return format!("content is not a real {ext} file");
    }
    if ext == ".pdf" && PDF_ACTIVE.is_match(d) {
        return "PDF contains active content (script/launch/embedded file)".into();
    }
    String::new()
}

/// The headers the sender verdict needs, read from the raw message.
pub fn auth_headers(raw: &[u8]) -> (String, Vec<String>) {
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else { return (String::new(), vec![]) };
    let hs = msg.root().headers();
    let get = |n: &str| hs.iter().filter(|h| h.raw_name().eq_ignore_ascii_case(n)).map(|h| String::from_utf8_lossy(h.raw_value()).split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
    let from = msg.from().and_then(|l| l.first()).and_then(|m| m.address().map(|a| format!("<{a}>"))).unwrap_or_else(|| get("From").into_iter().next().unwrap_or_default());
    (from, get("Authentication-Results"))
}

/// `{name: '' | reason}` for every attachment — checks 1–4, no disk.
pub fn precheck(cfg: &GateCfg, raw: &[u8], atts: &[AttachmentInfo]) -> Vec<(AttachmentInfo, String)> {
    if atts.is_empty() {
        return vec![];
    }
    let (from, ar) = auth_headers(raw);
    let sv = sender_verdict(cfg, &from, &ar);
    atts.iter().map(|a| (a.clone(), if sv.is_empty() { file_verdict(&a.name, None) } else { sv.clone() })).collect()
}

// ── ClamAV ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// The scanner to use: `clamdscan` when its daemon socket exists, else `clamscan`. `Err` = refuse (and why).
#[derive(Debug, Clone)]
pub struct Scanner {
    pub bin: PathBuf,
    pub daemon: bool,
}

fn which(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).chain([PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")]).map(|d| d.join(bin)).find(|p| p.is_file())
}

/// Newest signature database age (main/daily/bytecode `.cvd`/`.cld`).
pub fn signature_age(dir: &Path) -> Option<Duration> {
    let newest = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            (n.starts_with("daily") || n.starts_with("main") || n.starts_with("bytecode")) && (n.ends_with(".cvd") || n.ends_with(".cld"))
        })
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()?;
    SystemTime::now().duration_since(newest).ok().or(Some(Duration::ZERO))
}

pub fn scanner() -> std::result::Result<Scanner, String> {
    match signature_age(Path::new(CLAM_DB_DIR)) {
        None => return Err(format!("ClamAV signatures not found in {CLAM_DB_DIR}")),
        Some(a) if a > MAX_SIG_AGE => return Err(format!("ClamAV signatures are {} days old (max 3) — run freshclam", a.as_secs() / 86_400)),
        _ => {}
    }
    let sock = ["/run/clamav/clamd.ctl", "/run/clamav/clamd.sock", "/var/run/clamav/clamd.ctl"].iter().any(|p| Path::new(p).exists());
    if sock && let Some(b) = which("clamdscan") {
        return Ok(Scanner { bin: b, daemon: true });
    }
    which("clamscan").map(|b| Scanner { bin: b, daemon: false }).ok_or_else(|| "ClamAV (clamscan) not installed".to_string())
}

/// Scan one file: `''` = clean, else the refusal reason. Exit 0 = clean, 1 = FOUND, else an error.
pub fn scan(sc: &Scanner, path: &Path) -> String {
    let mut cmd = Command::new(&sc.bin);
    cmd.arg("--no-summary");
    if sc.daemon {
        cmd.arg("--fdpass");
    }
    let out = cmd.arg(path).stdin(Stdio::null()).output();
    match out {
        Err(e) => format!("ClamAV scan failed to start: {e}"),
        Ok(o) => match o.status.code() {
            Some(0) => String::new(),
            Some(1) => {
                let s = String::from_utf8_lossy(&o.stdout);
                let sig = s.lines().find(|l| l.ends_with("FOUND")).and_then(|l| l.rsplit(": ").next()).unwrap_or("FOUND").trim_end_matches(" FOUND").to_string();
                format!("ClamAV flagged it ({sig})")
            }
            c => format!("ClamAV scan error (exit {}): {}", c.map(|c| c.to_string()).unwrap_or("signal".into()), String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("").trim()),
        },
    }
}

fn safe_name(n: &str) -> String {
    n.chars().map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\'') { '-' } else { c }).collect()
}

/// Run all six checks per attachment; store passing files in tower-files (`data`), in `c` (a write connection).
/// Returns one entry per attachment: `{name, saved, token?, sha?, reason?}`. `app` names the token prefix.
pub fn save(c: &Connection, data: &Path, app: &str, cfg: &GateCfg, raw: &[u8], atts: &[AttachmentInfo], quarantine: &Path) -> Result<Vec<Value>> {
    let msg = mail_parser::MessageParser::default().parse(raw).ok_or_else(|| anyhow::anyhow!("stored raw message does not parse"))?;
    let (from, ar) = auth_headers(raw);
    let sv = sender_verdict(cfg, &from, &ar);
    let sc = scanner();
    let mut out = Vec::new();
    for a in atts {
        let name = safe_name(&a.name);
        let bytes = inbox::attachment_bytes(&msg, a.index).unwrap_or_default();
        let mut why = if sv.is_empty() { file_verdict(&name, Some(&bytes)) } else { sv.clone() };
        if why.is_empty() {
            why = match &sc {
                Err(e) => e.clone(),
                Ok(sc) => {
                    std::fs::create_dir_all(quarantine)?;
                    let q = quarantine.join(format!("{}-{}", std::process::id(), name));
                    std::fs::write(&q, &bytes)?;
                    let r = scan(sc, &q);
                    let _ = std::fs::remove_file(&q);
                    r
                }
            };
        }
        if why.is_empty() {
            let st = tower_files::Store::new(data).put_document(c, &bytes, Some(&name))?;
            out.push(json!({"name": a.name, "saved": true, "sha": st.sha, "ext": st.ext, "token": format!("@{app}/file:{}", st.sha), "new": st.new}));
        } else {
            out.push(json!({"name": a.name, "saved": false, "reason": why}));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::tests::{expected, fixtures};

    /// Golden: the sender verdict and the name-only precheck match `attachment_gate.py` on every fixture (for the
    /// attachments Python sees; the Rust manifest also lists inline PDFs Python misses).
    #[test]
    fn golden_gate_matches_python() {
        let exp = expected();
        let cfg = GateCfg::default();
        for (name, raw) in fixtures() {
            let e = &exp[&name];
            let (from, ar) = auth_headers(&raw);
            assert_eq!(sender_verdict(&cfg, &from, &ar), e["sender_verdict"].as_str().unwrap(), "{name}: sender verdict");
            let p = inbox::parse(&raw, &inbox::default_accounts()).unwrap();
            let pre = precheck(&cfg, &raw, &p.attachments);
            for (k, v) in e["precheck"].as_object().unwrap() {
                let got = pre.iter().find(|(a, _)| a.name == *k).unwrap_or_else(|| panic!("{name}: {k} missing from the manifest"));
                assert_eq!(got.1, v.as_str().unwrap(), "{name}: precheck {k}");
            }
        }
    }

    #[test]
    fn file_rules() {
        assert_eq!(file_verdict("a.pdf", Some(b"%PDF-1.4 ok")), "");
        assert!(file_verdict("a.exe", None).starts_with("type .exe not allowed"));
        assert_eq!(file_verdict("rechnung.pdf.exe", None), "type .exe not allowed (only .pdf, .png, .jpg, .jpeg)");
        assert_eq!(file_verdict("rechnung.exe.pdf", None), "double extension");
        assert_eq!(file_verdict("a.pdf", Some(b"MZ\x90")), "content is not a real .pdf file");
        assert!(file_verdict("a.pdf", Some(b"%PDF-1.4 /OpenAction << /JavaScript (x) >>")).contains("active content"));
        assert_eq!(file_verdict("x.png", Some(b"\x89PNG\r\n\x1a\nrest")), "");
        assert_eq!(file_verdict("noext", None), "type (none) not allowed (only .pdf, .png, .jpg, .jpeg)");
    }

    #[test]
    fn sender_rules() {
        let cfg = GateCfg::default();
        let ok = vec!["strato.com; dmarc=pass (p=NONE) header.from=\"jumingo.com\"; dkim=pass header.d=\"jumingo.com\"".to_string()];
        assert_eq!(sender_verdict(&cfg, "Support <support@jumingo.com>", &ok), "");
        assert!(sender_verdict(&cfg, "a@evil.com", &ok).contains("not authenticated"));
        assert!(sender_verdict(&cfg, "support@jumingo.com", &["evil.com; dmarc=pass header.from=jumingo.com".into()]).contains("no authentication result"));
        assert!(sender_verdict(&cfg, "mail@zeitwerk-home.de", &ok).contains("origin unverifiable"));
        let good_untrusted = vec!["strato.com; dmarc=pass header.from=\"example.org\"".to_string()];
        assert!(sender_verdict(&cfg, "a@example.org", &good_untrusted).contains("not in attachment_trusted_domains"));
    }

    /// The trusted-sender fixture's PDF passes every check and is stored in tower-files when ClamAV is installed
    /// with fresh signatures; otherwise the save is refused with the scanner reason (never skipped).
    #[test]
    fn save_stores_only_gate_approved_files() {
        let t = crate::testutil::db();
        let raw = fixtures().into_iter().find(|(n, _)| n.starts_with("07-")).unwrap().1;
        let p = inbox::parse(&raw, &inbox::default_accounts()).unwrap();
        let r = t.db.write(|c| save(c, &t.dir, "zwerk", &GateCfg::default(), &raw, &p.attachments, &t.dir.join("q"))).unwrap();
        assert_eq!(r.len(), 1);
        match scanner() {
            Ok(_) => {
                assert_eq!(r[0]["saved"], true, "{r:?}");
                let sha = r[0]["sha"].as_str().unwrap();
                assert_eq!(r[0]["token"].as_str().unwrap(), format!("@zwerk/file:{sha}"));
                assert!(t.dir.join("files").join(&sha[..2]).join(format!("{sha}.pdf")).exists());
            }
            Err(why) => assert_eq!((r[0]["saved"].as_bool(), r[0]["reason"].as_str()), (Some(false), Some(why.as_str()))),
        }
        // a forward never saves, scanner or not
        let raw = fixtures().into_iter().find(|(n, _)| n.starts_with("03-")).unwrap().1;
        let p = inbox::parse(&raw, &inbox::default_accounts()).unwrap();
        let r = t.db.write(|c| save(c, &t.dir, "zwerk", &GateCfg::default(), &raw, &p.attachments, &t.dir.join("q"))).unwrap();
        assert!(r.iter().all(|x| x["saved"] == false && x["reason"].as_str().unwrap().contains("origin unverifiable")), "{r:?}");
        assert!(std::fs::read_dir(t.dir.join("q")).map(|d| d.count()).unwrap_or(0) == 0, "quarantine is emptied");
    }

    /// EICAR through the real scanner (skipped when ClamAV is not installed).
    #[test]
    fn clamav_flags_eicar() {
        let Ok(sc) = scanner() else { return };
        let dir = std::env::temp_dir().join(format!("mod-mail-eicar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("eicar.txt");
        // split so the source file itself is not a signature hit
        std::fs::write(&f, format!("{}{}", r"X5O!P%@AP[4\PZX54(P^)7CC)7}$", "EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*")).unwrap();
        let r = scan(&sc, &f);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.contains("Eicar"), "{r}");
    }
}
