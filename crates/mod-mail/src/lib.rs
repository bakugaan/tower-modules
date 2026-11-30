//! mod-mail — the shared mail module (ADR 0022): one crate, one **instance** per app.
//!
//! zwerk runs the Zeitwerk instance (German, identities `zeitwerk` + `support`), TriebWerk the private one
//! (English, `quintlabs`). Both get the module id `mail`, permission `mail`, and their own `mail_*` tables in
//! their own DB — no mail data crosses apps.
//!
//! Implemented here: the store (send ledger with folded-in Resend evidence, Custom queue, templates, run lock,
//! settings), the renderer, the Resend transport behind [`Transport`], the Custom and Sent Out routes +
//! background auto-recheck, the MCP tools, Follow-up + Overview (feature-flagged, over the host's
//! [`FollowupSource`]), Newsletter (recipients from the host's [`NewsletterSource`], else the subscriber CSVs;
//! writer spawn; real send), the one-shot legacy import
//! ([`legacy`]) and the UI tabs (EN + DE).
//!
//! Safety order of a send: VALIDATE → RENDER → CONFIRM (digest) → CLAIM (ledger) → SEND → RECORD. Live sending
//! is off unless the instance's env flag (`ZWERK_MAIL_SEND` / `TW_MAIL_SEND`) is `on`.

pub mod attachments;
pub mod followup;
pub mod imap;
pub mod inbox;
pub mod legacy;
pub mod mcp;
pub mod newsletter;
pub mod render;
pub mod send;
pub mod sentout;
pub mod store;
pub mod transport;
#[cfg(feature = "web")]
pub mod web;

pub use transport::{FakeTransport, OutAttachment, OutMail, ResendTransport, SendError, Transport};

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tower_core::module::{McpTool, Module};
use tower_core::{Db, Migration};

/// Stable module id: URL `/api/m/mail`, `_migrations.module`, `zw.pages.mail`.
pub const ID: &str = "mail";
/// Permission a user needs for the Mail page.
pub const PERMISSION: &str = "mail";

pub const MIGRATIONS: &[Migration] = &[
    Migration { name: "001_init", sql: include_str!("../migrations/001_init.sql") },
    Migration { name: "002_newsletter_send", sql: include_str!("../migrations/002_newsletter_send.sql") },
    Migration { name: "003_inbox", sql: include_str!("../migrations/003_inbox.sql") },
];

/// UI + server-text language of an instance (ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    De,
    En,
}
impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
        }
    }
    /// Pick the string for this language.
    pub fn t(self, de: &'static str, en: &'static str) -> &'static str {
        if self == Lang::De { de } else { en }
    }
}

/// One sending identity (`From`, `Reply-To`, optional signature logo sent inline as `cid:<file name>`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Identity {
    pub key: String,
    pub from: String,
    pub reply_to: Option<String>,
    pub logo: Option<PathBuf>,
    /// `alt` text of the logo image.
    pub logo_alt: String,
    /// Custom template a row of this identity uses when the import names none (row and batch). Set by the
    /// host's instance (template names are host data); `None` = the instance-wide `default` template.
    pub default_template: Option<String>,
}

impl Identity {
    /// Philip Drozd <philip@zeitwerk-home.de>, red-signature logo.
    pub fn zeitwerk() -> Identity {
        Identity { key: "zeitwerk".into(), from: "Philip Drozd <philip@zeitwerk-home.de>".into(), reply_to: Some("philip@zeitwerk-home.de".into()), logo: Some(PathBuf::from(ZEITWERK_LOGO)), logo_alt: "Zeitwerk Home".into(), default_template: None }
    }
    /// Zeitwerk Home <support@zeitwerk-home.de>, red-signature logo.
    pub fn support() -> Identity {
        Identity { key: "support".into(), from: "Zeitwerk Home <support@zeitwerk-home.de>".into(), reply_to: Some("support@zeitwerk-home.de".into()), logo: Some(PathBuf::from(ZEITWERK_LOGO)), logo_alt: "Zeitwerk Home".into(), default_template: None }
    }
    /// Philip Drozd <pdrozd@quintlabs.com>, no logo.
    pub fn quintlabs() -> Identity {
        Identity { key: "quintlabs".into(), from: "Philip Drozd <pdrozd@quintlabs.com>".into(), reply_to: Some("pdrozd@quintlabs.com".into()), logo: None, logo_alt: String::new(), default_template: None }
    }
}

/// The Zeitwerk signature logo (since 2026-09-27, as in the old tool).
pub const ZEITWERK_LOGO: &str = "/home/julian/projects/zeitwerk-marketing/_assets/logo/red-signature.png";

/// Optional tabs. Custom and Sent Out are always on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Features {
    pub followup: bool,
    pub newsletter: bool,
    pub overview: bool,
}

