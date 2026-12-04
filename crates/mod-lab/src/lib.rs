//! mod-lab — 🎨 Image Lab: FLUX 3 Image Klein editing through ComfyUI (Freisteller / Bearbeiten / Umfärben).
//!
//! The ComfyUI graph builder (a 1:1 port of the hermes-web Image Lab workflow, proved against golden
//! JSON), the run queue over the module's own tables, the apply side (attach the output to a product /
//! create a colour variant), the five MCP tools, the axum routes under `/api/m/lab`, and the single
//! background [`worker`] that feeds ComfyUI one job at a time. The engine is off unless the server
//! environment carries this app's lab env var (`ZWERK_LAB=on` in zwerk): then routes() runs the startup
//! reset and spawns the worker; until then nothing here calls :8188, :8080 or systemctl.
//!
//! One crate, one instance per app (ADR 0026): the engine is shared, so nothing here may name an app or
//! its tables. Every tool is a [`tools::LabTool`] in the registry — a stable id plus an i18n label key
//! (never a UI literal) — and the run row stores that id. TriebWerk serves the same crate under its own
//! env var and its own labels. Each instance also declares its front door as a [`LabSurface`]
//! (ADR 0037): the cockpit row actions, the page `#lab`, or both doors at once.
//!
//! Recipe: zwerk-doc/platform/new-module.md · contract: zwerk-doc/platform/module-contract.md ·
//! decisions: zwerk-doc/decisions/0026-two-lab-entities-shared-engine-and-tool-registry.md ·
//! zwerk-doc/decisions/0037-mod-lab-instance-surface-three-shapes.md.

pub mod graph;
pub mod runs;
pub mod tools;
#[cfg(feature = "web")]
pub mod worker;

use tower_core::module::{ActionKind, ActionScope, McpTool, Module, RowAction};
use tower_core::Migration;

/// Stable module id: URL segment `/api/m/lab`, `_migrations.module`, `zw.registerModule({id})`.
pub const ID: &str = "lab";
/// Audit-log actor of writes this module makes on its own (the MCP tools write as the session actor).
pub const ACTOR: &str = "lab";

const MIGRATIONS: &[Migration] = &[
    Migration { name: "001_lab_runs", sql: include_str!("../migrations/001_lab_runs.sql") },
    Migration { name: "002_lab_runs_deleted", sql: include_str!("../migrations/002_lab_runs_deleted.sql") },
    Migration { name: "003_lab_tools", sql: include_str!("../migrations/003_lab_tools.sql") },
    Migration { name: "004_lab_subject", sql: include_str!("../migrations/004_lab_subject.sql") },
    Migration { name: "005_lab_outputs", sql: include_str!("../migrations/005_lab_outputs.sql") },
];

/// The one button: it opens the module's cockpit (UI handler key = action id `lab`). The cockpit UI and
/// its routes land in the next chunk, so this is `ui`, not `route`.
pub const ROW_ACTIONS: &[RowAction] = &[RowAction {
    id: "lab",
    module: ID,
    entity: "products",
    scope: ActionScope::Row,
    icon: "🎨",
    label: "Image Lab",
    title: "Bildbearbeitung für dieses Produkt",
    kind: ActionKind::Ui,
    target: "lab-open",
    permission: None,
    visible_if: Some("live"),
    group: false,
    hidden: false, params: &[],
}, RowAction {
    // table selection → one cockpit whose source strip holds the cover thumbnail of each selected
    // product; clicking a thumbnail makes that product the active one (UI handler key `lab-set`).
    id: "lab-set",
    module: ID,
    entity: "products",
    scope: ActionScope::Selection,
    icon: "🎨",
    label: "Image Lab ({n})",
    title: "Die ausgewählten Produkte im Image Lab öffnen (Titelbilder)",
    kind: ActionKind::Ui,
    target: "lab-open-set",
    permission: None,
    visible_if: Some("live"),
    group: false,
    hidden: false, params: &[],
}];

mod mcp;
pub use mcp::tools as mcp_tools;

/// The env switches one app instance reads (ADR 0026 §5). Every variable is `<PREFIX>_LAB…`, so each
/// app configures its own engine side by side: zwerk passes `ZWERK` (reproducing today's exact names
/// `ZWERK_LAB`, `ZWERK_LAB_QUEUE`, `ZWERK_LAB_UNIT`, `ZWERK_LAB_COMFY`, `ZWERK_LAB_STRATA`,
/// `ZWERK_LAB_MIN_RAM_GB`), TriebWerk passes `TW` (`TW_LAB`, …). Nothing in the crate names an app.
#[derive(Debug, Clone, Copy)]
pub struct LabEnv {
    /// The app's env-var prefix; the full name is `<PREFIX>_<suffix>` (suffix e.g. `LAB`, `LAB_UNIT`).
    pub prefix: &'static str,
}

impl LabEnv {
    pub const fn new(prefix: &'static str) -> Self {
        LabEnv { prefix }
    }
    /// The full variable name for one switch: `name("LAB")` → `ZWERK_LAB`.
    pub fn name(&self, suffix: &str) -> String {
        format!("{}_{}", self.prefix, suffix)
    }
    /// The switch's value, if the process environment carries it.
    pub fn var(&self, suffix: &str) -> Option<String> {
        std::env::var(self.name(suffix)).ok()
    }
    /// Is this switch set to `on`?
    pub fn on(&self, suffix: &str) -> bool {
        self.var(suffix).is_some_and(|v| v == "on")
    }
}

