//! Domain functions over `&Db` — no axum, callable from routes, MCP tools and tests.
//!
//! Queue side: `enqueue` / `get_run` / `list_runs` / `cancel_pending` / `heartbeat` / `worker_alive`.
//! Apply side (after a run is `done`): `apply` attaches the output to the product's images,
//! `new_product` creates a colour-variant product. Both write core rows ONLY through
//! `tower_core::write` + the same audit pattern the Bilder module uses for images, one batch per action.
//!
//! Nothing here is destructive: core undo reverts no image add/delete, so `apply` never deletes an image
//! row — cover swaps the cover row's file in place (undoable, old file kept), append adds one.

use anyhow::{Result, anyhow, bail};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tower_core::{Db, now, write};
use tower_files::Store;


/// The tools this module speaks live in the registry ([`crate::tools::TOOLS`], ADR 0026). Re-exported
/// here so callers and older code keep a `runs::TOOLS` path; `edit` is the same graph as `freisteller`
/// with the user's prompt.
pub use crate::tools::{TOOLS, for_app, get, ids};

const MAX_TEXT: usize = 300; // target / value / extra
const MAX_PROMPT: usize = 2000;

/// A queue request as the MCP tool and the (later) HTTP route receive it.
#[derive(Debug, Clone, Default)]
pub struct NewRun {
    pub artikel_no: i64,
    /// Registry tool id (`freisteller` / `bearbeiten` / `umfaerben`); the three legacy names
    /// (`nobg` / `edit` / `color`) are accepted as aliases via [`crate::tools::resolve`].
    pub tool: String,
    /// Which product image is the source (0 = cover). Ignored when `upload_sha` is given.
    pub image: i64,
    pub prompt: Option<String>,
    pub target: Option<String>,
    pub value: Option<String>,
    pub extra: Option<String>,
    pub hex: Option<String>,
    pub steps: Option<u32>,
    pub seed: Option<u64>,
    /// Optional region `[top, left, bottom, right]` on the 0–1000 grid of the source (FLUX 3 box).
    pub bbox: Option<Vec<i64>>,
    /// A file already in the store (by sha256) used instead of a product image.
    pub upload_sha: Option<String>,
    /// Nachbessern: a finished run whose OUTPUT is the source. With a bbox, only the box is taken from
    /// the new render; every pixel outside it stays exactly as in that run (paste-back, worker).
    pub from_run: Option<i64>,
    /// Multi-image run (0.8.14): every row queued together shares this key (`params.group`); the cockpit
    /// shows them as ONE queue card and applies them in one batch.
    pub group: Option<String>,
    /// Freisteller: the product has no wheels of its own — remove every caster (hidden dolly). 0.8.15
    pub no_wheels: bool,
    /// Freisteller: mirror glass reflects an empty white studio instead of the shoot. 0.8.16
    pub mirror_clean: bool,
    /// Process tool `factorize`: 1 or 8 directional sprites (default 1).
    pub directions: Option<i64>,
    /// Process tool `factorize`: sprite size in pixels, 16..=1024 (default 256).
    pub target_px: Option<i64>,
    /// Process tool `factorize`: post-processing, `"off"` (default) or `"palette"`.
    pub post: Option<String>,
    /// The app this request came in for (`zwerk` / `triebwerk`): enforces that the tool is offered
    /// there ([`crate::tools::for_app`]). `None` (tests, old callers) skips the check.
    pub app: Option<String>,
}

/// A fresh group key for a multi-image run.
pub fn new_group() -> String {
    format!("g{:016x}", rand::random::<u64>())
}

/// Queue one run per product image (`images`, positions) under one group key, all-or-nothing:
/// every request is validated before the first row exists. Returns (group, run ids, queue position of the first).
pub fn enqueue_many(db: &Db, req: &NewRun, images: &[i64], actor: &str) -> Result<(String, Vec<i64>, i64)> {
    if images.is_empty() {
        bail!("keine Bilder ausgewählt");
    }
    if req.from_run.is_some() || req.upload_sha.is_some() {
        bail!("Mehrere Bilder gehen nur mit Produktbildern (kein Nachbessern, kein eigenes Bild)");
    }
    let mut seen = std::collections::HashSet::new();
    if images.iter().any(|i| !seen.insert(*i)) {
        bail!("ein Bild ist doppelt ausgewählt");
    }
    let product_id = product_id_of(db, req.artikel_no)?;
    for &i in images {
        source_sha_of(db, product_id, req.artikel_no, i, None)?;
    }
    let group = new_group();
    let mut ids = Vec::with_capacity(images.len());
    let mut first_pos = 0;
    for &i in images {
        let r = NewRun { image: i, group: Some(group.clone()), ..req.clone() };
        let (id, pos) = enqueue(db, &r, actor)?;
        if ids.is_empty() {
            first_pos = pos;
        }
        ids.push(id);
    }
    Ok((group, ids, first_pos))
}

const RUN_COLS: &str = "run_id, artikel_no, product_id, tool, params_json, source_sha, comfy_prompt_id, status, phase, \
    error, output_path, actor, attempts, created_at, started_at, finished_at, subject_entity, subject_id, outputs_json";

fn run_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let params_raw: String = r.get(4)?;
    Ok(json!({
        "run_id": r.get::<_, i64>(0)?,
        "artikel_no": r.get::<_, i64>(1)?,
        "product_id": r.get::<_, i64>(2)?,
        "tool": r.get::<_, String>(3)?,
        "params": serde_json::from_str::<Value>(&params_raw).unwrap_or(Value::String(params_raw)),
        "source_sha": r.get::<_, Option<String>>(5)?,
        "comfy_prompt_id": r.get::<_, Option<String>>(6)?,
        "status": r.get::<_, String>(7)?,
        "phase": r.get::<_, Option<String>>(8)?,
        "error": r.get::<_, Option<String>>(9)?,
        "output_path": r.get::<_, Option<String>>(10)?,
        "actor": r.get::<_, String>(11)?,
        "attempts": r.get::<_, i64>(12)?,
        "created_at": r.get::<_, String>(13)?,
        "started_at": r.get::<_, Option<String>>(14)?,
        "finished_at": r.get::<_, Option<String>>(15)?,
        // the generalized subject (ADR 0026 step 2): 'products' + the product id for zwerk's runs,
        // an app-neutral 'upload' + 0 for a run with no product at all.
        "subject_entity": r.get::<_, String>(16)?,
        "subject_id": r.get::<_, Option<i64>>(17)?,
        // Process runs (e.g. `factorize`) list their produced files here ({frames, sheet}); NULL for a
        // single-picture Graph run. `output_path` stays the primary result (the /view/{id} picture).
        "outputs": r.get::<_, Option<String>>(18)?.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
    }))
}