/// Newsletter config: subscriber export folder and writer; `None` = empty list / "no writer configured".
/// `writer` is either a Claude Code skill file (`…/SKILL.md` or `….md`: run headless with the Arch `claude`
/// binary, port of `nl_generate.py`) or a command (`<program> [args…]`, brief on stdin, draft on stdout).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct NewsletterCfg {
    pub subscriber_source: Option<PathBuf>,
    pub writer: Option<String>,
}

/// One completed order the follow-up rule may mail, with its client (host data, see [`FollowupSource`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FollowupOrder {
    pub order_id: i64,
    /// Sale date `YYYY-MM-DD`.
    pub date: String,
    pub client_id: i64,
    pub client_name: Option<String>,
    pub email: Option<String>,
    pub kunden_nr: Option<String>,
    pub good_customer: bool,
    pub mail_sent: bool,
    pub archived: bool,
    pub order_kinds: Vec<String>,
    /// Legacy ledger refs of this order (e.g. `orders.source_product_notion_id`) — a legacy follow-up row under
    /// one of them counts as already sent.
    pub legacy_refs: Vec<String>,
    /// Legacy recipient keys of the client (e.g. `clients.notion_id`).
    pub legacy_keys: Vec<String>,
}

/// Host-supplied follow-up data (ADR 0022 §6): mod-mail cannot depend on an app's domain crate, so the app
/// implements this over its own tables. zwerk: `orders` (status `Abgeschlossen`, `date`) + `clients`
/// (`good_customer`, `mail_sent`, `email`).
pub trait FollowupSource: Send + Sync {
    /// Completed orders with a sale date in `[from, to]` (`YYYY-MM-DD`, inclusive), each with its client.
    fn completed_orders(&self, db: &Db, from: &str, to: &str) -> anyhow::Result<Vec<FollowupOrder>>;
    /// Set the client's `mail_sent` through the app's write door (`tower_core::write`) with `actor`.
    fn mark_mail_sent(&self, db: &Db, client_id: i64, actor: &str) -> anyhow::Result<()>;
    /// The Overview tab's customer panels (cards, order kinds, purchases by year, good_customer × mail_sent,
    /// duplicate e-mails) over the host's tables. `null` = no Overview data.
    fn overview(&self, _db: &Db) -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::Value::Null)
    }
}

/// One mailable newsletter recipient from the host: address + display name (may be empty).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NewsletterRecipient {
    pub email: String,
    pub name: String,
}

/// Host-supplied newsletter list (ADR 0034 §5): when an instance has one, the Newsletter tab's list, check, send and
/// "Abmelden" go through it and the Mailchimp CSV folder is ignored. zwerk: `clients` with `newsletter = 'Abonniert'`.
/// Local `mail_nl_unsub` rows stay an exclusion on top of it.
pub trait NewsletterSource: Send + Sync {
    /// Every address the host allows to be mailed (consent given). mod-mail still lower-cases, validates and
    /// de-duplicates them and drops local opt-outs. Called inside a read transaction.
    fn recipients(&self, c: &rusqlite::Connection) -> anyhow::Result<Vec<NewsletterRecipient>>;
    /// Record an opt-out in the host's data (through its write door, with `actor`). Returns how many host records
    /// changed; 0 = the address is not in the host's data (mod-mail then keeps a local opt-out instead).
    fn unsubscribe(&self, db: &Db, email: &str, actor: &str) -> anyhow::Result<usize>;
    /// Per-status counts for the tab's chips, e.g. `[("Abonniert", 370), ("Abgemeldet", 52)]`. Empty = no chips.
    fn counts(&self, _c: &rusqlite::Connection) -> anyhow::Result<Vec<(String, i64)>> {
        Ok(vec![])
    }
    /// Short label of the source shown on the tab (e.g. "Kunden · Newsletter = Abonniert").
    fn label(&self) -> String {
        String::new()
    }
}

/// An instance of the mail module — a config value (ADR 0022 §1).
#[derive(Clone)]
pub struct MailInstance {
    pub lang: Lang,
    /// Identities this instance sends as; the first is the default. A send for any other identity is refused.
    pub identities: Vec<Identity>,
    pub features: Features,
    pub newsletter: NewsletterCfg,
    pub followup_source: Option<Arc<dyn FollowupSource>>,
    /// Host newsletter list (ADR 0034); `None` = the CSV folder in `newsletter.subscriber_source` (or empty).
    pub newsletter_source: Option<Arc<dyn NewsletterSource>>,
    /// Env var that turns live sending on (`"on"`), e.g. `ZWERK_MAIL_SEND`. Off by default.
    pub send_env: &'static str,
    /// Env var that allows Resend reads (Verify / auto-recheck) while sending is off, e.g. `ZWERK_MAIL_VERIFY`.
    pub verify_env: &'static str,
    /// Env var that swaps in a fake transport (`on`) for a sandbox on a DB copy: "sends" are recorded with
    /// `fake-…` ids and nothing leaves the machine. Never set it on a live unit.
    pub fake_env: &'static str,
    /// Users allowed on the Mail routes (`None` = every logged-in user). The kernel's `permits()` lets every
    /// user through today, so the instance enforces "Mail is Philip's" itself (ADR 0022 decision).
    pub allowed_users: Option<Vec<String>>,
}

