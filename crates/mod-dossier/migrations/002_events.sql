-- mod-dossier 002 (ADR 0031): dated context on a dossier. Body = note_md. Every NOT NULL column has a DEFAULT
-- (the kernel inserts (created_at, updated_at) first, then runs the hooks).
CREATE TABLE dossier_event (
  id INTEGER PRIMARY KEY,
  version INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  deleted_at TEXT,
  note_md TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL DEFAULT '',
  dossier_row INTEGER REFERENCES dossier(id),
  at TEXT,
  type TEXT,
  source TEXT,
  ref TEXT
);
CREATE INDEX ix_dossier_event_row ON dossier_event(dossier_row, at);
