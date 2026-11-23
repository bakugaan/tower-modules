//! mod-repos — the repositories an app is built from, behind the version badge in the sidebar. One crate, one
//! **instance** per app ([`ReposInstance`]): the app passes its name + version, its repo list, its own workspace
//! `Cargo.toml` (via `include_str!`, so the pinned kernel/module tags are the ones the binary was built from),
//! the env var naming the repo root and its UI language.
//!
//! - Hover on the badge (`#side .brand .ver`) → tooltip with the version of every related repo.
//! - Click → the wiki opens on `repos` (overview); each repo slot opens `repo:<name>` = its git history.
//!
//! The kernel wiki has no module hook for extra entries, so `ui/repos.js` answers the two key families itself:
//! it wraps `api()` for `/api/wiki/index` (adds the entries, category "platform") and for `/api/wiki/repos` +
//! `/api/wiki/repo:<name>` (served here as wiki-page JSON). Everything else passes through.
//!
//! Versions: the app = the version the app passes in; `tower-core` = the kernel tags pinned in the app's
//! workspace manifest (grouped); `tower-modules` = the module tags pinned there; every other repo = its newest
//! git tag. Every repo also shows its live HEAD, branch and newest tag. Git runs read-only
//! (`git -C <repo> log/describe/status`) on the fixed instance list — no path ever comes from a request.
//!
//! Routes (nested under `/api/m/repos`, behind auth): `GET /summary` · `GET /wiki/{key}` (`repos` | `repo:<name>`).
//! The wiki page JSON is English (the wiki's default language); the badge tooltip follows the UI language.

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tower_core::module::Module;

/// Module id: `/api/m/repos`.
pub const ID: &str = "repos";

/// UI language of an instance (ADR 0018: zwerk German, TriebWerk English).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    De,
    En,
}

/// One related repository: name (= dir under the repo root), icon, role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub name: &'static str,
    pub icon: &'static str,
    pub role: &'static str,
}

/// The app's configuration of the module.
#[derive(Debug, Clone)]
pub struct ReposInstance {
    /// The app's repo name (its row shows `app_version`), e.g. `triebwerk`.
    pub app: &'static str,
    /// The app's version (`env!("CARGO_PKG_VERSION")` of the app).
    pub app_version: &'static str,
    /// The repositories, in display order.
    pub repos: Vec<Repo>,
    /// The app's workspace `Cargo.toml` (`include_str!`), read for the pinned kernel / module tags.
    pub workspace_toml: &'static str,
    /// Env var holding the root of the repo dirs (e.g. `TW_REPOS_ROOT`); unset → `$HOME/projects`.
    pub root_env: &'static str,
    pub lang: Lang,
}

