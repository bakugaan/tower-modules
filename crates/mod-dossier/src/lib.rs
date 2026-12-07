//! mod-dossier — the shared dossier module (ADR 0027): one master-data page per entity, one crate, one
//! **instance** per app (the mod-mail pattern, ADR 0022).
//!
//! zwerk runs the Zeitwerk instance (German UI, Zeitwerk Home and the legal entities behind it), TriebWerk the
//! private one (English UI, everything else). Both get the module id `dossier` and their own `dossier*` tables in
//! their own DB — no dossier exists in both apps, nothing syncs.
//!
//! - Entity `dossier` (main surface): `name`, `slug` (unique, immutable), `kind`, `parent` (no cycles), `opens`
//!   (ADR 0043: an internal address such as `#e=parts` — a plain click on the row opens it instead of the record),
//!   the page (`note_md`), documents + images through the kernel `documents` table.
//! - Entity `dossier_fact` (second entity, ADR 0025 §4): one dated value of one key — `valid_to` empty = current.
//! - Entity `dossier_key`: the fixed key vocabulary (seeded insert-if-missing; a fact can only use a key from here).
//! - One WriteHook [`rules::DossierRules`] holds every rule (close-on-replace, unknown key, secrets, slug, cycles).
//! - Entity `dossier_event` (ADR 0031): dated context on a dossier (timeline; facts stay single-truth values).
//! - MCP ([`tools`]): readers `dossier`, `fact`; writers `fact_set`, `dossier_attach`, `dossier_event`.
//! - [`port`]: the YAML seed import (`dossier-import`) and the vault export (`dossier-export`).

pub mod port;
pub mod rules;
pub mod tools;

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use tower_core::module::{McpTool, Module, WriteHook};
use tower_core::schema::{Entity, Kind, Target, col, formula, ic, rel_fk, rel_ro};
use tower_core::{Migration, now};

/// Module id: URL `/api/m/dossier`, `_migrations.module`, nav entry. Same key as the main entity.
pub const ID: &str = "dossier";
/// Entity keys.
pub const DOSSIER: &str = "dossier";
pub const FACT: &str = "dossier_fact";
pub const KEY: &str = "dossier_key";
pub const EVENT: &str = "dossier_event";
/// Event types (Select options, in this order).
pub const EVENT_TYPES: &[&str] = &["note", "visit", "call", "mail", "health", "purchase", "other"];
/// Audit actor of the seed import.
pub const IMPORT_ACTOR: &str = "dossier:import";

pub const MIGRATIONS: &[Migration] = &[
    Migration { name: "001_init", sql: include_str!("../migrations/001_init.sql") },
    Migration { name: "002_events", sql: include_str!("../migrations/002_events.sql") },
    Migration { name: "003_opens", sql: include_str!("../migrations/003_opens.sql") },
    Migration { name: "004_images", sql: include_str!("../migrations/004_images.sql") },
];

/// Migrations that read kernel tables (`documents`, `files`): `tower_core::migrate` runs module migrations BEFORE
/// the kernel baseline, so on a fresh DB these would fail there. They run once from `seed`, which comes after it,
/// recorded in `_migrations` like any other.
const AFTER_KERNEL: &[Migration] = &[
    Migration { name: "004b_images_backfill", sql: include_str!("../migrations/004b_images_backfill.sql") },
];

/// Dossier kinds (Select options, in this order).
pub const KINDS: &[&str] = &["person", "company", "brand", "place", "device", "account", "animal", "other"];
/// Sections of the page, in page order: (key, English label, German label).
pub const SECTIONS: &[(&str, &str, &str)] = &[
    ("legal", "Legal", "Rechtliches"),
    ("tax", "Tax", "Steuern"),
    ("address", "Addresses", "Adressen"),
    ("banking", "Banking", "Bank"),
    ("contact", "Contact", "Kontakt"),
    ("network", "Network", "Netzwerk"),
    ("other", "Other", "Sonstiges"),
];
/// Value kinds of a key.
pub const VALUE_KINDS: &[&str] = &["text", "address", "iban", "date", "number", "url", "email", "phone"];

