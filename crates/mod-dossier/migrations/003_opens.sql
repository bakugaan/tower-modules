-- mod-dossier 003 (ADR 0043): `opens` = an internal app address (e.g. `#e=parts`). A dossier row that has one is a
-- door: a plain click on it in the list opens that address instead of the record (a record window still shows the
-- row itself, so it stays editable). Navigation is configuration, so it is a column, not a dated fact.
ALTER TABLE dossier ADD COLUMN opens TEXT;
