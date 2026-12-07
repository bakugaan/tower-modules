//! mod-modlab — the shared playground shell (`#modlab`). ADR 0042 (experiment contract, containment rules), ADR
//! 0044 (shell shared in tower-modules, experiments per app).
//!
//! Shape: a page-only module with one own table (`modlab_kv`), no entity, no MCP tool; the last nav item of the app.
//! Each idea is an **experiment**: one folder `experiments/<slug>/` of the app's own experiments crate (manifest,
//! static HTML/CSS/JS, optional `server.rs` registered in that crate's `src/backends.rs`). The app hands its
//! [`Experiments`] to a [`ModlabInstance`]. The shell `ui/modlab.js` lists them as an icon grid and mounts one at
//! `#modlab&x=<slug>`; its files load only then. Deleting the folder removes the experiment; nothing else in the
//! repo knows it existed. The contract and the containment rules are in `README.md`.
//!
//! Routes (nested under `/api/m/modlab`, behind login + CSRF):
//! GET /experiments · GET /assets/{slug}/{*path} · /x/{slug}/… (the experiment's backend) ·
//! GET /kv/{slug} · GET|PUT|DELETE /kv/{slug}/{key} · GET /orphans · DELETE /kv/{slug} (orphans only)

pub mod assets;
pub mod kv;
pub mod manifest;

use std::path::Path;
use std::sync::Arc;
use tower_core::Migration;
use tower_core::module::{Host, Module};

pub use assets::dev_env;
pub use kv::Kv;

/// Stable module id: URL segment `/api/m/modlab`, `_migrations.module`, `zw.pages.modlab`.
pub const ID: &str = "modlab";

const MIGRATIONS: &[Migration] = &[Migration { name: "001_init", sql: include_str!("../migrations/001_init.sql") }];

/// UI + message language of an instance (ADR 0018: zwerk German, TriebWerk English).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn t(self, de: &'static str, en: &'static str) -> &'static str {
        if self == Lang::De { de } else { en }
    }
}

/// An experiment's `server.rs` entry point; its router is nested under `/api/m/modlab/x/<slug>`.
#[cfg(feature = "web")]
pub type Routes = fn(Ctx) -> axum::Router;

/// One app's experiments (ADR 0044 §2), built in the app's experiments crate: the file table its `build.rs` embeds
/// (`modlab-embed` → `$OUT_DIR/assets.rs`) and one backend per `experiments/<slug>/server.rs`.
pub struct Experiments {
    /// `(slug, relative path, bytes)`, sorted — the generated `ASSETS`.
    pub assets: &'static [(&'static str, &'static str, &'static [u8])],
    /// `(slug, routes)`, one per experiment with a backend (its crate's `src/backends.rs`).
    #[cfg(feature = "web")]
    pub backends: &'static [(&'static str, Routes)],
}

impl Experiments {
    /// True when `slug` has a registered backend; always false without feature `web`.
    pub fn has_backend(&self, slug: &str) -> bool {
        #[cfg(feature = "web")]
        {
            self.backends.iter().any(|b| b.0 == slug)
        }
        #[cfg(not(feature = "web"))]
        {
            let _ = slug;
            false
        }
    }
}

/// An instance of the module — a config value (ADR 0022 §1); one per app.
#[derive(Clone, Copy)]
pub struct ModlabInstance {
    /// App name (`triebwerk`, `zwerk`).
    pub app: &'static str,
    /// The app's env prefix: `<PREFIX>_MODLAB_DIR` (dev loop), `<PREFIX>_MODLAB_<SLUG>_<NAME>` (outside-world flags).
    pub env_prefix: &'static str,
    /// Language of the page and of the module's own error messages.
    pub lang: Lang,
    pub experiments: &'static Experiments,
}

/// What an experiment backend (`server.rs`) gets: its slug, the host (db, data dir, live-refresh events), its KV
/// namespace and the app's env prefix. A core write goes through `tower_core::write` with [`Ctx::actor`], one
/// batch per action, then `host.emit` after the commit.
#[derive(Clone)]
pub struct Ctx {
    pub slug: &'static str,
    pub host: Arc<Host>,
    pub kv: Kv,
    pub env_prefix: &'static str,
}