/// One key of the initial vocabulary (ADR 0027 table).
pub struct KeyDef {
    pub key: &'static str,
    pub en: &'static str,
    pub de: &'static str,
    pub section: &'static str,
    pub kind: &'static str,
    pub multi: bool,
}

const fn k(key: &'static str, en: &'static str, de: &'static str, section: &'static str, kind: &'static str, multi: bool) -> KeyDef {
    KeyDef { key, en, de, section, kind, multi }
}

/// The initial key vocabulary, in page order within each section (seeded insert-if-missing; the `sort` column is
/// section index × 100 + position × 10, so a later key can slot in between).
pub const KEYS: &[KeyDef] = &[
    k("legal_form", "Legal form", "Rechtsform", "legal", "text", false),
    k("register_court", "Register court", "Registergericht", "legal", "text", false),
    k("register_number", "Register number", "Registernummer", "legal", "text", false),
    k("founded", "Founded", "Gegründet", "legal", "date", false),
    k("owner", "Owner", "Inhaber", "legal", "text", false),
    k("managing_director", "Managing director", "Geschäftsführer", "legal", "text", false),
    k("tax_number", "Tax number", "Steuernummer", "tax", "text", false),
    k("tax_id", "Tax ID", "Steuer-ID", "tax", "text", false),
    k("vat_id", "VAT ID", "USt-IdNr.", "tax", "text", false),
    k("eori", "EORI", "EORI", "tax", "text", false),
    k("ihk_number", "IHK number", "IHK-Nummer", "tax", "text", false),
    k("tax_office", "Tax office", "Finanzamt", "tax", "text", false),
    k("registered_address", "Registered address", "Geschäftsadresse", "address", "address", false),
    k("billing_address", "Billing address", "Rechnungsadresse", "address", "address", false),
    k("shipping_address", "Shipping address", "Lieferadresse", "address", "address", false),
    k("studio_address", "Studio address", "Studio-Adresse", "address", "address", false),
    k("room", "Room", "Raum", "address", "text", false),
    k("iban", "IBAN", "IBAN", "banking", "iban", true),
    k("bank", "Bank", "Bank", "banking", "text", false),
    k("paypal_email", "PayPal e-mail", "PayPal-E-Mail", "banking", "email", false),
    k("card_last4", "Card (last 4)", "Karte (letzte 4)", "banking", "text", true),
    k("email", "E-mail", "E-Mail", "contact", "email", true),
    k("phone", "Phone", "Telefon", "contact", "phone", true),
    k("website", "Website", "Webseite", "contact", "url", false),
    // ADR 0043: a place carries only what a person needs; routers, APs, IPs live in `parts` rows
    k("wifi_ssid", "Wi-Fi name", "WLAN-Name", "network", "text", true),
    k("internet", "Internet line", "Internetanschluss", "network", "text", false),
    k("birthday", "Birthday", "Geburtstag", "other", "date", false),
    k("insurance_number", "Insurance number", "Versicherungsnummer", "other", "text", false),
    k("contract_number", "Contract number", "Vertragsnummer", "other", "text", true),
];

/// UI + message language of an instance (ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn t(self, de: &'static str, en: &'static str) -> &'static str {
        if self == Lang::De { de } else { en }
    }
}

/// An instance of the dossier module — a config value (ADR 0022 §1).
#[derive(Debug, Clone)]
pub struct DossierInstance {
    /// App name: the export subfolder `_context/dossier/<app>/` and the banner ("edit in <app_label>").
    pub app: &'static str,
    pub app_label: &'static str,
    pub lang: Lang,
}

