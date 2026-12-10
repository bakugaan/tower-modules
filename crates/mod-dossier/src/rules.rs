//! `DossierRules` — the module's one WriteHook (ADR 0027 §3–5). Every writer obeys it: the UI, the generic
//! MCP `create`/`update`, `fact_set`, the seed import.
//!
//! Facts (`dossier_fact`):
//! - a fact needs a dossier, a key from `dossier_key` (not trashed) and a non-empty value;
//! - `valid_from` defaults to today for a current value (an ended one without a start stays open-start);
//!   `valid_to` ≥ `valid_from`;
//! - **close-on-replace:** a new current value of a single-value key ends every other current row of the same
//!   dossier + key with `valid_to` = new `valid_from` − 1 day (never before the old row's own `valid_from`: a
//!   same-day replacement ends the old row the day it started) — follow-up writes in the same audit batch, so one
//!   undo reverts both. Multi keys (`multi` = 1) keep every current row.
//! - **no secrets:** a 13–19-digit run (card number; digits may be grouped by single spaces/dashes, a run right
//!   after a letter — IBAN, EORI, VAT ID — is not a card) or the words password/passwort/pin/pw: in the value or
//!   source are rejected with a pointer to `_context/credentials.md`.
//!
//! Dossiers: `slug` is derived from the name when not given (`a-z0-9-`), unique (column constraint) and immutable
//! after create; `parent` may not form a cycle; the page (`note_md`) may not carry a card number.
//! Events (`dossier_event`, ADR 0031): `at` defaults to today; title and body obey the no-secrets rule.
//! Keys: `key` is snake_case and immutable (the export's block ids hang off it); `section` is one of [`SECTIONS`].

use crate::{DOSSIER, EVENT, FACT, KEY, Lang, SECTIONS, today};
use anyhow::{Result, bail, ensure};
use regex::Regex;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use std::sync::OnceLock;
use tower_core::module::{Snapshot, WriteHook};
use tower_core::write;

pub const CREDENTIALS_HINT: &str = "_context/credentials.md";

pub struct DossierRules {
    pub lang: Lang,
}

enum Snap {
    Dossier { id: i64, slug: Option<String> },
    Fact { id: i64, was_current_live: bool, key_row: Option<i64>, dossier_row: Option<i64> },
    Key { id: i64, key: Option<String> },
    Event { id: i64 },
}

/// A card-number-like run: 13–19 digits, optionally grouped by single spaces or dashes, not right after a letter.
pub fn card_number_in(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\d(?:[ -]?\d)+").unwrap());
    for m in re.find_iter(s) {
        let digits = m.as_str().bytes().filter(u8::is_ascii_digit).count();
        if !(13..=19).contains(&digits) {
            continue;
        }
        let before = s[..m.start()].chars().next_back();
        if before.is_some_and(|c| c.is_alphabetic()) {
            continue; // IBAN / EORI / VAT ID: country letters, then digits
        }
        return true;
    }
    false
}

/// Password / PIN wording (`pin` as a whole word only — `shipping` is fine).
pub fn secret_word_in(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)password|passwort|kennwort|\bpins?\b|pw:").unwrap()).is_match(s)
}

/// Reject a value that looks like a secret (`what` names the field in the message).
pub fn check_secret(lang: Lang, what: &str, s: &str) -> Result<()> {
    if card_number_in(s) {
        bail!(
            "{}",
            lang.t("{w}: sieht nach einer Kartennummer aus — Dossiers speichern höchstens die letzten 4 Ziffern (Schlüssel card_last4). Geheimnisse gehören nach {c}.", "{w}: looks like a card number — dossiers store at most the last 4 digits (key card_last4). Secrets belong in {c}.")
                .replace("{w}", what)
                .replace("{c}", CREDENTIALS_HINT)
        );
    }
    if secret_word_in(s) {
        bail!(
            "{}",
            lang.t("{w}: Passwörter und PINs kommen nie in ein Dossier — sie gehören nach {c}.", "{w}: passwords and PINs never go into a dossier — they belong in {c}.")
                .replace("{w}", what)
                .replace("{c}", CREDENTIALS_HINT)
        );
    }
    Ok(())
}

