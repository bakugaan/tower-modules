-- lab migration 005: a place for a run's produced OUTPUTS beyond the single output_path. A Process tool
-- (e.g. `factorize`, a headless Blender run) writes several files per run — one frame per direction, a
-- preview and a sprite sheet — while a Graph run has exactly one picture. Append-only: the existing
-- output_path column stays the primary result (the cockpit's /view/{id} and every reader keep using it);
-- this column carries the extra list as JSON ({frames: [..], sheet: "sheet.png" | null}), NULL for the
-- single-picture Graph runs and for every row that exists today.
ALTER TABLE lab_runs ADD COLUMN outputs_json TEXT;
