#!/usr/bin/env python3
"""Factorize rig -- headless Blender renderer that turns a 3D model into
Factorio-style directional sprites.

Reimplementation of the six constants of AshenHermit/blender-factorio-utils
(master, 2024-05, operators/setup_rendering.py + setup_environment.py); the
addon itself is NOT used or depended on.

Invoke:
  blender --background --factory-startup --python rig.py -- --job <job.json>

job.json:
  model      : absolute path to the input model (.glb .gltf .obj .stl .fbx)
  out        : absolute output directory (created)
  directions : 1 or 8
  seed       : integer
  target_px  : output sprite size in pixels, default 256
  post       : "off" (default) or "palette"
  sheet      : true/false -- also write a sprite sheet
  samples    : optional render samples, default 64

Rig constants:
  camera  : ORTHO, ortho_scale 8.0, location (0,-60,60), rotation (45,0,0)
  render  : film_transparent True, 256x256 @100%
  sun     : rotation (45,0,225), energy 10, PARENTED to the object rotator
  catcher : a shadow-catcher plane supplies the drop shadow
  dirs    : rotate the rotator parent, one frame per direction (8 = 45 steps)

Last stdout line is one JSON object; on failure {"ok": false, ...} + exit 1.
"""

import sys
import os
import math
import json
import shutil

import numpy as np
import bpy
from mathutils import Vector

RENDER_PX = 256          # the rig renders at this size (constant)
ORTHO_SCALE = 8.0        # camera constant
FIT_LIMIT = 0.9 * (ORTHO_SCALE / 2.0)   # usable half-extent in the frame
U_AXIS = Vector((0.0, math.cos(math.radians(45)), math.sin(math.radians(45))))


def fail(msg):
    print(json.dumps({"ok": False, "error": str(msg)}))
    sys.stdout.flush()
    sys.exit(1)


def progress(stage):
    """One heartbeat line on stdout: the worker turns it into the run's phase (worker.rs
    `progress_phase`) and uses it to notice a stop. Must be flushed — stdout is a pipe, so it is
    block-buffered and an unflushed line would only arrive at the end of the run."""
    print("LABPROGRESS %s" % stage, flush=True)


def parse_job_path():
    argv = sys.argv
    args = argv[argv.index("--") + 1:] if "--" in argv else []
    job = None
    i = 0
    while i < len(args):
        if args[i] == "--job" and i + 1 < len(args):
            job = args[i + 1]
            i += 2
        else:
            i += 1
    if not job:
        fail("missing --job <job.json>")
    if not os.path.isfile(job):
        fail("job file not found: %s" % job)
    return job


def clear_scene():
    for o in list(bpy.data.objects):
        bpy.data.objects.remove(o, do_unlink=True)


def import_model(path):
    names_before = {o.name for o in bpy.data.objects}
    ext = os.path.splitext(path)[1].lower()
    if ext in (".glb", ".gltf"):
        bpy.ops.import_scene.gltf(filepath=path)
    elif ext == ".obj":
        bpy.ops.wm.obj_import(filepath=path)
    elif ext == ".stl":
        bpy.ops.wm.stl_import(filepath=path)
    elif ext == ".fbx":
        bpy.ops.import_scene.fbx(filepath=path)
    else:
        raise RuntimeError("unsupported model format: %s" % ext)
    imported = [o for o in bpy.data.objects if o.name not in names_before]
    if not imported:
        raise RuntimeError("import produced no objects: %s" % path)
    return imported


def world_bbox(objs):
    lo = Vector((1e30, 1e30, 1e30))
    hi = Vector((-1e30, -1e30, -1e30))
    found = False
    for o in objs:
        if o.type != "MESH":
            continue
        for c in o.bound_box:
            p = o.matrix_world @ Vector(c)
            lo.x, lo.y, lo.z = min(lo.x, p.x), min(lo.y, p.y), min(lo.z, p.z)
            hi.x, hi.y, hi.z = max(hi.x, p.x), max(hi.y, p.y), max(hi.z, p.z)
            found = True
    if not found:
        raise RuntimeError("no mesh geometry to normalize")
    return lo, hi


def new_empty(name, scene):
    e = bpy.data.objects.new(name, None)
    e.empty_display_size = 2.0
    scene.collection.objects.link(e)
    return e


