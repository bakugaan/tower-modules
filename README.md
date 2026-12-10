# tower-modules

Shared modules for the tower apps (zwerk, TriebWerk): one crate per module, compiled into each app that
wants it, each app running its own **instance** with its own config and its own tables (ADR 0016 §7,
ADR 0022).

**No licence yet. Local only — never pushed, no remote.** The apps depend on it by
`git = "file:///home/julian/projects/tower-modules", tag = "v…"` (like `tower-core`).

| Crate | Module id | What |
|---|---|---|
| `crates/mod-mail` | `mail` | Custom mail queue, Sent Out (send ledger + Resend evidence), Resend transport behind a trait. zwerk = Zeitwerk instance (DE, `zeitwerk`+`support`), TriebWerk = private instance (EN, `quintlabs`) |
| `crates/mod-repos` | `repos` | The repositories behind the app: sidebar version-badge tooltip + wiki pages `repos` / `repo:<name>` (git history, read-only). Instance = app name/version, repo list, the app's workspace `Cargo.toml` (`include_str!`, pinned tags), root env var, UI language. zwerk (DE, `ZWERK_REPOS_ROOT`), TriebWerk (EN, `TW_REPOS_ROOT`) |
| `crates/mod-dossier` | `dossier` | One master-data page per entity (ADR 0027): `dossier` + `dossier_fact` (dated values, history not deletion) + `dossier_key` (fixed vocabulary), documents via tower-files, MCP `dossier`/`fact`/`fact_set`/`dossier_attach`, YAML seed import + vault export; door rows via `dossier.opens` (an internal address a plain click opens) and the `network` keys `wifi_ssid` / `internet` (ADR 0043). zwerk = Zeitwerk instance (DE, Zeitwerk Home + its legal entities), TriebWerk = private instance (EN, everything else) |
| `crates/mod-modlab` | `modlab` | The 🧪 Modlab playground shell (ADR 0042, 0044): `#modlab` icon grid, experiment mounting + CSS isolation, `modlab_kv` store, asset serving, manifest validation, dev dir `<PREFIX>_MODLAB_DIR`, orphan list. No experiments here: each app hands in the `Experiments` of its own experiments crate. zwerk (DE, `ZWERK`, `crates/zwerk-modlab`), TriebWerk (EN, `TW`, `crates/tw-modlab`) |
| `crates/modlab-embed` | — | Build helper (no deps) of every experiments crate: embeds `experiments/` into `$OUT_DIR/assets.rs` (dotfiles and `*.rs` skipped) |

## Rules

- Kernel only: a crate here depends on `tower-core` (same tag as the apps) and third-party crates — never on
  an app crate (`zwerk-domain`, `tw-server`, …). Host data comes in through a host trait
  (`mod_mail::FollowupSource`).
- Live effects are off unless the app's env flag is on (`ZWERK_MAIL_SEND=on` / `TW_MAIL_SEND=on`, set only in
  the live unit). Tests use the fake transport only.
- Prove: `cargo test --workspace && cargo build`.
