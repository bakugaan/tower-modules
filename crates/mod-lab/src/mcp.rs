//! The five MCP tools of Image Lab. Definitions in English (agents read them), user-facing error text
//! in German. `lab_generate` only queues: the run itself belongs to the server's background worker, so
//! a tool call never waits for the GPU and never touches ComfyUI.

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tower_core::module::{McpTool, ToolCtx};

use crate::runs::{self, NewRun};

/// Same wording everywhere: without the worker there is nothing that would pick the run up.
fn worker_down() -> anyhow::Error {
    anyhow!("Image Lab ist aus (kein laufender Lab-Worker auf dem zwerk-Server)")
}

fn art_arg(a: &Value) -> Result<i64> {
    if let Some(n) = a["artikel_no"].as_i64() {
        return Ok(n);
    }
    let s = a["artikel_no"].as_str().ok_or_else(|| anyhow!("artikel_no (integer or \"AD-123\") required"))?;
    s.trim()
        .trim_start_matches("AD-")
        .trim_start_matches("ad-")
        .parse::<i64>()
        .map_err(|_| anyhow!("artikel_no must be a number or \"AD-<number>\", not '{s}'"))
}

fn opt_str(a: &Value, k: &str) -> Option<String> {
    a[k].as_str().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
}

pub fn tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "lab_generate",
            writer: true,
            def: || {
                json!({"name": "lab_generate",
                     "description": "Queue one Image Lab job (FLUX 3 Image Klein on the local GPU via ComfyUI) for a product: tool 'freisteller' = cut-out (product on pure white), 'bearbeiten' = apply the given prompt to the picture, 'umfaerben' = recolour one region (target) to hex/value. Asynchronous: returns a run_id at once; a run takes 1-3 min (local model unload + engine start). Never mutates product images — use lab_apply / lab_new_product afterwards. Agents running ON the local chat model must not poll lab_run in a loop (each run unloads the local model).",
                     "inputSchema": {"type": "object",
                        "properties": {
                            "artikel_no": {"anyOf": [{"type": "integer"}, {"type": "string"}], "description": "Artikel-Nr. of the product: 1737 or \"AD-1737\""},
                            "tool": {"type": "string", "enum": ["freisteller", "bearbeiten", "umfaerben"]},
                            "image": {"type": "integer", "description": "Which product image is the source (0 = cover, default 0)"},
                            "prompt": {"type": "string", "description": "tool=bearbeiten: what to change, in the model's words"},
                            "target": {"type": "string", "description": "tool=umfaerben: which region to recolour, e.g. \"the desk top\""},
                            "value": {"type": "string", "description": "tool=umfaerben: the colour as a word (optional; hex is used when absent)"},
                            "extra": {"type": "string", "description": "tool=umfaerben: extra instruction appended verbatim to the recolor prompt"},
                            "hex": {"type": "string", "description": "tool=umfaerben: swatch as #rrggbb, e.g. #8a9a5b"},
                            "seed": {"type": "integer", "description": "reproducible output; a random one is picked when absent"},
                            "steps": {"type": "integer", "description": "1-60, default 16"},
                            "bbox": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4,
                                     "description": "optional region [top, left, bottom, right] on a 0-1000 grid of the picture; bearbeiten/umfaerben act there (colour with hex never changes pixels outside it)"},
                            "no_wheels": {"type": "boolean", "description": "tool=freisteller: the product has no wheels of its own — every caster under it belongs to a hidden transport dolly and is removed (default false: built-in casters stay)"},
                            "mirror_clean": {"type": "boolean", "description": "tool=freisteller: mirrors / mirrored glass on the product reflect an empty white-grey studio instead of the photo shoot (camera, tripod, lights); tint and frame stay (default false)"},
                            "from_run": {"type": "integer", "description": "Nachbessern: a finished run_id of the same product whose OUTPUT is the source (instead of image). With bbox, only the box is re-rendered — every pixel outside it stays exactly as in that run. tool freisteller + bbox: the box marks where the cut-out failed; prompt = optional note on what is wrong there"}},
                        "required": ["artikel_no", "tool"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                if !runs::worker_alive(c.db)? {
                    return Err(worker_down());
                }
                let tool = a["tool"].as_str().ok_or_else(|| anyhow!("tool (freisteller | bearbeiten | umfaerben) required"))?;
                let req = NewRun {
                    artikel_no: art_arg(a)?,
                    tool: tool.to_string(),
                    image: a["image"].as_i64().unwrap_or(0),
                    prompt: opt_str(a, "prompt"),
                    target: opt_str(a, "target"),
                    value: opt_str(a, "value"),
                    extra: opt_str(a, "extra"),
                    hex: opt_str(a, "hex"),
                    steps: a["steps"].as_u64().map(|s| s as u32),
                    seed: a["seed"].as_u64(),
                    bbox: a["bbox"].as_array().map(|v| v.iter().filter_map(Value::as_i64).collect()),
                    upload_sha: None, // an HTTP upload picks this; the MCP tool only knows product images
                    from_run: a["from_run"].as_i64(),
                    group: None,
                    no_wheels: a["no_wheels"].as_bool().unwrap_or(false),
                    mirror_clean: a["mirror_clean"].as_bool().unwrap_or(false),
                    directions: a["directions"].as_i64(),
                    target_px: a["target_px"].as_i64(),
                    post: opt_str(a, "post"),
                    app: None,
                };
                let (run_id, queue_position) = runs::enqueue(c.db, &req, c.actor)?;
                Ok(json!({"run_id": run_id, "queue_position": queue_position,
                          "note": "asynchron: lab_run {run_id} zeigt Status; ein Lauf dauert 1–3 min"}))
            },
        },
        McpTool {
            name: "lab_run",
            writer: false,
            def: || {
                json!({"name": "lab_run",
                     "description": "One Image Lab run by run_id: status (pending/running/done/error/cancelled), phase, error, and output_path once done. Read it once after the run should be over — do not poll in a loop (each generation competes with the local chat model for the GPU).",
                     "inputSchema": {"type": "object", "properties": {"run_id": {"type": "integer"}}, "required": ["run_id"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let id = a["run_id"].as_i64().ok_or_else(|| anyhow!("run_id (integer) required"))?;
                let mut run = runs::get_run(c.db, id)?;
                if run["status"] == "done" {
                    let p = run["output_path"].as_str().map(|s| s.to_string()).unwrap_or_else(|| runs::output_path(c.data, id).display().to_string());
                    run["output_path"] = json!(p);
                }
                Ok(run)
            },
        },
        McpTool {
            name: "lab_runs",
            writer: false,
            def: || {
                json!({"name": "lab_runs",
                     "description": "The last 20 Image Lab runs (newest first), optionally only one product's by artikel_no.",
                     "inputSchema": {"type": "object", "properties": {"artikel_no": {"anyOf": [{"type": "integer"}, {"type": "string"}]}}}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let art = if a.get("artikel_no").is_some() { Some(art_arg(a)?) } else { None };
                Ok(json!({"runs": runs::list_runs(c.db, art, 20)?}))
            },
        },
        McpTool {
            name: "lab_apply",
            writer: true,
            def: || {
                json!({"name": "lab_apply",
                     "description": "Attach a finished Image Lab output to its product as a new image (stored as JPEG, alpha flattened on white): as='replace' REPLACES the product image the run was made from in place (same position; the old file stays in the store and Undo restores it; refused when the source was an upload that is no product image), as='cover' replaces image 1 the same way, as='append' adds it last. No image row is deleted. One undo batch; returns {batch, product_id, file}. Läuft nur bei Läufen mit Produkt als Gegenstand — ein Upload-Lauf antwortet mit dem Hinweis auf die Ausgabedatei (Download).",
                     "inputSchema": {"type": "object",
                        "properties": {"run_id": {"type": "integer"}, "as": {"type": "string", "enum": ["replace", "cover", "append"]}},
                        "required": ["run_id", "as"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let id = a["run_id"].as_i64().ok_or_else(|| anyhow!("run_id (integer) required"))?;
                let as_ = a["as"].as_str().ok_or_else(|| anyhow!("as (replace | cover | append) required"))?;
                runs::apply(c.db, c.data, id, as_, c.actor)
            },
        },
        McpTool {
            name: "lab_new_product",
            writer: true,
            def: || {
                json!({"name": "lab_new_product",
                     "description": "Create a colour-variant product from a finished Image Lab run: a new AD number, the output picture as its cover, and the parent's design fields copied (category, style, material, dimensions, weight, designer, manufacturer, origin, state, kind, description, extra_info, price, uvp, compare_price). Deliberately NOT copied: EK, Bestand, Shop/location, Progress, upload dates, Color, EN/SEO texts, Label, reserved, Notion/Shopify links. One undo batch. Läuft nur bei Läufen mit Produkt als Gegenstand — ein Upload-Lauf antwortet mit dem Hinweis auf die Ausgabedatei (Download).",
                     "inputSchema": {"type": "object",
                        "properties": {"run_id": {"type": "integer"},
                                       "name": {"type": "string", "description": "optional; default \"<parent> – Farbvariante <hex>\""}},
                        "required": ["run_id"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let id = a["run_id"].as_i64().ok_or_else(|| anyhow!("run_id (integer) required"))?;
                runs::new_product(c.db, c.data, id, opt_str(a, "name").as_deref(), c.actor)
            },
        },
    ]
}
