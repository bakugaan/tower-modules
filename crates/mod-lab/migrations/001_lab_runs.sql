-- lab (Image Lab) module, migration 001. Recorded as _migrations('lab', '001_lab_runs'); runs once at server start.
-- One row per image-generation request: the HTTP route / MCP tool enqueues it, the background worker
-- (chunk 2) picks it up, talks to ComfyUI and fills status/phase/error/output_path.
CREATE TABLE lab_runs (
  run_id INTEGER PRIMARY KEY,
  artikel_no INTEGER NOT NULL,          -- the AD number the human sees (stable across undo)
  product_id INTEGER NOT NULL,
  mode TEXT NOT NULL,                   -- nobg | edit | color
  params_json TEXT NOT NULL DEFAULT '{}', -- resolved prompt, hex, steps, seed, source image position
  source_sha TEXT NOT NULL,             -- files.sha256 of the input picture
  comfy_prompt_id TEXT,                 -- the ComfyUI queue prompt this run was submitted as
  status TEXT NOT NULL DEFAULT 'pending', -- pending | running | done | error | cancelled
  phase TEXT,                           -- German, shown in the cockpit
  error TEXT,
  output_path TEXT,                     -- <data>/lab/runs/<run_id>/out.png
  actor TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  started_at TEXT,
  finished_at TEXT
);
CREATE INDEX ix_lab_runs_status ON lab_runs(status);
CREATE INDEX ix_lab_runs_artikel ON lab_runs(artikel_no);

-- module scratch: heartbeat_at of the lab worker (the MCP tools refuse to queue when it is stale).
CREATE TABLE lab_state (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