impl Ctx {
    /// Audit actor of the experiment's own writes: `modlab:<slug>`.
    pub fn actor(&self) -> String {
        format!("{ID}:{}", self.slug)
    }
    /// Outside-world switch (containment rule 4): true only when `<PREFIX>_MODLAB_<SLUG>_<NAME>=on`
    /// (slug upper-cased, `-` → `_`), e.g. `ctx.flag("NET")` reads `TW_MODLAB_STARTER_NET` in TriebWerk.
    pub fn flag(&self, name: &str) -> bool {
        let var = format!("{}_MODLAB_{}_{}", self.env_prefix, self.slug.to_ascii_uppercase().replace('-', "_"), name.to_ascii_uppercase());
        std::env::var(var).is_ok_and(|v| v == "on")
    }
}

/// The checks every experiments crate runs in its tests (one call): `dir` is its `experiments/` folder, `exp` its
/// embedded [`Experiments`], `backends_rs` the source of its `src/backends.rs`. Panics with the reason when an
/// experiment does not validate, the embedded table is not the folder, the `starter` copy source is missing, or the
/// backends table and the `server.rs` files disagree.
pub fn assert_experiments_crate(exp: &'static Experiments, dir: &Path, backends_rs: &str) {
    use assets::{Listing, Source};
    let disk = Source::dir(exp, dir.to_path_buf()).list();
    assert!(disk.errors.is_empty(), "{:?}", disk.errors);
    let emb = Source::embedded(exp).list();
    assert!(emb.errors.is_empty(), "{:?}", emb.errors);
    let slugs = |l: &Listing| l.experiments.iter().map(|e| e.manifest.slug.clone()).collect::<Vec<_>>();
    assert_eq!(slugs(&disk), slugs(&emb), "the embedded table is the experiments dir");
    assert!(slugs(&emb).contains(&"starter".to_string()), "the starter experiment (copy source) exists");
    for e in &emb.experiments {
        assert!(e.html || e.js, "{} has an entry file", e.manifest.slug);
    }
    let mut with_server: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("server.rs").is_file())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    with_server.sort();
    let mut registered: Vec<String> = emb.experiments.iter().filter(|e| e.has_backend).map(|e| e.manifest.slug.clone()).collect();
    registered.sort();
    assert_eq!(with_server, registered, "every experiments/<slug>/server.rs has exactly one src/backends.rs entry");
    for s in &registered {
        assert!(backends_rs.contains(&format!("experiments/{s}/server.rs\"]")), "backend {s} is its own folder's server.rs");
    }
}

// ── HTTP (only with feature `web`) ───────────────────────────────────────────────────────────────────────

#[cfg(feature = "web")]
pub use web::blocking;

#[cfg(feature = "web")]
mod web {
    use super::*;
    use crate::assets::{Listing, Source, content_type, etag};
    use anyhow::anyhow;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use std::borrow::Cow;
    use std::sync::OnceLock;
    use tower_core::module::web::ApiError;

    type R = Result<Json<Value>, ApiError>;

    struct St {
        host: Arc<Host>,
        src: Source,
        /// The embedded listing, parsed once (it cannot change while the binary runs); unused for a dev dir.
        cache: OnceLock<Listing>,
        dev_env: String,
        lang: Lang,
    }

