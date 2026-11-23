-- lab migration 002: soft delete of runs, so "Löschen" can be undone (Cmd/Ctrl+Z, 0.9.1).
-- A deleted run is hidden from every list; its output folder stays until it is purged
-- (runs deleted more than 7 days ago are purged on the next delete).
ALTER TABLE lab_runs ADD COLUMN deleted_at TEXT;