impl std::fmt::Debug for MailInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailInstance").field("lang", &self.lang).field("identities", &self.identities).field("features", &self.features).field("send_env", &self.send_env).finish()
    }
}

impl MailInstance {
    /// zwerk's instance: German, `zeitwerk` + `support`, all features, `ZWERK_MAIL_SEND`.
    pub fn zeitwerk(followup_source: Option<Arc<dyn FollowupSource>>, newsletter: NewsletterCfg) -> MailInstance {
        MailInstance {
            lang: Lang::De,
            identities: vec![Identity::zeitwerk(), Identity::support()],
            features: Features { followup: true, newsletter: true, overview: true },
            newsletter,
            followup_source,
            newsletter_source: None,
            send_env: "ZWERK_MAIL_SEND",
            verify_env: "ZWERK_MAIL_VERIFY",
            fake_env: "ZWERK_MAIL_FAKE",
            allowed_users: Some(vec!["philip".into()]),
        }
    }
    /// TriebWerk's instance: English, `quintlabs`, Custom + Newsletter (empty) + Sent Out, `TW_MAIL_SEND`.
    pub fn private() -> MailInstance {
        MailInstance {
            lang: Lang::En,
            identities: vec![Identity::quintlabs()],
            features: Features { followup: false, newsletter: true, overview: false },
            newsletter: NewsletterCfg::default(),
            followup_source: None,
            newsletter_source: None,
            send_env: "TW_MAIL_SEND",
            verify_env: "TW_MAIL_VERIFY",
            fake_env: "TW_MAIL_FAKE",
            allowed_users: None,
        }
    }
    /// The same instance with a host newsletter list (ADR 0034): recipients + "Abmelden" come from the host.
    pub fn with_newsletter_source(mut self, src: Arc<dyn NewsletterSource>) -> MailInstance {
        self.newsletter_source = Some(src);
        self
    }
    /// The same instance with `template` as the default custom template of identity `key` (a row of that
    /// identity without a template renders with it). An unknown key is a no-op.
    pub fn with_default_template(mut self, key: &str, template: &str) -> MailInstance {
        for i in self.identities.iter_mut().filter(|i| i.key == key) {
            i.default_template = Some(template.to_string());
        }
        self
    }
    /// The identity for a row: absent/empty → the default (first); unknown or not owned here → error.
    pub fn identity(&self, key: Option<&str>) -> anyhow::Result<&Identity> {
        let k = key.map(|s| s.trim().to_lowercase()).unwrap_or_default();
        if k.is_empty() {
            return self.identities.first().ok_or_else(|| anyhow::anyhow!("mail instance has no identity"));
        }
        self.identities.iter().find(|i| i.key == k).ok_or_else(|| anyhow::anyhow!("identity: {k:?} is not sent from this instance (owned: {})", self.identity_keys().join(", ")))
    }
    /// May `user` use the Mail routes?
    pub fn allows(&self, user: &str) -> bool {
        self.allowed_users.as_ref().is_none_or(|v| v.iter().any(|u| u.eq_ignore_ascii_case(user.trim())))
    }
    pub fn identity_keys(&self) -> Vec<&str> {
        self.identities.iter().map(|i| i.key.as_str()).collect()
    }
    /// Sending on? `<send_env>=on`, or the sandbox's fake transport (`<fake_env>=on`, never reaches anyone).
    pub fn send_enabled(&self) -> bool {
        env_on(self.send_env) || self.fake_transport()
    }
    /// Sandbox fake transport switched on?
    pub fn fake_transport(&self) -> bool {
        env_on(self.fake_env)
    }
    /// Resend reads allowed? Real sending on, or `<verify_env>=on` (the fake transport never turns them on).
    pub fn verify_enabled(&self) -> bool {
        env_on(self.send_env) || env_on(self.verify_env)
    }
}

fn env_on(name: &str) -> bool {
    std::env::var(name).map(|v| v.trim().eq_ignore_ascii_case("on")).unwrap_or(false)
}

/// The instance of this process (MCP tools are plain `fn`s without state, so they read it from here). One
/// mail instance per binary; the first [`MailModule::new`] wins.
static INSTANCE: OnceLock<Arc<MailInstance>> = OnceLock::new();