impl ReposInstance {
    /// Root of the repo dirs: `$<root_env>`, else `$HOME/projects`.
    pub fn root(&self) -> PathBuf {
        std::env::var_os(self.root_env).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("projects")
        })
    }

    /// Live state of one repo: HEAD, branch, last commit, newest tag, uncommitted file count.
    pub fn repo_state(&self, r: &Repo) -> Value {
        let dir = self.root().join(r.name);
        let Some(head) = git(&dir, &["rev-parse", "--short", "HEAD"]) else {
            return json!({"name": r.name, "icon": r.icon, "role": r.role, "path": dir.display().to_string(), "found": false});
        };
        let branch = git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
        let date = git(&dir, &["log", "-1", "--format=%cs"]).unwrap_or_default();
        let tag = git(&dir, &["describe", "--tags", "--abbrev=0"]).filter(|t| !t.is_empty());
        let dirty = git(&dir, &["status", "--porcelain"]).map(|s| s.lines().count()).unwrap_or(0);
        let version = if r.name == self.app {
            self.app_version.to_string()
        } else {
            let pins = pinned_tags(self.workspace_toml, r.name);
            match r.name {
                "tower-core" | "tower-modules" if !pins.is_empty() => kernel_version(&pins),
                _ => tag.clone().unwrap_or_else(|| head.clone()),
            }
        };
        json!({"name": r.name, "icon": r.icon, "role": r.role, "path": dir.display().to_string(), "found": true,
               "version": version, "head": head, "branch": branch, "date": date, "tag": tag, "dirty": dirty})
    }

    /// `GET /summary`: every repo's state (tooltip + wiki index).
    pub fn summary(&self) -> Value {
        json!({"app": self.app_version, "lang": self.lang, "repos": self.repos.iter().map(|r| self.repo_state(r)).collect::<Vec<_>>()})
    }

    /// Wiki page `repos`: the overview, one slot per repo (→ `repo:<name>`).
    pub fn overview_page(&self) -> Value {
        let s = self.summary();
        let repos = s["repos"].as_array().cloned().unwrap_or_default();
        let items: Vec<Value> = repos.iter().map(|r| json!({
            "ref": format!("repo:{}", r["name"].as_str().unwrap_or("")),
            "name": r["name"], "icon": r["icon"], "note": r["role"], "value": short_line(r),
        })).collect();
        json!({
            "key": "repos", "name": "Repositories", "icon": "🗂", "kinds": ["Platform"], "category": "platform",
            "stats": [stat("App version", format!("{} {}", self.app, self.app_version)), stat("Repositories", repos.len() as i64),
                      json!({"label": "Root", "value": self.root().display().to_string(), "deep": true})],
            "sections": [{"id": "repos", "title": "Repositories — click one for its git history", "items": items}],
        })
    }

    /// Wiki page `repo:<name>`: state + the last `n` commits. None = not one of the instance's repos.
    pub fn repo_page(&self, name: &str, n: usize) -> Option<Value> {
        let r = self.repos.iter().find(|r| r.name == name)?;
        let st = self.repo_state(r);
        let mut stats = vec![stat("Role", r.role)];
        let mut sections = vec![];
        if st["found"] == true {
            stats.push(stat("Version", st["version"].clone()));
            stats.push(stat("Branch", st["branch"].clone()));
            stats.push(stat("HEAD", format!("{} ({})", st["head"].as_str().unwrap_or(""), st["date"].as_str().unwrap_or(""))));
            if let Some(t) = st["tag"].as_str() {
                stats.push(stat("Newest tag", t));
            }
            stats.push(stat("Uncommitted files", st["dirty"].clone()));
            let dir = self.root().join(r.name);
            let fmt = "--format=%h%x1f%cs%x1f%an%x1f%D%x1f%s";
            let log = git(&dir, &["log", &format!("-{n}"), fmt]).unwrap_or_default();
            let items: Vec<Value> = log.lines().filter_map(|l| {
                let f: Vec<&str> = l.split('\x1f').collect();
                let [h, d, a, refs, subj] = f.as_slice() else { return None };
                let tags: Vec<&str> = refs.split(", ").filter_map(|x| x.strip_prefix("tag: ")).collect();
                let note = if tags.is_empty() { format!("{subj} — {a}") } else { format!("[{}] {subj} — {a}", tags.join(", ")) };
                Some(json!({"name": format!("{h} · {d}"), "note": note}))
            }).collect();
            sections.push(json!({"id": "history", "title": format!("Git history (last {})", items.len()), "items": items}));
        } else {
            stats.push(stat("State", "repository not found"));
        }
        stats.push(json!({"label": "Path", "value": st["path"], "deep": true}));
        sections.push(json!({"id": "up", "title": "Repositories", "items": [{"ref": "repos", "name": "All repositories", "icon": "🗂"}]}));
        Some(json!({"key": format!("repo:{name}"), "name": name, "icon": r.icon, "kinds": ["Repository"], "category": "platform",
                    "stats": stats, "sections": sections}))
    }

    /// Wiki page by key: `repos` or `repo:<name>`.
    pub fn wiki_page(&self, key: &str) -> Option<Value> {
        match key {
            "repos" => Some(self.overview_page()),
            k => self.repo_page(k.strip_prefix("repo:")?, 60),
        }
    }
}