impl DossierInstance {
    /// TriebWerk's instance: English, export `_context/dossier/triebwerk/`.
    pub fn private() -> DossierInstance {
        DossierInstance { app: "triebwerk", app_label: "TriebWerk", lang: Lang::En }
    }
    /// zwerk's instance: German, export `_context/dossier/zwerk/`.
    pub fn zeitwerk() -> DossierInstance {
        DossierInstance { app: "zwerk", app_label: "zwerk", lang: Lang::De }
    }
}

/// The instance of this process (MCP tools are plain `fn`s). One dossier instance per binary; the first
/// [`DossierModule::new`] wins.
static INSTANCE: OnceLock<Arc<DossierInstance>> = OnceLock::new();

pub(crate) fn process_instance() -> Arc<DossierInstance> {
    INSTANCE.get().cloned().unwrap_or_else(|| Arc::new(DossierInstance::private()))
}

pub(crate) fn today() -> String {
    now()[..10].to_string()
}

/// Section label in the instance language.
pub fn section_label(lang: Lang, section: &str) -> String {
    SECTIONS.iter().find(|s| s.0 == section).map(|s| lang.t(s.2, s.1).to_string()).unwrap_or_else(|| section.to_string())
}

/// The four entities, labelled in `lang` (built once per language).
pub fn entities(lang: Lang) -> &'static [Entity] {
    static EN: OnceLock<Vec<Entity>> = OnceLock::new();
    static DE: OnceLock<Vec<Entity>> = OnceLock::new();
    let cell = if lang == Lang::De { &DE } else { &EN };
    cell.get_or_init(|| build_entities(lang))
}