def build_rig(imported):
    scene = bpy.context.scene

    # --- rotator (rotation only) -> model holder (normalization) + sun ------
    rotator = new_empty("Rotator", scene)
    holder = new_empty("ModelHolder", scene)
    holder.parent = rotator
    holder.matrix_parent_inverse = rotator.matrix_world.inverted()

    imported_names = {o.name for o in imported}
    roots = [o for o in imported if o.parent is None or o.parent.name not in imported_names]
    for o in roots:
        o.parent = holder
        o.matrix_parent_inverse = holder.matrix_world.inverted()

    # --- normalize: center bbox at origin, uniform scale to fit the frame ---
    lo, hi = world_bbox(imported)
    center = (lo + hi) * 0.5
    half = (hi - lo) * 0.5
    r_h = math.hypot(half.x, half.y)            # horizontal radius (rotation-safe)
    zmax = half.z
    s = 1.0
    if r_h > 1e-9:
        s = min(s, FIT_LIMIT / r_h)
    up_r = math.sqrt(0.5) * (r_h + zmax)
    if up_r > 1e-9:
        s = min(s, FIT_LIMIT / up_r)
    holder.scale = (s, s, s)
    holder.location = (-s * center.x, -s * center.y, -s * center.z)
    base_z = -s * zmax
    bpy.context.view_layer.update()

    # --- camera (constant) --------------------------------------------------
    cam_data = bpy.data.cameras.new("FactorizeCam")
    cam_data.type = "ORTHO"
    cam_data.ortho_scale = ORTHO_SCALE
    cam = bpy.data.objects.new("Camera", cam_data)
    scene.collection.objects.link(cam)
    cam.location = (0.0, -60.0, 60.0)
    cam.rotation_euler = (math.radians(45), 0.0, 0.0)
    scene.camera = cam

    # --- sun (constant), parented to the rotator ---------------------------
    sun_data = bpy.data.lights.new("Sun", "SUN")
    sun_data.energy = 10.0
    sun = bpy.data.objects.new("Sun", sun_data)
    scene.collection.objects.link(sun)
    sun.parent = rotator
    sun.matrix_parent_inverse = rotator.matrix_world.inverted()
    sun.rotation_euler = (math.radians(45), 0.0, math.radians(225))
    bpy.context.view_layer.update()

    # --- shadow catcher -----------------------------------------------------
    bpy.ops.mesh.primitive_plane_add(size=400.0, location=(0.0, 0.0, base_z))
    catcher = bpy.context.active_object
    catcher.name = "ShadowCatcher"
    catcher.is_shadow_catcher = True
    mat = bpy.data.materials.new("CatcherMat")
    mat.use_nodes = True
    catcher.data.materials.append(mat)

    return rotator


def configure_render(seed, samples):
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = int(samples)
    scene.cycles.seed = int(seed) % (2 ** 31)
    scene.cycles.use_adaptive_sampling = False
    scene.cycles.use_denoising = False
    scene.render.film_transparent = True
    scene.render.resolution_x = RENDER_PX
    scene.render.resolution_y = RENDER_PX
    scene.render.resolution_percentage = 100
    # Single thread -> byte-identical output between runs (Cycles CPU sample
    # accumulation is order-sensitive across worker threads).
    scene.render.threads_mode = "FIXED"
    scene.render.threads = 1
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"
    scene.view_settings.view_transform = "Standard"
    scene.view_settings.look = "None"
    # Strip all written metadata (date/time/text/Exif) so identical renders
    # produce byte-identical PNGs.
    scene.render.use_stamp = False
    for attr in (
        "use_stamp_date", "use_stamp_time", "use_stamp_render_time",
        "use_stamp_frame", "use_stamp_frame_range", "use_stamp_scene",
        "use_stamp_camera", "use_stamp_lens", "use_stamp_filename",
        "use_stamp_marker", "use_stamp_sequencer_strip", "use_stamp_note",
        "use_stamp_memory", "use_stamp_hostname",
    ):
        if hasattr(scene.render, attr):
            setattr(scene.render, attr, False)


def load_rgba(path):
    img = bpy.data.images.load(path)
    w, h = img.size
    px = np.array(img.pixels[:], dtype=np.float32).reshape(h, w, 4)
    bpy.data.images.remove(img)
    return px


