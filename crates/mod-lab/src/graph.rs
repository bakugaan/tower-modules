//! The ComfyUI graph builder — FLUX 3 Image Klein (since 0.8.0; replaced Qwen-Image 2.1).
//!
//! Ported from Comfy's own template `image_flux3_klein_distilled_image_edit.json` (comfyui workflow
//! templates, shipped with the venv) and proved on AD-1694 on 2026-11-13 (scratch test kept in the vault:
//! `_assets/2026-11-13_flux3-klein-test/klein_test.py`). Golden JSON in `tests/golden/klein_*.json`.
//!
//! Model set (`~/models/flux3-klein`, wired via ComfyUI `extra_model_paths.yaml`): distilled Klein DiT
//! bf16 11.1 GB · Qwen3-VL-4B text encoder bf16 8.9 GB · Qwen3.5-9B prompt upsampler int8 9.8 GB ·
//! FLUX 2 VAE 0.3 GB. Peak 15.8 GB VRAM on the 5070 Ti, ~31 GB RSS. Distilled = 16 steps, cfg 1.
//!
//! Two prompt paths:
//! * **upsampled** (freisteller, bearbeiten, colour by name): the user's short request goes to the prompt upsampler
//!   together with the photo; it writes the full scene caption Klein was trained on (BFL: "a short
//!   prompt sent as typed gives generic output"). System prompt = BFL's `i2i`, verbatim.
//! * **verbatim** (colour with hex): our own full caption tells Klein to paint the region flat magenta;
//!   the upsampler would paraphrase that instruction away, so it is off. TriebwerkMagentaRecolor then
//!   recolours the ORIGINAL pixels in Lab space — exact hue, grain kept.
//!
//! A box (`[top, left, bottom, right]`, 0–1000 grid of the source) is appended to the prompt as BFL's
//! layout table; Klein treats it as guidance only, so the recolor node also clips its mask to it (hard).

use serde_json::{Value, json};

pub const DIT: &str = "flux3-image-klein-bf16.safetensors";
pub const CLIP: &str = "qwen3vl_4b_bf16.safetensors";
pub const UPSAMPLER: &str = "qwen3.5_9b_flux3_prompt_upsampler_int8_convrot.safetensors";
pub const VAE: &str = "flux2-vae.safetensors";

/// Distilled Klein: BFL's default sampling.
pub const DEFAULT_STEPS: u32 = 16;

/// Reference image size fed to Klein (megapixels). 1.0 measured at 15.8 GB peak on the 16 GB card.
pub const REF_MEGAPIXELS: f64 = 1.0;

/// SaveImage prefix: keeps zwerk's outputs apart from other ComfyUI users.
pub const FILENAME_PREFIX: &str = "zwerk_lab";

/// Freisteller: product onto pure white. The FLUX 2 VAE is RGB-only (no alpha); a JPG on white is the
/// deliverable (Philip, 2026-11-13). Goes through the upsampler like any edit.
pub const BG_PROMPT: &str = concat!(
    "Remove the background completely and place the product on a pure, flat, seamless white background ",
    "(#FFFFFF). Everything that is not part of the product counts as background and is removed too, ",
    "especially any transport or studio aid it stands on or leans against: moving dollies, rolling boards ",
    "with their casters, wooden blocks, blankets, straps, stands. Wheels or casters that are built into the ",
    "product itself stay. Where such an aid hid part of the product (feet, legs, plinth, lower edge), ",
    "continue that part plainly in the product's own material and style. ",
    "Keep the product itself exactly as it is: shape, proportions, colours, materials, grain and ",
    "every detail unchanged. Keep the framing exactly: the product stays at the same position and size in the \
     frame; do not move, re-center, rescale or crop it. No shadow, no floor, no floor reflection.",
);

