//! mod-repos — the repositories an app is built from, behind the version badge in the header. One crate, one
//! **instance** per app ([`ReposInstance`]): the app passes its name + version, its repo list, its own workspace
//! `Cargo.toml` (via `include_str!`), the env var naming the repo root and its UI language.
//!
//! - Hover on the badge (`#side .brand .ver`) → tooltip with the version of every related repo.
//! - Click → the wiki opens on `repos` (the repos by layer and how they depend on each other); each repo slot
//!   opens `repo:<name>`: its layer and role, its crates and the app modules built from them, what it depends on
//!   and what uses it, how it is built and shipped, and its git history.
//!
//! The wiki pages come through the kernel's module hook ([`Module::wiki_source`] → [`WikiSource`]), so they run
//! through the kernel's page tail: place in the system, glossary names, `<!-- wiki:repo:<name> -->` prose, the
//! staleness guard. Repo pages set `"repo"`, so the kernel places them in the repo they describe.
//!
//! Versions: the app = the version the app passes in; `tower-core` / `tower-modules` = tags pinned in the app's
//! workspace manifest when it pins by tag, else (path deps, ADR 0036) the repo's newest tag like every other repo.
//! Git and the manifests are read read-only on the fixed instance list — no path ever comes from a request.
//!
//! Routes (nested under `/api/m/repos`, behind auth): `GET /summary` (the badge tooltip).
//! The wiki page JSON is English (the wiki's default language); the badge tooltip follows the UI language.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tower_core::module::Module;
use tower_core::wiki::{IndexEntry, Wiki, WikiSource};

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
    /// The app's workspace `Cargo.toml` (`include_str!`), read for kernel / module tags pinned by tag.
    pub workspace_toml: &'static str,
    /// Env var holding the root of the repo dirs (e.g. `TW_REPOS_ROOT`); unset → `$HOME/projects`.
    pub root_env: &'static str,
    pub lang: Lang,
}

/// One crate of a repo, read from its `crates/<dir>/Cargo.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CrateInfo {
    /// `crates/<dir>` (the form `Module::crate_dir` uses).
    pub dir: String,
    pub name: String,
    pub description: String,
    /// Binaries it builds: `[[bin]]` names, else the package name when it has `src/main.rs`.
    pub bins: Vec<String>,
}

/// Display name of a layer (`Wiki::layer_of`).
fn layer_name(layer: &str) -> &'static str {
    match layer {
        "kernel" => "Kernel",
        "shared" => "Shared modules",
        "docs" => "Docs",
        _ => "App",
    }
}