fn build_entities(lang: Lang) -> Vec<Entity> {
    use Kind::*;
    let t = |de: &'static str, en: &'static str| lang.t(de, en);
    let dossier_t = Target { key: DOSSIER, table: "dossier", title_tpl: "{a}.name" };
    let key_t = Target { key: KEY, table: "dossier_key", title_tpl: "{a}.key" };
    let fact_title = "COALESCE((SELECT k.key FROM dossier_key k WHERE k.id = {a}.key_row) || ': ', '') || {a}.value";
    let fact_t = Target { key: FACT, table: "dossier_fact", title_tpl: fact_title };
    let event_t = Target { key: EVENT, table: "dossier_event", title_tpl: "{a}.title" };
    let mut section = formula("section", t("Abschnitt", "Section"), Select, "SELECT k.section FROM dossier_key k WHERE k.id = t.key_row");
    section.options_from = Some((KEY, "section"));
    vec![
        Entity {
            key: DOSSIER,
            label: t("Dossiers", "Dossiers"),
            singular: t("Dossier", "Dossier"),
            table: "dossier",
            title_tpl: "{a}.name",
            title_field: "name",
            icon: "🗂",
            fields: vec![
                col("name", t("Name", "Name"), Title),
                ic("🔗", col("slug", t("Kürzel", "Slug"), Text)),
                col("kind", t("Art", "Kind"), Select),
                rel_fk("parent", t("Übergeordnet", "Parent"), "parent_row", dossier_t),
                col("opens", t("Öffnet", "Opens"), Url),
                rel_ro("children", t("Untergeordnet", "Children"), dossier_t, "SELECT x.id FROM dossier x WHERE x.parent_row = t.id AND x.deleted_at IS NULL"),
                formula(
                    "facts",
                    t("Aktuelle Fakten", "Current facts"),
                    Number,
                    "SELECT COUNT(*) FROM dossier_fact f WHERE f.dossier_row = t.id AND f.deleted_at IS NULL AND (f.valid_to IS NULL OR f.valid_to = '')",
                ),
                rel_ro("events", t("Ereignisse", "Events"), event_t, "SELECT e.id FROM dossier_event e WHERE e.dossier_row = t.id AND e.deleted_at IS NULL"),
                formula("last_event", t("Letztes Ereignis", "Last event"), Date, "SELECT MAX(e.at) FROM dossier_event e WHERE e.dossier_row = t.id AND e.deleted_at IS NULL"),
                formula(
                    "cover",
                    t("Bild", "Image"),
                    Image,
                    "SELECT f.sha256 || '.' || f.ext FROM dossier_images di JOIN files f ON f.id = di.file_id WHERE di.dossier_id = t.id AND f.width IS NOT NULL ORDER BY di.position, di.id LIMIT 1",
                ),
                col("created", t("Erstellt", "Created"), Created),
                col("edited", t("Bearbeitet", "Edited"), Edited),
            ],
            has_images: true,
            image_table: Some(("dossier_images", "dossier_id")),
            searchable: true,
            tool_args: &["entity"],
            tip_fields: &[],
        },
        Entity {
            key: FACT,
            label: t("Fakten", "Facts"),
            singular: t("Fakt", "Fact"),
            table: "dossier_fact",
            title_tpl: fact_title,
            title_field: "value",
            icon: "📋",
            fields: vec![
                col("value", t("Wert", "Value"), Title),
                rel_fk("dossier", t("Dossier", "Dossier"), "dossier_row", dossier_t),
                rel_fk("key", t("Schlüssel", "Key"), "key_row", key_t),
                section,
                ic("📅", col("valid_from", t("Gültig ab", "Valid from"), Date)),
                col("valid_to", t("Gültig bis", "Valid to"), Date),
                formula("current", t("Aktuell", "Current"), Checkbox, "CASE WHEN t.valid_to IS NULL OR t.valid_to = '' THEN 1 ELSE 0 END"),
                col("source", t("Quelle", "Source"), Text),
                col("verified", t("Geprüft", "Verified"), Date),
                formula(
                    "unverified",
                    t("Ungeprüft", "Unverified"),
                    Checkbox,
                    "CASE WHEN t.verified IS NULL OR t.verified = '' OR substr(t.verified, 1, 10) < date('now', '-365 days') THEN 1 ELSE 0 END",
                ),
                col("document", t("Dokument (Nr.)", "Document (id)"), Number),
                col("created", t("Erstellt", "Created"), Created),
                col("edited", t("Bearbeitet", "Edited"), Edited),
            ],
            has_images: false,
            image_table: None,
            searchable: true,
            tool_args: &[],
            tip_fields: &[],
        },
        Entity {
            key: KEY,
            label: t("Schlüssel", "Keys"),
            singular: t("Schlüssel", "Key"),
            table: "dossier_key",
            title_tpl: "{a}.key",
            title_field: "key",
            icon: "🔑",
            fields: vec![
                col("key", t("Schlüssel", "Key"), Title),
                col("label", t("Bezeichnung", "Label"), Text),
                col("section", t("Abschnitt", "Section"), Select),
                col("kind", t("Typ", "Kind"), Select),
                col("multi", t("Mehrfach", "Multi"), Checkbox),
                col("sort", t("Reihenfolge", "Sort"), Number),
                rel_ro("facts", t("Fakten", "Facts"), fact_t, "SELECT f.id FROM dossier_fact f WHERE f.key_row = t.id AND f.deleted_at IS NULL"),
                col("created", t("Erstellt", "Created"), Created),
                col("edited", t("Bearbeitet", "Edited"), Edited),
            ],
            has_images: false,
            image_table: None,
            searchable: false,
            tool_args: &["key"],
            tip_fields: &[],
        },
        Entity {
            key: EVENT,
            label: t("Ereignisse", "Events"),
            singular: t("Ereignis", "Event"),
            table: "dossier_event",
            title_tpl: "{a}.title",
            title_field: "title",
            icon: "🕐",
            fields: vec![
                col("title", t("Titel", "Title"), Title),
                rel_fk("dossier", t("Dossier", "Dossier"), "dossier_row", dossier_t),
                ic("🕐", col("at", t("Zeitpunkt", "At"), Date)),
                col("type", t("Art", "Type"), Select),
                col("source", t("Quelle", "Source"), Text),
                col("ref", t("Referenz", "Ref"), Text),
                col("created", t("Erstellt", "Created"), Created),
                col("edited", t("Bearbeitet", "Edited"), Edited),
            ],
            has_images: false,
            image_table: None,
            searchable: true,
            tool_args: &[],
            tip_fields: &[],
        },
    ]
}