/// Freisteller for a product WITHOUT wheels (0.8.15, checkbox „Rollen gehören nicht zum Produkt“): a dolly
/// hidden under the plinth shows only its casters, which BG_PROMPT's "built-in casters stay" kept (AD-1737
/// runs 45/47/48). Here every wheel is declared part of the hidden aid.
pub const BG_PROMPT_NO_WHEELS: &str = concat!(
    "Remove the background completely and place the product on a pure, flat, seamless white background ",
    "(#FFFFFF). This product has NO wheels or casters of its own: every wheel, caster or roller visible under ",
    "or beside it belongs to a transport dolly or rolling board hidden beneath it, and is removed together with ",
    "that board, as is every other aid it stands on (blocks, blankets, straps, stands). The product's base, ",
    "plinth or feet then end in a clean, straight lower edge in the product's own material and style, standing ",
    "directly on the white; continue any part the aid hid plainly. ",
    "Keep the product itself exactly as it is: shape, proportions, colours, materials, grain and ",
    "every detail unchanged. Keep the framing exactly: the product stays at the same position and size in the \
     frame; do not move, re-center, rescale or crop it. No wheels, no casters, no shadow, no floor, no floor reflection.",
);

/// Freisteller option „Spiegel neutralisieren" (0.8.16): mirror glass on the product shows the photo studio
/// (camera, tripod, lights, room). Only run 45 of AD-1737 (seed luck on "no reflection") came out clean; this
/// sentence asks for it explicitly. Appended to BG_PROMPT / BG_PROMPT_NO_WHEELS.
pub const MIRROR_CLAUSE: &str = concat!(
    "Every mirror and mirrored glass surface of the product, including small mirrored niches, drawers, \
     compartments and back panels, keeps its glass, frame and tint, but no longer reflects anything of the photo \
     studio: no people, cameras, tripods, lights, umbrellas, softboxes, quilted moving blankets or padded panels, \
     furniture, walls or room. Those patterns are reflections, not part of the product. Above all, cut out every camera and tripod \
     reflected in any mirror (often a dark silhouette with a lens and thin legs in the middle or lower part of the \
     glass), and every light stand or tripod leg: none of them may remain, not even as a faint shape or dark spot. \
     Render every such mirror \
     as if the product stood alone in an endless, evenly lit white studio: a smooth, soft gradient from white to \
     light grey through the mirror's own tint, with only the product's own parts (shelves, rails, glasses) \
     mirrored in it.",
);

/// The Freisteller prompt for the two checkboxes.
pub fn bg_prompt(no_wheels: bool, mirror_clean: bool) -> String {
    let base = if no_wheels { BG_PROMPT_NO_WHEELS } else { BG_PROMPT };
    if mirror_clean { format!("{base} {MIRROR_CLAUSE}") } else { base.to_string() }
}

/// BFL's upsampler system prompts (`flux-3-image-klein-pup/system_prompts.json`, verbatim).
const SYSTEM_PROMPTS: &str = include_str!("flux3_system_prompts.json");

pub fn i2i_system_prompt() -> String {
    let v: Value = serde_json::from_str(SYSTEM_PROMPTS).expect("flux3_system_prompts.json");
    v["i2i"].as_str().expect("i2i system prompt").to_string()
}

/// Hex colour: Klein only MARKS the region (flat magenta); the recolor node paints the exact hex onto
/// the original pixels. Sent verbatim (no upsampler). `{X}` = what to recolour.
const MARK_TMPL: &str = concat!(
    "Keep the photograph exactly as it is: same framing, perspective, lighting and every object unchanged. ",
    "Paint only {X} in flat, fully opaque pure magenta (#FF00FF), covering all of its surface and nothing ",
    "else; edge bands, side faces, trims, frames, legs, handles, hardware and other materials stay in their ",
    "original colour. Every other pixel stays identical to the source.",
);

/// A box on BFL's 0–1000 grid: `[top, left, bottom, right]`.
pub type Box4 = [u16; 4];

/// The layout table BFL's format expects after the caption; the caption cites the row as `<target_1>`.
fn box_table(b: &Box4) -> String {
    json!([{"id": "target_1", "bbox": b, "desc": "the region to change"}]).to_string()
}

fn with_box(text: String, b: Option<&Box4>) -> String {
    match b {
        Some(b) => format!("{} {}", text.trim_end(), box_table(b)),
        None => text,
    }
}