impl ReposInstance {
    /// Root of the repo dirs: `$<root_env>`, else `$HOME/projects`.
    pub fn root(&self) -> PathBuf {
        std::env::var_os(self.root_env).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("projects")
        })
    }

    fn repo(&self, name: &str) -> Option<&Repo> {
        self.repos.iter().find(|r| r.name == name)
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

    /// `GET /summary`: every repo's state (the badge tooltip).
    pub fn summary(&self) -> Value {
        json!({"app": self.app_version, "lang": self.lang, "repos": self.repos.iter().map(|r| self.repo_state(r)).collect::<Vec<_>>()})
    }

    /// The crates of a repo: every `crates/<dir>/Cargo.toml`, sorted by dir. Empty for a repo without crates.
    pub fn crates(&self, name: &str) -> Vec<CrateInfo> {
        let base = self.root().join(name).join("crates");
        let Ok(rd) = std::fs::read_dir(&base) else { return vec![] };
        let mut out: Vec<CrateInfo> = rd
            .flatten()
            .filter_map(|d| {
                let dir = d.path();
                let toml = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
                let mut c = manifest_info(&toml);
                if c.bins.is_empty() && dir.join("src/main.rs").is_file() {
                    c.bins.push(c.name.clone());
                }
                c.dir = format!("crates/{}", d.file_name().to_string_lossy());
                Some(c)
            })
            .collect();
        out.sort_by(|a, b| a.dir.cmp(&b.dir));
        out
    }

    /// The listed repos a repo's root manifest depends on by path (`path = "../<repo>/crates/<crate>"`),
    /// in list order: `[(repo, [crate dir names])]`.
    pub fn path_deps(&self, name: &str) -> Vec<(&'static str, Vec<String>)> {
        let toml = std::fs::read_to_string(self.root().join(name).join("Cargo.toml")).unwrap_or_default();
        let names: Vec<&'static str> = self.repos.iter().map(|r| r.name).filter(|n| *n != name).collect();
        path_deps_in(&toml, &names)
    }

    /// Wiki page `repos`: the repos by layer (top uses bottom) and the path dependencies between them.
    pub fn overview_page(&self, w: &Wiki) -> Value {
        let s = self.summary();
        let repos = s["repos"].as_array().cloned().unwrap_or_default();
        let order = ["app", "shared", "kernel", "docs"];
        let mut sorted: Vec<&Value> = repos.iter().collect();
        sorted.sort_by_key(|r| order.iter().position(|l| *l == w.layer_of(r["name"].as_str().unwrap_or(""))).unwrap_or(9));
        let items: Vec<Value> = sorted.iter().map(|r| {
            let name = r["name"].as_str().unwrap_or("");
            json!({"ref": format!("repo:{name}"), "name": name, "icon": r["icon"],
                   "note": format!("{} — {}", layer_name(w.layer_of(name)), r["role"].as_str().unwrap_or("")), "value": short_line(r)})
        }).collect();
        let mut deps = vec![];
        for r in &self.repos {
            for (to, crates) in self.path_deps(r.name) {
                deps.push(json!({"name": format!("{} → {to}", r.name), "note": format!("path deps: {}", crates.join(", "))}));
            }
        }
        if let Some(d) = w.docs_repo().filter(|d| self.repo(d).is_some()) {
            deps.push(json!({"name": format!("{} → {d}", self.app), "note": "read at runtime: the wiki's prose ({ENV}_DOC)"}));
        }
        let mut sections = vec![json!({"id": "repos", "title": "Repositories by layer — the app uses the shared modules, both use the kernel", "items": items})];
        if !deps.is_empty() {
            sections.push(json!({"id": "deps", "title": "How they depend on each other", "items": deps}));
        }
        json!({
            "kind": "repos", "name": "Repositories", "icon": "🗂", "kinds": ["Platform", "Architecture"],
            "stats": [stat("App version", format!("{} {}", self.app, self.app_version)), stat("Repositories", repos.len() as i64),
                      json!({"label": "Root", "value": self.root().display().to_string(), "deep": true})],
            "sections": sections,
        })
    }

    /// Wiki page `repo:<name>`: layer, role and live state; its crates and the modules of this app built from
    /// them; what it depends on and what uses it; how it is built and shipped; the last `n` commits.
    /// None = not one of the instance's repos.
    pub fn repo_page(&self, w: &Wiki, name: &str, n: usize) -> Option<Value> {
        let r = self.repo(name)?;
        let st = self.repo_state(r);
        let layer = w.layer_of(r.name);
        let mut stats = vec![stat("Layer", layer_name(layer)), stat("Role", r.role)];
        let mut sections = vec![];
        if st["found"] == true {
            stats.push(stat("Version", st["version"].clone()));
            stats.push(stat("Branch", st["branch"].clone()));
            stats.push(stat("HEAD", format!("{} ({})", st["head"].as_str().unwrap_or(""), st["date"].as_str().unwrap_or(""))));
            if let Some(t) = st["tag"].as_str() {
                stats.push(stat("Newest tag", t));
            }
            stats.push(stat("Uncommitted files", st["dirty"].clone()));
        } else {
            stats.push(stat("State", "repository not found"));
        }
        stats.push(json!({"label": "Path", "value": st["path"], "deep": true}));

        // what is built from here: one line per crate; a crate an app module lives in links that module
        let mods: Vec<(&'static str, &'static str, String)> = w.mods.iter().filter_map(|m| {
            let (repo, dir) = w.module_home(m.id);
            (repo == r.name).then(|| (m.id, m.label, dir))
        }).collect();
        let mut built = vec![];
        for c in self.crates(r.name) {
            let module = mods.iter().find(|(_, _, dir)| *dir == c.dir);
            let mut parts: Vec<String> = vec![];
            if let Some((_, label, _)) = module {
                parts.push(format!("module {label}"));
            }
            if !c.bins.is_empty() {
                parts.push(format!("binary {}", c.bins.join(", ")));
            }
            if !c.description.is_empty() {
                parts.push(c.description.clone());
            }
            let note = (!parts.is_empty()).then(|| parts.join(" — "));
            match module {
                Some((id, _, _)) => built.push(json!({"ref": format!("module:{id}"), "name": c.name, "icon": "🧩", "note": note})),
                None => built.push(json!({"name": c.name, "note": note})),
            }
        }
        if layer == "docs" {
            built.push(json!({"name": "The wiki's prose", "note": "modules/, platform/, decisions/, glossary.md, guides/ — read per request from {ENV}_DOC; an edit shows without a deploy"}));
        }
        if !built.is_empty() {
            sections.push(json!({"id": "bestandteile", "title": "What is built from here", "items": built}));
        }

        // relations: the listed repos this one uses (by path), and those that use it
        let mut uses: Vec<Value> = self.path_deps(r.name).into_iter().map(|(to, crates)| self.repo_slot(to, format!("path deps: {}", crates.join(", ")))).collect();
        let docs = w.docs_repo().filter(|d| self.repo(d).is_some());
        if r.name == self.app {
            if let Some(d) = &docs {
                uses.push(self.repo_slot(self.repo(d).map(|x| x.name).unwrap_or(""), "read at runtime: the wiki's prose ({ENV}_DOC)".into()));
            }
        }
        if !uses.is_empty() {
            sections.push(json!({"id": "uses", "title": "Uses", "items": uses}));
        }
        let mut used_by: Vec<Value> = self.repos.iter().filter(|o| o.name != r.name).filter_map(|o| {
            let (_, crates) = self.path_deps(o.name).into_iter().find(|(to, _)| *to == r.name)?;
            Some(self.repo_slot(o.name, format!("path deps: {}", crates.join(", "))))
        }).collect();
        if docs.as_deref() == Some(r.name) {
            used_by.push(self.repo_slot(self.app, "reads it at runtime ({ENV}_DOC)".into()));
        }
        if !used_by.is_empty() {
            sections.push(json!({"id": "used_by", "title": "Used by", "items": used_by}));
        }

        // how it is built and shipped: the kernel's platform pages
        let mut how = vec![json!({"ref": "repos", "name": "All repositories", "icon": "🗂"})];
        let mut keys = vec!["platform:repos", "platform:dev", "platform:deploy"];
        if self.crates(r.name).iter().any(|c| c.name == "tower-queue") {
            keys.push("platform:queue");
        }
        if layer == "docs" {
            keys = vec!["platform:docs", "platform:repos"];
        }
        for k in keys {
            if let Some(c) = tower_core::wiki::concept(k) {
                how.push(json!({"ref": k, "name": c.name, "icon": c.icon}));
            }
        }
        sections.push(json!({"id": "andere_wege", "title": "Build, ship, read on", "items": how}));

        if st["found"] == true {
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
        }
        Some(json!({"kind": "repo", "name": name, "icon": r.icon, "kinds": ["Repository", layer_name(layer)], "repo": r.name,
                    "stats": stats, "sections": sections}))
    }

    fn repo_slot(&self, name: &str, note: String) -> Value {
        let icon = self.repo(name).map(|r| r.icon).unwrap_or("🗂");
        json!({"ref": format!("repo:{name}"), "name": name, "icon": icon, "note": note})
    }
}

