//! `experiment.toml`: parse + validate. Every error names the experiment and the field.

use serde::{Deserialize, Serialize};

/// `active` = in use; `parked` = kept but idle (shown the same in the grid, the tooltip tells).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Parked,
}

/// How the experiment's CSS is contained: `scope` wraps it in `@scope ([data-modlab="<slug>"])`, `shadow` mounts
/// the experiment in an open shadow root with `/app.css` linked inside.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Isolate {
    #[default]
    Scope,
    Shadow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    title: String,
    summary: String,
    status: Status,
    created: String,
    plan: Option<String>,
    #[serde(default)]
    isolate: Isolate,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub status: Status,
    /// `YYYY-MM-DD`
    pub created: String,
    pub plan: Option<String>,
    pub isolate: Isolate,
}

/// Slug = folder name: `^[a-z][a-z0-9-]{1,40}$`.
pub fn valid_slug(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=41).contains(&b.len()) && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Parse `experiment.toml` of experiment `slug`.
pub fn parse(slug: &str, text: &str) -> anyhow::Result<Manifest> {
    let e = |field: &str, msg: &str| anyhow::anyhow!("experiment {slug}: {field} {msg}");
    if !valid_slug(slug) {
        return Err(e("slug", "must match ^[a-z][a-z0-9-]{1,40}$ (the folder name)"));
    }
    let r: Raw = toml::from_str(text).map_err(|x| anyhow::anyhow!("experiment {slug}: {}", toml_error(text, &x)))?;
    if r.title.trim().is_empty() {
        return Err(e("title", "must not be empty"));
    }
    if r.summary.trim().is_empty() {
        return Err(e("summary", "must not be empty"));
    }
    if r.created.len() != 10 || chrono::NaiveDate::parse_from_str(&r.created, "%Y-%m-%d").is_err() {
        return Err(e("created", "must be a date YYYY-MM-DD"));
    }
    if r.plan.as_deref().is_some_and(|p| p.trim().is_empty()) {
        return Err(e("plan", "must not be empty when set"));
    }
    Ok(Manifest { slug: slug.to_string(), title: r.title.trim().to_string(), summary: r.summary.trim().to_string(), status: r.status, created: r.created, plan: r.plan, isolate: r.isolate })
}

/// A TOML error as `<field>: <message>`: missing/unknown fields name themselves; a bad value names the key of
/// the line its span starts on.
fn toml_error(text: &str, x: &toml::de::Error) -> String {
    let msg = x.message().trim();
    if msg.contains(" field `") {
        return format!("experiment.toml: {msg}");
    }
    let key = x.span().and_then(|s| text.get(..s.start)).map(|before| {
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        text[start..].split(['=', '\n']).next().unwrap_or("").trim().to_string()
    });
    match key {
        Some(k) if !k.is_empty() => format!("{k}: {msg}"),
        _ => format!("experiment.toml: {msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = "title = \"T\"\nsummary = \"S\"\nstatus = \"active\"\ncreated = \"2026-12-05\"\n";

    #[test]
    fn slugs() {
        for s in ["ab", "starter", "a-1", &format!("a{}", "b".repeat(40))] {
            assert!(valid_slug(s), "{s}");
        }
        for s in ["a", "1ab", "Ab", "a_b", "a.b", "-ab", "", &format!("a{}", "b".repeat(41))] {
            assert!(!valid_slug(s), "{s}");
        }
    }

    #[test]
    fn parses_and_defaults() {
        let m = parse("x-y", OK).unwrap();
        assert_eq!((m.status, m.isolate, m.plan), (Status::Active, Isolate::Scope, None));
        let m = parse("x-y", &format!("{OK}plan = \"_plans/p.md\"\nisolate = \"shadow\"\n")).unwrap();
        assert_eq!((m.isolate, m.plan.as_deref()), (Isolate::Shadow, Some("_plans/p.md")));
    }

    #[test]
    fn errors_name_slug_and_field() {
        let cases = [
            ("bad", OK.replace("\"active\"", "\"live\""), "status"),
            ("bad", OK.replace("2026-12-05", "05.12.2026"), "created"),
            ("bad", OK.replace("2026-12-05", "2026-13-01"), "created"),
            ("bad", OK.replace("title = \"T\"", "title = \" \""), "title"),
            ("bad", OK.replace("summary = \"S\"\n", ""), "summary"),
            ("bad", format!("{OK}colour = \"red\"\n"), "colour"),
            ("bad", format!("{OK}isolate = \"iframe\"\n"), "isolate"),
            ("Bad", OK.to_string(), "slug"),
        ];
        for (slug, text, field) in cases {
            let err = parse(slug, &text).unwrap_err().to_string();
            assert!(err.starts_with(&format!("experiment {slug}:")) && err.contains(field), "{field}: {err}");
        }
    }
}