fn too_long(s: &str, max: usize) -> bool {
    s.chars().count() > max
}

/// `#rrggbb` (the only spelling the recolor node and the swatch UI accept).
fn valid_hex(h: &str) -> bool {
    let b = h.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|c| c.is_ascii_hexdigit())
}

/// AD number → live product row id.
fn product_id_of(db: &Db, artikel_no: i64) -> Result<i64> {
    db.read(|c| {
        Ok(c.query_row("SELECT id FROM products WHERE artikel_no = ? AND deleted_at IS NULL", [artikel_no], |r| r.get(0))
            .optional()?
            .ok_or_else(|| anyhow!("AD-{artikel_no} nicht gefunden"))?)
    })
}

/// The source picture's sha: an uploaded file, else the product image at `image` (0 = cover).
fn source_sha_of(db: &Db, product_id: i64, artikel_no: i64, image: i64, upload_sha: Option<&str>) -> Result<String> {
    match upload_sha {
        Some(sha) => db
            .read(|c| Ok(c.query_row("SELECT sha256 FROM files WHERE sha256 = ?", [sha], |r| r.get::<_, String>(0)).optional()?))?
            .ok_or_else(|| anyhow!("Bild {sha} ist nicht im Dateispeicher")),
        None => db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT f.sha256 FROM product_images pi JOIN files f ON f.id = pi.file_id \
                     WHERE pi.product_id = ? ORDER BY pi.position, pi.id LIMIT 1 OFFSET ?",
                    rusqlite::params![product_id, image],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
            })?
            .ok_or_else(|| anyhow!("AD-{artikel_no} hat kein Bild an Position {image}")),
    }
}

/// Decode a stored original upright (EXIF orientation applied, like the thumbnails).
fn decode_upright(bytes: &[u8]) -> Result<image::DynamicImage> {
    use image::ImageDecoder;
    let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orient);
    Ok(img)
}

// ── instant local edits (no GPU, no queue) ─────────────────────────────────────────────────────────

/// Local operations: mirror left↔right (`flip_h`) and top↔bottom (`flip_v`).
pub const OPS: &[&str] = &["flip_h", "flip_v"];

/// A local edit request. Source = a finished run's output (`run_id`, to chain edits), else an upload,
/// else the product image at `image`.
#[derive(Debug, Clone, Default)]
pub struct TransformReq {
    pub artikel_no: i64,
    pub op: String,
    pub image: i64,
    pub upload_sha: Option<String>,
    pub run_id: Option<i64>,
    pub group: Option<String>,
}

/// Run a local edit synchronously and record it as a `done` run (tool column `flip` — a local mirror
/// value with no registry entry: [`crate::tools`] does not register it), so JPG / PNG /
/// Übernehmen / Als Cover work on it exactly like on an engine result. Works with the engine off.
/// Returns the new run_id.
pub fn transform(db: &Db, data: &Path, req: &TransformReq, actor: &str) -> Result<i64> {
    if !OPS.contains(&req.op.as_str()) {
        bail!("unbekannte Operation '{}' (flip_h, flip_v)", req.op);
    }
    let product_id = product_id_of(db, req.artikel_no)?;
    let (img, source_sha) = match req.run_id {
        Some(rid) => {
            let run = get_run(db, rid)?;
            if run["status"] != "done" {
                bail!("Lauf {rid} ist nicht fertig");
            }
            if run["artikel_no"].as_i64() != Some(req.artikel_no) {
                bail!("Lauf {rid} gehört nicht zu AD-{}", req.artikel_no);
            }
            let p = run["output_path"].as_str().map(PathBuf::from).unwrap_or_else(|| output_path(data, rid));
            let img = image::open(&p).map_err(|e| anyhow!("Ausgabe von Lauf {rid} unlesbar: {e}"))?;
            (img, run["source_sha"].as_str().unwrap_or_default().to_string())
        }
        None => {
            let sha = source_sha_of(db, product_id, req.artikel_no, req.image, req.upload_sha.as_deref())?;
            let ext: String = db.read(|c| Ok(c.query_row("SELECT ext FROM files WHERE sha256 = ?", [&sha], |r| r.get(0))?))?;
            let path = Store::new(data).original_path(&sha, &ext);
            let bytes = std::fs::read(&path).map_err(|e| anyhow!("Quellbild fehlt ({}): {e}", path.display()))?;
            (decode_upright(&bytes)?, sha)
        }
    };
    let out = if req.op == "flip_h" { img.fliph() } else { img.flipv() };
    // PNG keeps a Freisteller's alpha; encode before taking the write lock.
    let mut png = std::io::Cursor::new(Vec::new());
    out.write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();

    let params = json!({"op": req.op, "image": req.image, "from_run": req.run_id, "upload_sha": req.upload_sha, "group": req.group});
    db.write(|c| {
        let tx = c.transaction()?;
        let ts = now();
        tx.execute(
            "INSERT INTO lab_runs (artikel_no, product_id, tool, params_json, source_sha, status, phase, actor, created_at, started_at, finished_at, subject_entity, subject_id) \
             VALUES (?, ?, 'flip', ?, ?, 'done', 'fertig', ?, ?, ?, ?, 'products', ?)",
            rusqlite::params![req.artikel_no, product_id, params.to_string(), source_sha, actor, ts, ts, ts, product_id],
        )?;
        let id = tx.last_insert_rowid();
        let p = output_path(data, id);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, &png)?;
        tx.execute("UPDATE lab_runs SET output_path = ? WHERE run_id = ?", rusqlite::params![p.display().to_string(), id])?;
        tx.commit()?;
        Ok(id)
    })
}

/// Pixel size + data size of what the cockpit shows. `sha`: a stored file (bytes as stored).
/// `run`: a finished output — PNG bytes on disk plus the JPEG bytes Übernehmen would store.
pub fn info(db: &Db, data: &Path, sha: Option<&str>, run: Option<i64>) -> Result<Value> {
    if let Some(rid) = run {
        let (r, jpg) = done_run_jpg(db, data, rid)?;
        let p = r["output_path"].as_str().map(PathBuf::from).unwrap_or_else(|| output_path(data, rid));
        let (w, h) = image::image_dimensions(&p).map_err(|e| anyhow!("Ausgabe unlesbar: {e}"))?;
        let png = std::fs::metadata(&p)?.len();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok(json!({"w": w, "h": h, "bytes": png, "format": "png", "jpg_bytes": jpg.len(),
            "name": name, "path": abs(&p)}));
    }
    let sha = sha.ok_or_else(|| anyhow!("sha oder run fehlt"))?;
    let (ext, bytes, w, h, orig): (String, i64, Option<i64>, Option<i64>, Option<String>) = db
        .read(|c| Ok(c.query_row("SELECT ext, bytes, width, height, orig_name FROM files WHERE sha256 = ?", [sha], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional()?))?
        .ok_or_else(|| anyhow!("Bild {sha} ist nicht im Dateispeicher"))?;
    let p = Store::new(data).original_path(sha, &ext);
    let (w, h) = match (w, h) {
        (Some(w), Some(h)) => (w, h),
        _ => {
            let img = decode_upright(&std::fs::read(&p)?)?;
            (img.width() as i64, img.height() as i64)
        }
    };
    // name = the file name it arrived with (shoot import, upload, lab apply); path = where it lives now
    let name = orig.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("{sha}.{ext}"));
    Ok(json!({"w": w, "h": h, "bytes": bytes, "format": ext, "name": name, "path": abs(&p)}))
}

