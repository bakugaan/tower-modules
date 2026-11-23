//! The Image Lab tool registry (ADR 0026). Every tool the module can run is one entry here: a stable,
//! app-neutral id, an i18n label key (the crate never ships a UI literal, so TriebWerk can serve the
//! same tools in English), the parameter names it reads, the apps it is enabled for and which backend
//! runs it. The three legacy mode strings (`nobg` / `edit` / `color`) stay accepted as aliases so old
//! clients and old rows keep working, but the registry is the single source of truth everywhere else.

/// Which engine runs a tool: a ComfyUI graph (GPU, asynchronous) or a local CPU process (instant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabBackend {
    /// A ComfyUI API-format graph handed to the Lab worker (`:8188`).
    Graph,
    /// A synchronous local image operation, no engine and no GPU (`transform`, `crop`, mirror).
    Process,
}

/// One tool as the registry holds it.
pub struct LabTool {
    /// Stable, app-neutral id. Stored on the run row and sent over the wire.
    pub id: &'static str,
    /// i18n key of the human label (`Freisteller` / `Bearbeiten` / `Umfärben` in a German app).
    pub label_key: &'static str,
    /// Parameter names this tool reads (subset of the run's fields).
    pub params: &'static [&'static str],
    /// Apps that offer this tool. Every app that instantiates the module opts in per entry
    /// (`zwerk` for all three; TriebWerk so far only for the cutout).
    pub apps: &'static [&'static str],
    /// Which engine runs it.
    pub backend: LabBackend,
}

/// Every tool this module speaks, in display order.
pub const TOOLS: &[LabTool] = &[
    LabTool {
        id: "freisteller",
        label_key: "lab.tool.freisteller",
        params: &["no_wheels", "mirror_clean", "prompt"],
        apps: &["zwerk", "triebwerk"],
        backend: LabBackend::Graph,
    },
    LabTool {
        id: "bearbeiten",
        label_key: "lab.tool.bearbeiten",
        params: &["prompt"],
        apps: &["zwerk"],
        backend: LabBackend::Graph,
    },
    LabTool {
        id: "umfaerben",
        label_key: "lab.tool.umfaerben",
        params: &["target", "value", "hex", "extra"],
        apps: &["zwerk"],
        backend: LabBackend::Graph,
    },
    LabTool {
        // A Process tool: a headless Blender run (tools/factorize/rig.py) turning an uploaded 3D
        // model into directional sprites. No ComfyUI, no GPU, no queue — the worker runs it locally.
        // TriebWerk-only for now; the model is the run's uploaded file (source_sha), not a product.
        id: "factorize",
        label_key: "lab.tool.factorize",
        params: &["model", "directions", "seed", "target_px", "post"],
        apps: &["triebwerk"],
        backend: LabBackend::Process,
    },
];

/// Legacy mode string → current tool id. Accepted on input (old clients, old rows), never emitted.
const LEGACY: &[(&str, &str)] = &[("nobg", "freisteller"), ("edit", "bearbeiten"), ("color", "umfaerben")];

/// Look a tool up by its exact id.
pub fn get(id: &str) -> Option<&'static LabTool> {
    TOOLS.iter().find(|t| t.id == id)
}

/// Resolve a request's tool string to a registry entry, accepting the three legacy mode names as
/// aliases (`nobg` → `freisteller`, `edit` → `bearbeiten`, `color` → `umfaerben`).
pub(crate) fn resolve(id: &str) -> Option<&'static LabTool> {
    let id = LEGACY.iter().find(|(old, _)| *old == id).map(|(_, new)| *new).unwrap_or(id);
    get(id)
}

/// The tools an app offers, in display order.
pub fn for_app(app: &str) -> Vec<&'static LabTool> {
    TOOLS.iter().filter(|t| t.apps.contains(&app)).collect()
}

/// The registered ids, for error messages ("erlaubt: …").
pub fn ids() -> Vec<&'static str> {
    TOOLS.iter().map(|t| t.id).collect()
}
