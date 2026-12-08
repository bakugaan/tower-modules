# mod-modlab — the experiment playground (`#modlab`)

An idea for a module, tool or feature is tried here as an **experiment**: one folder that runs inside the real app
with real data and can be dropped or graduated without having touched anything else. Modlab is the last item of
the app's nav; ⌘O finds it too ("modlab", "experiment", "playground", "spielwiese"). The page shows every
experiment as a square icon tile (hover = title, summary, status, created, backend, plan); a click opens
`#modlab&x=<slug>`. Rules: ADR 0042 (`zwerk-doc/decisions/0042-modlab-experiments-contained-in-one-module.md`,
experiment contract + containment) and ADR 0044 (`…/0044-modlab-shared-shell-experiments-per-app.md`, this shell
shared, experiments per app). Docs: `zwerk-doc/modules/modlab.md`.

## Shell and experiments

This crate is the shell only: page, grid, mounting, CSS isolation, KV store, asset serving, manifest validation,
dev-dir override, orphan list. It holds no experiment (its `tests/fixtures/experiments/starter` is a test copy).
Each app keeps its experiments in its own experiments crate and hands them to its instance:

| App | Experiments crate | Env prefix | UI |
|---|---|---|---|
| TriebWerk | `crates/tw-modlab/experiments/<slug>/` | `TW` | English |
| zwerk | `crates/zwerk-modlab/experiments/<slug>/` | `ZWERK` | German |

An experiments crate is `build.rs` = `modlab_embed::embed(<crate>/experiments)` (crate `modlab-embed`, the one
embedding walk), `src/backends.rs` (one `#[path]` module line + one table entry per `server.rs`) and `src/lib.rs`:

```rust
pub use mod_modlab::{Ctx, blocking, kv};
mod backends;
include!(concat!(env!("OUT_DIR"), "/assets.rs"));
pub static EXPERIMENTS: mod_modlab::Experiments = mod_modlab::Experiments { assets: ASSETS, backends: backends::BACKENDS };
```

It depends on `mod-modlab` with `features = ["web"]` (backends are axum routers) and calls
`mod_modlab::assert_experiments_crate(&EXPERIMENTS, <experiments dir>, include_str!("backends.rs"))` in one test.
The app registers `ModlabModule::new(ModlabInstance { app, env_prefix, lang, experiments: &<crate>::EXPERIMENTS })`
and puts `"modlab"` last in its `AppSpec.nav`. Below, `crates/<app>-modlab` stands for the app's experiments crate.

## New experiment

```sh
cp -r crates/<app>-modlab/experiments/starter crates/<app>-modlab/experiments/<slug>
```

