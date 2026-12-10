-- modlab module, migration 001: the experiments' key-value store — the ONLY table modlab ever has
-- (containment rule 2). One namespace per experiment slug; `value` is JSON text (≤ 1 MiB). A slug whose
-- experiment folder is gone is an orphan: the #modlab page lists it with a Delete button.
CREATE TABLE modlab_kv (
  slug TEXT NOT NULL,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
  PRIMARY KEY (slug, key)
) WITHOUT ROWID;
