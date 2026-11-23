-- lab migration 003: the neutral tool registry (ADR 0026 step 1a). The module used to speak three
-- hardcoded mode strings; from here each tool has a stable, app-neutral id and the run row stores it.
-- Old rows stay readable: `mode` becomes `tool`, and the three legacy values are mapped to their ids
-- (nobg -> freisteller, edit -> bearbeiten, color -> umfaerben). Append-only; nothing is dropped.
ALTER TABLE lab_runs RENAME COLUMN mode TO tool;
UPDATE lab_runs SET tool = 'freisteller' WHERE tool = 'nobg';
UPDATE lab_runs SET tool = 'bearbeiten' WHERE tool = 'edit';
UPDATE lab_runs SET tool = 'umfaerben' WHERE tool = 'color';