Then edit `experiment.toml` (title, summary, `status = "active"`, today's `created`, the plan), replace `icon.svg`,
and either register `server.rs` in `crates/<app>-modlab/src/backends.rs` (one `#[path]` module line + one table
entry) or delete `server.rs` if the experiment has no backend. Nothing else in the repo changes.

## The folder `experiments/<slug>/`

Slug = folder name, `^[a-z][a-z0-9-]{1,40}$`.

| File | |
|---|---|
| `experiment.toml` | required: `title`, `summary`, `status = "active" \| "parked"`, `created = "YYYY-MM-DD"`, optional `plan = "@triebwerk/plans:<id>"` (the plan's pipette token; shown as text), optional `isolate = "scope" \| "shadow"` (default `scope`). Unknown keys are refused. Title and summary in the app's language. |
| `icon.svg` / `icon.png` | optional, square: the tile. An SVG is painted in the theme's text colour (CSS mask), so draw it with one colour (`currentColor`); a PNG keeps its colours. None → a two-letter monogram of the title. |
| `index.html` | markup put into the experiment's root. Inline scripts never run (CSP). The root fills the page below the bar and scrolls itself (`position: absolute; inset: 0; overflow: auto`): lay content out top-down, no own page scroll box needed. |
| `style.css` | scoped to the root (below). No `@import` (it cannot sit inside `@scope`). |
| `main.js` | ES module: `export function mount(root, ctx)`, optionally returning a cleanup function. Other `*.js` files import relatively (`import { x } from './util.js'`); any other file of the folder by URL via `ctx.asset('file.png')`. |
| `server.rs` | optional backend: `pub fn routes(ctx: crate::Ctx) -> axum::Router`, nested under `/api/m/modlab/x/<slug>`. Needs its line in `src/backends.rs`. |

At least one of `index.html` / `main.js`. Every file but `*.rs` and dotfiles is embedded into the binary
(`modlab-embed`); nothing is added to `/modules.js` — the files load only when the experiment opens.

### `ctx` (browser)

| | |
|---|---|
| `ctx.slug`, `ctx.root` | the slug; the element holding `index.html` (inside the shadow root with `isolate = "shadow"`) |
| `ctx.asset(path)` | URL of a file of the folder |
| `ctx.api(path, opts)` | kernel `api()` on `/api/m/modlab/x/<slug><path>` (JSON, CSRF handled) |
| `ctx.kv.get(key, fallback)` · `put(key, value)` · `del(key)` · `list()` | the experiment's key-value namespace: any JSON ≤ 1 MiB, key `^[A-Za-z0-9._-]{1,128}$`; `list()` = `[{key, bytes, updated_at}]` |
| `ctx.onLeave(fn)` | run `fn` when the experiment closes (with the returned cleanup) |

Kernel globals (`h`, `api`, `toast`, `ask`, `S`) stay usable. A module's top-level names are private, so an
experiment cannot shadow a kernel global by accident. Everything an experiment starts — timers, listeners on
`document`/`window`, observers, global state — it must stop in its cleanup or an `onLeave` function: the shell runs
them when another page or experiment takes the view, but cannot enforce them. The starter shows both.

### `Ctx` (backend)

`crate::Ctx { slug, host, kv, env_prefix }` (re-exported from `mod-modlab`): `host.db` (read freely), `kv`
(`get/put/del/list`, blocking: wrap in `crate::blocking(…)`), `ctx.actor()` = `modlab:<slug>`, `ctx.flag("NET")`
= `<PREFIX>_MODLAB_<SLUG>_NET=on` (`TW_MODLAB_STARTER_NET`, `ZWERK_MODLAB_STARTER_NET`).

### CSS isolation

- `scope` (default): the shell wraps `style.css` in `@scope ([data-modlab="<slug>"]) { … }`. Kernel styles still
  apply inside (buttons, inputs, theme tokens like `--radius`, `--line`, `--ink`); the experiment's rules reach
  nothing outside its root.
- `shadow`: the root gets an open shadow root with `/app.css` linked inside, then `style.css`. A clean slate — but
  kernel tooltips, delegated click handlers and the pipette do not reach into a shadow root.

## Containment rules (ADR 0042, per app since ADR 0044)

Paths are relative to the app's experiments crate.

1. An experiment touches only its folder, plus at most one `src/backends.rs` line and `Cargo.toml` dependency lines
   tagged `# experiment <slug>`. Its third-party deps go into the experiments crate's `Cargo.toml` directly, not
   `[workspace.dependencies]`, so dropping it stays local.
2. No migrations, entities, MCP tools, row actions, job kinds, write hooks, `zw.pages` entries, `zwHook`
   registrations or edits to `#side`. Persistence = `modlab_kv` only (`ctx.kv`).
3. Reading app data: kernel REST (`api('/api/rows/…')`) or `host.db` read-only. Writing real rows: kernel REST
   from the browser (user actor, undo works) or `tower_core::write` with actor `modlab:<slug>`, one batch per
   action, `host.emit` after the commit.
4. The outside world (mail, network, queue leases, GPU) stays off unless `<PREFIX>_MODLAB_<SLUG>_…=on` is set.
5. Graduation = a normal module via `zwerk-doc/platform/new-module.md` (own crate, own migrations, own doc page);
   the experiment folder is deleted in the same branch; its KV data is migrated by the new module's migration or
   dropped from the orphan list.
6. Drop = delete the folder (+ its registry and dep lines); git history keeps it. Its stored data then shows below
   the grid as orphaned, with a Delete button. Parked = kept but idle.
7. A branch that only touches experiments (`experiments/**`, its `src/backends.rs` line, its `# experiment <slug>`
   dep lines) needs no version note / changelog in either app. Changes to this shell (page, routes, KV,
   `modlab-embed`) are `tower-modules` changes with the normal kernel deploy order.
8. No MCP tools for experiments; an app's MCP binary does not need to link Modlab at all.
9. An experiment never lands in `tower-modules`: one app's ideas are never compiled into the other app's binary.

## Dev loop

`<PREFIX>_MODLAB_DIR=<path to an experiments/ dir>` (sandbox only, never in a live unit) makes `/experiments` and
`/assets` read from disk on every request (`Cache-Control: no-store`): static experiments are edited and reloaded
without a rebuild, and new ones appear without one. `main.js` changes need a browser reload (the browser keeps an
imported module for the page's life). Backends always need a rebuild.

## Routes (`/api/m/modlab`, behind login + CSRF)

`GET /experiments` (`{dev, dev_env, experiments, errors}`) · `GET /assets/{slug}/{*path}` (ETag, `no-cache`) ·
`/x/{slug}/…` · `GET /kv/{slug}` · `GET|PUT|DELETE /kv/{slug}/{key}` · `GET /orphans` · `DELETE /kv/{slug}`
(orphans only, else 409).
