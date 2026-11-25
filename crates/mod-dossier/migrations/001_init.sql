-- mod-dossier 001 (ADR 0027): one master-data page per entity.
-- `dossier` = the entity (person, company, brand, place, device, account, other); documents and images hang off it
-- through the kernel `documents` table (entity = 'dossier'), so no own link table.
-- `dossier_key` = the fixed key vocabulary (a fact can only use a key from here).
-- `dossier_fact` = one dated value of one key on one dossier; valid_to empty = current. History, never deletion.
-- Standard entity columns (id/version/created_at/updated_at/deleted_at/note_md) so the kernel write door works;
-- every NOT NULL column has a DEFAULT (the kernel inserts (created_at, updated_at) first, then runs the hooks).
CREATE TABLE dossier (
  id INTEGER PRIMARY KEY,
  version INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  deleted_at TEXT,
  note_md TEXT NOT NULL DEFAULT '',
  name TEXT NOT NULL DEFAULT '',
  slug TEXT UNIQUE,
  kind TEXT,
  parent_row INTEGER REFERENCES dossier(id)
);
CREATE INDEX ix_dossier_parent ON dossier(parent_row);

CREATE TABLE dossier_key (
  id INTEGER PRIMARY KEY,
  version INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  deleted_at TEXT,
  note_md TEXT NOT NULL DEFAULT '',
  key TEXT UNIQUE,
  label TEXT,
  section TEXT,
  kind TEXT,
  multi INTEGER NOT NULL DEFAULT 0,
  sort REAL
);

CREATE TABLE dossier_fact (
  id INTEGER PRIMARY KEY,
  version INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  deleted_at TEXT,
  note_md TEXT NOT NULL DEFAULT '',
  value TEXT NOT NULL DEFAULT '',
  dossier_row INTEGER REFERENCES dossier(id),
  key_row INTEGER REFERENCES dossier_key(id),
  valid_from TEXT,
  valid_to TEXT,
  source TEXT,
  verified TEXT,
  document INTEGER
);
CREATE INDEX ix_dossier_fact_current ON dossier_fact(dossier_row, key_row, valid_to);
