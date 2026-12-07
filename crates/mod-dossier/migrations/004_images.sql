-- mod-dossier 004 (ADR 0040 amendment, 2026-12-07): a dossier gets the products' image strip (kernel `image_table`,
-- same shape as zwerk's product_images). Illustrative pictures live here and the first one is the cover; documents
-- (passport scans, PDFs, …) stay in the kernel `documents` strip.
CREATE TABLE dossier_images (
  id INTEGER PRIMARY KEY,
  dossier_id INTEGER NOT NULL REFERENCES dossier(id),
  file_id INTEGER NOT NULL REFERENCES files(id),
  position INTEGER NOT NULL DEFAULT 0,
  alt TEXT,
  notion_block_id TEXT UNIQUE,
  created_at TEXT NOT NULL DEFAULT ''
);
CREATE INDEX dossier_images_dossier ON dossier_images(dossier_id, position);