fn abs(p: &Path) -> String {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().into_owned()
}

/// Resolve + validate one request and insert it as `pending`. Returns (run_id, queue_position).
pub fn enqueue(db: &Db, req: &NewRun, actor: &str) -> Result<(i64, i64)> {
    let tool = crate::tools::resolve(&req.tool)
        .ok_or_else(|| anyhow!("unbekannter Modus '{}' (erlaubt: {})", req.tool, crate::tools::ids().join(", ")))?;
    // ADR 0026: a tool may only run where an app actually offers it (today nothing checked this).
    if let Some(app) = req.app.as_deref() {
        if !tool.apps.contains(&app) {
            bail!("Werkzeug '{}' ist für '{}' nicht freigeschaltet (erlaubt: {})", tool.id, app, tool.apps.join(", "));
        }
    }
    for (k, v) in [("target", &req.target), ("value", &req.value), ("extra", &req.extra)] {
        if let Some(s) = v {
            if too_long(s, MAX_TEXT) {
                bail!("{k} ist zu lang (max {MAX_TEXT} Zeichen)");
            }
        }
    }
    if let Some(p) = &req.prompt {
        if too_long(p, MAX_PROMPT) {
            bail!("prompt ist zu lang (max {MAX_PROMPT} Zeichen)");
        }
    }
    // an empty hex field is "no hex" (the UI always sends the field), not an invalid one
    let hex: Option<String> = req.hex.as_ref().map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
    let req = &NewRun { hex: hex.clone(), ..req.clone() };
    if let Some(h) = &req.hex {
        if !valid_hex(h) {
            bail!("hex muss #rrggbb sein (z. B. #8a9a5b), nicht '{h}'");
        }
    }

    let bbox: Option<crate::graph::Box4> = match &req.bbox {
        None => None,
        Some(v) if v.is_empty() => None,
        Some(v) => {
            if v.len() != 4 || v.iter().any(|n| !(0..=1000).contains(n)) || v[2] <= v[0] || v[3] <= v[1] {
                bail!("bbox muss [oben, links, unten, rechts] auf 0–1000 sein, oben < unten, links < rechts");
            }
            Some([v[0] as u16, v[1] as u16, v[2] as u16, v[3] as u16])
        }
    };

    // 1. resolve the SUBJECT (a product, or — for an app with no products — the caller's uploaded
    //    file), its source picture and the final prompt (all reads, no write yet). `artikel_no == 0`
    //    is the app-neutral "no product" marker (ADR 0026 step 2): the run's subject becomes
    //    ('upload', 0) and its product_id 0. zwerk never sends 0, so its path is byte-for-byte
    //    unchanged — same validation, same error messages, same rows.
    let (product_id, subject_entity, subject_id): (i64, &str, i64) = if req.artikel_no == 0 {
        if req.upload_sha.is_none() && req.from_run.is_none() {
            bail!("ohne Produkt (artikel_no 0) braucht der Lauf ein hochgeladenes Bild (upload_sha)");
        }
        (0, "upload", 0)
    } else {
        let pid = product_id_of(db, req.artikel_no)?;
        (pid, "products", pid)
    };
    // from_run: the chain keeps the ORIGINAL source_sha, so "Bild ersetzen" still replaces the product
    // image the first run was made from; the worker reads the run's output instead.
    let source_sha = match req.from_run {
        Some(rid) => {
            let run = get_run(db, rid)?;
            if run["status"] != "done" {
                bail!("Lauf {rid} ist nicht fertig");
            }
            if run["artikel_no"].as_i64() != Some(req.artikel_no) {
                bail!("Lauf {rid} gehört nicht zu AD-{}", req.artikel_no);
            }
            run["source_sha"].as_str().unwrap_or_default().to_string()
        }
        None => source_sha_of(db, product_id, req.artikel_no, req.image, req.upload_sha.as_deref())?,
    };

    // Nachbessern with a box: Klein gets a crop (box + margin) of the base, so it re-renders a close-up
    // instead of drifting the whole frame; the prompt's box is relative to that crop.
    let crop: Option<crate::graph::Box4> = match (req.from_run, bbox) {
        (Some(_), Some(b)) => Some(fix_crop(&b)),
        _ => None,
    };
    let bbox_full = bbox;
    let bbox: Option<crate::graph::Box4> = match (crop, bbox) {
        (Some(c), Some(b)) => Some(box_in(&b, &c)),
        _ => bbox,
    };

    let mut params = Map::new();
    // A Graph tool bakes a Klein prompt here; a Process tool (local, no ComfyUI) has none.
    let prompt: String = if tool.backend == crate::tools::LabBackend::Graph {
        match tool.id {
        // Nachbessern a Freisteller: same instruction, the box names the spot, the note says what is wrong
        "freisteller" if req.from_run.is_some() && bbox.is_some() => crate::graph::nobg_fix_prompt(req.prompt.as_deref().unwrap_or(""), bbox.as_ref()),
        "freisteller" => crate::graph::bg_prompt(req.no_wheels, req.mirror_clean),
        "bearbeiten" => {
            let p = req.prompt.clone().unwrap_or_default().trim().to_string();
            if p.is_empty() {
                bail!("Modus bearbeiten braucht einen prompt");
            }
            crate::graph::edit_prompt(&p, bbox.as_ref())
        }
        // umfaerben: `value` is the colour word, `hex` the swatch; the prompt says the word when given.
        _ => {
            let target = req.target.clone().unwrap_or_default().trim().to_string();
            if target.is_empty() {
                bail!("Modus umfaerben braucht ein target (was umgefärbt wird, z. B. 'the desk top')");
            }
            let y = req.value.clone().filter(|v| !v.trim().is_empty()).or_else(|| req.hex.clone()).unwrap_or_default();
            if y.is_empty() {
                bail!("Modus umfaerben braucht eine Farbe: Farbname oder Hex");
            }
            if req.hex.is_some() {
                // exact: Klein marks magenta, the recolor node paints the hex onto the original pixels
                crate::graph::color_prompt(&target, req.extra.as_deref().unwrap_or(""), bbox.as_ref())
            } else {
                // name only: no hex for the recolor node → Klein recolours directly (approximate shade)
                crate::graph::color_prompt_direct(&target, &y, req.extra.as_deref().unwrap_or(""), bbox.as_ref())
            }
        }
        }
    } else {
        String::new()
    };
    if too_long(&prompt, MAX_PROMPT) {
        bail!("prompt ist zu lang (max {MAX_PROMPT} Zeichen)");
    }

    let seed = req.seed.filter(|s| *s > 0).unwrap_or_else(|| rand::random::<u32>() as u64);
    let steps = req.steps.unwrap_or(crate::graph::DEFAULT_STEPS).clamp(1, 60);
    params.insert("prompt".into(), json!(prompt));
    params.insert("hex".into(), req.hex.clone().map(|h| json!(h)).unwrap_or(Value::Null));
    params.insert("steps".into(), json!(steps));
    params.insert("seed".into(), json!(seed));
    params.insert("target".into(), req.target.clone().map(|s| json!(s)).unwrap_or(Value::Null));
    params.insert("value".into(), req.value.clone().map(|s| json!(s)).unwrap_or(Value::Null));
    params.insert("extra".into(), req.extra.clone().map(|s| json!(s)).unwrap_or(Value::Null));
    params.insert("image".into(), json!(req.image));
    params.insert("bbox".into(), bbox_full.map(|b| json!(b)).unwrap_or(Value::Null));
    params.insert("crop".into(), crop.map(|c| json!(c)).unwrap_or(Value::Null));
    params.insert("from_run".into(), req.from_run.map(|r| json!(r)).unwrap_or(Value::Null));
    params.insert("engine".into(), json!("flux3-klein"));
    params.insert("no_wheels".into(), json!(req.no_wheels));
    params.insert("mirror_clean".into(), json!(req.mirror_clean));
    params.insert("group".into(), req.group.clone().map(|g| json!(g)).unwrap_or(Value::Null));
    // the human's own words (edit request / Nachbessern note), shown on the queue tile; `prompt` is the full text
    params.insert("user_prompt".into(), req.prompt.clone().filter(|s| !s.trim().is_empty()).map(|s| json!(s.trim())).unwrap_or(Value::Null));

    // A Process tool is a local CPU job: validate its own params (no Klein prompt) and record them.
    if tool.backend == crate::tools::LabBackend::Process {
        if req.upload_sha.is_none() {
            bail!("Werkzeug '{}' braucht eine hochgeladene Modelldatei (upload_sha)", tool.id);
        }
        let directions = req.directions.unwrap_or(1);
        if directions != 1 && directions != 8 {
            bail!("directions muss 1 oder 8 sein, nicht {directions}");
        }
        let target_px = req.target_px.unwrap_or(256);
        if !(16..=1024).contains(&target_px) {
            bail!("target_px muss zwischen 16 und 1024 liegen, nicht {target_px}");
        }
        let post = req.post.clone().unwrap_or_else(|| "off".into());
        if post != "off" && post != "palette" {
            bail!("post muss 'off' oder 'palette' sein, nicht '{post}'");
        }
        params.insert("directions".into(), json!(directions));
        params.insert("target_px".into(), json!(target_px));
        params.insert("post".into(), json!(post));
        // `model` names the run's uploaded file (its store sha); the worker stages that blob for Blender.
        params.insert("model".into(), json!(source_sha.clone()));
    }

    let (run_id, queue_position) = db.write(|c| {
        c.execute(
            "INSERT INTO lab_runs (artikel_no, product_id, tool, params_json, source_sha, status, phase, actor, created_at, subject_entity, subject_id) \
             VALUES (?, ?, ?, ?, ?, 'pending', 'wartet', ?, ?, ?, ?)",
            rusqlite::params![req.artikel_no, product_id, tool.id, json!(params).to_string(), source_sha, actor, now(), subject_entity, subject_id],
        )?;
        let id = c.last_insert_rowid();
        // position in the queue the human sees: everything ahead of (and including) this run
        let pos: i64 = c.query_row(
            "SELECT COUNT(*) FROM lab_runs WHERE status IN ('pending','running') AND run_id <= ?",
            [id],
            |r| r.get(0),
        )?;
        Ok((id, pos))
    })?;
    Ok((run_id, queue_position))
}