def save_rgba(px, path):
    h, w = px.shape[0], px.shape[1]
    img = bpy.data.images.new("tmp_out", width=w, height=h, alpha=True)
    img.pixels = px.reshape(-1).tolist()
    img.filepath_raw = path
    img.file_format = "PNG"
    img.save()
    bpy.data.images.remove(img)


def downscale(path, target):
    """Render is RENDER_PX; bring a frame to target keeping alpha."""
    if int(target) == RENDER_PX:
        return
    img = bpy.data.images.load(path)
    img.scale(int(target), int(target))
    img.filepath_raw = path
    img.file_format = "PNG"
    img.save()
    bpy.data.images.remove(img)


def post_palette(path):
    """Factorio-style hand-painted look: posterize + dark alpha outline."""
    px = load_rgba(path)
    alpha = px[..., 3]
    rgb = px[..., :3]
    levels = 6.0
    rgb = np.round(rgb * levels) / levels
    solid = alpha > 0.5
    nb = np.zeros_like(alpha)
    for dy, dx in ((1, 0), (-1, 0), (0, 1), (0, -1)):
        nb = np.maximum(nb, np.roll(np.roll(alpha, dy, 0), dx, 1))
    edge = solid & (nb <= 0.5)
    rgb[edge] = rgb[edge] * 0.25
    px[..., :3] = rgb
    save_rgba(px, path)


def grid_dims(n):
    best = (1, n)
    for c in range(1, int(math.sqrt(n)) + 1):
        if n % c == 0:
            best = (n // c, c)   # (cols, rows), cols >= rows
    return best


def build_sheet(frame_paths, out_path):
    n = len(frame_paths)
    cols, rows = grid_dims(n)
    size = load_rgba(frame_paths[0]).shape[0]
    canvas = np.zeros((rows * size, cols * size, 4), dtype=np.float32)
    for idx, fp in enumerate(frame_paths):
        tile = load_rgba(fp)
        r = idx // cols       # grid row from top
        c = idx % cols
        rr = (rows - 1 - r)   # bpy pixels are bottom-up
        canvas[rr * size:(rr + 1) * size, c * size:(c + 1) * size] = tile
    save_rgba(canvas, out_path)
    return cols, rows


def main():
    job_path = parse_job_path()
    with open(job_path) as fh:
        job = json.load(fh)

    model = job["model"]
    out = job["out"]
    directions = int(job.get("directions", 8))
    seed = int(job.get("seed", 0))
    target_px = int(job.get("target_px", 256))
    post = str(job.get("post", "off")).lower()
    sheet = bool(job.get("sheet", False))
    samples = int(job.get("samples", 64))

    if directions not in (1, 8):
        fail("directions must be 1 or 8, got %r" % (directions,))
    if post not in ("off", "palette"):
        fail("post must be 'off' or 'palette', got %r" % (post,))
    if not os.path.isfile(model):
        fail("model not found: %s" % model)

    os.makedirs(out, exist_ok=True)

    clear_scene()
    progress("import")
    imported = import_model(model)
    progress("fit")
    rotator = build_rig(imported)
    configure_render(seed, samples)

    frame_names = []
    frame_paths = []
    for i in range(directions):
        progress("render %d %d" % (i + 1, directions))
        angle = (2.0 * math.pi) * i / directions
        rotator.rotation_euler = (0.0, 0.0, angle)
        bpy.context.view_layer.update()
        name = "frame_%d.png" % i
        path = os.path.join(out, name)
        bpy.context.scene.render.filepath = path
        bpy.ops.render.render(write_still=True)
        downscale(path, target_px)
        if post == "palette":
            post_palette(path)
        frame_names.append(name)
        frame_paths.append(path)

    preview = os.path.join(out, "preview.png")
    shutil.copyfile(frame_paths[0], preview)

    sheet_name = None
    if sheet:
        sheet_name = "sheet.png"
        build_sheet(frame_paths, os.path.join(out, sheet_name))

    print(json.dumps({
        "ok": True,
        "frames": frame_names,
        "sheet": sheet_name,
        "preview": "preview.png",
    }))
    sys.stdout.flush()


try:
    main()
except SystemExit:
    raise
except Exception as exc:  # noqa: BLE001
    import traceback
    traceback.print_exc()
    fail(exc)
