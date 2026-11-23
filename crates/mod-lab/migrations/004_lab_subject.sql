-- lab migration 004: generalize the run's SUBJECT (ADR 0026 step 2). A run's subject was always a
-- product row; TriebWerk's lab runs on an uploaded file with no product at all. Append-only: the
-- product columns stay (old rows and zwerk keep reading them), the two new columns carry the neutral
-- pair (subject_entity, subject_id) so a run needs no product to exist.
-- subject_entity: which kind of thing the run is about — 'products' (today) or an app-neutral
--                 'upload' for a caller-supplied file. New rows default to 'products'.
-- subject_id:     the subject row's id; for every row that exists today it mirrors product_id (the
--                 backfill below); a product-free run stores 0 (no subject id), mirroring product_id.
ALTER TABLE lab_runs ADD COLUMN subject_entity TEXT NOT NULL DEFAULT 'products';
ALTER TABLE lab_runs ADD COLUMN subject_id INTEGER;

-- every row that exists today is a product run
UPDATE lab_runs SET subject_id = product_id;