pub(crate) fn process_instance() -> anyhow::Result<Arc<MailInstance>> {
    INSTANCE.get().cloned().ok_or_else(|| anyhow::anyhow!("mail module not registered in this binary"))
}

/// The module. `MailModule::new(MailInstance::zeitwerk(..))` in zwerk, `MailModule::new(MailInstance::private())`
/// in TriebWerk.
pub struct MailModule {
    pub inst: Arc<MailInstance>,
    transport: Arc<dyn Transport>,
}

impl MailModule {
    pub fn new(inst: MailInstance) -> MailModule {
        let t: Arc<dyn Transport> = if inst.fake_transport() { Arc::new(transport::SandboxTransport::default()) } else { Arc::new(ResendTransport::default()) };
        Self::with_transport(inst, t)
    }
    /// Same, with an explicit transport (tests, a mock server).
    pub fn with_transport(inst: MailInstance, transport: Arc<dyn Transport>) -> MailModule {
        let inst = Arc::new(inst);
        let _ = INSTANCE.set(inst.clone());
        mcp::set_transport(transport.clone());
        MailModule { inst, transport }
    }
}

impl Module for MailModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Mail"
    }
    fn permission(&self) -> Option<&'static str> {
        Some(PERMISSION)
    }
    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }
    fn seed(&self, c: &rusqlite::Connection) -> anyhow::Result<()> {
        store::seed_default_template(c, self.inst.lang)?;
        if self.inst.features.followup {
            followup::seed_templates(c)?;
        }
        Ok(())
    }
    #[cfg(feature = "web")]
    fn routes(&self, host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(host, self.inst.clone(), self.transport.clone()))
    }
    fn mcp_tools(&self) -> Vec<McpTool> {
        mcp::tools()
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/mail.js"))
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("~/projects/tower-modules/crates/mod-mail")
    }
}

/// Test helpers: a throwaway DB with the module's tables.
#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        let dir = std::env::temp_dir().join(format!("mod-mail-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();
        db.write(|c| {
            tower_core::migrate_module(c, ID, MIGRATIONS)?;
            store::seed_default_template(c, Lang::De)
        })
        .unwrap();
        TempDb { db, dir }
    }
    pub fn zeitwerk() -> MailInstance {
        let mut i = MailInstance::zeitwerk(None, NewsletterCfg::default());
        // tests never depend on the real logo file
        for id in &mut i.identities {
            id.logo = None;
        }
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_ownership_and_env_flag() {
        let z = testutil::zeitwerk();
        assert_eq!(z.identity(None).unwrap().key, "zeitwerk");
        assert_eq!(z.identity(Some(" Support ")).unwrap().key, "support");
        assert!(z.identity(Some("quintlabs")).unwrap_err().to_string().contains("not sent from this instance"));
        let p = MailInstance::private();
        assert_eq!(p.identity(None).unwrap().from, "Philip Drozd <pdrozd@quintlabs.com>");
        assert!(p.identity(Some("zeitwerk")).is_err());
        // an env var nobody sets: sending stays off
        let mut off = testutil::zeitwerk();
        off.send_env = "MOD_MAIL_TEST_NEVER_SET_SEND";
        off.verify_env = "MOD_MAIL_TEST_NEVER_SET_VERIFY";
        off.fake_env = "MOD_MAIL_TEST_NEVER_SET_FAKE";
        assert!(!off.send_enabled() && !off.verify_enabled());
        // the sandbox fake: sending works (nothing leaves), provider reads stay off
        off.fake_env = "MOD_MAIL_TEST_FAKE_ON";
        // SAFETY: a unique test-only variable
        unsafe { std::env::set_var("MOD_MAIL_TEST_FAKE_ON", "on") };
        assert!(off.send_enabled() && off.fake_transport() && !off.verify_enabled());
        assert!(z.allows("Philip") && !z.allows("artur") && p.allows("anyone"));
    }

    #[test]
    fn module_shape() {
        let m = MailModule::with_transport(testutil::zeitwerk(), Arc::new(FakeTransport::new()));
        assert_eq!((m.id(), m.permission()), ("mail", Some("mail")));
        assert_eq!(m.migrations().len(), 3);
        let names: Vec<_> = m.mcp_tools().iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["mail_draft", "mail_preview", "mail_send", "mail_test", "mail_status", "mail_sent_out", "mail_inbox", "mail_read", "mail_brief", "mail_attachments", "mail_inbox_sync"]);
        for t in m.mcp_tools() {
            let d = (t.def)();
            assert_eq!(d["name"], t.name);
            assert!(d["inputSchema"].is_object());
        }
        assert!(m.ui_js().unwrap().contains("zw.pages.mail"));
    }
}
