# tower-modules

Shared modules for the tower apps (zwerk, TriebWerk): one crate per module, compiled into each app that
wants it, each app running its own **instance** with its own config and its own tables (ADR 0016 §7,
ADR 0022).

**No licence yet. Local only — never pushed, no remote.** The apps depend on it by
`git = "file:///home/julian/projects/tower-modules", tag = "v…"` (like `tower-core`).

| Crate | Module id | What |
|---|---|---|
| `crates/mod-mail` | `mail` | Custom mail queue, Sent Out (send ledger + Resend evidence), Resend transport behind a trait. zwerk = Zeitwerk instance (DE, `zeitwerk`+`support`), TriebWerk = private instance (EN, `quintlabs`) |

## Rules

- Kernel only: a crate here depends on `tower-core` (same tag as the apps) and third-party crates — never on
  an app crate (`zwerk-domain`, `tw-server`, …). Host data comes in through a host trait
  (`mod_mail::FollowupSource`).
- Live effects are off unless the app's env flag is on (`ZWERK_MAIL_SEND=on` / `TW_MAIL_SEND=on`, set only in
  the live unit). Tests use the fake transport only.
- Prove: `cargo test --workspace && cargo build`.
