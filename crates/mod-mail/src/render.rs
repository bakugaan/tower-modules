//! Rendering: template split (`Subject:` first line), `{token}` placeholders, the `[[review]]…[[/review]]`
//! block, the `{logo}` line (dropped from the text part, an inline `cid:` image in the HTML part), the HTML part
//! built from the text, reply quoting + threading headers, and the render digest that binds a send approval to
//! the exact recipients and content. Port of `custom_mail.py` (render half) — same rules, same outputs.

use crate::Identity;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

/// Marker the `{logo}` line becomes before token substitution (must survive it).
pub const LOGO_TOKEN: &str = "@@MAIL-LOGO@@";
/// Built-in placeholders; an import may not shadow them.
pub const RESERVED: &[&str] = &["first_name", "last_name", "email", "to"];
pub const MAX_SUBJECT: usize = 500;
pub const MAX_BODY: usize = 200_000;

pub static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static ADDR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^@\s<>,;]+@[^@\s<>,;]+\.[A-Za-z]{2,}$").unwrap());
static MSGID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^<[^<>\s]+>$").unwrap());
static CONTROL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f]").unwrap());
static REVIEW_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\[\[review\]\].*?\[\[/review\]\]\s*").unwrap());

/// A `{token}` the mail supplies no value for (or a malformed brace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingPlaceholder(pub String);
impl std::fmt::Display for MissingPlaceholder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unresolved placeholder: {{{}}}", self.0)
    }
}
impl std::error::Error for MissingPlaceholder {}

/// One address: no CR/LF anywhere, no `<>,;` in it, a dotted domain.
pub fn valid_addr(a: &str) -> bool {
    // CR/LF checked BEFORE trimming: a trailing newline is refused, never silently cut off
    if a.contains('\n') || a.contains('\r') {
        return false;
    }
    let a = a.trim();
    !a.is_empty() && ADDR_RE.is_match(a)
}

/// Comma-separated list (or JSON array) → (clean addresses, errors).
pub fn normalize_recipients(v: &Value, field: &str) -> (Vec<String>, Vec<String>) {
    let items: Vec<String> = match v {
        Value::Null => vec![],
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
        Value::String(s) => s.split(',').map(str::to_string).collect(),
        other => vec![other.to_string()],
    };
    let (mut ok, mut errs) = (vec![], vec![]);
    for s in items {
        let s = s.trim().to_string();
        if s.is_empty() {
            continue;
        }
        if valid_addr(&s) {
            ok.push(s);
        } else {
            errs.push(format!("{field}: invalid address {s:?}"));
        }
    }
    (ok, errs)
}