/// Select options + the key vocabulary, insert-if-missing (runs after every migration; never overwrites a
/// label or sort Philip changed by hand).
pub fn seed(c: &Connection, lang: Lang) -> anyhow::Result<()> {
    let opt = |entity: &str, field: &str, name: &str, color: &str, pos: usize| {
        c.execute(
            "INSERT OR IGNORE INTO prop_options (entity, field, name, color, grp, position) VALUES (?, ?, ?, ?, NULL, ?)",
            params![entity, field, name, color, pos as i64],
        )
    };
    let kind_colors = ["blue", "green", "purple", "orange", "gray", "yellow", "brown", "default"];
    for (i, k) in KINDS.iter().enumerate() {
        opt(DOSSIER, "kind", k, kind_colors[i], i)?;
    }
    let sec_colors = ["purple", "red", "blue", "green", "orange", "pink", "gray"];
    for (i, s) in SECTIONS.iter().enumerate() {
        opt(KEY, "section", s.0, sec_colors[i], i)?;
    }
    for (i, v) in VALUE_KINDS.iter().enumerate() {
        opt(KEY, "kind", v, "default", i)?;
    }
    for (i, ty) in EVENT_TYPES.iter().enumerate() {
        opt(EVENT, "type", ty, if *ty == "health" { "red" } else { "default" }, i)?;
    }
    let ts = now();
    let mut pos_in: std::collections::HashMap<&str, i64> = Default::default();
    for kd in KEYS {
        let si = SECTIONS.iter().position(|s| s.0 == kd.section).unwrap_or(5) as i64;
        let p = pos_in.entry(kd.section).or_insert(0);
        *p += 1;
        let sort = (si + 1) * 100 + *p * 10;
        c.execute(
            "INSERT OR IGNORE INTO dossier_key (created_at, updated_at, key, label, section, kind, multi, sort) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![ts, ts, kd.key, lang.t(kd.de, kd.en), kd.section, kd.kind, kd.multi as i64, sort as f64],
        )?;
    }
    Ok(())
}