/// Tags pinned in a workspace manifest for the crates from repo `repo` (`tower-core` or `tower-modules`):
/// `[(crate, tag)]`, e.g. `("tower-core", "v0.1.0")`. A line counts when it is a `git = "…/<repo>"` dependency.
pub fn pinned_tags(toml: &str, repo: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let needle = format!("/{repo}\"");
    for l in toml.lines() {
        let l = l.trim();
        if l.starts_with('#') || !l.contains(&needle) {
            continue;
        }
        let (Some(name), Some(i)) = (l.split([' ', '=']).next(), l.find("tag = \"")) else { continue };
        let rest = &l[i + 7..];
        let tag = &rest[..rest.find('"').unwrap_or(rest.len())];
        if !tag.is_empty() && !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), tag.to_string()));
        }
    }
    out
}

/// The version line of pinned tags, grouped: `v0.1.0 (core) · v0.2.1 (queue)`; a tag shared by several crates
/// reads `(core)`, a single crate its short name (`tower-`/`mod-` stripped).
fn kernel_version(pins: &[(String, String)]) -> String {
    let mut tags: Vec<(String, Vec<String>)> = vec![];
    for (n, t) in pins {
        let short = n.trim_start_matches("tower-").trim_start_matches("mod-").to_string();
        match tags.iter_mut().find(|(x, _)| x == t) {
            Some((_, v)) => v.push(short),
            None => tags.push((t.clone(), vec![short])),
        }
    }
    tags.iter()
        .map(|(t, ns)| if ns.len() > 1 { format!("{t} (core)") } else { format!("{t} ({})", ns[0]) })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn git(dir: &PathBuf, args: &[&str]) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// One tooltip/slot line: `0.1.5 · a1b2c3d`.
fn short_line(s: &Value) -> String {
    if s["found"] != true {
        return "not found".into();
    }
    let (v, h) = (s["version"].as_str().unwrap_or(""), s["head"].as_str().unwrap_or(""));
    if v == h { h.to_string() } else { format!("{v} · {h}") }
}

fn stat(label: &str, value: impl Into<Value>) -> Value {
    json!({"label": label, "value": value.into()})
}

// ── routes ──────────────────────────────────────────────────────────────────────────────────────

#[cfg(feature = "web")]
mod web {
    use super::ReposInstance;
    use axum::extract::Path;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::Value;
    use std::sync::Arc;
    use tower_core::module::web::ApiError;

    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, ApiError> {
        tokio::task::spawn_blocking(f).await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }

    pub fn routes(inst: Arc<ReposInstance>) -> Router {
        let i1 = inst.clone();
        let summary = move || {
            let i = i1.clone();
            async move { Ok::<_, ApiError>(Json(blocking(move || i.summary()).await?)) }
        };
        let wiki = move |Path(key): Path<String>| {
            let i = inst.clone();
            async move {
                let k = key.clone();
                blocking(move || i.wiki_page(&k)).await?
                    .map(Json::<Value>)
                    .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("wiki: {key} not found")))
            }
        };
        Router::new().route("/summary", get(summary)).route("/wiki/{key}", get(wiki))
    }
}

// ── the module ──────────────────────────────────────────────────────────────────────────────────

/// The module: `ReposModule::new(ReposInstance { … })` in each app's server (and MCP module list, for the wiki).
pub struct ReposModule {
    pub inst: Arc<ReposInstance>,
}

impl ReposModule {
    pub fn new(inst: ReposInstance) -> ReposModule {
        ReposModule { inst: Arc::new(inst) }
    }
}