/// The module's wiki entries (the kernel's [`WikiSource`] hook): `repos` + one `repo:<name>` per listed repo.
impl WikiSource for ReposInstance {
    fn entries(&self, _w: &Wiki) -> Vec<IndexEntry> {
        let e = |key: String, name: &str, icon: &str| IndexEntry { key, name: name.to_string(), icon: icon.to_string(), category: "platform", subgroup: "Repositories".into() };
        let mut v = vec![e("repos".into(), "Repositories", "🗂")];
        v.extend(self.repos.iter().map(|r| e(format!("repo:{}", r.name), r.name, r.icon)));
        v
    }
    fn page(&self, w: &Wiki, key: &str) -> Option<Value> {
        match key {
            "repos" => Some(self.overview_page(w)),
            k => self.repo_page(w, k.strip_prefix("repo:")?, 30),
        }
    }
}

/// `[package]` name + description and `[[bin]]` names of a crate manifest (line-based; enough for ours).
pub fn manifest_info(toml: &str) -> CrateInfo {
    let mut c = CrateInfo::default();
    let mut section = "";
    for l in toml.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            section = if l == "[package]" { "package" } else if l == "[[bin]]" { "bin" } else { "" };
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        let Some(v) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else { continue };
        match (section, k.trim()) {
            ("package", "name") => c.name = v.to_string(),
            ("package", "description") => c.description = v.to_string(),
            ("bin", "name") => c.bins.push(v.to_string()),
            _ => {}
        }
    }
    c
}