/// Split a stored `a, b` list.
pub fn split_list(s: Option<&str>) -> Vec<String> {
    s.unwrap_or("").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

/// "Frank Biess" → ("Frank", "Biess"); "Familie Müller" → ("Müller", ""). Titles dropped.
pub fn name_parts(name: Option<&str>) -> (String, String) {
    const TITLES: &[&str] = &["herr", "herrn", "frau", "familie", "fam.", "dr", "dr.", "prof.", "dipl.-ing."];
    let mut parts: Vec<&str> = name.unwrap_or("").split_whitespace().collect();
    while let Some(p) = parts.first() {
        let low = p.trim_matches(|c| c == '.' || c == ',').to_lowercase();
        if TITLES.contains(&p.to_lowercase().as_str()) || TITLES.contains(&low.as_str()) {
            parts.remove(0);
        } else {
            break;
        }
    }
    if parts.is_empty() {
        return (String::new(), String::new());
    }
    (parts[0].trim_matches(|c| c == '.' || c == ',').to_string(), parts[1..].join(" ").trim().to_string())
}

/// The substitution map: custom placeholders first, then the built-ins (which therefore cannot be shadowed).
pub fn make_values(name: Option<&str>, to: &str, placeholders: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut v = placeholders.clone();
    let (f, l) = name_parts(name);
    v.insert("first_name".into(), f);
    v.insert("last_name".into(), l);
    v.insert("email".into(), to.to_string());
    v.insert("to".into(), to.to_string());
    v
}

/// Substitute `{token}`; `{{` / `}}` are literal braces. Any unresolved token is an error — a mail can never
/// go out with a raw `{gutschein}` in it.
pub fn render_text(text: &str, values: &BTreeMap<String, String>) -> Result<String, MissingPlaceholder> {
    let mut out = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let c = b[i];
        if c == b'{' {
            if b.get(i + 1) == Some(&b'{') {
                out.push('{');
                i += 2;
                continue;
            }
            let Some(rel) = text[i..].find('}') else { return Err(MissingPlaceholder(text[i..].to_string())) };
            let token = &text[i + 1..i + rel];
            if !TOKEN_RE.is_match(token) {
                return Err(MissingPlaceholder(token.to_string()));
            }
            match values.get(token) {
                Some(v) => out.push_str(v),
                None => return Err(MissingPlaceholder(token.to_string())),
            }
            i += rel + 1;
            continue;
        }
        if c == b'}' && b.get(i + 1) == Some(&b'}') {
            out.push('}');
            i += 2;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

/// Every `{token}` of a template, minus the escaped `{{ }}` pairs.
pub fn template_tokens(text: &str) -> Vec<String> {
    let scrubbed = text.replace("{{", "").replace("}}", "");
    let re = Regex::new(r"\{([^{}]*)\}").unwrap();
    let mut v: Vec<String> = re.captures_iter(&scrubbed).map(|c| c[1].to_string()).filter(|t| TOKEN_RE.is_match(t)).collect();
    v.sort();
    v.dedup();
    v
}

fn canon(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// (subject source, body source) from a template whose first line is `Subject: …` (any case).
pub fn split_template(text: &str) -> anyhow::Result<(String, String)> {
    let raw = canon(text);
    anyhow::ensure!(!raw.trim().is_empty(), "template is empty");
    let (first, body) = raw.split_once('\n').unwrap_or((raw.as_str(), ""));
    anyhow::ensure!(first.to_lowercase().starts_with("subject:"), "first line must start with \"Subject:\"");
    Ok((first["subject:".len()..].trim().to_string(), body.to_string()))
}

/// Editor checks for a template text (same as the follow-up editor's).
pub fn validate_template(text: &str) -> Vec<String> {
    let t = canon(text);
    if t.trim().is_empty() {
        return vec!["text is empty".into()];
    }
    let mut e = vec![];
    let (first, body) = t.split_once('\n').unwrap_or((t.as_str(), ""));
    if !first.to_lowercase().starts_with("subject:") {
        e.push("first line must start with \"Subject:\"".into());
    }
    if body.trim().is_empty() {
        e.push("body is empty".into());
    }
    e
}

/// The `[[review]]…[[/review]]` block: kept (markers stripped) when `keep`, removed whole otherwise — so a
/// mail without a review link never prints an empty line where the link would be.
pub fn review_block(body: &str, keep: bool) -> String {
    let b = if keep { body.to_string() } else { REVIEW_RE.replace_all(body, "").into_owned() };
    b.replace("[[review]]", "").replace("[[/review]]", "")
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// The same words as the text part, as HTML; only the `{logo}` line turns into markup (`<img src=cid:…>`).
pub fn html_from_text(body: &str, logo_src: Option<&str>, logo_alt: &str) -> String {
    let mut parts: Vec<String> = vec![];
    for block in body.split("\n\n") {
        let block = block.trim_matches('\n');
        if block.trim().is_empty() {
            continue;
        }
        let lines: Vec<&str> = block.split('\n').collect();
        if let Some(k) = lines.iter().position(|l| *l == LOGO_TOKEN) {
            let head = lines[..k].join("\n");
            let tail = lines[k + 1..].join("\n");
            if !head.trim().is_empty() {
                parts.push(format!("<p>{}</p>", esc(head.trim())));
            }
            if let Some(src) = logo_src {
                parts.push(format!(
                    "<p style=\"margin:14px 0 10px\"><img src=\"{src}\" alt=\"{}\" width=\"180\" style=\"width:180px;max-width:60%;height:auto;border:0\"></p>",
                    esc(logo_alt)
                ));
            }
            if !tail.trim().is_empty() {
                parts.push(format!("<p>{}</p>", esc(tail.trim()).replace('\n', "<br>")));
            }
            continue;
        }
        parts.push(format!("<p>{}</p>", esc(block).replace('\n', "<br>")));
    }
    format!(
        "<html><body style=\"margin:0;padding:20px\"><div style=\"font-family:-apple-system,Segoe UI,Roboto,Helvetica,Arial,sans-serif;font-size:15px;line-height:1.55;max-width:640px\">{}</div></body></html>",
        parts.join("\n")
    )
}

/// Reply fields of a queue row (`{}` = not a reply).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_attribution: Option<String>,
}
impl Reply {
    pub fn is_empty(&self) -> bool {
        self.in_reply_to.is_none() && self.references.is_none() && self.quote_text.is_none() && self.quote_attribution.is_none()
    }
}

/// Validate a Message-ID (`<x@y>`): anything else could inject a header.
pub fn valid_msgid(s: &str) -> bool {
    MSGID_RE.is_match(s)
}

/// `In-Reply-To` / `References` for the transport (empty for a non-reply). References always end with the
/// replied-to id.
pub fn reply_headers(r: &Reply) -> Vec<(String, String)> {
    let Some(irt) = r.in_reply_to.as_deref().filter(|s| !s.is_empty()) else { return vec![] };
    let refs = r.references.clone().unwrap_or_default();
    let references = if refs.split_whitespace().any(|x| x == irt) { refs } else { format!("{refs} {irt}").trim().to_string() };
    vec![("In-Reply-To".into(), irt.to_string()), ("References".into(), references)]
}

fn quote_body(t: &str) -> String {
    let t = canon(t);
    let re = Regex::new(r"\n[ \t]*(?:\n[ \t]*){3,}").unwrap();
    re.replace_all(&t, "\n\n\n").trim_matches('\n').to_string()
}

/// Quote the original BELOW the signature: `> ` lines in text, a blockquote in HTML.
pub fn append_quote(text: String, html: String, r: &Reply) -> (String, String) {
    if r.quote_text.is_none() && r.quote_attribution.is_none() {
        return (text, html);
    }
    let body = quote_body(r.quote_text.as_deref().unwrap_or(""));
    let attr = r.quote_attribution.clone().unwrap_or_default();
    let mut lines: Vec<String> = vec![];
    if !attr.is_empty() {
        lines.push(attr.clone());
    }
    if !body.is_empty() {
        lines.extend(body.split('\n').map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") }));
    }
    let text = format!("{text}\n\n{}", lines.join("\n"));
    let mut block = String::new();
    if !attr.is_empty() {
        block.push_str(&format!("<p style=\"margin:24px 0 6px;color:#555\">{}</p>", esc(&attr)));
    }
    block.push_str(&format!(
        "<blockquote style=\"margin:0 0 0 4px;padding:0 0 0 10px;border-left:2px solid #ccc;color:#555\">{}</blockquote>",
        esc(&body).replace('\n', "<br>")
    ));
    let html = html.replacen("</div></body></html>", &format!("{block}</div></body></html>"), 1);
    (text, html)
}

/// `cid:<file name>` when the identity has a logo file on disk.
pub fn logo_src(id: &Identity) -> Option<String> {
    let p = id.logo.as_ref()?;
    if !p.is_file() {
        return None;
    }
    Some(format!("cid:{}", p.file_name()?.to_string_lossy()))
}

/// One rendered mail.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Rendered {
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// (subject, text, html) from independent subject and body sources (a per-mail subject override may carry
/// `{first_name}` while the body comes from the template, and vice versa).
pub fn render_parts(subject_src: &str, body_src: &str, name: Option<&str>, to: &str, placeholders: &BTreeMap<String, String>, id: &Identity) -> Result<Rendered, MissingPlaceholder> {
    let vals = make_values(name, to, placeholders);
    let keep_review = vals.get("review_link").is_some_and(|v| !v.trim().is_empty());
    let body = review_block(body_src, keep_review).replace("{logo}", LOGO_TOKEN);
    let subject = render_text(subject_src, &vals)?;
    let rendered = render_text(&body, &vals)?;
    let rendered = Regex::new(r"\n{3,}").unwrap().replace_all(&rendered, "\n\n").into_owned();
    let text = rendered.split('\n').filter(|l| l.trim() != LOGO_TOKEN).collect::<Vec<_>>().join("\n").trim().to_string();
    let html = html_from_text(&rendered, logo_src(id).as_deref(), &id.logo_alt);
    Ok(Rendered { subject, text, html })
}

/// The signature block of a template: its non-empty trimmed lines after the `{body}` line (the `{logo}` line and
/// lines with other tokens left out, they cannot be compared literally). A template without a `{body}` line has
/// no signature here → an empty list, so the duplicate check below is a no-op, never a false refusal.
pub fn signature_lines(template_text: &str) -> Vec<String> {
    let t = canon(template_text);
    let mut lines = t.split('\n');
    if !lines.any(|l| l.trim() == "{body}") {
        return vec![];
    }
    lines.map(str::trim).filter(|l| !l.is_empty() && !l.contains('{') && !l.contains('}')).map(str::to_string).collect()
}

/// Does `body` repeat the signature? `Some(<what>)` when it contains `{logo}`, or when two or more CONSECUTIVE
/// signature lines appear as consecutive non-empty body lines (trimmed, verbatim). One matching line alone — a
/// street or a postcode in a billing address — passes.
pub fn duplicates_signature(body: &str, sig: &[String]) -> Option<String> {
    if body.contains("{logo}") {
        return Some("{logo}".into());
    }
    let b: Vec<&str> = body.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
    for w in b.windows(2) {
        if let Some(j) = sig.iter().position(|s| s == w[0])
            && sig.get(j + 1).is_some_and(|s| s == w[1])
        {
            return Some(w[0].to_string());
        }
    }
    None
}

/// Header checks on a rendered subject/body (after substitution): newline = header injection.
pub fn check_rendered(r: &Rendered) -> Vec<String> {
    let mut e = vec![];
    if r.subject.trim().is_empty() {
        e.push("subject is empty after rendering".into());
    }
    if r.subject.contains('\n') || r.subject.contains('\r') {
        e.push("subject contains a newline (header injection after substitution)".into());
    }
    if CONTROL_RE.is_match(&r.subject) {
        e.push("subject contains control characters".into());
    }
    if r.text.trim().is_empty() {
        e.push("body is empty after rendering".into());
    }
    if r.subject.chars().count() > MAX_SUBJECT {
        e.push(format!("rendered subject too long ({} > {MAX_SUBJECT})", r.subject.chars().count()));
    }
    if r.text.chars().count() > MAX_BODY {
        e.push(format!("rendered body too large ({} > {MAX_BODY})", r.text.chars().count()));
    }
    e
}

/// Filename + sha256 + size of each attachment's bytes (unreadable → nulls), part of the digest.
pub fn attachment_digest(atts: &[crate::store::Attachment]) -> Vec<Value> {
    atts.iter()
        .map(|a| match std::fs::read(Path::new(&a.path)) {
            Ok(b) => json!({"filename": a.filename, "sha256": hex::encode(Sha256::digest(&b)), "size": b.len()}),
            Err(_) => json!({"filename": a.filename, "sha256": null, "size": null}),
        })
        .collect()
}

/// sha256 over the exact recipients, identity and rendered content (+ attachment bytes, + reply fields).
/// Computed when the operator confirms, re-checked at send time: any edit voids the approval.
#[allow(clippy::too_many_arguments)]
pub fn digest(id: &str, to: &str, cc: &[String], bcc: &[String], r: &Rendered, ident: &Identity, atts: &[crate::store::Attachment], reply: &Reply) -> String {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("to".into(), json!(to));
    m.insert("cc".into(), json!(cc));
    m.insert("bcc".into(), json!(bcc));
    m.insert("subject".into(), json!(r.subject));
    m.insert("text".into(), json!(r.text));
    m.insert("identity".into(), json!(ident.key));
    m.insert("from".into(), json!(ident.from));
    m.insert("reply_to".into(), json!(ident.reply_to));
    m.insert("attachments".into(), Value::Array(attachment_digest(atts)));
    if !reply.is_empty() {
        m.insert("reply".into(), serde_json::to_value(reply).unwrap_or(Value::Null));
    }
    // serde_json's Map is a BTreeMap (no preserve_order): keys serialise sorted — a stable digest.
    hex::encode(Sha256::digest(Value::Object(m).to_string().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(logo: Option<std::path::PathBuf>) -> Identity {
        Identity { key: "zeitwerk".into(), from: "Philip Drozd <philip@zeitwerk-home.de>".into(), reply_to: Some("philip@zeitwerk-home.de".into()), logo, logo_alt: "Zeitwerk Home".into(), default_template: None }
    }
    fn ph(p: &[(&str, &str)]) -> BTreeMap<String, String> {
        p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn address_validation_refuses_crlf_and_junk() {
        assert!(valid_addr("anna@example.com"));
        assert!(valid_addr("  anna@example.com "));
        for bad in ["anna@example.com\r\nBcc: x@y.de", "anna@example.com\n", "a<b>@x.de", "a,b@x.de", "no-at.example.com", "a@b", "a@b.c", ""] {
            assert!(!valid_addr(bad), "{bad:?}");
        }
        let (ok, e) = normalize_recipients(&json!("a@b.de, bad, c@d.de"), "cc");
        assert_eq!(ok, vec!["a@b.de", "c@d.de"]);
        assert_eq!(e.len(), 1);
        let (_, e) = normalize_recipients(&json!(["x@y.de\nBcc: z@z.de"]), "bcc");
        assert_eq!(e.len(), 1);
    }

    #[test]
    fn tokens_resolve_or_error_and_braces_escape() {
        let v = ph(&[("gutschein", "ZW-1")]);
        assert_eq!(render_text("Code {gutschein} {{x}}", &v).unwrap(), "Code ZW-1 {x}");
        assert_eq!(render_text("Hi {missing}", &v).unwrap_err(), MissingPlaceholder("missing".into()));
        assert!(render_text("broken {", &v).is_err());
        assert!(render_text("{not a token}", &v).is_err());
        assert_eq!(template_tokens("{a} {{b}} {c} {a}"), vec!["a", "c"]);
    }

    #[test]
    fn subject_line_split() {
        assert_eq!(split_template("Subject: Hallo {first_name}\n\nBody").unwrap(), ("Hallo {first_name}".into(), "\nBody".into()));
        assert_eq!(split_template("SUBJECT:  X\r\nB").unwrap(), ("X".into(), "B".into()));
        assert!(split_template("Hallo\nBody").unwrap_err().to_string().contains("Subject:"));
        assert!(split_template("  ").is_err());
        assert_eq!(validate_template("Subject: x\n"), vec!["body is empty".to_string()]);
        assert!(validate_template("Subject: x\nbody").is_empty());
    }

    #[test]
    fn review_block_kept_or_dropped() {
        let b = "Danke.\n\n[[review]]Bewerten Sie uns: {review_link}\n\n[[/review]]Grüße";
        assert_eq!(review_block(b, false), "Danke.\n\nGrüße");
        assert_eq!(review_block(b, true), "Danke.\n\nBewerten Sie uns: {review_link}\n\nGrüße");
        let id = ident(None);
        let r = render_parts("S", b, None, "a@b.de", &ph(&[("review_link", "https://r.example")]), &id).unwrap();
        assert!(r.text.contains("Bewerten Sie uns: https://r.example"));
        let r = render_parts("S", b, None, "a@b.de", &ph(&[]), &id).unwrap();
        assert!(!r.text.contains("Bewerten"), "{}", r.text);
    }

    #[test]
    fn html_from_text_with_cid_logo() {
        let dir = std::env::temp_dir().join(format!("mod-mail-logo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let logo = dir.join("red-signature.png");
        std::fs::write(&logo, b"\x89PNG fake").unwrap();
        let id = ident(Some(logo.clone()));
        let r = render_parts("Hallo {first_name}", "Hallo {first_name},\n\nZeile <1>\nZeile 2\n\n{logo}\n\nGrüße", Some("Herr Frank Biess"), "f@b.de", &ph(&[]), &id).unwrap();
        assert_eq!(r.subject, "Hallo Frank");
        assert!(!r.text.contains(LOGO_TOKEN) && !r.text.contains("{logo}"));
        // parity with the old tool: the dropped {logo} line leaves its surrounding blank lines
        assert_eq!(r.text, "Hallo Frank,\n\nZeile <1>\nZeile 2\n\n\nGrüße");
        assert!(r.html.contains("<img src=\"cid:red-signature.png\" alt=\"Zeitwerk Home\""), "{}", r.html);
        assert!(r.html.contains("<p>Zeile &lt;1&gt;<br>Zeile 2</p>"));
        // no logo identity → no img at all
        let r2 = render_parts("S", "A\n\n{logo}\n\nB", None, "f@b.de", &ph(&[]), &ident(None)).unwrap();
        assert!(!r2.html.contains("<img"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reply_threading_headers_and_quote() {
        let r = Reply { in_reply_to: Some("<m1@x>".into()), references: Some("<m0@x>".into()), quote_text: Some("Hallo\n\n\n\n\nFrage?".into()), quote_attribution: Some("Am 1.1. schrieb Anna:".into()) };
        assert_eq!(reply_headers(&r), vec![("In-Reply-To".to_string(), "<m1@x>".to_string()), ("References".to_string(), "<m0@x> <m1@x>".to_string())]);
        let r2 = Reply { references: Some("<m0@x> <m1@x>".into()), ..r.clone() };
        assert_eq!(reply_headers(&r2)[1].1, "<m0@x> <m1@x>");
        assert!(reply_headers(&Reply::default()).is_empty());
        let (t, h) = append_quote("Antwort".into(), html_from_text("Antwort", None, ""), &r);
        assert!(t.ends_with("Am 1.1. schrieb Anna:\n> Hallo\n>\n>\n> Frage?"), "{t}");
        assert!(h.contains("<blockquote") && h.ends_with("</blockquote></div></body></html>"));
        assert!(valid_msgid("<a@b>") && !valid_msgid("a@b") && !valid_msgid("<a@b>\r\nX: y"));
    }

    const ZW_TPL: &str = "Subject: {subject}\n\n{body}\n\n{logo}\n\nSuarezstr. 61\n14057 Berlin\n\n0172 52 52 531\nmail@zeitwerk-home.de\nhttps://zeitwerk-home.de/\n";

    #[test]
    fn signature_lines_after_body_slot() {
        assert_eq!(signature_lines(ZW_TPL), vec!["Suarezstr. 61", "14057 Berlin", "0172 52 52 531", "mail@zeitwerk-home.de", "https://zeitwerk-home.de/"]);
        // no body slot (or the slot moved into a line) → empty → the check is a no-op
        assert!(signature_lines("Subject: x\n\nHallo {first_name},\n\n{logo}\n\nGrüße\nPhilip").is_empty());
        assert!(signature_lines("Subject: {subject}\n\nText: {body}\n\nSuarezstr. 61\n14057 Berlin").is_empty());
        // body slot last (Quintlabs) → nothing to repeat
        assert!(signature_lines("Subject: {subject}\n\n{body}\n").is_empty());
    }

    #[test]
    fn duplicate_signature_needs_a_block_not_a_word() {
        let sig = signature_lines(ZW_TPL);
        // (a) the Pamono billing address: street + postcode in the body pass
        let pamono = "Hallo,\n\nbitte stellen Sie die Rechnungsadresse um auf:\n\nArtur Drozd Einzelunternehmen\nSuarezstraße 61\n14057 Berlin\n\nViele Grüße\nPhilip Drozd";
        assert_eq!(duplicates_signature(pamono, &sig), None);
        assert_eq!(duplicates_signature("Adresse: Suarezstr. 61\nund sonst nichts", &sig), None);
        assert_eq!(duplicates_signature("Wir sitzen in\n14057 Berlin", &sig), None);
        // (b) a pasted signature block, with or without the blank lines
        let pasted = "Danke!\n\nViele Grüße\nPhilip Drozd\n\nSuarezstr. 61\n14057 Berlin\n\n0172 52 52 531";
        assert_eq!(duplicates_signature(pasted, &sig).as_deref(), Some("Suarezstr. 61"));
        assert_eq!(duplicates_signature("Grüße\n  0172 52 52 531\n\n  mail@zeitwerk-home.de ", &sig).as_deref(), Some("0172 52 52 531"));
        // (c) a {logo} token in the body
        assert_eq!(duplicates_signature("Grüße\n\n{logo}", &sig).as_deref(), Some("{logo}"));
        assert_eq!(duplicates_signature("Grüße\n\n{logo}", &[]).as_deref(), Some("{logo}"));
        // no signature known → only {logo} refuses
        assert_eq!(duplicates_signature(pasted, &[]), None);
    }

    #[test]
    fn name_parts_drop_titles() {
        assert_eq!(name_parts(Some("Frank Biess")), ("Frank".into(), "Biess".into()));
        assert_eq!(name_parts(Some("Familie Müller")), ("Müller".into(), "".into()));
        assert_eq!(name_parts(Some("Dr. Anna Maria Schmidt")), ("Anna".into(), "Maria Schmidt".into()));
        assert_eq!(name_parts(None), ("".into(), "".into()));
    }
}
