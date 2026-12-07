-- mod-dossier 004b (ADR 0040 amendment, 2026-12-07), run once after the kernel baseline (it reads the kernel's
-- `documents`, which a fresh DB only has after the module migrations): keep today's gallery — the cover so far (the
-- first decodable image document) becomes the dossier's first image. The document itself stays in the documents strip.
INSERT INTO dossier_images (dossier_id, file_id, position, created_at)
SELECT row_id, file_id, 0, strftime('%Y-%m-%dT%H:%M:%S', 'now') FROM (
  SELECT d.row_id, d.file_id, ROW_NUMBER() OVER (PARTITION BY d.row_id ORDER BY d.position, d.id) AS n
  FROM documents d JOIN files f ON f.id = d.file_id
  WHERE d.entity = 'dossier' AND d.deleted_at IS NULL AND lower(f.ext) IN ('jpg', 'jpeg', 'png', 'webp') AND f.width IS NOT NULL
) WHERE n = 1;