/// Path dependencies of a manifest into the given repos: `path = "../<repo>/crates/<crate>"` →
/// `[(repo, [crate…])]` in `repos` order, each crate once.
pub fn path_deps_in<'a>(toml: &str, repos: &[&'a str]) -> Vec<(&'a str, Vec<String>)> {
    let mut out: Vec<(&'a str, Vec<String>)> = vec![];
    for l in toml.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
        for r in repos {
            let needle = format!("\"../{r}/crates/");
            let Some(i) = l.find(&needle) else { continue };
            let rest = &l[i + needle.len()..];
            let cr = rest[..rest.find(['"', '/']).unwrap_or(rest.len())].to_string();
            match out.iter_mut().find(|(x, _)| x == r) {
                Some((_, v)) if !v.contains(&cr) => v.push(cr),
                Some(_) => {}
                None => out.push((r, vec![cr])),
            }
        }
    }
    out.sort_by_key(|(r, _)| repos.iter().position(|x| x == r));
    out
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

fn git(dir: &Path, args: &[&str]) -> Option<String> {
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
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::{Json, Router};
    use std::sync::Arc;
    use tower_core::module::web::ApiError;

    pub fn routes(inst: Arc<ReposInstance>) -> Router {
        let summary = move || {
            let i = inst.clone();
            async move {
                tokio::task::spawn_blocking(move || i.summary())
                    .await
                    .map(Json)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
            }
        };
        Router::new().route("/summary", get(summary))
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
    // no entities, no migrations, no MCP tools: git and the manifests are the source, read live.
    #[cfg(feature = "web")]
    fn routes(&self, _host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(self.inst.clone()))
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/repos.js"))
    }
    fn wiki_source(&self) -> Option<Arc<dyn WikiSource>> {
        Some(self.inst.clone())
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

    fn wiki(i: ReposInstance) -> (Arc<ReposInstance>, Wiki) {
        let m = ReposModule::new(i);
        let src = m.inst.clone();
        let mods: Vec<Arc<dyn Module>> = vec![Arc::new(m)];
        (src, Wiki::new(&mods, &[], "philip"))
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

    /// Manifests are read line by line: package name/description, `[[bin]]` names, path deps grouped per repo
    /// (comments and in-repo paths ignored, each crate once).
    #[test]
    fn manifests_give_crates_bins_and_path_deps() {
        let c = manifest_info("[package]\nname = \"tower-queue\"\ndescription = \"The queue\"\n\n[features]\nname = \"x\"\n\n[[bin]]\nname = \"tower-queued\"\npath = \"src/main.rs\"\n");
        assert_eq!((c.name.as_str(), c.description.as_str(), c.bins.clone()), ("tower-queue", "The queue", vec!["tower-queued".to_string()]));
        let app = "# x = { path = \"../tower-modules/crates/mod-old\" }\n\
            tower-core = { path = \"../tower-core/crates/tower-core\" }\n\
            tower-queue = { path = \"../tower-core/crates/tower-queue\", default-features = false }\n\
            tower-core-again = { path = \"../tower-core/crates/tower-core\" }\n\
            mod-mail = { path = \"../tower-modules/crates/mod-mail\" }\n\
            mod-cases = { path = \"crates/mod-cases\" }\n";
        assert_eq!(path_deps_in(app, &["tower-modules", "tower-core"]), vec![
            ("tower-modules", vec!["mod-mail".to_string()]),
            ("tower-core", vec!["tower-core".to_string(), "tower-queue".to_string()]),
        ]);
    }

    #[test]
    fn unknown_keys_and_repos_are_refused() {
        let (i, w) = wiki(inst("someapp", "MOD_REPOS_TEST_ROOT_NONE"));
        assert!(i.page(&w, "repo:../etc").is_none());
        assert!(i.page(&w, "repo:zwerk").is_none());
        assert!(i.page(&w, "entity:tasks").is_none());
        assert!(i.page(&w, "repos").is_some());
        let keys: Vec<String> = i.entries(&w).into_iter().map(|e| e.key).collect();
        assert_eq!(keys, ["repos", "repo:someapp", "repo:tower-core", "repo:tower-modules"]);
    }

    /// The real checkout this test runs in (tower-modules or a worktree of it) next to the kernel: its page names
    /// its layer, lists its crates with mod-repos linked as the module built there, what it uses (the kernel by
    /// path) and its history; the kernel's page lists it under "Used by".
    #[test]
    fn repo_pages_show_structure_relations_and_history() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let name: &'static str = Box::leak(repo.file_name().unwrap().to_string_lossy().into_owned().into_boxed_str());
        unsafe { std::env::set_var("MOD_REPOS_TEST_ROOT", repo.parent().unwrap()) };
        let mut i = inst(name, "MOD_REPOS_TEST_ROOT");
        if name != "tower-modules" {
            i.repos.retain(|r| r.name != "tower-modules");   // a worktree stands in for tower-modules
        }
        let (i, w) = wiki(i);
        let pg = i.page(&w, &format!("repo:{name}")).unwrap();
        let sec = |p: &Value, id: &str| p["sections"].as_array().unwrap().iter().find(|s| s["id"] == id).cloned().unwrap_or(Value::Null);
        let built = sec(&pg, "bestandteile");
        assert!(built["items"].as_array().unwrap().iter().any(|x| x["name"] == "mod-lab"), "{built}");
        assert_eq!(pg["repo"], name);
        let uses = sec(&pg, "uses");
        assert!(uses["items"].as_array().unwrap().iter().any(|x| x["ref"] == "repo:tower-core"), "{uses}");
        let hist = sec(&pg, "history");
        assert!(!hist["items"].as_array().unwrap().is_empty());
        let kernel = i.page(&w, "repo:tower-core").unwrap();
        assert_eq!(kernel["stats"][0]["value"], "Kernel");
        assert!(sec(&kernel, "used_by")["items"].as_array().unwrap().iter().any(|x| x["ref"] == format!("repo:{name}")), "{kernel}");
        let s = i.summary();
        assert_eq!(s["repos"][0]["version"], "9.9.9", "the app row shows the app's version");
        assert_eq!(s["lang"], "en");
        let o = i.page(&w, "repos").unwrap();
        assert_eq!(o["sections"][0]["items"].as_array().unwrap().len(), i.repos.len());
        assert!(o["stats"][0]["value"].as_str().unwrap().ends_with(" 9.9.9"));
        assert!(sec(&o, "deps")["items"].as_array().unwrap().iter().any(|x| x["name"] == format!("{name} → tower-core")), "{o}");
    }
}