/// The module page an instance serves wherever its [`LabSurface`] has a page — alone (`Page`) or
/// beside the row actions (`RowsAndPage`) (ADR 0026 §5, ADR 0037).
/// The shell renders it from the module's `ui_js` (`zw.pages.<id>` in the app's nav); this is the
/// crate-side description of that page, so the routes, the UI and the tests read one surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabPage {
    /// Page id and hash: `#lab` (also the module id, `zw.pages.lab`).
    pub id: &'static str,
    /// Icon shown before the page title in the shell's nav.
    pub icon: &'static str,
}

/// What the app shows as this instance's front door (ADR 0037). The terms *row-shaped* /
/// *page-shaped* survive only as the two extremes; `RowsAndPage` is an app that wants both doors —
/// zwerk lists `#lab` in its own nav beside the product row actions.
#[derive(Debug, Clone, Copy)]
pub enum LabSurface {
    /// The two cockpit row actions on `entity`; `#lab` stays reachable by deep link only.
    Rows { entity: &'static str },
    /// The page `#lab` and nothing else — this app has no product to attach an output to.
    Page,
    /// Both: the row actions AND `#lab`, which the app lists in its own nav.
    RowsAndPage { entity: &'static str },
}

impl LabSurface {
    /// Wire name of the shape, as `/surface` serves it (ADR 0037).
    pub fn as_str(&self) -> &'static str {
        match self {
            LabSurface::Rows { .. } => "rows",
            LabSurface::Page => "page",
            LabSurface::RowsAndPage { .. } => "rows+page",
        }
    }
}

/// The app's configuration of the module (ADR 0026 §5: one crate, one **instance** per app). The app
/// passes its own name so the registry route and the UI serve that app's tool set and labels, the
/// env prefix it reads so the engine switches are its own ([`LabEnv`]), and its **front door**
/// ([`LabSurface`], ADR 0037).
#[derive(Debug, Clone)]
pub struct LabInstance {
    /// The app's name (e.g. `zwerk`, `triebwerk`); the `/tools` route defaults to this app's tools.
    pub app: &'static str,
    /// Env-var prefix of this instance's engine switches (`ZWERK` for zwerk, `TW` for TriebWerk) —
    /// see [`LabEnv`]. All of the crate's lab env flags come from here, never a hardcoded app name.
    pub env_prefix: &'static str,
    /// This instance's front door ([`LabSurface`], ADR 0037): row actions, the page `#lab`, or both.
    /// Whether a run may land on a product is NOT decided here — it is a property of the run
    /// ([`runs::require_product_subject`]).
    pub surface: LabSurface,
}

impl LabInstance {
    /// This instance's env switches.
    pub fn env(&self) -> LabEnv {
        LabEnv::new(self.env_prefix)
    }
    /// The entity whose rows carry the cockpit actions (`Rows` / `RowsAndPage`), `None` for `Page`.
    pub fn row_entity(&self) -> Option<&'static str> {
        match self.surface {
            LabSurface::Rows { entity } | LabSurface::RowsAndPage { entity } => Some(entity),
            LabSurface::Page => None,
        }
    }
    /// The row actions this instance exposes: the two cockpit actions on its row entity, or none
    /// when its surface is `Page`.
    pub fn row_actions(&self) -> &'static [RowAction] {
        self.row_entity().is_some().then_some(ROW_ACTIONS).unwrap_or(&[])
    }
    /// The module page this instance serves when its surface has one (`Page`, `RowsAndPage`).
    pub fn page(&self) -> Option<LabPage> {
        match self.surface {
            LabSurface::Page | LabSurface::RowsAndPage { .. } => Some(LabPage { id: ID, icon: "🎨" }),
            LabSurface::Rows { .. } => None,
        }
    }
}

/// The module: `LabModule::new(LabInstance { app })` in each app's server (and MCP module list).
pub struct LabModule {
    pub inst: std::sync::Arc<LabInstance>,
}

impl LabModule {
    pub fn new(inst: LabInstance) -> LabModule {
        LabModule { inst: std::sync::Arc::new(inst) }
    }
}

impl Module for LabModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Image Lab"
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("~/projects/tower-modules/crates/mod-lab")
    }
    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }
    /// Mounted at `/api/m/lab` (auth + CSRF like every core route). Also the mount hook: it runs the
    /// startup reset (rows left `running` by a crash → `error`, always) and spawns the lab worker —
    /// only when the environment carries this instance's `<PREFIX>_LAB=on`.
    #[cfg(feature = "web")]
    fn routes(&self, host: std::sync::Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(host, self.inst.clone()))
    }
    fn row_actions(&self) -> &'static [RowAction] {
        self.inst.row_actions()
    }
    fn mcp_tools(&self) -> Vec<McpTool> {
        mcp::tools()
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/lab.js"))
    }
}

/// Test helper: register this module alone (its migrations then run inside `Db::open`), idempotent and
/// any thread. The crate owns no domain tables, so this is all its tests need — no app crate involved.
#[doc(hidden)]
pub fn test_init() {
    let mods: Vec<std::sync::Arc<dyn Module>> = vec![std::sync::Arc::new(LabModule::new(LabInstance { app: "zwerk", env_prefix: "ZWERK", surface: LabSurface::RowsAndPage { entity: "products" } }))];
    tower_core::module::init_registry(&mods).unwrap();
}

#[cfg(test)]
mod instance_tests {
    use super::*;

    /// The per-app env prefix may not rename a single live switch: the zwerk instance must keep
    /// resolving exactly today's variable names (ADR 0026 §5). (`ZWERK_GOLDEN_WRITE`, the golden
    /// harness's own flag, is unrelated and stays as-is.)
    #[test]
    fn zwerk_instance_keeps_todays_env_var_names() {
        let zwerk = LabInstance { app: "zwerk", env_prefix: "ZWERK", surface: LabSurface::RowsAndPage { entity: "products" } };
        let env = zwerk.env();
        for suffix in ["LAB", "LAB_QUEUE", "LAB_UNIT", "LAB_COMFY", "LAB_STRATA", "LAB_MIN_RAM_GB"] {
            assert_eq!(env.name(suffix), format!("ZWERK_{suffix}"));
        }
        // a second app derives its own names from its own prefix — no app name is baked into the crate
        let tw = LabInstance { app: "triebwerk", env_prefix: "TW", surface: LabSurface::Page };
        assert_eq!(tw.env().name("LAB"), "TW_LAB");
        assert_eq!(tw.env().name("LAB_QUEUE"), "TW_LAB_QUEUE");
    }