impl Module for ReposModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Repositories"
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("~/projects/tower-modules/crates/mod-repos")
    }
    // no entities, no migrations, no MCP tools: git is the source, read live.
    #[cfg(feature = "web")]
    fn routes(&self, _host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(self.inst.clone()))
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/repos.js"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOML: &str = r#"
# tower-core = { git = "file:///home/julian/projects/tower-core", tag = "v0.0.1" }
tower-core = { git = "file:///home/julian/projects/tower-core", tag = "v0.8.6" }
tower-web = { git = "file:///home/julian/projects/tower-core", tag = "v0.8.6" }
tower-queue = { git = "file:///home/julian/projects/tower-core", tag = "v0.2.1", default-features = false }
mod-mail = { git = "file:///home/julian/projects/tower-modules", tag = "v0.1.23" }
mod-repos = { git = "file:///home/julian/projects/tower-modules", tag = "v0.1.23" }
mod-local = { path = "crates/mod-local" }
"#;

    fn inst(app: &'static str, root_env: &'static str) -> ReposInstance {
        ReposInstance {
            app, app_version: "9.9.9", workspace_toml: TOML, root_env, lang: Lang::En,
            repos: vec![
                Repo { name: app, icon: "🦀", role: "The app" },
                Repo { name: "tower-core", icon: "⚙", role: "The kernel" },
                Repo { name: "tower-modules", icon: "🧩", role: "Shared modules" },
            ],
        }
    }

    #[test]
    fn pins_come_from_the_workspace_manifest() {
        let p = pinned_tags(TOML, "tower-core");
        assert_eq!(p, vec![("tower-core".into(), "v0.8.6".into()), ("tower-web".into(), "v0.8.6".into()), ("tower-queue".into(), "v0.2.1".into())]);
        assert_eq!(kernel_version(&p), "v0.8.6 (core) · v0.2.1 (queue)");
        let m = pinned_tags(TOML, "tower-modules");
        assert_eq!(m.len(), 2);
        assert_eq!(kernel_version(&m), "v0.1.23 (core)");
        assert_eq!(kernel_version(&m[..1]), "v0.1.23 (mail)");
    }

    #[test]
    fn kernel_version_groups_equal_tags() {
        let p = vec![("tower-core".into(), "v0.1.0".into()), ("tower-web".into(), "v0.1.0".into()), ("tower-queue".into(), "v0.2.1".into())];
        assert_eq!(kernel_version(&p), "v0.1.0 (core) · v0.2.1 (queue)");
    }

    #[test]
    fn unknown_keys_and_repos_are_refused() {
        let i = inst("someapp", "MOD_REPOS_TEST_ROOT_NONE");
        assert!(i.wiki_page("repo:../etc").is_none());
        assert!(i.wiki_page("repo:zwerk").is_none());
        assert!(i.wiki_page("entity:tasks").is_none());
        assert!(i.wiki_page("repos").is_some());
    }

    #[test]
    fn this_repo_has_a_history_page() {
        // the checkout this test runs in (tower-modules or a worktree of it): its parent is the root
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let name: &'static str = Box::leak(repo.file_name().unwrap().to_string_lossy().into_owned().into_boxed_str());
        unsafe { std::env::set_var("MOD_REPOS_TEST_ROOT", repo.parent().unwrap()) };
        let i = inst(name, "MOD_REPOS_TEST_ROOT");
        let pg = i.repo_page(name, 5).unwrap();
        assert_eq!(pg["sections"][0]["id"], "history");
        assert!(!pg["sections"][0]["items"].as_array().unwrap().is_empty());
        let s = i.summary();
        assert_eq!(s["repos"][0]["version"], "9.9.9", "the app row shows the app's version");
        assert_eq!(s["lang"], "en");
        let o = i.overview_page();
        assert_eq!(o["sections"][0]["items"].as_array().unwrap().len(), 3);
        assert_eq!(o["sections"][0]["items"][0]["ref"], format!("repo:{name}"));
        assert!(o["stats"][0]["value"].as_str().unwrap().ends_with(" 9.9.9"));
    }
}