/// One run by id (all columns; `params` parsed).
pub fn get_run(db: &Db, run_id: i64) -> Result<Value> {
    db.read(|c| {
        Ok(c.query_row(&format!("SELECT {RUN_COLS} FROM lab_runs WHERE run_id = ?"), [run_id], run_json).optional()?.ok_or_else(|| anyhow!("run {run_id} not found"))?)
    })
}

/// Runs newest first, optionally only one product's.
pub fn list_runs(db: &Db, artikel_no: Option<i64>, limit: i64) -> Result<Vec<Value>> {
    db.read(|c| {
        let sql = format!(
            "SELECT {RUN_COLS} FROM lab_runs WHERE deleted_at IS NULL {} ORDER BY run_id DESC LIMIT ?",
            if artikel_no.is_some() { "AND artikel_no = ?" } else { "" }
        );
        let mut s = c.prepare(&sql)?;
        let rows = match artikel_no {
            Some(a) => s.query_map(rusqlite::params![a, limit], run_json)?.collect::<rusqlite::Result<Vec<_>>>()?,
            None => s.query_map([limit], run_json)?.collect::<rusqlite::Result<Vec<_>>>()?,
        };
        Ok(rows)
    })
}

/// Cancel a queued run. Returns the previous status. A `running` run stays: only the worker can
/// interrupt ComfyUI, so the caller is told to wait for it.
pub fn cancel_pending(db: &Db, run_id: i64) -> Result<String> {
    db.write(|c| {
        let status: String = c
            .query_row("SELECT status FROM lab_runs WHERE run_id = ?", [run_id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| anyhow!("run {run_id} not found"))?;
        match status.as_str() {
            "pending" => {
                c.execute(
                    "UPDATE lab_runs SET status = 'cancelled', phase = 'abgebrochen', finished_at = ? WHERE run_id = ?",
                    rusqlite::params![now(), run_id],
                )?;
                Ok(status)
            }
            "running" => Ok(status),
            s => bail!("run {run_id} ist bereits {s} — nicht abbrechbar"),
        }
    })
}

/// Delete a finished/failed/cancelled run: soft delete (hidden from every list, undoable via `restore_run`).
/// Queued or running runs must be stopped first. Product images made from it are separate files and stay.
/// Runs deleted more than 7 days ago are purged here for good (row + output folder).
pub fn delete_run(db: &Db, data: &Path, run_id: i64) -> Result<()> {
    let purge: Vec<i64> = db.write(|c| {
        let status: String = c
            .query_row(
                "SELECT status FROM lab_runs WHERE run_id = ? AND deleted_at IS NULL",
                [run_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("run {run_id} not found"))?;
        if matches!(status.as_str(), "pending" | "running") {
            bail!("Lauf #{run_id} läuft noch — erst stoppen");
        }
        c.execute(
            "UPDATE lab_runs SET deleted_at = ? WHERE run_id = ?",
            rusqlite::params![now(), run_id],
        )?;
        let cutoff = (chrono::Local::now() - chrono::Duration::days(7))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let old: Vec<i64> = c
            .prepare("SELECT run_id FROM lab_runs WHERE deleted_at IS NOT NULL AND deleted_at < ?")?
            .query_map([&cutoff], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        c.execute(
            "DELETE FROM lab_runs WHERE deleted_at IS NOT NULL AND deleted_at < ?",
            [&cutoff],
        )?;
        Ok(old)
    })?;
    for id in purge {
        let dir = data.join("lab").join("runs").join(id.to_string());
        if dir.is_dir() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    Ok(())
}

/// Undo of `delete_run`: the run is listed again (its output folder was kept).
pub fn restore_run(db: &Db, run_id: i64) -> Result<()> {
    db.write(|c| {
        let n = c.execute(
            "UPDATE lab_runs SET deleted_at = NULL WHERE run_id = ? AND deleted_at IS NOT NULL",
            [run_id],
        )?;
        if n == 0 {
            bail!("Lauf #{run_id} ist nicht (mehr) gelöscht");
        }
        Ok(())
    })
}

/// Where the worker drops the finished PNG of a run (never inside ComfyUI's output dir, so the
/// apply step can read it without ComfyUI being up).
pub fn output_path(data: &Path, run_id: i64) -> PathBuf {
    data.join("lab").join("runs").join(run_id.to_string()).join("out.png")
}

/// Called by the lab worker every few seconds: the MCP tools refuse to queue while it is stale.
pub fn heartbeat(db: &Db) -> Result<()> {
    db.write(|c| {
        c.execute(
            "INSERT INTO lab_state (key, value) VALUES ('heartbeat_at', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [now()],
        )?;
        Ok(())
    })
}

/// Is the worker alive? `now()` is local wall-clock without offset (single-timezone app), so compare
/// against the same clock.
pub fn worker_alive(db: &Db) -> Result<bool> {
    let ts: Option<String> = db.read(|c| Ok(c.query_row("SELECT value FROM lab_state WHERE key = 'heartbeat_at'", [], |r| r.get(0)).optional()?))?;
    let Some(ts) = ts else { return Ok(false) };
    let Ok(last) = chrono::NaiveDateTime::parse_from_str(&ts, "%Y-%m-%dT%H:%M:%S") else { return Ok(false) };
    let age = chrono::Local::now().naive_local().signed_duration_since(last);
    Ok(age.num_seconds() >= 0 && age.num_seconds() < 30)
}

// ── after a run is done: make it real (one undo batch each) ────────────────────────────────────────

/// Flatten RGBA onto white (JPEG has no alpha). Fully transparent pixels snap to white; partial-alpha
/// edges blend normally. Copied from the old Bilder-module cutout prototype so a Freisteller lands as a clean JPEG.
/// (Also used by the `/view` route for `?dl=jpg`.)
pub(crate) fn flatten_white(img: image::RgbaImage) -> image::RgbImage {
    let (w, h) = img.dimensions();
    image::RgbImage::from_vec(w, h, img.into_raw().chunks_exact(4).flat_map(|p| {
        if p[3] == 0 {
            return [255u8, 255, 255];
        }
        let a = p[3] as u32;
        [0, 1, 2].map(|c| ((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8)
    }).collect()).expect("pixel count")
}

/// Only a run whose subject is a product can land on one (ADR 0037) — an upload run's result is
/// its output file. Checked before `done_run_jpg`, so the hint wins over a missing file.
/// The typed error lets the web layer answer 409; everywhere else it reads as its text.
#[derive(Debug)]
pub struct NoProductTarget(pub i64);
impl std::fmt::Display for NoProductTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lauf {} hat kein Produkt als Gegenstand — das Ergebnis ist die Ausgabedatei (Download).", self.0)
    }
}
impl std::error::Error for NoProductTarget {}

pub fn require_product_subject(db: &Db, run_id: i64) -> Result<()> {
    let subj: String = db.read(|c| {
        c.query_row("SELECT subject_entity FROM lab_runs WHERE run_id = ?", [run_id], |r| r.get::<_, String>(0))
            .map_err(|_| anyhow!("Lauf {run_id} nicht gefunden"))
    })?;
    if subj != "products" {
        return Err(NoProductTarget(run_id).into());
    }
    Ok(())
}

/// Read a run that finished, and turn its PNG into the JPEG zwerk stores (alpha flattened on white).
fn done_run_jpg(db: &Db, data: &Path, run_id: i64) -> Result<(Value, Vec<u8>)> {
    let run = get_run(db, run_id)?;
    if run["status"] != "done" {
        bail!(
            "Lauf {run_id} ist nicht fertig (Status {}) — erst lab_run abwarten",
            run["status"].as_str().unwrap_or("?")
        );
    }
    let png = run["output_path"].as_str().map(PathBuf::from).unwrap_or_else(|| output_path(data, run_id));
    if !png.exists() {
        bail!("Ausgabedatei fehlt: {}", png.display());
    }
    let img = image::open(&png).map_err(|e| anyhow!("output png unreadable: {e}"))?;
    let rgb = flatten_white(img.to_rgba8());
    let mut buf = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92).encode_image(&rgb)?;
    Ok((run, buf.into_inner()))
}

/// Put the output picture on a product, one batch, actor = the caller. `replace` swaps the product image the
/// run was made from (matched by its file; an uploaded source that is no product image is refused). `cover` REPLACES the current cover
/// in place (`write::swap_image_file`: same row and position, new file; undo points it back at the old
/// file, which stays in the store); with no picture yet it becomes the first. `append` adds it last with
/// the image-import audit shape (an add core undo cannot remove). No image row is ever deleted.
pub fn apply(db: &Db, data: &Path, run_id: i64, as_: &str, actor: &str) -> Result<Value> {
    let v = apply_many(db, data, &[run_id], as_, actor)?;
    Ok(json!({"batch": v["batch"], "product_id": v["product_id"], "artikel_no": v["artikel_no"], "as": as_, "file": v["files"][0]}))
}

/// `apply` for several finished runs of ONE product in one transaction and ONE undo batch (0.8.14,
/// multi-image runs: „Bild ersetzen“ swaps every chosen result at once; Undo restores them all).
/// All-or-nothing: one bad run (not done, other product, source gone) and nothing is written.
pub fn apply_many(db: &Db, data: &Path, run_ids: &[i64], as_: &str, actor: &str) -> Result<Value> {
    if !matches!(as_, "replace" | "cover" | "append") {
        bail!("as muss replace, cover oder append sein");
    }
    if run_ids.is_empty() {
        bail!("keine Läufe ausgewählt");
    }
    if as_ == "cover" && run_ids.len() > 1 {
        bail!("cover geht nur mit einem Lauf");
    }
    // every run must have a product as its subject BEFORE anything is read or encoded (ADR 0037);
    // `apply` delegates here, so both entry points answer with the hint, not "Ausgabedatei fehlt"
    for &id in run_ids {
        require_product_subject(db, id)?;
    }
    // encode every JPEG before taking the write lock
    let mut items = Vec::with_capacity(run_ids.len());
    for &id in run_ids {
        items.push((id, done_run_jpg(db, data, id)?));
    }
    let (_, (r0, _)) = &items[0];
    let product_id = r0["product_id"].as_i64().ok_or_else(|| anyhow!("run {} hat keine product_id", run_ids[0]))?;
    let artikel_no = r0["artikel_no"].as_i64().ok_or_else(|| anyhow!("run {} hat keine artikel_no", run_ids[0]))?;
    let mut srcs = std::collections::HashSet::new();
    for (id, (run, _)) in &items {
        if run["product_id"].as_i64() != Some(product_id) {
            bail!("Lauf {id} gehört nicht zu AD-{artikel_no}");
        }
        if as_ == "replace" && !srcs.insert(run["source_sha"].as_str().unwrap_or_default().to_string()) {
            bail!("Lauf {id} hat dasselbe Quellbild wie ein anderer gewählter Lauf — nur einen davon ersetzen");
        }
    }
    let label = if run_ids.len() == 1 { format!("lab apply run {} ({as_})", run_ids[0]) } else { format!("lab apply runs {:?} ({as_})", run_ids) };

    let (batch, files) = db.write(|c| {
        let tx = c.transaction()?;
        let store = Store::new(data);
        let b = write::new_batch(&tx, actor, &label)?;
        let mut files = Vec::with_capacity(items.len());
        for (run_id, (run, jpg)) in &items {
            let run_id = *run_id;
            let st = store.put(&tx, jpg, Some(&format!("AD-{artikel_no}-lab-{run_id}.jpg")), None)?;
            let target: Option<i64> = match as_ {
                "cover" => tx.query_row("SELECT id FROM product_images WHERE product_id = ? ORDER BY position, id LIMIT 1", [product_id], |r| r.get(0)).optional()?,
                // replace: the product image the run was made from (by file, so a reorder does not matter);
                // a row already holding this output (applied before) is the same target
                "replace" => {
                    let src = run["source_sha"].as_str().unwrap_or_default();
                    let pi: Option<i64> = tx.query_row(
                        "SELECT pi.id FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = ?1 AND f.sha256 IN (?2, ?3) ORDER BY pi.position, pi.id LIMIT 1",
                        rusqlite::params![product_id, src, st.sha],
                        |r| r.get(0),
                    ).optional()?;
                    Some(pi.ok_or_else(|| anyhow!("Das Quellbild von Lauf {run_id} ist kein Bild von AD-{artikel_no} (mehr) — „Zu den Bildern hinzufügen“ nutzen"))?)
                }
                _ => None,
            };
            files.push(format!("{}.{}", st.sha, st.ext));
            if let Some(pi) = target {
                // replace in place: same row/position, new file — undoable via core undo
                let cur: i64 = tx.query_row("SELECT file_id FROM product_images WHERE id = ?", [pi], |r| r.get(0))?;
                if cur != st.id {
                    write::swap_image_file(&tx, b, actor, "products", pi, st.id)?;
                }
                continue;
            }
            // cover with no picture yet → first; append → last. Both undoable (`_image_link`).
            write::add_row_image(&tx, b, actor, "products", product_id, st.id, if as_ == "cover" { Some(0) } else { None })?;
        }
        tx.commit()?;
        Ok((b, files))
    })?;
    Ok(json!({"batch": batch, "product_id": product_id, "artikel_no": artikel_no, "as": as_, "files": files, "run_ids": run_ids}))
}

/// Copy the descriptive fields of a product to a fresh one (a colour variant): `write::create_in`
/// assigns a new AD number and the core defaults; stock, price-independent workflow and every
/// Notion/Shopify link stay behind. One batch, incl. the variant's picture.
pub fn new_product(db: &Db, data: &Path, run_id: i64, name: Option<&str>, actor: &str) -> Result<Value> {
    require_product_subject(db, run_id)?;
    let (run, jpg) = done_run_jpg(db, data, run_id)?;
    let src_id = run["product_id"].as_i64().ok_or_else(|| anyhow!("run {run_id} hat keine product_id"))?;
    let src_artikel = run["artikel_no"].as_i64().ok_or_else(|| anyhow!("run {run_id} hat keine artikel_no"))?;

    // what a variant shares with its parent; deliberately NOT: ek, quantity, location, posted_to,
    // progress, date_of_upload, color, the EN/SEO fields, label, reserved, repeatable/own_make,
    // parent, notion ids — those describe the stock item, not the design.
    const TEXT: &[&str] = &["category", "material", "dimensions", "designer", "manufacturer", "origin", "description", "extra_info"];
    const MULTI: &[&str] = &["style", "state", "kind"];
    const NUM: &[&str] = &["weight_kg", "price", "uvp", "compare_price"];
    let cols = TEXT.iter().chain(MULTI).chain(NUM).cloned().collect::<Vec<_>>().join(", ");
    let src: Vec<Value> = db.read(|c| {
        let mut s = c.prepare(&format!("SELECT name, {cols} FROM products WHERE id = ?"))?;
        let mut row = s.query([src_id])?;
        let Some(r) = row.next()? else { bail!("AD-{src_artikel} nicht gefunden") };
        let mut v = vec![json!(r.get::<_, String>(0)?)];
        for (i, _) in TEXT.iter().chain(MULTI).enumerate() {
            v.push(r.get::<_, Option<String>>(i + 1)?.map(|s| json!(s)).unwrap_or(Value::Null));
        }
        for (i, _) in NUM.iter().enumerate() {
            v.push(r.get::<_, Option<f64>>(TEXT.len() + MULTI.len() + i + 1)?.map(|s| json!(s)).unwrap_or(Value::Null));
        }
        Ok(v)
    })?;

    let mut values = Map::new();
    let mut idx = 1usize;
    for f in TEXT {
        if src[idx] != Value::Null {
            values.insert((*f).into(), src[idx].clone());
        }
        idx += 1;
    }
    for f in MULTI {
        // multi-select columns hold JSON text: hand the parsed array back to write_cell.
        if let Some(s) = src[idx].as_str() {
            if let Ok(v @ Value::Array(_)) = serde_json::from_str::<Value>(s) {
                if !v.as_array().unwrap().is_empty() {
                    values.insert((*f).into(), v);
                }
            }
        }
        idx += 1;
    }
    for f in NUM {
        if src[idx] != Value::Null {
            values.insert((*f).into(), src[idx].clone());
        }
        idx += 1;
    }

    let src_name = src[0].as_str().unwrap_or("").to_string();
    let given = name.map(str::trim).filter(|s| !s.is_empty());
    let name = match given {
        Some(n) => n.to_string(),
        None => {
            let colour = ["hex", "value"].iter().find_map(|k| run["params"][k].as_str().filter(|s| !s.is_empty()));
            match colour {
                Some(c) => format!("{src_name} \u{2013} Farbvariante {c}"),
                None => format!("{src_name} \u{2013} Variante"),
            }
        }
    };
    values.insert("name".into(), json!(name));
    values.insert("_note".into(), json!(format!("Farbvariante von AD-{src_artikel} (Image Lab, Lauf {run_id})")));

    let out = db.write(|c| {
        let tx = c.transaction()?;
        let b = write::new_batch(&tx, actor, &format!("lab variant of AD-{src_artikel} (run {run_id})"))?;
        let pid = write::create_in(&tx, b, actor, "products", &values)?;
        let store = Store::new(data);
        let st = store.put(&tx, &jpg, Some(&format!("AD-{src_artikel}-lab-{run_id}.jpg")), None)?;
        write::add_row_image(&tx, b, actor, "products", pid, st.id, Some(0))?;
        let artikel: i64 = tx.query_row("SELECT artikel_no FROM products WHERE id = ?", [pid], |r| r.get(0))?;
        tx.commit()?;
        Ok(json!({"product_id": pid, "artikel_no": artikel, "batch": b}))
    })?;
    Ok(out)
}


/// Crop window for Nachbessern on the 0–1000 grid: the box plus half its size on every side (at least
/// 60 grid units), clamped to the picture.
pub fn fix_crop(b: &crate::graph::Box4) -> crate::graph::Box4 {
    let (h, w) = (b[2] - b[0], b[3] - b[1]);
    let (mh, mw) = ((h / 2).max(60), (w / 2).max(60));
    [b[0].saturating_sub(mh), b[1].saturating_sub(mw), (b[2] + mh).min(1000), (b[3] + mw).min(1000)]
}

/// `b` re-expressed on the 0–1000 grid of crop `c`.
pub fn box_in(b: &crate::graph::Box4, c: &crate::graph::Box4) -> crate::graph::Box4 {
    let f = |v: u16, a: u16, z: u16| (((v - a) as u32 * 1000 + (z - a) as u32 / 2) / (z - a) as u32).min(1000) as u16;
    [f(b[0], c[0], c[2]), f(b[1], c[1], c[3]), f(b[2], c[0], c[2]), f(b[3], c[1], c[3])]
}

fn px(v: u16, n: u32) -> u32 {
    ((v as f64 / 1000.0 * n as f64).round() as u32).min(n)
}

/// The base run's output as an RGB picture on white (old Qwen Freisteller outputs are RGBA — ComfyUI's
/// LoadImage would drop the alpha and show the old background again).
fn base_rgb(base: &Path) -> Result<image::RgbImage> {
    let img = image::open(base).map_err(|e| anyhow!("Basisbild unlesbar ({}): {e}", base.display()))?;
    Ok(if img.color().has_alpha() { flatten_white(img.to_rgba8()) } else { img.to_rgb8() })
}

/// What Klein gets for a Nachbessern run: the crop `c` of the base, flattened on white, as PNG.
pub fn fix_input(base: &Path, c: &crate::graph::Box4) -> Result<Vec<u8>> {
    let img = base_rgb(base)?;
    let (w, h) = img.dimensions();
    let (t, l, b, r) = (px(c[0], h), px(c[1], w), px(c[2], h), px(c[3], w));
    anyhow::ensure!(b > t && r > l, "Bereich ist leer");
    let sub = image::imageops::crop_imm(&img, l, t, r - l, b - t).to_image();
    let mut png = std::io::Cursor::new(Vec::new());
    sub.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

/// Nachbessern paste-back: the render (of crop `c`, or of the whole picture when `c` is None) goes into
/// box `b` (0–1000 of the full picture); every pixel outside `b` is the base's, bit-exact. A feather
/// (1/6 of the box's short side, ≤ 24 px) INSIDE the box hides the seam.
pub fn paste_back(base: &Path, render: &[u8], b: &crate::graph::Box4, c: Option<&crate::graph::Box4>) -> Result<Vec<u8>> {
    let base = base_rgb(base)?;
    let (w, h) = base.dimensions();
    let c = c.copied().unwrap_or([0, 0, 1000, 1000]);
    let (ct, cl, cb, cr) = (px(c[0], h), px(c[1], w), px(c[2], h), px(c[3], w));
    let mut r = image::load_from_memory(render).map_err(|e| anyhow!("Ergebnis unlesbar: {e}"))?.to_rgb8();
    if r.dimensions() != (cr - cl, cb - ct) {
        r = image::imageops::resize(&r, cr - cl, cb - ct, image::imageops::FilterType::Lanczos3);
    }
    let (t, l, bo, ri) = (px(b[0], h).max(ct), px(b[1], w).max(cl), px(b[2], h).min(cb), px(b[3], w).min(cr));
    let mut out = base.clone();
    if bo <= t || ri <= l {
        bail!("Bereich ist leer");
    }
    let feather = (((bo - t).min(ri - l)) / 6).min(24) as f32;
    for y in t..bo {
        for x in l..ri {
            // distance to the nearest box edge, in pixels (0 at the border row/column); smoothstep ramp
            let d = (x - l).min(ri - 1 - x).min(y - t).min(bo - 1 - y) as f32;
            let k = if feather <= 0.0 { 1.0 } else { ((d + 1.0) / (feather + 1.0)).min(1.0) };
            let a = k * k * (3.0 - 2.0 * k);
            let (p, q) = (base.get_pixel(x, y).0, r.get_pixel(x - cl, y - ct).0);
            let mix = |i: usize| (p[i] as f32 * (1.0 - a) + q[i] as f32 * a).round() as u8;
            out.put_pixel(x, y, image::Rgb([mix(0), mix(1), mix(2)]));
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    out.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

#[cfg(test)]
mod subject_tests {
    use super::*;

    /// Temp DB with the core + lab schema and one fake file in the store — app-neutral: no app crate,
    /// no `products` table, no domain rows (mirrors the worker tests' `setup`).
    fn setup(tag: &str) -> (Db, PathBuf, String) {
        crate::test_init();
        let dir = std::env::temp_dir().join(format!("zwerk-lab-runs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("zwerk.db")).unwrap();
        let sha = format!("{tag}{}", "b".repeat(56 - tag.len()));
        let path = Store::new(&dir).original_path(&sha, "png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"source-png-bytes").unwrap();
        db.write(|c| {
            Ok(c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES (?, 'png', 'image/png', 16, ?)", rusqlite::params![sha, now()])?)
        })
        .unwrap();
        (db, dir, sha)
    }

    /// A run with no product at all: the subject is the caller's uploaded file, `product_id` is 0, and
    /// the result file lives under the run dir — the module never needs a product to store or return a
    /// result (ADR 0026 step 2).
    #[test]
    fn upload_run_has_no_product_an_app_neutral_subject_and_a_run_dir_output() {
        let (db, dir, sha) = setup("upload");
        let req = NewRun { artikel_no: 0, tool: "freisteller".into(), upload_sha: Some(sha.clone()), ..Default::default() };
        let (id, pos) = enqueue(&db, &req, "tester").unwrap();
        assert_eq!(pos, 1);
        let run = get_run(&db, id).unwrap();
        assert_eq!(run["status"], "pending");
        assert_eq!(run["subject_entity"], "upload");
        assert_eq!(run["subject_id"], 0);
        assert_eq!(run["product_id"], 0);
        assert_eq!(run["artikel_no"], 0);
        assert_eq!(run["source_sha"], sha);
        // the output path is product-free and under <data>/lab/runs/<run_id>/
        let out = run["output_path"].as_str().map(PathBuf::from).unwrap_or_else(|| output_path(&dir, id));
        assert!(out.ends_with(Path::new("lab").join("runs").join(id.to_string()).join("out.png")), "output under the run dir: {}", out.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A product-free run may never land on a product: `apply`, `apply_many` and `new_product` all
    /// refuse with the download hint — and no output file exists, which proves the subject guard
    /// runs before the output is read (ADR 0037; keys on the run, so it holds in BOTH apps).
    #[test]
    fn product_free_runs_refuse_every_apply_path() {
        let (db, dir, sha) = setup("refuse");
        let req = NewRun { artikel_no: 0, tool: "freisteller".into(), upload_sha: Some(sha), ..Default::default() };
        let (id, _) = enqueue(&db, &req, "tester").unwrap();
        for (what, err) in [
            ("apply", apply(&db, &dir, id, "append", "tester").unwrap_err().to_string()),
            ("apply_many", apply_many(&db, &dir, &[id], "append", "tester").unwrap_err().to_string()),
            ("new_product", new_product(&db, &dir, id, None, "tester").unwrap_err().to_string()),
        ] {
            assert!(err.contains("kein Produkt als Gegenstand"), "{what} must hint the download: {err}");
            assert!(!err.contains("Ausgabedatei fehlt"), "{what} must check the subject before the file: {err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `artikel_no = 0` with neither an upload nor a chained run is refused, app-neutral.
    #[test]
    fn upload_run_without_a_source_is_refused() {
        let (db, dir, _sha) = setup("nofile");
        let req = NewRun { artikel_no: 0, tool: "freisteller".into(), ..Default::default() };
        let err = enqueue(&db, &req, "tester").unwrap_err().to_string();
        assert!(err.contains("upload_sha"), "message names the missing upload: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Process tool (`factorize`) validates its OWN params (directions/target_px/post) instead of a
    /// Klein prompt, needs an uploaded model, and is refused for an app that does not offer it.
    #[test]
    fn factorize_validates_its_params_and_the_app() {
        let (db, dir, sha) = setup("factorize");
        let base = NewRun {
            artikel_no: 0,
            tool: "factorize".into(),
            upload_sha: Some(sha.clone()),
            directions: Some(8),
            target_px: Some(512),
            post: Some("palette".into()),
            app: Some("triebwerk".into()),
            ..Default::default()
        };
        let (id, pos) = enqueue(&db, &base, "tester").unwrap();
        assert_eq!(pos, 1, "factorize does not queue through tower-queue, but still reports position 1");
        let run = get_run(&db, id).unwrap();
        assert_eq!(run["status"], "pending");
        assert_eq!(run["source_sha"], sha);
        assert_eq!(run["params"]["directions"], 8);
        assert_eq!(run["params"]["target_px"], 512);
        assert_eq!(run["params"]["post"], "palette");
        assert_eq!(run["params"]["model"], sha, "the model blob sha is recorded as the tool's param");

        // omitted params fall back to the documented defaults
        let (id2, _) = enqueue(&db, &NewRun { directions: None, target_px: None, post: None, ..base.clone() }, "tester").unwrap();
        let r2 = get_run(&db, id2).unwrap();
        assert_eq!(r2["params"]["directions"], 1);
        assert_eq!(r2["params"]["target_px"], 256);
        assert_eq!(r2["params"]["post"], "off");

        // out-of-range / unknown values are refused
        assert!(enqueue(&db, &NewRun { directions: Some(3), ..base.clone() }, "tester").is_err());
        assert!(enqueue(&db, &NewRun { target_px: Some(8), ..base.clone() }, "tester").is_err());
        assert!(enqueue(&db, &NewRun { target_px: Some(4096), ..base.clone() }, "tester").is_err());
        assert!(enqueue(&db, &NewRun { post: Some("wave".into()), ..base.clone() }, "tester").is_err());
        // a Process tool needs its uploaded model
        assert!(enqueue(&db, &NewRun { upload_sha: None, ..base.clone() }, "tester").is_err());

        // wrong app: factorize is offered only in triebwerk, not zwerk
        let err = enqueue(&db, &NewRun { app: Some("zwerk".into()), ..base.clone() }, "tester").unwrap_err().to_string();
        assert!(err.contains("nicht freigeschaltet"), "app check names the refusal: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