    /// The per-instance front door (ADR 0037): `Rows` keeps the two cockpit actions and no page,
    /// `Page` is the module page `#lab` alone, `RowsAndPage` — zwerk's shape — has BOTH doors.
    #[test]
    fn surface_switch_follows_the_lab_surface() {
        let rows = LabModule::new(LabInstance { app: "test", env_prefix: "TEST", surface: LabSurface::Rows { entity: "products" } });
        assert_eq!(rows.row_actions().len(), 2, "a rows instance keeps the two cockpit actions");
        assert_eq!(rows.row_actions().iter().map(|a| a.id).collect::<Vec<_>>(), vec!["lab", "lab-set"]);
        assert_eq!(rows.row_actions()[0].entity, "products");
        assert!(rows.inst.page().is_none(), "a rows instance exposes no page");
        assert_eq!(rows.inst.surface.as_str(), "rows");

        let page = LabModule::new(LabInstance { app: "triebwerk", env_prefix: "TW", surface: LabSurface::Page });
        assert!(page.row_actions().is_empty(), "a page instance exposes no row actions");
        assert_eq!(page.inst.page(), Some(LabPage { id: "lab", icon: "🎨" }), "a page instance exposes the module page");
        assert_eq!(page.inst.surface.as_str(), "page");

        let both = LabModule::new(LabInstance { app: "zwerk", env_prefix: "ZWERK", surface: LabSurface::RowsAndPage { entity: "products" } });
        assert_eq!(both.row_actions().len(), 2, "rows+page keeps the two cockpit actions");
        assert_eq!(both.inst.page(), Some(LabPage { id: "lab", icon: "🎨" }), "rows+page exposes the module page too");
        assert_eq!(both.inst.row_entity(), Some("products"));
        assert_eq!(both.inst.surface.as_str(), "rows+page");
        assert_eq!(page.ui_js(), both.ui_js(), "every surface serves the same cockpit ui_js");
    }
}

#[cfg(feature = "web")]
mod web {
    use axum::extract::{DefaultBodyLimit, Multipart, Path, Query as Q, State};
    use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
    use axum::http::StatusCode;
    use axum::response::Response;
    use axum::routing::{delete, get, post};
    use axum::{Extension, Json, Router};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use tower_core::module::web::{ApiError, User};
    use tower_core::module::Host;

    use crate::runs::{self, NewRun};
    use crate::worker;
    use crate::{ACTOR, LabEnv, LabInstance};

    type S = State<Arc<Host>>;
    type R<T> = Result<T, ApiError>;

    /// Ceiling for one uploaded file on `/upload`. The kernel caps **every** request body at 40 MB
    /// (`tower-web`: `DefaultBodyLimit::max(40 * 1024 * 1024)`), and an over-limit body does not answer
    /// 413 — the multipart parser fails mid-body and the cockpit only sees "error parsing multipart".
    /// A model from an AI generator (Meshy & co.) is easily 150 MB, so `/upload` raises the cap for
    /// itself alone; see [`upload_routes`].
    pub const MAX_UPLOAD: usize = 512 * 1024 * 1024;

    /// The upload error, with the cap spelled out: the multipart parser cannot tell a size overrun from a
    /// broken form, so without this the message is only "error parsing multipart/form-data request".
    fn upload_err(e: impl std::fmt::Display) -> ApiError {
        ApiError(StatusCode::PAYLOAD_TOO_LARGE, format!("upload: {e} (max {} MB je Datei)", MAX_UPLOAD >> 20))
    }

    fn off() -> ApiError {
        ApiError(StatusCode::SERVICE_UNAVAILABLE, "Image Lab ist aus".into())
    }

    /// Default tool when a request names none: the first registered entry (`freisteller`, the old `nobg`).
    fn default_tool() -> String { crate::tools::TOOLS[0].id.to_string() }