    impl St {
        /// The listing of the source (embedded: cached, dev dir: re-read).
        fn listing(&self) -> Cow<'_, Listing> {
            if self.src.is_dev() { Cow::Owned(self.src.list()) } else { Cow::Borrowed(self.cache.get_or_init(|| self.src.list())) }
        }
        /// The slugs of every experiment that validates.
        fn known(&self) -> Vec<String> {
            self.listing().experiments.iter().map(|e| e.manifest.slug.clone()).collect()
        }
        /// 404 unless `slug` is an experiment.
        fn live(&self, slug: &str) -> Result<(), ApiError> {
            if self.listing().get(slug).is_none() {
                return Err(not_found(format!("{} {slug} {}", self.lang.t("Experiment", "experiment"), self.lang.t("nicht gefunden", "not found"))));
            }
            Ok(())
        }
    }

    /// Run blocking work (SQLite, disk) off the async runtime; for experiment backends too.
    pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, ApiError> {
        Ok(tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!("{e}"))??)
    }

    fn not_found(what: String) -> ApiError {
        ApiError(StatusCode::NOT_FOUND, what)
    }

    async fn experiments_r(State(st): State<Arc<St>>) -> R {
        let s = st.clone();
        let l = blocking(move || Ok(s.listing().into_owned())).await?;
        Ok(Json(json!({"dev": st.src.is_dev(), "dev_env": st.dev_env, "experiments": l.experiments, "errors": l.errors})))
    }

    async fn asset_r(State(st): State<Arc<St>>, Path((slug, path)): Path<(String, String)>, req: HeaderMap) -> Result<Response, ApiError> {
        let (src, s, p) = (st.src.clone(), slug.clone(), path.clone());
        let missing = || not_found(format!("{} {slug}/{path} {}", st.lang.t("Datei", "asset"), st.lang.t("nicht gefunden", "not found")));
        let bytes = blocking(move || Ok(src.file(&s, &p))).await?.ok_or_else(missing)?;
        let tag = etag(&bytes);
        // no-cache + ETag: the browser revalidates every module import, so a deploy never leaves a stale file;
        // the dev dir is re-read on every request and must never be cached at all
        let cache = if st.src.is_dev() { "no-store" } else { "no-cache" };
        if req.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim() == tag)) {
            return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, tag), (header::CACHE_CONTROL, cache.to_string())]).into_response());
        }
        Ok(([(header::CONTENT_TYPE, content_type(&path).to_string()), (header::ETAG, tag), (header::CACHE_CONTROL, cache.to_string())], bytes.into_owned()).into_response())
    }

    async fn kv_list_r(State(st): State<Arc<St>>, Path(slug): Path<String>) -> R {
        st.live(&slug)?;
        let kv = Kv::new(st.host.db.clone(), &slug);
        Ok(Json(json!({"items": blocking(move || kv.list()).await?})))
    }
    async fn kv_get_r(State(st): State<Arc<St>>, Path((slug, key)): Path<(String, String)>) -> R {
        st.live(&slug)?;
        let kv = Kv::new(st.host.db.clone(), &slug);
        let k = key.clone();
        match blocking(move || kv.get(&k)).await? {
            Some(value) => Ok(Json(json!({"key": key, "value": value}))),
            None => Err(not_found(format!("{} {key} {}", st.lang.t("Schlüssel", "key"), st.lang.t("nicht gefunden", "not found")))),
        }
    }
    async fn kv_put_r(State(st): State<Arc<St>>, Path((slug, key)): Path<(String, String)>, Json(value): Json<Value>) -> R {
        st.live(&slug)?;
        let kv = Kv::new(st.host.db.clone(), &slug);
        blocking(move || kv.put(&key, &value)).await?;
        Ok(Json(json!({"ok": true})))
    }
    async fn kv_del_r(State(st): State<Arc<St>>, Path((slug, key)): Path<(String, String)>) -> R {
        st.live(&slug)?;
        let kv = Kv::new(st.host.db.clone(), &slug);
        Ok(Json(json!({"deleted": blocking(move || kv.del(&key)).await?})))
    }
    async fn orphans_r(State(st): State<Arc<St>>) -> R {
        let (db, k) = (st.host.db.clone(), st.known());
        Ok(Json(json!({"orphans": blocking(move || kv::orphans(&db, &k.iter().map(String::as_str).collect::<Vec<_>>())).await?})))
    }
    async fn kv_drop_r(State(st): State<Arc<St>>, Path(slug): Path<String>) -> R {
        let (db, k) = (st.host.db.clone(), st.known());
        if k.contains(&slug) {
            let msg = st.lang.t("existiert: seine gespeicherten Daten gehen mit seinem Ordner, nicht von hier", "exists: its stored data goes with its folder, not from here");
            return Err(ApiError(StatusCode::CONFLICT, format!("{} {slug} {msg}", st.lang.t("Experiment", "experiment"))));
        }
        let n = blocking(move || kv::drop_orphan(&db, &slug, &k.iter().map(String::as_str).collect::<Vec<_>>())).await?;
        Ok(Json(json!({"deleted": n})))
    }

    pub(super) fn router(host: Arc<Host>, inst: &ModlabInstance, src: Source) -> Router {
        let mut r = Router::new();
        for (slug, routes) in inst.experiments.backends {
            r = r.nest(&format!("/x/{slug}"), routes(Ctx { slug, host: host.clone(), kv: Kv::new(host.db.clone(), slug), env_prefix: inst.env_prefix }));
        }
        let st = Arc::new(St { host, src, cache: OnceLock::new(), dev_env: dev_env(inst.env_prefix), lang: inst.lang });
        r.merge(
            Router::new()
                .route("/experiments", get(experiments_r))
                .route("/assets/{slug}/{*path}", get(asset_r))
                .route("/kv/{slug}", get(kv_list_r).delete(kv_drop_r))
                .route("/kv/{slug}/{key}", get(kv_get_r).put(kv_put_r).delete(kv_del_r))
                .route("/orphans", get(orphans_r))
                .with_state(st),
        )
    }
}