/// The app's default views of this module, in the `tower_web::DefaultView` tuple shape
/// `(entity, name, type, position, config)` — the app appends them to its own list.
pub fn default_views(lang: Lang) -> Vec<(&'static str, &'static str, &'static str, i64, Value)> {
    let cols = |keys: &[&str]| json!(keys.iter().map(|k| json!({"field": k})).collect::<Vec<_>>());
    let t = |de: &'static str, en: &'static str| lang.t(de, en);
    vec![
        (DOSSIER, t("Alle", "All"), "table", 0, json!({"columns": cols(&["name", "slug", "kind", "parent", "facts", "edited"]), "sorts": [{"field": "name", "dir": "asc"}], "aggs": {"name": "count"}, "frozen": 1})),
        (DOSSIER, t("Nach Art", "By kind"), "board", 1, json!({"columns": cols(&["name", "slug", "parent"]), "board_by": "kind", "card_size": "medium", "board_order": KINDS, "sorts": [{"field": "name", "dir": "asc"}]})),
        (FACT, t("Aktuell", "Current"), "table", 0, json!({"columns": cols(&["value", "key", "dossier", "section", "valid_from", "source", "verified"]),
            "sorts": [{"field": "dossier", "dir": "asc"}, {"field": "section", "dir": "asc"}], "aggs": {"value": "count"}, "frozen": 1,
            "filter": {"op": "and", "items": [{"field": "current", "cmp": "eq", "value": true}]}})),
        (FACT, t("Verlauf", "History"), "table", 1, json!({"columns": cols(&["value", "key", "dossier", "valid_from", "valid_to", "source"]),
            "sorts": [{"field": "valid_to", "dir": "desc"}], "aggs": {"value": "count"}, "frozen": 1,
            "filter": {"op": "and", "items": [{"field": "current", "cmp": "eq", "value": false}]}})),
        (FACT, t("Ungeprüft", "Unverified"), "table", 2, json!({"columns": cols(&["value", "key", "dossier", "source", "verified"]),
            "sorts": [{"field": "verified", "dir": "asc"}], "aggs": {"value": "count"}, "frozen": 1,
            "filter": {"op": "and", "items": [{"field": "current", "cmp": "eq", "value": true}, {"field": "unverified", "cmp": "eq", "value": true}]}})),
        (DOSSIER, t("Galerie", "Gallery"), "gallery", 2, json!({"columns": cols(&["name", "kind", "last_event"]), "preview": "cover", "card_size": "medium", "sorts": [{"field": "name", "dir": "asc"}]})),
        (EVENT, t("Zuletzt", "Recent"), "table", 0, json!({"columns": cols(&["at", "title", "dossier", "type", "source"]), "sorts": [{"field": "at", "dir": "desc"}], "aggs": {"title": "count"}, "frozen": 1})),
        (KEY, t("Schlüssel", "Keys"), "table", 0, json!({"columns": cols(&["key", "label", "section", "kind", "multi", "sort"]),
            "sorts": [{"field": "section", "dir": "asc"}, {"field": "sort", "dir": "asc"}], "aggs": {"key": "count"}, "frozen": 1})),
    ]
}

/// The module. `DossierModule::new(DossierInstance::private())` in TriebWerk, `::zeitwerk()` in zwerk.
pub struct DossierModule {
    pub inst: Arc<DossierInstance>,
}

impl DossierModule {
    pub fn new(inst: DossierInstance) -> DossierModule {
        let inst = Arc::new(inst);
        let _ = INSTANCE.set(inst.clone());
        DossierModule { inst }
    }
}

impl Module for DossierModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Dossiers"
    }
    fn entities(&self) -> &'static [Entity] {
        entities(self.inst.lang)
    }
    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }
    fn seed(&self, c: &Connection) -> anyhow::Result<()> {
        tower_core::migrate_module(c, ID, AFTER_KERNEL)?;
        seed(c, self.inst.lang)
    }
    fn write_hooks(&self) -> Vec<Arc<dyn WriteHook>> {
        vec![Arc::new(rules::DossierRules { lang: self.inst.lang })]
    }
    fn mcp_tools(&self) -> Vec<McpTool> {
        tools::mcp_tools()
    }
    #[cfg(feature = "web")]
    fn routes(&self, host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(host, self.inst.clone()))
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/dossier.js"))
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("~/projects/tower-modules/crates/mod-dossier")
    }
}

/// The one route: `GET /api/m/dossier/page/{id}?history=1` — the grouped page the UI draws under the title.
#[cfg(feature = "web")]
pub mod web {
    use crate::DossierInstance;
    use axum::extract::{Path, Query};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tower_core::module::Host;
    use tower_core::module::web::ApiError;

    pub fn routes(host: Arc<Host>, inst: Arc<DossierInstance>) -> Router {
        Router::new().route(
            "/page/{id}",
            get(move |Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>| {
                let (host, inst) = (host.clone(), inst.clone());
                async move {
                    let history = q.get("history").is_some_and(|v| v == "1" || v == "true");
                    let v: Value = host.db.read(|c| crate::tools::page(c, &inst, id, history))?;
                    Ok::<_, ApiError>(Json(v))
                }
            }),
        )
    }
}