    /// Await a spawn_blocking handle; JoinError → 500-ish error row.
    async fn join<T>(h: tokio::task::JoinHandle<T>) -> R<T> {
        h.await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("lab-task abgestürzt: {e}")))
    }

    /// Routes relative to `/api/m/lab`. The mount hook (ADR 0006, like the image-import watcher):
    /// startup reset always; the worker only when this instance's `<PREFIX>_LAB=on`.
    pub fn routes(host: Arc<Host>, inst: Arc<LabInstance>) -> Router {
        let env = inst.env();
        if let Err(e) = worker::startup_reset(&host.db) {
            tracing::warn!("lab: Start-Reset fehlgeschlagen: {e:#}");
        }
        if worker::enabled(env) {
            worker::spawn(host.db.clone(), host.data.clone(), &inst);
            tracing::info!("lab: Arbeiter gestartet ({} = on)", env.name("LAB"));
        } else {
            tracing::info!("lab: Engine aus ({} != on) — Läufe werden nicht angenommen", env.name("LAB"));
        }
        Router::new()
            .route("/tools", get(tools_list))
            .route("/status", get(status))
            .route("/runs", get(list_runs).post(create_run))
            .route("/runs/{id}", delete(delete_run))
            .route("/runs/{id}/restore", post(restore_run))
            .route("/runs/{id}/cancel", post(cancel_run))
            .route("/runs/{id}/apply", post(apply_run))
            .route("/runs/{id}/new-product", post(new_product_run))
            .route("/apply-many", post(apply_many))
            .route("/view/{id}", get(view))
            .route("/product/{artikel_no}", get(product_ref))
            .route("/transform", post(transform))
            .route("/info", get(info))
            .route("/surface", get(surface))
            .merge(upload_routes())
            .layer(Extension(inst))
            .with_state(host)
    }

    /// `/upload` with its own request-body limit (see [`MAX_UPLOAD`]). The layer sits *inside* the module
    /// router, so it runs after the kernel's 40 MB one and replaces its value for this route only — a
    /// layer set further out cannot raise the cap again.
    fn upload_routes() -> Router<Arc<Host>> {
        Router::new().route("/upload", post(upload)).layer(DefaultBodyLimit::max(MAX_UPLOAD))
    }

    // ── POST /transform — instant local edit (mirror); works while the engine is off ────────────────

    #[derive(Deserialize)]
    struct TransformIn {
        artikel_no: i64,
        op: String,
        #[serde(default)]
        image: i64,
        upload_sha: Option<String>,
        run_id: Option<i64>,
        /// several product images at once (0.8.14) → one flip run each, one group
        images: Option<Vec<i64>>,
    }

    async fn transform(State(h): S, Extension(u): Extension<User>, Json(b): Json<TransformIn>) -> R<Json<Value>> {
        let db = h.db.clone();
        let data = h.data.clone();
        let actor = u.name.clone();
        if let Some(images) = b.images.filter(|v| v.len() > 1) {
            let group = runs::new_group();
            let ids = join(tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<i64>> {
                // mirrors are cheap: fail-fast on the first bad position before anything was written
                let reqs: Vec<_> = images.iter().map(|&i| runs::TransformReq { artikel_no: b.artikel_no, op: b.op.clone(), image: i, group: Some(group.clone()), ..Default::default() }).collect();
                reqs.iter().map(|r| runs::transform(&db, &data, r, &actor)).collect()
            }))
            .await??;
            return Ok(Json(json!({"run_id": ids[0], "run_ids": ids})));
        }
        let req = runs::TransformReq { artikel_no: b.artikel_no, op: b.op, image: b.image, upload_sha: b.upload_sha, run_id: b.run_id, group: None };
        let run_id = join(tokio::task::spawn_blocking(move || runs::transform(&db, &data, &req, &actor))).await??;
        Ok(Json(json!({"run_id": run_id})))
    }

    // ── GET /surface — this instance's front door (ADR 0037), so the ui_js knows its surface ───────

    /// The front door of this instance (ADR 0037): `surface` = `rows` | `page` | `rows+page`.
    /// The cockpit `ui_js` reads this at load — only `rows` hides `#lab` from the ⌘O switcher.
    /// Static and app-neutral.
    async fn surface(Extension(inst): Extension<Arc<LabInstance>>) -> R<Json<Value>> {
        Ok(Json(json!({
            "app": inst.app,
            "surface": inst.surface.as_str(),
            "row_entity": inst.row_entity(),
            "page": inst.page().map(|p| json!({ "id": p.id, "icon": p.icon })),
        })))
    }

    // ── GET /info?sha=… | ?run=… — pixel size + data size of what the stage shows ───────────────────

    #[derive(Deserialize)]
    struct InfoQ {
        sha: Option<String>,
        run: Option<i64>,
    }

    async fn info(State(h): S, Q(q): Q<InfoQ>) -> R<Json<Value>> {
        let db = h.db.clone();
        let data = h.data.clone();
        let v = join(tokio::task::spawn_blocking(move || runs::info(&db, &data, q.sha.as_deref(), q.run))).await??;
        Ok(Json(v))
    }

    // ── GET /status — works (and never starts anything) while disabled ──────────────────────────────

    async fn unit_state(env: LabEnv) -> String {
        match tokio::process::Command::new("systemctl").args(["--user", "is-active", &worker::unit(env)]).output().await {
            Ok(o) => {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if s.is_empty() { "unknown".into() } else { s }
            }
            Err(_) => "unknown".into(),
        }
    }

    async fn status(State(h): S, Extension(inst): Extension<Arc<LabInstance>>) -> R<Json<Value>> {
        let env = inst.env();
        let db = h.db.clone();
        let (pending, running, alive) = join(
            tokio::task::spawn_blocking(move || -> anyhow::Result<(i64, i64, bool)> {
                let p: i64 = db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM lab_runs WHERE status = 'pending'", [], |r| r.get(0))?))?;
                let r: i64 = db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM lab_runs WHERE status = 'running'", [], |r| r.get(0))?))?;
                Ok((p, r, runs::worker_alive(&db)?))
            }),
        )
        .await??;
        let mut body = json!({"enabled": worker::enabled(env), "unit": unit_state(env).await, "comfy_up": false, "pending": pending, "running": running, "worker_alive": alive});
        // 2 s budget (comfy_stats); when the engine is down the fields simply stay absent.
        if let Some(st) = worker::comfy_stats(worker::shared_client(), env).await {
            if let Some(dev) = st["devices"].get(0) {
                let gb = |k: &str| dev[k].as_f64().map(|v| (v / 1_073_741_824.0 * 10.0).round() / 10.0);
                body["comfy_up"] = json!(true);
                body["device"] = dev["name"].clone();
                body["vram_free_gb"] = json!(gb("vram_free"));
                body["vram_total_gb"] = json!(gb("vram_total"));
            }
        }
        Ok(Json(body))
    }

    // ── GET /tools — the registry, so the UI's tabs/labels come from the crate (ADR 0026) ──────────

    /// The tool registry for this app: id, i18n label key, params, backend. Read-only and available
    /// while the engine is off (the registry is static). An app renders `label_key` in its own language;
    /// `?app=` may name another app, but defaults to this instance's app (ADR 0026 §5).
    async fn tools_list(Extension(inst): Extension<Arc<LabInstance>>, Q(q): Q<ToolsQ>) -> R<Json<Value>> {
        let app = q.app.as_deref().unwrap_or(inst.app);
        let tools: Vec<Value> = crate::tools::for_app(app)
            .into_iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "label_key": t.label_key,
                    "params": t.params,
                    "apps": t.apps,
                    "backend": match t.backend {
                        crate::tools::LabBackend::Graph => "graph",
                        crate::tools::LabBackend::Process => "process",
                    },
                })
            })
            .collect();
        Ok(Json(json!({ "tools": tools })))
    }

    // ── queue: POST /runs · GET /runs ───────────────────────────────────────────────────────────────

    #[derive(Deserialize)]
    struct ToolsQ {
        /// Which app's tool set to return (defaults to this instance's app).
        app: Option<String>,
    }

    #[derive(Deserialize)]
    struct RunIn {
        artikel_no: i64,
        /// Registry tool id; the legacy `mode` key is still accepted (old clients/rows).
        #[serde(default = "default_tool", alias = "mode")]
        tool: String,
        #[serde(default)]
        image: i64,
        prompt: Option<String>,
        target: Option<String>,
        value: Option<String>,
        extra: Option<String>,
        hex: Option<String>,
        steps: Option<u32>,
        seed: Option<u64>,
        bbox: Option<Vec<i64>>,
        upload_sha: Option<String>,
        from_run: Option<i64>,
        /// several product images at once (0.8.14): one run each, one group, one queue card
        images: Option<Vec<i64>>,
        #[serde(default)]
        no_wheels: bool,
        #[serde(default)]
        mirror_clean: bool,
        /// Process tool `factorize`: 1 or 8 directional sprites.
        directions: Option<i64>,
        /// Process tool `factorize`: sprite size in pixels (16..=1024).
        target_px: Option<i64>,
        /// Process tool `factorize`: `off` | `palette`.
        post: Option<String>,
    }

    async fn create_run(State(h): S, Extension(u): Extension<User>, Extension(inst): Extension<Arc<LabInstance>>, Json(b): Json<RunIn>) -> R<Json<Value>> {
        if !worker::enabled(inst.env()) {
            return Err(off());
        }
        let req = NewRun {
            artikel_no: b.artikel_no,
            tool: b.tool,
            image: b.image,
            prompt: b.prompt,
            target: b.target,
            value: b.value,
            extra: b.extra,
            hex: b.hex,
            steps: b.steps,
            seed: b.seed,
            bbox: b.bbox,
            upload_sha: b.upload_sha,
            from_run: b.from_run,
            group: None,
            no_wheels: b.no_wheels,
            mirror_clean: b.mirror_clean,
            directions: b.directions,
            target_px: b.target_px,
            post: b.post,
            // the app this HTTP request arrived at (ADR 0026): enforced against the registry
            app: Some(inst.app.to_string()),
        };
        let db = h.db.clone();
        let actor = u.name.clone();
        if let Some(images) = b.images.filter(|v| v.len() > 1) {
            let (group, ids, queue_position) = join(tokio::task::spawn_blocking(move || runs::enqueue_many(&db, &req, &images, &actor))).await??;
            return Ok(Json(json!({"run_id": ids[0], "run_ids": ids, "group": group, "queue_position": queue_position})));
        }
        let (run_id, queue_position) = join(tokio::task::spawn_blocking(move || runs::enqueue(&db, &req, &actor))).await??;
        Ok(Json(json!({"run_id": run_id, "queue_position": queue_position})))
    }

    #[derive(Deserialize)]
    struct ListQ {
        artikel_no: Option<i64>,
        limit: Option<i64>,
    }

    async fn list_runs(State(h): S, Q(q): Q<ListQ>) -> R<Json<Value>> {
        // reads work while disabled — the cockpit must be able to show old runs
        let limit = q.limit.unwrap_or(30).clamp(1, 100);
        let db = h.db.clone();
        let runs = join(tokio::task::spawn_blocking(move || runs::list_runs(&db, q.artikel_no, limit))).await??;
        Ok(Json(json!({"runs": runs})))
    }

    // ── DELETE /runs/{id} — remove a finished run and its picture ───────────────────────────────────
    async fn delete_run(State(h): S, Path(id): Path<i64>) -> R<Json<Value>> {
        let (db, data) = (h.db.clone(), h.data.clone());
        join(tokio::task::spawn_blocking(move || runs::delete_run(&db, &data, id))).await??;
        Ok(Json(json!({"deleted": id})))
    }

    // ── POST /runs/{id}/restore — undo of a delete (the UI's Cmd/Ctrl+Z) ─────────────────────────────
    async fn restore_run(State(h): S, Path(id): Path<i64>) -> R<Json<Value>> {
        let db = h.db.clone();
        join(tokio::task::spawn_blocking(move || runs::restore_run(&db, id))).await??;
        Ok(Json(json!({"restored": id})))
    }

    // ── POST /runs/{id}/cancel ──────────────────────────────────────────────────────────────────────

    async fn cancel_run(State(h): S, Path(id): Path<i64>, Extension(inst): Extension<Arc<LabInstance>>) -> R<Json<Value>> {
        let db = h.db.clone();
        let prev = join(tokio::task::spawn_blocking(move || runs::cancel_pending(&db, id))).await??;
        if prev == "running" {
            // A running row: the route interrupts ComfyUI itself (best effort; the worker may already
            // be past the prompt) and marks the row — the worker notices on its next status poll and
            // lets go without writing done.
            let _ = worker::shared_client().post(format!("{}/interrupt", worker::comfy_base(inst.env()))).timeout(Duration::from_secs(3)).json(&json!({})).send().await;
            let db2 = h.db.clone();
            join(
                tokio::task::spawn_blocking(move || {
                    db2.write(|c| {
                        Ok(c.execute("UPDATE lab_runs SET status = 'cancelled', phase = 'abgebrochen', finished_at = ? WHERE run_id = ? AND status = 'running'", rusqlite::params![tower_core::now(), id])?)
                    })
                }),
            )
            .await??;
        }
        Ok(Json(json!({"previous": prev, "status": "cancelled"})))
    }

    // ── GET /view/{id} — ComfyUI stays loopback; only this persisted file is served ─────────────────

    #[derive(Deserialize)]
    struct ViewQ {
        dl: Option<String>,
    }

    async fn view(State(h): S, Path(id): Path<i64>, Q(q): Q<ViewQ>) -> R<Response> {
        let db = h.db.clone();
        let data = h.data.clone();
        let dl = q.dl.unwrap_or_default();
        let (bytes, ctype, download, name) = join(
            tokio::task::spawn_blocking(move || -> anyhow::Result<(Vec<u8>, &'static str, bool, String)> {
                let run = runs::get_run(&db, id)?;
                let artikel = run["artikel_no"].as_i64().unwrap_or(0);
                // a product run names its download AD-<nr>-lab-<id>; an upload (page) run has no AD number.
                let base = if artikel > 0 { format!("AD-{artikel}") } else { "image".to_string() };
                let path = run["output_path"].as_str().map(PathBuf::from).unwrap_or_else(|| runs::output_path(&data, id));
                let png = std::fs::read(&path).map_err(|_| anyhow::anyhow!("output not found: run {id} hat keine Ausgabedatei"))?;
                match dl.as_str() {
                    "jpg" | "jpeg" => {
                        let img = image::open(&path).map_err(|e| anyhow::anyhow!("output png unreadbar: {e}"))?;
                        let rgb = runs::flatten_white(img.to_rgba8());
                        let mut buf = std::io::Cursor::new(Vec::new());
                        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92).encode_image(&rgb)?;
                        Ok((buf.into_inner(), "image/jpeg", true, format!("{base}-lab-{id}.jpg")))
                    }
                    "png" => Ok((png, "image/png", true, format!("{base}-lab-{id}.png"))),
                    "" => Ok((png, "image/png", false, String::new())),
                    other => anyhow::bail!("dl muss jpg oder png sein, nicht '{other}'"),
                }
            }),
        )
        .await??;
        // inline: cacheable privately; as download the browser should not cache the filename anyway.
        let mut b = Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, ctype);
        if download {
            b = b.header(CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""));
        } else {
            b = b.header(CACHE_CONTROL, "private, max-age=86400");
        }
        Ok(b.body(axum::body::Body::from(bytes)).expect("response"))
    }

    // ── POST /upload (multipart field `image`) — allowed even while disabled (harmless store) ──────

    async fn upload(State(h): S, mut mp: Multipart) -> R<Json<Value>> {
        let mut stored: Option<Value> = None;
        while let Some(field) = mp.next_field().await.map_err(upload_err)? {
            let fname = field.file_name().map(String::from);
            let bytes = field.bytes().await.map_err(upload_err)?;
            if bytes.is_empty() {
                continue;
            }
            let db = h.db.clone();
            let store = tower_files::Store::new(&h.data);
            let s = join(
                tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
                    // a 3D model keeps its extension (`put_document` names by file suffix); `put` would
                    // sniff it as `bin` and the factorize worker could not tell Blender the format
                    let is_model = fname
                        .as_deref()
                        .and_then(|n| n.rsplit_once('.'))
                        .is_some_and(|(_, e)| crate::worker::is_model_ext(e));
                    let st = db.write(|c| {
                        Ok(if is_model { store.put_document(c, &bytes, fname.as_deref())? } else { store.put(c, &bytes, fname.as_deref(), None)? })
                    })?;
                    Ok(json!({"sha": st.sha, "ext": st.ext}))
                }),
            )
            .await??;
            stored = Some(s); // usually exactly one field; the last non-empty one wins
        }
        stored.map(Json).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Kein Bild im Feld 'image' empfangen".into()))
    }

    // ── GET /product/{artikel_no} — deep-link helper: resolve AD-<n> → row id for the cockpit ──────

    async fn product_ref(State(h): S, Path(nr): Path<i64>) -> R<Json<Value>> {
        use rusqlite::OptionalExtension;
        let db = h.db.clone();
        let found = join(
            tokio::task::spawn_blocking(move || -> anyhow::Result<Option<Value>> {
                let row = db.read(|c| {
                    Ok(c.query_row(
                        "SELECT id, artikel_no, name FROM products WHERE artikel_no = ? AND deleted_at IS NULL",
                        [nr],
                        |r| Ok(json!({ "id": r.get::<_, i64>(0)?, "artikel_no": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)? })),
                    )
                    .optional()?)
                })?;
                Ok(row)
            }),
        )
        .await??;
        found.map(Json).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("AD-{nr} nicht gefunden")))
    }

    // ── apply / new-product — work while disabled too (only read the persisted file) ────────────────

    #[derive(Deserialize)]
    struct ApplyIn {
        #[serde(rename = "as")]
        as_: String,
    }

    // The apply routes refuse by the RUN's subject, never by the instance (ADR 0037):
    // runs::require_product_subject runs before any output file is read or decoded.

    /// A run without a product subject answers 409 with the download hint (ADR 0037); every other
    /// engine error keeps the module's usual 400 text.
    fn subject_conflict(e: anyhow::Error) -> ApiError {
        if e.downcast_ref::<runs::NoProductTarget>().is_some() {
            ApiError(StatusCode::CONFLICT, e.to_string())
        } else {
            e.into()
        }
    }

    async fn apply_run(State(h): S, Path(id): Path<i64>, Json(b): Json<ApplyIn>) -> R<Json<Value>> {
        let db = h.db.clone();
        let data = h.data.clone();
        let v = join(tokio::task::spawn_blocking(move || runs::apply(&db, &data, id, &b.as_, ACTOR))).await?.map_err(subject_conflict)?;
        if let (Some(pid), Some(batch)) = (v["product_id"].as_i64(), v["batch"].as_i64()) {
            h.emit("products", &[pid], ACTOR, Some(batch));
        }
        Ok(Json(v))
    }

    #[derive(Deserialize)]
    struct ApplyManyIn {
        run_ids: Vec<i64>,
        #[serde(rename = "as")]
        as_: String,
    }

    /// POST /apply-many {run_ids, as} — several finished runs of one product, one undo batch (0.8.14)
    async fn apply_many(State(h): S, Json(b): Json<ApplyManyIn>) -> R<Json<Value>> {
        let db = h.db.clone();
        let data = h.data.clone();
        let v = join(tokio::task::spawn_blocking(move || runs::apply_many(&db, &data, &b.run_ids, &b.as_, ACTOR))).await?.map_err(subject_conflict)?;
        if let (Some(pid), Some(batch)) = (v["product_id"].as_i64(), v["batch"].as_i64()) {
            h.emit("products", &[pid], ACTOR, Some(batch));
        }
        Ok(Json(v))
    }

    #[derive(Deserialize)]
    struct NewProductIn {
        name: Option<String>,
    }

    async fn new_product_run(State(h): S, Path(id): Path<i64>, body: Option<Json<NewProductIn>>) -> R<Json<Value>> {
        let name = body.and_then(|Json(b)| b.name).filter(|n| !n.trim().is_empty());
        let db = h.db.clone();
        let data = h.data.clone();
        let v = join(tokio::task::spawn_blocking(move || runs::new_product(&db, &data, id, name.as_deref(), ACTOR))).await?.map_err(subject_conflict)?;
        if let (Some(pid), Some(batch)) = (v["product_id"].as_i64(), v["batch"].as_i64()) {
            h.emit("products", &[pid], ACTOR, Some(batch));
        }
        Ok(Json(v))
    }

    /// The 3D-model upload over HTTP: the cockpit posts a model of 100–200 MB and the kernel caps every
    /// request body at 40 MB, which the multipart parser reports as *"error parsing multipart"* — the
    /// failure Philip hit on a 161 MB Meshy GLB. Both sides are pinned here: the bare route under the
    /// kernel's limit fails, the same body through the module router lands in the store.
    #[cfg(test)]
    mod upload_tests {
        use super::*;
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        const MB: usize = 1024 * 1024;

        /// A multipart body with one `image` field holding `n` bytes (the shape the cockpit sends).
        fn multipart_model(n: usize) -> (String, Vec<u8>) {
            let b = "----labtestboundary";
            let mut v = Vec::with_capacity(n + 512);
            v.extend_from_slice(
                format!("--{b}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"model.glb\"\r\nContent-Type: model/gltf-binary\r\n\r\n").as_bytes(),
            );
            v.extend_from_slice(b"glTF\x02\x00\x00\x00"); // a real GLB header, then filler
            v.extend(std::iter::repeat(0x47u8).take(n));
            v.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
            (b.to_string(), v)
        }

        async fn send(r: &Router, boundary: &str, body: Vec<u8>) -> (StatusCode, Value) {
            let req = Request::builder()
                .method("POST")
                .uri("/upload")
                .header("content-type", format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(body))
                .expect("request");
            let res = r.clone().oneshot(req).await.expect("router");
            let st = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
            (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }

        fn host(dir: &std::path::Path) -> Arc<Host> {
            crate::test_init();
            let db = tower_core::Db::open(&dir.join("t.db")).expect("db");
            Arc::new(Host { db: Arc::new(db), data: dir.to_path_buf(), events: tokio::sync::broadcast::channel(8).0 })
        }

        #[tokio::test]
        async fn a_model_over_the_kernel_body_limit_uploads() {
            let dir = std::env::temp_dir().join(format!("mod-lab-upload-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let host = host(&dir);
            let inst = Arc::new(LabInstance { app: "triebwerk", env_prefix: "TW", surface: crate::LabSurface::Page });
            let (boundary, body) = multipart_model(48 * MB); // over the kernel's 40 MB, under MAX_UPLOAD

            // what used to happen: the handler sees the kernel's 40 MB limit and fails mid-body
            let bare = Router::new()
                .route("/upload", post(upload))
                .layer(DefaultBodyLimit::max(40 * MB))
                .with_state(host.clone());
            let (st, v) = send(&bare, &boundary, body.clone()).await;
            assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "the 40 MB cap must still bite here: {v}");
            assert!(v["error"].as_str().unwrap_or_default().contains("max 512 MB"), "the cap must be named: {v}");

            // and now: the module's own router raises it for /upload alone
            let app = Router::new().merge(routes(host, inst)).layer(DefaultBodyLimit::max(40 * MB));
            let (st, v) = send(&app, &boundary, body).await;
            assert_eq!(st, StatusCode::OK, "a 48 MB model must upload: {v}");
            let sha = v["sha"].as_str().unwrap_or_default();
            assert_eq!(sha.len(), 64, "a stored sha comes back: {v}");
            assert!(dir.join("files").join(&sha[..2]).join(format!("{sha}.glb")).exists(), "the model is stored under its own extension, not .bin");
            assert_eq!(v["ext"], "glb", "the upload answers the model extension: {v}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}


/// The graph builder's golden tests: the Rust builder must keep producing the Klein graph proved on
/// AD-1694 (2026-11-13). Re-record with `ZWERK_GOLDEN_WRITE=1 cargo test -p mod-lab golden` ONLY after
/// a new graph has been verified against the real engine. App-neutral: builds graphs only — no DB, no
/// product tables.
#[cfg(test)]
mod golden_tests {
    use super::graph::{BG_PROMPT, Job, build_graph, color_prompt, color_prompt_direct, edit_prompt};
    use super::tools;
    use serde_json::{Value, json};

    fn check(name: &str, got: &Value) {
        let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
        if std::env::var("ZWERK_GOLDEN_WRITE").is_ok() {
            std::fs::write(&path, serde_json::to_string_pretty(got).unwrap() + "\n").unwrap();
        }
        let want: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(got, &want, "{name} graph drifted from tests/golden/{name}.json");
    }

    #[test]
    fn graph_matches_klein_goldens() {
        let b = [382u16, 66, 488, 958];
        let job = |tool, prompt, hex, bbox| build_graph(&Job { tool, prompt, steps: 16, seed: 42, upload_name: "UPLOAD.png", hex, bbox });
        let nobg = job("freisteller", BG_PROMPT, None, None);
        check("klein_nobg", &nobg);
        let cp = color_prompt("the desk top", "", Some(&b));
        let color = job("umfaerben", &cp, Some("#8a9a5b"), Some(&b));
        check("klein_color", &color);
        let named_p = color_prompt_direct("the desk top", "sage green", "", None);
        let named = job("umfaerben", &named_p, None, None);

        // every graph: the reference picture enters through the DOTTED Autogrow key (a nested object is
        // silently ignored), and the output latent is the reference-sized one.
        for g in [&nobg, &color, &named] {
            let inputs = g["6"]["inputs"].as_object().unwrap();
            assert_eq!(inputs["images.image0"], json!(["9", 0]));
            assert!(!inputs.contains_key("images"), "node 6 must not carry a nested images object");
            assert_eq!(g["7"]["inputs"]["latent_image"], json!(["6", 2]));
            assert_eq!(g["7"]["inputs"]["cfg"], json!(1.0));
        }
        // hex: verbatim magenta caption, no upsampler, recolor node clipped to the box
        assert!(color.get("21").is_none(), "hex path must not run the upsampler");
        assert_eq!(color["4"]["inputs"]["text"].as_str().unwrap(), cp);
        assert!(cp.contains("magenta") && cp.contains("<target_1>") && cp.ends_with("\"desc\":\"the region to change\",\"id\":\"target_1\"}]"));
        assert_eq!(color["12"]["inputs"]["box"], json!("382,66,488,958"));
        assert_eq!(color["10"]["inputs"]["images"], json!(["12", 0]));
        // upsampled paths: node 4 encodes the upsampler's caption, the upsampler sees the photo
        for g in [&nobg, &named] {
            assert_eq!(g["4"]["inputs"]["text"], json!(["21", 0]));
            assert_eq!(g["21"]["inputs"]["images.image1"], json!(["9", 0]));
            assert!(g.get("12").is_none());
        }
        assert!(!named_p.contains("magenta"));
        // extra is appended after a newline; a box adds the citation + table
        assert!(color_prompt("x", " more ", None).ends_with("\nmore"));
        assert!(edit_prompt("make it blue", Some(&b)).contains("<target_1>. [{"));
        assert_eq!(edit_prompt("make it blue", None), "make it blue");
    }

    /// The registry (ADR 0026): every entry resolves by id and by its legacy alias, and carries a
    /// backend + an i18n label key. `flip` is a local mirror and must NOT be registered.
    #[test]
    fn registry_resolves_by_id_and_legacy_alias() {
        assert!(!tools::TOOLS.is_empty());
        for t in tools::TOOLS {
            assert_eq!(tools::get(t.id).map(|x| x.id), Some(t.id), "{} must resolve by id", t.id);
            assert!(t.label_key.starts_with("lab.tool."), "{} has no i18n label key", t.id);
            assert!(matches!(t.backend, tools::LabBackend::Graph | tools::LabBackend::Process), "{} has no backend", t.id);
            assert!(tools::resolve(t.id).is_some());
        }
        for (legacy, id) in [("nobg", "freisteller"), ("edit", "bearbeiten"), ("color", "umfaerben")] {
            assert_eq!(tools::resolve(legacy).map(|t| t.id), Some(id), "legacy '{legacy}' must alias {id}");
        }
        assert!(tools::resolve("flip").is_none(), "flip is a local mirror, not a registered tool");
        assert!(tools::get("nobg").is_none(), "get() is exact-id only; aliases live in resolve()");
        // factorize is the one Process tool (headless Blender); the rest are Graph (ComfyUI).
        let fz = tools::get("factorize").expect("factorize must be registered");
        assert_eq!(fz.backend, tools::LabBackend::Process);
        assert_eq!(fz.params, &["model", "directions", "seed", "target_px", "post"]);
        assert_eq!(fz.apps, &["triebwerk"]);
        assert_eq!(
            tools::TOOLS.iter().filter(|t| t.backend == tools::LabBackend::Process).count(),
            1,
            "factorize is the only Process tool"
        );
        assert_eq!(tools::for_app("zwerk").len(), tools::TOOLS.len() - 1, "every tool but factorize ships in zwerk");
        let tw: Vec<&str> = tools::for_app("triebwerk").iter().map(|t| t.id).collect();
        assert_eq!(tw, vec!["freisteller", "factorize"], "triebwerk opts into the cutout and the Blender factorize");
    }
}