// ── the module ───────────────────────────────────────────────────────────────────────────────────────────

pub struct ModlabModule {
    // read by `routes` only: without feature `web` the module contributes just its migration
    #[cfg_attr(not(feature = "web"), allow(dead_code))]
    inst: ModlabInstance,
}

impl ModlabModule {
    pub fn new(inst: ModlabInstance) -> ModlabModule {
        ModlabModule { inst }
    }
}

impl Module for ModlabModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Modlab"
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("~/projects/tower-modules/crates/mod-modlab")
    }
    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }
    #[cfg(feature = "web")]
    fn routes(&self, host: Arc<Host>) -> Option<axum::Router> {
        let src = assets::Source::from_env(self.inst.experiments, &dev_env(self.inst.env_prefix));
        Some(web::router(host, &self.inst, src))
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/modlab.js"))
    }
}

// ── test fixture: a copy of the starter experiment, embedded and registered like an app's experiments crate ─

#[cfg(test)]
#[path = "../tests/fixtures/experiments/starter/server.rs"]
mod fixture_starter;

#[cfg(test)]
mod fixture {
    include!(concat!(env!("OUT_DIR"), "/assets.rs"));

    pub static EXPERIMENTS: crate::Experiments = crate::Experiments { assets: ASSETS, backends: &[("starter", crate::fixture_starter::routes)] };

    pub fn dir() -> &'static std::path::Path {
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/experiments"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{Source, content_type, valid_path};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use fixture::{EXPERIMENTS, dir};
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use tower_core::Db;

    fn inst(env_prefix: &'static str, lang: Lang) -> ModlabInstance {
        ModlabInstance { app: "test", env_prefix, lang, experiments: &EXPERIMENTS }
    }