/// `Zeitwerk Home` → `zeitwerk-home` (umlauts folded, everything else non-alphanumeric → `-`).
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().to_lowercase().chars() {
        let rep: &str = match ch {
            'ä' => "ae",
            'ö' => "oe",
            'ü' => "ue",
            'ß' => "ss",
            c if c.is_ascii_alphanumeric() => {
                out.push(c);
                continue;
            }
            _ => "-",
        };
        out.push_str(rep);
    }
    let s: Vec<&str> = out.split('-').filter(|p| !p.is_empty()).collect();
    s.join("-")
}

pub fn slug_ok(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap()).is_match(s)
}

pub fn key_ok(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_]*$").unwrap()).is_match(s)
}

fn is_blank(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(|x| x.trim().is_empty())
}

fn day_before(d: &str) -> Option<String> {
    chrono::NaiveDate::parse_from_str(&d[..d.len().min(10)], "%Y-%m-%d").ok().map(|x| (x - chrono::Duration::days(1)).to_string())
}

impl DossierRules {
    #[allow(clippy::too_many_arguments)]
    fn settle_fact(&self, tx: &Transaction, batch: i64, actor: &str, id: i64, was_current_live: bool, old_key: Option<i64>, old_dossier: Option<i64>) -> Result<()> {
        let lang = self.lang;
        type Row = (String, Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>, Option<String>);
        let (value, dossier_row, key_row, valid_from, valid_to, source, deleted): Row = tx.query_row(
            "SELECT value, dossier_row, key_row, valid_from, valid_to, source, deleted_at FROM dossier_fact WHERE id = ?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )?;
        if deleted.is_some() {
            return Ok(()); // trashing a fact is always allowed (history stays in the trash + audit)
        }
        ensure!(!value.trim().is_empty(), "{}", lang.t("Ein Fakt braucht einen Wert.", "A fact needs a value."));
        let dossier_row = dossier_row.ok_or_else(|| anyhow::anyhow!("{}", lang.t("Ein Fakt braucht ein Dossier.", "A fact needs a dossier.")))?;
        let key_row = key_row.ok_or_else(|| anyhow::anyhow!("{}", lang.t("Ein Fakt braucht einen Schlüssel aus der Schlüsselliste (dossier_key).", "A fact needs a key from the key list (dossier_key).")))?;
        let key: Option<(String, bool, Option<String>)> =
            tx.query_row("SELECT key, multi, deleted_at FROM dossier_key WHERE id = ?", [key_row], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))).optional()?;
        let Some((key, multi, None)) = key else {
            bail!("{}", lang.t("Unbekannter oder gelöschter Schlüssel — neue Schlüssel werden bewusst in „Schlüssel“ angelegt.", "Unknown or trashed key — new keys are added deliberately in Keys."))
        };
        let live: bool = tx.query_row("SELECT deleted_at IS NULL FROM dossier WHERE id = ?", [dossier_row], |r| r.get(0)).optional()?.unwrap_or(false);
        ensure!(live, "{}", lang.t("Das Dossier ist gelöscht.", "The dossier is in the trash."));
        check_secret(lang, &key, &value)?;
        if let Some(s) = &source {
            check_secret(lang, "source", s)?;
        }
        if let (Some(f), Some(t)) = (valid_from.as_deref().filter(|s| !s.is_empty()), valid_to.as_deref().filter(|s| !s.is_empty())) {
            ensure!(t[..t.len().min(10)] >= f[..f.len().min(10)], "{}", lang.t("Gültig bis liegt vor Gültig ab.", "valid_to is before valid_from."));
        }
        // close-on-replace: this row became the current value of a single-value key
        let current = is_blank(&valid_to);
        let became = current && (!was_current_live || old_key != Some(key_row) || old_dossier != Some(dossier_row));
        if became && !multi {
            let from = valid_from.clone().filter(|s| !s.is_empty()).unwrap_or_else(today);
            let others: Vec<(i64, Option<String>)> = {
                let mut st = tx.prepare(
                    "SELECT id, valid_from FROM dossier_fact WHERE dossier_row = ? AND key_row = ? AND id <> ? AND deleted_at IS NULL \
                     AND (valid_to IS NULL OR valid_to = '') ORDER BY id",
                )?;
                st.query_map(params![dossier_row, key_row, id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
            };
            for (oid, ofrom) in others {
                let mut end = day_before(&from).unwrap_or_else(today);
                if let Some(of) = ofrom.as_deref().filter(|s| !s.is_empty())
                    && end.as_str() < &of[..of.len().min(10)] {
                        end = of[..of.len().min(10)].to_string();
                    }
                let mut ch = Map::new();
                ch.insert("valid_to".into(), json!(end));
                write::update_cells(tx, batch, actor, FACT, oid, None, &ch)?;
            }
        }
        Ok(())
    }

    fn settle_dossier(&self, tx: &Transaction, id: i64, old_slug: Option<String>) -> Result<()> {
        let lang = self.lang;
        let (slug, parent, note, deleted): (Option<String>, Option<i64>, String, Option<String>) =
            tx.query_row("SELECT slug, parent_row, note_md, deleted_at FROM dossier WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        if let Some(old) = old_slug.filter(|s| !s.is_empty()) {
            ensure!(slug.as_deref() == Some(old.as_str()), "{}", lang.t("Das Kürzel (slug) ist nach dem Anlegen fest ({s}).", "slug is fixed after create ({s}).").replace("{s}", &old));
        }
        if deleted.is_some() {
            return Ok(());
        }
        let slug = slug.unwrap_or_default();
        ensure!(slug_ok(&slug), "{}", lang.t("Kürzel (slug) ungültig: nur a–z, 0–9 und Bindestriche ({s}).", "invalid slug: a–z, 0–9 and dashes only ({s}).").replace("{s}", &slug));
        // no parent cycle: walk up from the parent
        let mut cur = parent;
        let mut hops = 0;
        while let Some(p) = cur {
            ensure!(p != id, "{}", lang.t("Übergeordnetes Dossier ergäbe einen Kreis.", "parent would form a cycle."));
            hops += 1;
            ensure!(hops < 64, "parent chain too deep");
            cur = tx.query_row("SELECT parent_row FROM dossier WHERE id = ?", [p], |r| r.get(0)).optional()?.flatten();
        }
        if card_number_in(&note) {
            check_secret(lang, "note", &note)?;
        }
        Ok(())
    }

    /// Events (ADR 0031): no secrets in the title or the body, from any writer (UI edits included).
    fn settle_event(&self, tx: &Transaction, id: i64) -> Result<()> {
        let (title, note, deleted): (String, String, Option<String>) =
            tx.query_row("SELECT title, note_md, deleted_at FROM dossier_event WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if deleted.is_some() {
            return Ok(());
        }
        check_secret(self.lang, "title", &title)?;
        check_secret(self.lang, "body", &note)?;
        Ok(())
    }

    fn settle_key(&self, tx: &Transaction, id: i64, old_key: Option<String>) -> Result<()> {
        let lang = self.lang;
        let (key, section, label, deleted): (Option<String>, Option<String>, Option<String>, Option<String>) =
            tx.query_row("SELECT key, section, label, deleted_at FROM dossier_key WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        if let Some(old) = old_key.filter(|s| !s.is_empty()) {
            ensure!(key.as_deref() == Some(old.as_str()), "{}", lang.t("Ein Schlüssel ist nach dem Anlegen fest ({k}).", "a key is fixed after create ({k}).").replace("{k}", &old));
        }
        if deleted.is_some() {
            return Ok(());
        }
        let key = key.unwrap_or_default();
        ensure!(key_ok(&key), "{}", lang.t("Schlüssel ungültig: snake_case (a–z, 0–9, _) ({k}).", "invalid key: snake_case (a–z, 0–9, _) ({k}).").replace("{k}", &key));
        check_secret(lang, "key", &key)?;
        if let Some(l) = &label {
            check_secret(lang, "label", l)?;
        }
        let s = section.unwrap_or_default();
        ensure!(SECTIONS.iter().any(|x| x.0 == s), "section must be one of {} (got {s:?})", SECTIONS.iter().map(|x| x.0).collect::<Vec<_>>().join(", "));
        Ok(())
    }
}

impl WriteHook for DossierRules {
    fn affects(&self, ekey: &str, changes: &Map<String, Value>) -> bool {
        match ekey {
            FACT => true,
            DOSSIER => changes.contains_key("slug") || changes.contains_key("parent") || changes.contains_key("_note"),
            KEY => changes.contains_key("key") || changes.contains_key("section") || changes.contains_key("label"),
            EVENT => changes.contains_key("title") || changes.contains_key("_note"),
            _ => false,
        }
    }