/// Test helpers: a throwaway DB with the module registered (private instance).
#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower_core::Db;

    static N: AtomicUsize = AtomicUsize::new(0);

    pub struct TempDb {
        pub db: Db,
        pub dir: PathBuf,
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
    pub fn db() -> TempDb {
        let mods: Vec<Arc<dyn Module>> = vec![Arc::new(DossierModule::new(DossierInstance::private()))];
        tower_core::module::init_registry(&mods).unwrap();
        let dir = std::env::temp_dir().join(format!("mod-dossier-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();
        TempDb { db, dir }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_shape_and_seed() {
        let t = testutil::db();
        let n: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM dossier_key", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n as usize, KEYS.len());
        // seed is idempotent (Db::open ran it once; run again)
        t.db.write(|c| seed(c, Lang::En)).unwrap();
        let n2: i64 = t.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM dossier_key", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, n2);
        let multi: Vec<String> = t
            .db
            .read(|c| {
                let mut s = c.prepare("SELECT key FROM dossier_key WHERE multi = 1 ORDER BY sort")?;
                Ok(s.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert_eq!(multi, vec!["iban", "card_last4", "email", "phone", "wifi_ssid", "contract_number"]);
        let m = DossierModule::new(DossierInstance::private());
        let names: Vec<_> = m.mcp_tools().iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["dossier", "fact", "fact_set", "dossier_attach", "dossier_event"]);
        for tl in m.mcp_tools() {
            let d = (tl.def)();
            assert_eq!(d["name"], tl.name);
            assert!(d["inputSchema"].is_object());
        }
        assert!(m.ui_js().unwrap().contains("data-dossier"));
        // German labels for the zwerk instance; same keys/fields
        let de = entities(Lang::De);
        assert_eq!(de[0].label, "Dossiers");
        assert_eq!(de[1].field("valid_from").unwrap().label, "Gültig ab");
        assert_eq!(entities(Lang::En)[1].field("valid_from").unwrap().label, "Valid from");
        assert_eq!(default_views(Lang::De).len(), 8);
    }

    /// ADR 0043 on a live DB from before 003: the column arrives, the `network` section option and its two keys are
    /// seeded exactly once, and no key or option that was already there is duplicated or changed.
    #[test]
    fn opens_migration_and_network_keys_on_an_older_db() {
        let t = testutil::db();
        let count = |sql: &str| t.db.read(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap();
        // fresh DB: column + section + keys
        assert_eq!(count("SELECT COUNT(*) FROM pragma_table_info('dossier') WHERE name = 'opens'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM dossier_key WHERE section = 'network'"), 2);
        // turn it into a DB as it was before 003 (seeded by the old code), then reopen with the new code
        t.db.write(|c| {
            c.execute_batch(
                "ALTER TABLE dossier DROP COLUMN opens;
                 DELETE FROM _migrations WHERE module = 'dossier' AND name = '003_opens';
                 DELETE FROM dossier_key WHERE key IN ('wifi_ssid', 'internet');
                 DELETE FROM prop_options WHERE entity = 'dossier_key' AND field = 'section' AND name = 'network';
                 UPDATE dossier_key SET label = 'Mine' WHERE key = 'birthday';",
            )?;
            Ok(())
        })
        .unwrap();
        let before = count("SELECT COUNT(*) FROM dossier_key");
        let path = t.dir.join("t.db");
        let db = tower_core::Db::open(&path).unwrap();
        let n = |sql: &str| db.read(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap();
        assert_eq!(n("SELECT COUNT(*) FROM pragma_table_info('dossier') WHERE name = 'opens'"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM dossier_key"), before + 2);
        assert_eq!(n("SELECT COUNT(*) FROM dossier_key WHERE key = 'wifi_ssid' AND section = 'network' AND multi = 1"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM dossier_key WHERE key = 'internet' AND section = 'network' AND multi = 0"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM prop_options WHERE entity = 'dossier_key' AND field = 'section' AND name = 'network'"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM dossier_key WHERE key = 'birthday' AND label = 'Mine'"), 1, "a hand-edited label survives");
        // a re-run seeds nothing twice
        db.write(|c| seed(c, Lang::En)).unwrap();
        assert_eq!(n("SELECT COUNT(*) FROM dossier_key"), before + 2);
        assert_eq!(n("SELECT COUNT(*) FROM prop_options WHERE entity = 'dossier_key' AND field = 'section'"), SECTIONS.len() as i64);
        // the column is a plain field: the kernel write door stores an address on a dossier
        let mut ch = serde_json::Map::new();
        ch.insert("name".into(), json!("Hardware"));
        ch.insert("kind".into(), json!("device"));
        ch.insert("opens".into(), json!("#e=parts"));
        let (id, _) = db.write(|c| tower_core::write::create(c, "test", DOSSIER, &ch)).unwrap();
        let row = db.read(|c| tower_core::query::get_row(c, &entities(Lang::En)[0], id)).unwrap().unwrap();
        assert_eq!(row["values"]["opens"], "#e=parts");
        assert_eq!(row["values"]["slug"], "hardware");
    }

    #[test]
    fn images_backfill_keeps_the_gallery_cover_once() {
        let t = testutil::db();
        // a DB from before 004: dossier covers came from the first decodable image document
        t.db.write(|c| {
            c.execute_batch(
                "DROP TABLE dossier_images;
                 DELETE FROM _migrations WHERE module = 'dossier' AND name IN ('004_images', '004b_images_backfill');
                 INSERT INTO dossier (id, created_at, updated_at, name, slug) VALUES (1, 'x', 'x', 'A', 'a'), (2, 'x', 'x', 'B', 'b'), (3, 'x', 'x', 'C', 'c');
                 INSERT INTO files (id, sha256, ext, mime, bytes, width, created_at) VALUES
                   (1, 's1', 'pdf', 'application/pdf', 1, NULL, 'x'), (2, 's2', 'jpg', 'image/jpeg', 1, NULL, 'x'),
                   (3, 's3', 'jpg', 'image/jpeg', 1, 10, 'x'), (4, 's4', 'png', 'image/png', 1, 10, 'x');
                 INSERT INTO documents (entity, row_id, file_id, name, position, created_at) VALUES
                   ('dossier', 1, 1, 'scan.pdf', 0, 'x'), ('dossier', 1, 2, 'broken.jpg', 1, 'x'),
                   ('dossier', 1, 3, 'photo.jpg', 2, 'x'), ('dossier', 1, 4, 'later.png', 3, 'x');
                 INSERT INTO documents (entity, row_id, file_id, name, position, created_at, deleted_at) VALUES ('dossier', 2, 4, 'gone.png', 0, 'x', 'x');",
            )?;
            Ok(())
        })
        .unwrap();
        let path = t.dir.join("t.db");
        let imgs = |db: &tower_core::Db| {
            db.read(|c| {
                let mut s = c.prepare("SELECT dossier_id, file_id, position FROM dossier_images ORDER BY id")?;
                Ok(s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
        };
        let db = tower_core::Db::open(&path).unwrap();
        // A: the first decodable image (not the PDF, not the undecodable jpg); B: only a trashed one; C: none
        assert_eq!(imgs(&db), vec![(1, 3, 0)]);
        let row = db.read(|c| tower_core::query::get_row(c, &entities(Lang::En)[0], 1)).unwrap().unwrap();
        assert_eq!(row["values"]["cover"], "s3.jpg");
        assert_eq!(db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM documents WHERE row_id = 1 AND deleted_at IS NULL", [], |r| r.get::<_, i64>(0))?)).unwrap(), 4, "documents stay");
        // the backfill ran once: removing the picture and reopening does not bring it back
        db.write(|c| Ok(c.execute("DELETE FROM dossier_images", [])?)).unwrap();
        drop(db);
        let db = tower_core::Db::open(&path).unwrap();
        assert!(imgs(&db).is_empty());
    }
}