    fn host(name: &str) -> (Arc<Host>, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("modlab-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        db.write(|c| tower_core::migrate_module(c, ID, ModlabModule::new(inst("TW", Lang::En)).migrations())).unwrap();
        let host = Host { db: Arc::new(db), data: std::env::temp_dir(), events: tokio::sync::broadcast::channel(4).0 };
        (Arc::new(host), path)
    }

    async fn call(r: &axum::Router, method: &str, uri: &str, body: Option<String>, hdr: Option<(&str, &str)>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(uri);
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        if let Some((k, v)) = hdr {
            b = b.header(k, v);
        }
        let res = r.clone().oneshot(b.body(body.map(Body::from).unwrap_or_default()).unwrap()).await.unwrap();
        let (st, h) = (res.status(), res.headers().clone());
        (st, h, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
    }
    fn js(b: &[u8]) -> Value {
        serde_json::from_slice(b).unwrap()
    }

    #[test]
    fn fixture_validates_as_an_experiments_crate() {
        assert_experiments_crate(&EXPERIMENTS, dir(), include_str!("lib.rs"));
        let emb = Source::embedded(&EXPERIMENTS).list();
        let st = emb.get("starter").unwrap();
        assert_eq!((st.manifest.status, st.icon, st.has_backend, st.css), (manifest::Status::Parked, Some("icon.svg"), true, true));
    }

    #[test]
    #[should_panic(expected = "src/backends.rs entry")]
    fn a_server_file_without_its_backend_line_fails_the_check() {
        static NO_BACKENDS: Experiments = Experiments { assets: fixture::ASSETS, backends: &[] };
        assert_experiments_crate(&NO_BACKENDS, dir(), "");
    }

    #[test]
    fn asset_lookup_and_content_types() {
        let e = Source::embedded(&EXPERIMENTS);
        let js = e.file("starter", "main.js").expect("embedded main.js");
        assert_eq!(&*js, std::fs::read(dir().join("starter/main.js")).unwrap().as_slice());
        assert!(e.file("starter", "nope.js").is_none());
        assert!(e.file("nope", "main.js").is_none());
        assert!(e.file("starter", "server.rs").is_none(), "backends are compiled, never served");
        for (p, t) in [("a.js", "text/javascript; charset=utf-8"), ("a.CSS", "text/css; charset=utf-8"), ("x/a.svg", "image/svg+xml"), ("a.png", "image/png"), ("a.json", "application/json"), ("a.html", "text/html; charset=utf-8"), ("a", "application/octet-stream")] {
            assert_eq!(content_type(p), t, "{p}");
        }
    }

    #[test]
    fn dev_dir_refuses_paths_out_of_it() {
        let d = std::env::temp_dir().join(format!("modlab-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("exp/sub")).unwrap();
        std::fs::write(d.join("exp/sub/a.txt"), "ok").unwrap();
        std::fs::write(d.join("exp/.secret"), "no").unwrap();
        std::fs::write(d.join("outside.txt"), "no").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", d.join("exp/link.txt")).unwrap();
        let src = Source::dir(&EXPERIMENTS, d.clone());
        assert_eq!(src.file("exp", "sub/a.txt").as_deref(), Some(&b"ok"[..]));
        for (slug, p) in [("exp", "../outside.txt"), ("exp", "sub/../../outside.txt"), ("exp", ".secret"), ("exp", "/etc/hostname"), ("exp", "sub//a.txt"), ("..", "outside.txt"), (".", "outside.txt"), ("exp", "link.txt"), ("exp", "sub/a.rs")] {
            assert!(src.file(slug, p).is_none(), "{slug}/{p}");
        }
        assert!(!valid_path("") && !valid_path("a/") && valid_path("a/b.c-d_e"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn kv_routes() {
        let (h, p) = host("kv");
        let r = web::router(h.clone(), &inst("TW", Lang::En), Source::embedded(&EXPERIMENTS));
        assert_eq!(call(&r, "GET", "/kv/starter/count", None, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&r, "PUT", "/kv/starter/count", Some("41".into()), None).await.0, StatusCode::OK);
        assert_eq!(call(&r, "PUT", "/kv/starter/count", Some("42".into()), None).await.0, StatusCode::OK);
        let obj = json!({"a": [1, "x", null], "b": {"c": true}});
        assert_eq!(call(&r, "PUT", "/kv/starter/doc.v1", Some(obj.to_string()), None).await.0, StatusCode::OK);
        assert_eq!(js(&call(&r, "GET", "/kv/starter/count", None, None).await.2)["value"], 42);
        assert_eq!(js(&call(&r, "GET", "/kv/starter/doc.v1", None, None).await.2)["value"], obj);
        let list = js(&call(&r, "GET", "/kv/starter", None, None).await.2);
        assert_eq!(list["items"].as_array().unwrap().iter().map(|i| i["key"].as_str().unwrap()).collect::<Vec<_>>(), ["count", "doc.v1"]);
        // the backend reads the same namespace through its Ctx
        assert_eq!(js(&call(&r, "GET", "/x/starter/count", None, None).await.2)["count"], 42);
        assert_eq!(js(&call(&r, "GET", "/x/starter/ping", None, None).await.2)["slug"], "starter");
        // 1 MiB cap on the JSON text
        let big = format!("\"{}\"", "x".repeat(kv::MAX_VALUE - 2));
        assert_eq!(call(&r, "PUT", "/kv/starter/big", Some(big), None).await.0, StatusCode::OK);
        let over = format!("\"{}\"", "x".repeat(kv::MAX_VALUE - 1));
        assert_eq!(call(&r, "PUT", "/kv/starter/big", Some(over), None).await.0, StatusCode::BAD_REQUEST);
        // bad key, unknown slug
        assert_eq!(call(&r, "PUT", "/kv/starter/a%20b", Some("1".into()), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&r, "PUT", &format!("/kv/starter/{}", "k".repeat(129)), Some("1".into()), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&r, "PUT", "/kv/nope/a", Some("1".into()), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&r, "GET", "/kv/nope", None, None).await.0, StatusCode::NOT_FOUND);
        // delete one key
        assert_eq!(js(&call(&r, "DELETE", "/kv/starter/big", None, None).await.2)["deleted"], true);
        assert_eq!(js(&call(&r, "DELETE", "/kv/starter/big", None, None).await.2)["deleted"], false);
        // orphans: a namespace without an experiment; only an orphan may be dropped as a whole
        Kv::new(h.db.clone(), "gone-exp").put("x", &json!(1)).unwrap();
        Kv::new(h.db.clone(), "gone-exp").put("y", &json!(2)).unwrap();
        let o = js(&call(&r, "GET", "/orphans", None, None).await.2);
        assert_eq!(o["orphans"].as_array().unwrap().len(), 1);
        assert_eq!((o["orphans"][0]["slug"].as_str(), o["orphans"][0]["keys"].as_i64()), (Some("gone-exp"), Some(2)));
        assert_eq!(call(&r, "DELETE", "/kv/starter", None, None).await.0, StatusCode::CONFLICT);
        assert_eq!(js(&call(&r, "GET", "/kv/starter/count", None, None).await.2)["value"], 42, "a refused drop keeps the data");
        assert_eq!(js(&call(&r, "DELETE", "/kv/gone-exp", None, None).await.2)["deleted"], 2);
        assert_eq!(call(&r, "DELETE", "/kv/gone-exp", None, None).await.0, StatusCode::NOT_FOUND);
        assert!(js(&call(&r, "GET", "/orphans", None, None).await.2)["orphans"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_file(p);
    }

    #[tokio::test]
    async fn experiments_and_assets_routes() {
        let (h, p) = host("assets");
        let r = web::router(h, &inst("TW", Lang::En), Source::embedded(&EXPERIMENTS));
        let (st, _, b) = call(&r, "GET", "/experiments", None, None).await;
        assert_eq!(st, StatusCode::OK);
        let l = js(&b);
        assert_eq!((l["dev"].as_bool(), l["dev_env"].as_str()), (Some(false), Some("TW_MODLAB_DIR")));
        let starter = l["experiments"].as_array().unwrap().iter().find(|e| e["slug"] == "starter").unwrap().clone();
        assert_eq!((starter["has_backend"].as_bool(), starter["icon"].as_str(), starter["status"].as_str()), (Some(true), Some("icon.svg"), Some("parked")));
        let (st, hd, body) = call(&r, "GET", "/assets/starter/main.js", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hd["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(hd["cache-control"], "no-cache");
        assert!(String::from_utf8(body).unwrap().contains("export function mount"));
        let tag = hd["etag"].to_str().unwrap().to_string();
        let (st, hd, body) = call(&r, "GET", "/assets/starter/main.js", None, Some(("if-none-match", &tag))).await;
        assert_eq!((st, hd["etag"].to_str().unwrap(), body.len()), (StatusCode::NOT_MODIFIED, tag.as_str(), 0));
        for bad in ["/assets/starter/..%2f..%2fCargo.toml", "/assets/starter/server.rs", "/assets/starter/nope.js", "/assets/nope/main.js", "/assets/starter/%2e%2e/Cargo.toml"] {
            assert_eq!(call(&r, "GET", bad, None, None).await.0, StatusCode::NOT_FOUND, "{bad}");
        }
        assert_eq!(call(&r, "GET", "/x/nope/ping", None, None).await.0, StatusCode::NOT_FOUND);
        let _ = std::fs::remove_file(p);
    }

    /// The instance's env prefix names the outside-world flags and the dev-dir variable; its language the
    /// module's own error messages.
    #[tokio::test]
    async fn env_names_and_messages_follow_the_instance() {
        let (h, p) = host("prefix");
        let d = std::env::temp_dir().join(format!("modlab-prefix-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // safe here: only this test reads these two variables, and nothing else in it reads the environment
        unsafe {
            std::env::set_var("ZWERK_MODLAB_STARTER_NET", "on");
            std::env::set_var("ZWERK_MODLAB_DIR", &d);
        }
        let zw = inst("ZWERK", Lang::De);
        assert!(Source::from_env(&EXPERIMENTS, &dev_env("ZWERK")).is_dev(), "ZWERK_MODLAB_DIR selects the dev dir");
        let r = web::router(h.clone(), &zw, Source::from_env(&EXPERIMENTS, &dev_env("ZWERK")));
        let l = js(&call(&r, "GET", "/experiments", None, None).await.2);
        assert_eq!((l["dev"].as_bool(), l["dev_env"].as_str(), l["experiments"].as_array().map(Vec::len)), (Some(true), Some("ZWERK_MODLAB_DIR"), Some(0)));
        assert_eq!(js(&call(&r, "GET", "/x/starter/ping", None, None).await.2)["net"], true, "ZWERK_MODLAB_STARTER_NET=on");
        let (st, _, b) = call(&r, "GET", "/kv/starter/count", None, None).await;
        assert_eq!((st, String::from_utf8(b).unwrap().contains("Experiment starter nicht gefunden")), (StatusCode::NOT_FOUND, true), "the empty dev dir has no starter");
        // the same backend under TriebWerk's prefix reads TW_MODLAB_STARTER_NET, which is not set
        let tw = web::router(h, &inst("TW", Lang::En), Source::embedded(&EXPERIMENTS));
        assert_eq!(js(&call(&tw, "GET", "/x/starter/ping", None, None).await.2)["net"], false);
        unsafe {
            std::env::remove_var("ZWERK_MODLAB_STARTER_NET");
            std::env::remove_var("ZWERK_MODLAB_DIR");
        }
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(p);
    }
}