    fn snapshot(&self, tx: &Transaction, ekey: &str, id: i64) -> Result<Option<Snapshot>> {
        Ok(match ekey {
            DOSSIER => {
                let slug: Option<String> = tx.query_row("SELECT slug FROM dossier WHERE id = ?", [id], |r| r.get(0))?;
                Some(Box::new(Snap::Dossier { id, slug }))
            }
            FACT => {
                let (vt, del, key_row, dossier_row, value): (Option<String>, Option<String>, Option<i64>, Option<i64>, String) = tx.query_row(
                    "SELECT valid_to, deleted_at, key_row, dossier_row, value FROM dossier_fact WHERE id = ?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?;
                // a row being created is still empty here: it was not "current" before
                let was_current_live = del.is_none() && is_blank(&vt) && key_row.is_some() && !value.is_empty();
                Some(Box::new(Snap::Fact { id, was_current_live, key_row, dossier_row }))
            }
            KEY => {
                let key: Option<String> = tx.query_row("SELECT key FROM dossier_key WHERE id = ?", [id], |r| r.get(0))?;
                Some(Box::new(Snap::Key { id, key }))
            }
            EVENT => Some(Box::new(Snap::Event { id })),
            _ => None,
        })
    }

    fn settle(&self, tx: &Transaction, batch: i64, actor: &str, before: Snapshot) -> Result<()> {
        match *before.downcast::<Snap>().map_err(|_| anyhow::anyhow!("DossierRules snapshot"))? {
            Snap::Dossier { id, slug } => self.settle_dossier(tx, id, slug),
            Snap::Fact { id, was_current_live, key_row, dossier_row } => self.settle_fact(tx, batch, actor, id, was_current_live, key_row, dossier_row),
            Snap::Key { id, key } => self.settle_key(tx, id, key),
            Snap::Event { id } => self.settle_event(tx, id),
        }
    }

    fn after_insert(&self, tx: &Transaction, ekey: &str, id: i64, values: &Map<String, Value>) -> Result<()> {
        let given = |k: &str| values.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        match ekey {
            // an already ended value without a start stays open-start (today would lie after its end)
            FACT if given("valid_from").is_empty() && given("valid_to").is_empty() => {
                tx.execute("UPDATE dossier_fact SET valid_from = ? WHERE id = ?", params![today(), id])?;
            }
            EVENT if given("at").is_empty() => {
                tx.execute("UPDATE dossier_event SET at = ? WHERE id = ?", params![today(), id])?;
            }
            DOSSIER if given("slug").is_empty() => {
                let base = slugify(&given("name"));
                let base = if base.is_empty() { format!("dossier-{id}") } else { base };
                let mut slug = base.clone();
                let mut n = 2;
                while tx.query_row("SELECT COUNT(*) > 0 FROM dossier WHERE slug = ?", [&slug], |r| r.get::<_, bool>(0))? {
                    slug = format!("{base}-{n}");
                    n += 1;
                }
                tx.execute("UPDATE dossier SET slug = ? WHERE id = ?", params![slug, id])?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_detection() {
        assert!(card_number_in("4111 1111 1111 1111"));
        assert!(card_number_in("Visa 4111-1111-1111-1111 05/29"));
        assert!(card_number_in("4111111111111111"));
        assert!(!card_number_in("DE89 3704 0044 0532 0130 00"), "German IBAN");
        assert!(!card_number_in("LT12 1000 0111 0100 1000"), "Lithuanian IBAN (18 digits after the letters)");
        assert!(!card_number_in("DE123456789012345"), "EORI");
        assert!(!card_number_in("1234 · 05/29"), "last 4 + expiry");
        assert!(!card_number_in("+49 172 5252531"), "phone");
        assert!(!card_number_in("13/267/00453"), "tax number");
        assert!(!card_number_in("56843390170"), "tax id (11 digits)");
        assert!(secret_word_in("Password: hunter2") && secret_word_in("PIN 1234") && secret_word_in("pw: x") && secret_word_in("Passwort"));
        assert!(!secret_word_in("shipping address") && !secret_word_in("Spinner") && !secret_word_in("pinned"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Zeitwerk Home"), "zeitwerk-home");
        assert_eq!(slugify("ART.D UG (haftungsbeschränkt)"), "art-d-ug-haftungsbeschraenkt");
        assert!(slug_ok("art-d-ug") && !slug_ok("Art D") && !slug_ok("-x") && !slug_ok(""));
        assert!(key_ok("billing_address") && !key_ok("Billing") && !key_ok("1x"));
    }
}
