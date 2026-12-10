/* Modlab (shared crate mod-modlab, ADR 0042/0044) — `#modlab`: the playground. The overview is a grid of square icon
   tiles, one per experiment (active and parked alike; status, dates and plan live in the kernel tooltip).
   `#modlab&x=<slug>` mounts one experiment: its index.html, its style.css (scoped), its main.js (ES module, dynamic
   import — only now, never in /modules.js). Leaving runs the experiment's cleanups and removes its root and style.
   Served inside /modules.js after app.js, so it uses the kernel globals: h, $, api, toast, fail, ask, S, renderSide,
   pageTitle, pageHash, closeDetail, waitBox. Last item of the app's nav (AppSpec.nav); ⌘O finds it by `keywords` too.
   Strings: own DE/EN table by the app language (ADR 0018: zwerk German, TriebWerk English).
   Every helper is prefixed `ml…`: a bare `load`/`render` would shadow the kernel global. */
(() => {
  const BASE = '/api/m/modlab';
  // shown = the slug on screen ('' = the grid, undefined = nothing yet); seq = the latest route; cur = the mounted experiment
  const ML = { shown: undefined, seq: 0, cur: null };
  const onPage = () => S.review && S.page === 'modlab';
  const isOurs = () => /^#modlab(&|$)/.test(location.hash);
  const mlArg = () => (isOurs() ? new URLSearchParams(location.hash.slice(1)).get('x') || '' : '');

  const ML_T = {
    en: {
      status: 'Status', created: 'Created', backend: 'Backend', yes: 'yes', no: 'no', plan: 'Plan', experiment: 'Experiment',
      active: 'active', parked: 'parked', del: 'Delete', empty: 'No experiments yet.',
      back: 'All experiments', backTip: 'Back to the experiment grid',
      dropAsk: (s, n) => `Delete the stored data of "${s}"? Its ${n} ${n === 1 ? 'key goes' : 'keys go'} for good.`,
      dropped: s => `Stored data of ${s} deleted`,
      dev: env => `Dev: experiments are read from ${env} on every request.`,
      orphan: (s, n, at) => `${s}: ${n} stored ${n === 1 ? 'key' : 'keys'}, no experiment folder (last change ${at})`,
      missing: s => `No experiment "${s}"`,
    },
    de: {
      status: 'Status', created: 'Erstellt', backend: 'Backend', yes: 'ja', no: 'nein', plan: 'Plan', experiment: 'Experiment',
      active: 'aktiv', parked: 'geparkt', del: 'Löschen', empty: 'Noch keine Experimente.',
      back: 'Alle Experimente', backTip: 'Zurück zur Experiment-Übersicht',
      dropAsk: (s, n) => `Gespeicherte Daten von „${s}“ löschen? ${n === 1 ? 'Der Schlüssel geht' : `Alle ${n} Schlüssel gehen`} endgültig verloren.`,
      dropped: s => `Gespeicherte Daten von ${s} gelöscht`,
      dev: env => `Dev: Experimente werden bei jeder Anfrage aus ${env} gelesen.`,
      orphan: (s, n, at) => `${s}: ${n} gespeicherte${n === 1 ? 'r' : ''} Schlüssel, kein Experiment-Ordner (letzte Änderung ${at})`,
      missing: s => `Kein Experiment „${s}“`,
    },
  };
  /** String `k` in the app language; a function entry gets `args`. */
  function mlT(k, ...args) {
    let lang; try { lang = S.lang; } catch { /* before boot */ }
    lang = lang || document.documentElement.lang || 'en';
    const s = (ML_T[lang] || ML_T.en)[k] ?? ML_T.en[k];
    return typeof s === 'function' ? s(...args) : s;
  }

  const CSS = `
/* #view is overflow:hidden (the kernel's pages bring their own scroll box, like .scroll): the grid and every
   mounted experiment fill it and scroll themselves */
.ml-wrap,[data-modlab]{position:absolute;inset:0;overflow:auto}
.ml-wrap{padding:16px}
.ml-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(96px,1fr));gap:12px}
.ml-tile{aspect-ratio:1;display:grid;place-items:center;border:1px solid var(--line);border-radius:var(--radius);cursor:pointer;color:var(--ink);text-decoration:none;box-sizing:border-box}
.ml-tile:hover,.ml-tile:focus-visible{border-color:var(--line-strong);background:var(--raised);outline:none}
.ml-ico{width:48px;height:48px;background:currentColor;mask:center / contain no-repeat;pointer-events:none}
.ml-img{width:48px;height:48px;object-fit:contain;pointer-events:none}
.ml-mono{font-size:1.6rem;font-weight:600;letter-spacing:.04em;pointer-events:none}
.ml-notes{margin-top:24px;display:grid;font-size:.9rem}
.ml-line{display:flex;align-items:center;gap:12px;padding:6px 0;border-top:1px solid var(--line);color:var(--ink-2)}
.ml-line.ml-err{color:var(--warn)}
.ml-empty{color:var(--muted)}
`;
  if (!document.getElementById('ml-style')) { const st = document.createElement('style'); st.id = 'ml-style'; st.textContent = CSS; document.head.append(st); }

  const asset = (slug, p) => `${BASE}/assets/${slug}/${p}`;
  /** Two letters of the title: the first letters of its first two words, else its first two characters. */
  const mlMono = t => { const w = String(t).trim().split(/\s+/).filter(Boolean); return (w.length > 1 ? [...w[0]][0] + [...w[1]][0] : [...(w[0] || '?')].slice(0, 2).join('')).toUpperCase(); };
  async function mlText(slug, file) {
    const r = await fetch(asset(slug, file));
    if (!r.ok) throw new Error(`${slug}/${file}: ${r.status}`);
    return r.text();
  }

  /* ── the overview grid ──────────────────────────────────────────────────────────────────────────────── */
  function mlTile(e) {
    const href = `#modlab&x=${e.slug}`;
    // an SVG icon is painted in the text colour through a mask (dark and light theme alike); a PNG keeps its colours
    const icon = !e.icon ? h('span', { class: 'ml-mono', 'aria-hidden': 'true' }, mlMono(e.title))
      : e.icon.endsWith('.svg') ? h('span', { class: 'ml-ico', style: `mask-image:url("${asset(e.slug, e.icon)}")` })
      : h('img', { class: 'ml-img', src: asset(e.slug, e.icon), alt: '' });
    const rows = [[mlT('status'), mlT(e.status) ?? e.status], [mlT('created'), e.created], [mlT('backend'), mlT(e.has_backend ? 'yes' : 'no')]];
    if (e.plan) rows.push([mlT('plan'), e.plan]);
    // kernel tooltip (ADR 0020): the spec on the element AND a data-tip anchor attribute
    return h('a', { class: 'ml-tile', href, 'data-href': href, 'data-title': e.title, 'aria-label': e.title, 'data-slug': e.slug, 'data-tip': '',
      tip: { kind: 'object', head: e.title, body: e.summary, sections: [{ head: mlT('experiment'), rows }] } }, icon);
  }
  async function mlDropOrphan(o) {
    if (!await ask(mlT('dropAsk', o.slug, o.keys), mlT('del'))) return;
    try { await api(`${BASE}/kv/${encodeURIComponent(o.slug)}`, { method: 'DELETE' }); toast(mlT('dropped', o.slug), '', null, false); }
    catch (e) { fail(e); }
    ML.shown = undefined; mlRoute();
  }
  async function mlGrid(seq) {
    pageTitle('modlab'); $('#bar').innerHTML = '';
    const v = $('#view'); v.replaceChildren(waitBox());
    let l, o;
    try { [l, o] = await Promise.all([api(`${BASE}/experiments`), api(`${BASE}/orphans`)]); }
    catch (e) { fail(e); return; }
    if (seq !== ML.seq || !onPage()) return;
    const notes = [];
    if (l.dev) notes.push(h('div', { class: 'ml-line' }, mlT('dev', l.dev_env)));
    for (const err of l.errors) notes.push(h('div', { class: 'ml-line ml-err' }, err));
    for (const x of o.orphans) notes.push(h('div', { class: 'ml-line ml-orphan', 'data-slug': x.slug },
      h('span', {}, mlT('orphan', x.slug, x.keys, x.updated_at.slice(0, 10))),
      h('button', { class: 'btn sm', type: 'button', onclick: () => mlDropOrphan(x) }, mlT('del'))));
    v.replaceChildren(h('div', { class: 'ml-wrap' },
      l.experiments.length ? h('div', { class: 'ml-grid' }, l.experiments.map(mlTile)) : h('p', { class: 'ml-empty' }, mlT('empty')),
      notes.length ? h('div', { class: 'ml-notes' }, notes) : null));
  }

  /* ── one experiment ─────────────────────────────────────────────────────────────────────────────────── */
  /** What main.js's mount(root, ctx) gets. Kernel api() under the hood: CSRF handled, 401 → login. */
  function mlCtx(slug, root, cur) {
    const kvUrl = k => `${BASE}/kv/${slug}/${encodeURIComponent(k)}`;
    return Object.freeze({
      slug, root,
      asset: p => asset(slug, p),
      api: (p, opt) => api(`${BASE}/x/${slug}${p}`, opt),
      kv: Object.freeze({
        get: async (k, fallback) => { try { return (await api(kvUrl(k))).value; } catch (e) { if (e.status === 404) return fallback; throw e; } },
        put: (k, v) => api(kvUrl(k), { method: 'PUT', body: v ?? null }),
        del: k => api(kvUrl(k), { method: 'DELETE' }).then(r => r.deleted),
        list: () => api(`${BASE}/kv/${slug}`).then(r => r.items),
      }),
      // registered after the experiment closed already (a late async mount): run at once
      onLeave: fn => { if (ML.cur === cur) cur.leave.push(fn); else fn(); },
    });
  }
  async function mlOpen(slug, seq) {
    let l;
    try { l = await api(`${BASE}/experiments`); } catch (e) { fail(e); return; }
    if (seq !== ML.seq || !onPage()) return;
    const e = l.experiments.find(x => x.slug === slug);
    if (!e) { toast(mlT('missing', slug), 'err'); history.replaceState(null, '', '#modlab'); ML.shown = undefined; mlRoute(); return; }
    pageTitle('modlab', e.title);
    $('#bar').replaceChildren(h('button', { class: 'btn', type: 'button', title: mlT('backTip'), onclick: () => { location.hash = '#modlab'; } }, mlT('back')));
    $('#view').replaceChildren(waitBox());
    let html, css;
    try { [html, css] = await Promise.all([e.html ? mlText(slug, 'index.html') : '', e.css ? mlText(slug, 'style.css') : '']); }
    catch (err) { fail(err); return; }
    if (seq !== ML.seq || !onPage()) return;
    const root = h('div', { 'data-modlab': slug });
    let inner = root, style = null;
    if (e.isolate === 'shadow') {
      // clean slate: only /app.css (theme tokens, .btn) inside; kernel tooltips and delegated handlers do not reach in
      const sr = root.attachShadow({ mode: 'open' });
      inner = h('div', { class: 'ml-shadow' });
      sr.append(h('link', { rel: 'stylesheet', href: '/app.css' }), h('style', {}, css), inner);
    } else if (css) {
      style = h('style', { 'data-modlab-style': slug }, `@scope ([data-modlab="${slug}"]) {\n${css}\n}`);
      document.head.append(style);
    }
    inner.innerHTML = html;   // the experiment's own reviewed markup; scripts in it never run (CSP + innerHTML)
    const cur = ML.cur = { slug, root, style, leave: [] };
    $('#view').replaceChildren(root);
    if (!e.js) return;
    try {
      const mod = await import(asset(slug, 'main.js'));
      if (ML.cur !== cur) return;
      const done = await mod.mount?.(inner, mlCtx(slug, inner, cur));
      if (typeof done === 'function') { if (ML.cur === cur) cur.leave.push(done); else done(); }
    } catch (err) { console.error(err); toast(`Experiment ${slug}: ${err.message}`, 'err'); }
  }
  /** Close the mounted experiment: its cleanups first (they may still read the DOM), then its root and style. */
  function mlUnmount() {
    const c = ML.cur; if (!c) return;
    ML.cur = null;
    for (const fn of c.leave.splice(0)) { try { fn(); } catch (e) { console.error(e); } }
    c.root.remove(); c.style?.remove();
  }

  /* ── routing: #modlab = the grid, #modlab&x=<slug> = one experiment ─────────────────────────────────── */
  function mlRoute() {
    const want = mlArg();
    if (want === ML.shown) return;
    ML.shown = want;
    const seq = ++ML.seq;
    mlUnmount();
    return want ? mlOpen(want, seq) : mlGrid(seq);
  }
  function mlShow() {
    if (S.detail || $('#detail').classList.contains('open')) closeDetail();
    S.review = true; S.page = 'modlab'; S.start = false; S.hist = false; S.doc = null; renderSide();
    if (!isOurs()) pageHash('#modlab');
    $('#title').title = ''; $('#tabs').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = true;
    ML.shown = undefined;   // the kernel calls show() when the page is (re)entered: always draw it fresh
    mlRoute();
  }

  zw.pages.modlab = { title: 'Modlab', icon: '🧪', show: mlShow, addr: () => '#modlab' + (ML.shown ? `&x=${ML.shown}` : ''),
    keywords: 'modlab playground experiment prototype try idea spielwiese prototyp ausprobieren idee' };

  // the kernel's own listener only calls show() when another page was open; switching grid ↔ experiment is ours
  addEventListener('hashchange', () => { if (onPage() && isOurs()) mlRoute(); });
  // another page took #view (header nav, ⌘O, Back): the experiment closes with it
  new MutationObserver(() => { if (ML.cur && !ML.cur.root.isConnected) { mlUnmount(); ML.shown = undefined; } })
    .observe(document.getElementById('view'), { childList: true });
})();