fn append_extra(mut p: String, extra: &str) -> String {
    let e = extra.trim();
    if !e.is_empty() {
        p.push('\n');
        p.push_str(e);
    }
    p
}

fn cite(x: &str, b: Option<&Box4>) -> String {
    if b.is_some() { format!("{x} <target_1>") } else { x.to_string() }
}

/// Colour with a hex: the verbatim marking caption (+ box table).
pub fn color_prompt(target: &str, extra: &str, b: Option<&Box4>) -> String {
    let x = cite(target.trim(), b);
    with_box(append_extra(MARK_TMPL.replace("{X}", &x), extra), b)
}

/// Colour by name only: a short request for the upsampler; Klein recolours itself (approximate shade).
pub fn color_prompt_direct(target: &str, value: &str, extra: &str, b: Option<&Box4>) -> String {
    let x = cite(target.trim(), b);
    let p = format!(
        "Change the colour of {x} to {y}. Keep its material, grain, texture, shading and reflections; only its \
         colour changes. Its edge bands, side faces, trims, frames, legs, handles, hardware and other materials \
         keep their original colour.",
        y = value.trim()
    );
    with_box(append_extra(p, extra), b)
}

/// Nachbessern a Freisteller: the background instruction, the spot that still shows background (box)
/// and the user's note on what is wrong there (+ box table). Upsampled like any Freisteller.
pub fn nobg_fix_prompt(note: &str, b: Option<&Box4>) -> String {
    let note = note.trim().trim_end_matches('.');
    // The note is THE instruction for the box (BG_PROMPT's "keep the product unchanged" made Klein keep
    // a dolly flush under the product, 2026-11-13); "keep unchanged" applies only outside the box.
    let (p, desc) = if note.is_empty() {
        ("In the region <target_1> the background was not removed completely: make every remaining trace of the old \
          background there pure white (#FFFFFF), seamless with the white around it, and keep the product's edge clean. \
          Outside <target_1> keep the picture exactly as it is.".to_string(),
         "leftover background to turn white".to_string())
    } else {
        (format!("Edit only the region <target_1>: {note}. Whatever is removed there becomes pure white background \
                  (#FFFFFF), flat and seamless with the white around it; no shadow, no floor. Outside <target_1> keep \
                  the picture exactly as it is, at the same position and size in the frame."),
         note.chars().take(120).collect())
    };
    match b {
        Some(b) => format!("{p} {}", json!([{"id": "target_1", "bbox": b, "desc": desc}])),
        None => p,
    }
}

/// Edit: the user's request (+ box table); the upsampler expands it.
pub fn edit_prompt(prompt: &str, b: Option<&Box4>) -> String {
    let p = prompt.trim().to_string();
    match b {
        // the request may not cite the box itself: name it once so the table row is tied to the words
        Some(_) if !p.contains("<target_1>") => with_box(format!("{p} The edit applies to the region <target_1>."), b),
        _ => with_box(p, b),
    }
}

/// One job's graph inputs.
pub struct Job<'a> {
    pub tool: &'a str,
    /// Final prompt as stored in the run (`params.prompt`).
    pub prompt: &'a str,
    pub steps: u32,
    pub seed: u64,
    /// ComfyUI's name of the uploaded source image.
    pub upload_name: &'a str,
    /// Colour mode with a hex → magenta mark + recolor node, upsampler off.
    pub hex: Option<&'a str>,
    /// Hard clip for the recolor mask (the same box as in the prompt).
    pub bbox: Option<&'a Box4>,
}

/// Build a ComfyUI API-format graph. Every tool edits the one reference picture (node 9); the output
/// latent is the reference's own size (ReferenceMultiLatent's third output), so nothing shifts.
pub fn build_graph(j: &Job) -> Value {
    let mut wf = json!({
        "1": {"class_type": "UNETLoader", "inputs": {"unet_name": DIT, "weight_dtype": "default"}},
        "2": {"class_type": "CLIPLoader", "inputs": {"clip_name": CLIP, "type": "flux3", "device": "default"}},
        "3": {"class_type": "VAELoader", "inputs": {"vae_name": VAE}},
        "9": {"class_type": "LoadImage", "inputs": {"image": j.upload_name}},
        "4": {"class_type": "CLIPTextEncode", "inputs": {"clip": ["2", 0], "text": j.prompt}},
        // distilled Klein has no guidance: the negative is the zeroed positive (template node 32)
        "5": {"class_type": "ConditioningZeroOut", "inputs": {"conditioning": ["4", 0]}},
        // DynamicCombo + Autogrow inputs are flattened to DOTTED keys by ComfyUI (finalize_prefix):
        // "resolution.megapixels", "images.image0". A nested object is silently ignored (the Qwen
        // graph learnt that the hard way on 2026-09-23: the picture was dropped without an error).
        "6": {"class_type": "ReferenceMultiLatent",
              "inputs": {"positive": ["4", 0], "negative": ["5", 0], "vae": ["3", 0],
                         "resolution": "resize", "resolution.megapixels": REF_MEGAPIXELS,
                         "images.image0": ["9", 0]}},
        "7": {"class_type": "KSampler",
              "inputs": {"model": ["1", 0], "positive": ["6", 0], "negative": ["6", 1], "latent_image": ["6", 2],
                         "seed": j.seed, "steps": j.steps, "cfg": 1.0, "sampler_name": "euler",
                         "scheduler": "simple", "denoise": 1.0}},
        "8": {"class_type": "VAEDecode", "inputs": {"samples": ["7", 0], "vae": ["3", 0]}},
        "10": {"class_type": "SaveImage", "inputs": {"images": ["8", 0], "filename_prefix": FILENAME_PREFIX}},
    });
    // Hex recolour: the `umfaerben` tool with a hex marks the region magenta (this node paints the
    // exact hex onto the ORIGINAL pixels afterwards); any other tool goes through the upsampler.
    if j.hex.is_some() && crate::tools::resolve(j.tool).map(|t| t.id) == Some("umfaerben") {
        // Klein marks the region magenta; this node masks it and recolours the ORIGINAL photo (node 9)
        // in Lab. Colour gate off, soft colour match on (Philip, 2026-10-06). `box` clips the mask.
        let mut inputs = json!({"original": ["9", 0], "marked": ["8", 0], "hex": j.hex.unwrap_or("#808080"),
                                "strength": 1.0, "gate_tolerance": 0.0, "soft_tolerance": 10.0, "edge_grow": 6});
        if let Some(b) = j.bbox {
            inputs["box"] = json!(format!("{},{},{},{}", b[0], b[1], b[2], b[3]));
        }
        wf["12"] = json!({"class_type": "TriebwerkMagentaRecolor", "inputs": inputs});
        wf["10"]["inputs"]["images"] = json!(["12", 0]);
    } else {
        // the upsampler sees the same photo and writes the full caption node 4 encodes. Greedy decoding
        // (top_k 1) as in BFL's template: the same request gives the same caption.
        wf["20"] = json!({"class_type": "CLIPLoader",
                          "inputs": {"clip_name": UPSAMPLER, "type": "flux3", "device": "default"}});
        wf["21"] = json!({"class_type": "TextGenerateV2",
                          "inputs": {"clip": ["20", 0], "prompt": j.prompt, "images.image1": ["9", 0],
                                     "max_length": 3584, "sampling_mode": "on",
                                     "sampling_mode.temperature": 1.0, "sampling_mode.top_k": 1,
                                     "sampling_mode.top_p": 0.95, "sampling_mode.min_p": 0.0,
                                     "sampling_mode.repetition_penalty": 1.05,
                                     "sampling_mode.presence_penalty": 0.0, "sampling_mode.seed": 0,
                                     "thinking": false, "use_default_template": true, "mtp": "off",
                                     "system_prompt": i2i_system_prompt()}});
        wf["4"]["inputs"]["text"] = json!(["21", 0]);
    }
    wf
}
