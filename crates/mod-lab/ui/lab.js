/* mod-lab Image Lab module UI (crate mod-lab, ADR 0006 / 0026 / 0029) — the cockpit PAGE.
   Served inside /modules.js after app.js and views.js, so it uses their globals:
   h, api, toast, fail, openDetail, openIn, pageHash, renderSide, renderCrumbs, closeDetail, S, M.

   A kernel page (ADR 0029 §4), never an overlay: the title goes to #title, the engine pill and the
   "AD-<nr>" back link to #bar, the cockpit to #view — the main nav stays visible in the base window,
   and in a utility window the kernel hides it. Addresses: #lab (upload), #lab&nr=<AD>[&img=<i>],
   #lab&ids=<row ids> (a set); the legacy #lab=<nr> is redirected at script load. Leaving = any other
   page / entity (the kernel replaces #view; the cockpit tears itself down — timer, keys, listeners).

   The cockpit: source strip (product images + own upload),
   tool tabs come from the module's tool registry (GET /api/m/lab/tools; labels from the kernel i18n), instant mirror buttons + px/data size under the stage
   (POST /transform, GET /info — no engine), queue tiles polling GET runs every 2 s
   (runs started via MCP show up too), Stop / JPG / PNG / Apply / new colour product.

   The front door is the instance's surface (ADR 0037; GET /api/m/lab/surface → rows | page | rows+page):
   rows — the two product row actions open #lab&nr= / #lab&ids=, the bare page is deep-link only;
   page — `lab` sits in the app's nav (no products table); rows+page (zwerk) — both doors at once.
   Bare #lab is always the upload cockpit: every run an upload run, no apply / new product — an
   upload run's result is its output file (the server refuses apply by the run's subject).
   Behaviour ported from hermes-web's imagelab.js (swatch = mean colour of the central 60 %,
   white plate); restyled on zwerk's app.css tokens. No inline handlers (CSP). */
(function () {
  'use strict';

  // Shortcut labels come from the central registry (ADR 0020 §7): every '⌘/Strg-…' hint below is
  // rendered from a display-only binding (no run → never dispatches; the keydown handlers in this
  // file stay the dispatchers), so a label can never drift from the combo it describes.
  const KEYS = (window.zw || {}).keys;
  if (KEYS) {
    KEYS.register({ id: 'lab.prev', combo: 'ArrowLeft' });
    KEYS.register({ id: 'lab.next', combo: 'ArrowRight' });
    KEYS.register({ id: 'lab.flip', combo: 'p' });
    KEYS.register({ id: 'lab.select_all', combo: 'mod+a' });
  }
  const K = id => (KEYS && KEYS.display(id)) || id;

  // ── legacy deep link #lab=<nr> → #lab&nr=<nr> (before the kernel's boot reads the page address) ──
  {
    const m = (location.hash || '').match(/^#lab=(\d+)(&wt=new)?$/);
    if (m) history.replaceState(null, '', '#lab&nr=' + m[1] + (m[2] || ''));
    // a broken lab hash (e.g. "#lab=undefined" bookmarked/reloaded from 0.6.0) is dropped at load
    else if (/^#lab=/.test(location.hash || '')) history.replaceState(null, '', location.pathname + location.search);
  }

  // Tool registry (ADR 0026): the ids and their i18n keys come from GET /api/m/lab/tools at load time.
  // Labels resolve through the kernel's global t() so each app renders them in its own UI language
  // (the kernel serves ui/i18n.js — the de/en table — before /modules.js); the id-only list below keeps
  // the tabs painting while the fetch is in flight or fails.
  const LAB_TOOLS_FALLBACK = [
    { id: 'freisteller', label_key: 'lab.tool.freisteller' },
    { id: 'bearbeiten', label_key: 'lab.tool.bearbeiten' },
    { id: 'umfaerben', label_key: 'lab.tool.umfaerben' },
    { id: 'factorize', label_key: 'lab.tool.factorize' },
  ];
  let LAB_TOOLS = LAB_TOOLS_FALLBACK;
  let MODE_LABEL = {};                        // tool id → label, refilled by useTools below
  // tile labels only (the tabs are the registry); `flip` = instant local mirror, no engine
  let RUN_LABEL = { flip: 'Gespiegelt' };
  // paint MODE_LABEL/RUN_LABEL from whatever tool list we have (registry or fallback)
  function useTools(list) {
    if (!Array.isArray(list) || !list.length) return;
    LAB_TOOLS = list;
    MODE_LABEL = {}; RUN_LABEL = { flip: 'Gespiegelt' };
    LAB_TOOLS.forEach(tool => { const lbl = t(tool.label_key) || tool.id; MODE_LABEL[tool.id] = lbl; RUN_LABEL[tool.id] = lbl; });
  }
  useTools(LAB_TOOLS_FALLBACK);
  api('/api/m/lab/tools').then(d => { useTools(d && d.tools); if (U && U.rebuildTabs) U.rebuildTabs(); }).catch(() => {});
  const OP_LABEL = { flip_h: '⇋ horizontal', flip_v: '⇵ vertikal' };
  const STATUS_LABEL = { pending: 'wartend', running: 'läuft', done: 'fertig', error: 'Fehler', cancelled: 'abgebrochen' };

  // ── styles (one injected <style>; style-src 'unsafe-inline' allows this) ────────────────────
  const CSS = `
.lab-page { position: absolute; inset: 0; background: var(--bg); color: var(--ink);
  display: flex; flex-direction: column; }
.lab-tile.deleting { opacity: .45; pointer-events: none; transition: opacity .15s; }
.lab-gomsg { font-size: var(--fs-sm2); margin: 0; min-height: 18px; color: var(--muted); }
.lab-gomsg.ok { color: var(--ok); } .lab-gomsg.warn { color: var(--warn); } .lab-gomsg.err { color: var(--bad); }
.lab-pill { font: var(--fs-xs) var(--font-mono); padding: 2px 8px; border-radius: var(--radius); border: 1px solid var(--line-strong);
  color: var(--muted); white-space: nowrap; }
.lab-pill.off { color: var(--bad); } .lab-pill.on { color: var(--ok); } .lab-pill.busy { color: var(--warn); }
.lab-back { flex: none; }
.lab-body { flex: 1; min-height: 0; display: grid; grid-template-columns: 320px 1fr 400px; }
.lab-left { border-right: 1px solid var(--line); overflow-y: auto; padding: 10px; display: flex;
  flex-direction: column; gap: 10px; min-width: 0; }
.lab-main { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
.lab-strip { display: flex; flex-wrap: wrap; gap: 6px; }
.lab-src { width: 76px; cursor: pointer; border: 2px solid transparent; border-radius: var(--radius); }
.lab-src.sel { border-color: var(--accent); }
.lab-src.cur:not(.sel) { border-color: var(--line-strong); }
.lab-src-nr { font: var(--fs-2xs) var(--font-mono); color: var(--muted); text-align: center; white-space: nowrap; overflow: hidden; }
.lab-src-none { height: 76px; display: flex; align-items: center; justify-content: center; font-size: var(--fs-2xs);
  color: var(--faint); background: var(--well); }
.lab-src img { width: 100%; height: 76px; object-fit: cover; display: block; background: var(--well); }
/* an uploaded 3D model has no thumbnail: a 3D chip + its size, never a broken <img> */
.lab-src.model { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 2px; height: 76px; background: var(--well); }
.lab-src-3d { font: 600 var(--fs-lg) var(--font-mono); color: var(--accent-ink); }
.lab-drop { border: 1px dashed var(--line-strong); border-radius: var(--radius); padding: 10px; text-align: center;
  color: var(--muted); cursor: pointer; font-size: var(--fs-sm); }
.lab-drop.over { border-color: var(--accent); color: var(--accent-ink); background: var(--accent-wash); }
.lab-filein { display: none; }
.lab-tabs { display: flex; flex-wrap: wrap; gap: 3px; }
.lab-field { display: flex; flex-direction: column; gap: 6px; }
.lab-field label { font-size: var(--fs-sm); color: var(--muted); }
.lab-hint { font-size: var(--fs-sm); color: var(--muted); margin: 0; }
.lab-in, .lab-ta { background: var(--well); border: 1px solid var(--line-strong); border-radius: var(--radius);
  padding: 4px 8px; min-width: 0; width: 100%; }
.lab-colorrow { display: flex; align-items: center; gap: 6px; }
.lab-swatch { width: 22px; height: 22px; border-radius: var(--radius); border: 1px solid var(--line-strong); flex: none;
  background: transparent; }
.lab-adv summary { cursor: pointer; font-size: var(--fs-sm); color: var(--muted); }
.lab-advrow { display: flex; align-items: center; gap: 6px; margin-top: 6px; }
.lab-advrow label { font-size: var(--fs-sm); color: var(--muted); width: 52px; flex: none; }
.lab-advrow input { width: 100px; }
.lab-stagebar { display: flex; flex-wrap: wrap; gap: 3px; padding: 6px 10px 0; }
.lab-stagebar .lab-sp { flex: 1; }
.lab-info { font: var(--fs-sm) var(--font-mono); color: var(--muted); padding: 0 10px 6px; min-height: 16px; }
.lab-info-file { overflow-wrap: anywhere; user-select: text; }
.lab-info-file b { color: var(--ink); font-weight: 600; }
.lab-stageview { flex: 1; min-height: 0; display: flex; align-items: center; justify-content: center; padding: 10px; position: relative; }
.lab-stage-img.boxable { cursor: crosshair; touch-action: none; user-select: none; }
.lab-box { position: absolute; border: 2px solid var(--accent); background: color-mix(in srgb, var(--accent) 14%, transparent);
  pointer-events: none; border-radius: var(--radius); }
.lab-stage-img { max-width: 100%; max-height: 100%; object-fit: contain; display: block; border-radius: var(--radius); }
.lab-stage-img.on-white { background-color: #fff; } /* stays white in both themes: judge it against shipping */
.lab-stage-empty { text-align: center; color: var(--muted); padding: 24px; }
.lab-queue { border-left: 1px solid var(--line); min-height: 0; overflow-y: auto; padding: 8px;
  display: flex; flex-direction: column; gap: 6px; }
.lab-queue-empty { color: var(--faint); font-size: var(--fs-sm); padding: 4px; }
.lab-tile { display: flex; gap: 10px; align-items: flex-start; border: 1px solid var(--line-strong);
  border-radius: var(--radius); padding: 8px; background: var(--surface); }
.lab-tile.done { cursor: pointer; }
.lab-tile.sel { border-color: var(--accent); }
.lab-thumb { width: 76px; height: 76px; flex: none; background: #fff; border-radius: var(--radius); }
.lab-thumb img { width: 76px; height: 76px; object-fit: contain; display: block; }
.lab-tinfo { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 3px; }
.lab-trow { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.lab-time { font: var(--fs-xs) var(--font-mono); color: var(--muted); }
.lab-chip { font-size: var(--fs-xs); padding: 1px 7px; border-radius: var(--radius); }
.lab-st-pending, .lab-st-running { background: var(--warn); color: var(--bg); }
.lab-st-done { background: var(--ok); color: var(--bg); }
.lab-st-error { background: var(--bad); color: var(--bg); }
.lab-st-cancelled { background: var(--muted); color: var(--bg); }
.lab-mcp { font-size: var(--fs-xs); color: var(--accent-ink); }
.lab-phase { color: var(--muted); font-size: var(--fs-sm); }
.lab-err { color: var(--bad); font-size: var(--fs-sm); overflow-wrap: anywhere; }
.lab-prompt { font-size: var(--fs-sm); color: var(--muted); overflow-wrap: anywhere; display: -webkit-box; -webkit-line-clamp: 3; -webkit-box-orient: vertical; overflow: hidden; }
.lab-tacts { display: flex; gap: 4px; flex-wrap: wrap; margin-top: 4px; }
.lab-tacts a { text-decoration: none; }
.lab-tacts .lab-sp { flex: 1; }
.lab-tacts + .lab-tacts { margin-top: 2px; }
/* multi-image runs (0.8.14): one card per run group, a thumb per image; ✓ = goes into Bild ersetzen */
.lab-src.multi { border-color: var(--accent); box-shadow: 0 0 0 1px var(--accent) inset; }
.lab-multi { font-size: var(--fs-sm); color: var(--accent-ink); }
.lab-gtile { flex-direction: column; gap: 6px; }
.lab-gthumbs { display: flex; flex-wrap: wrap; gap: 4px; }
.lab-gthumb { position: relative; width: 64px; height: 64px; background: #fff; border-radius: var(--radius); border: 2px solid transparent; cursor: pointer; }
.lab-gthumb img { width: 100%; height: 100%; object-fit: contain; display: block; }
.lab-gthumb.sel { border-color: var(--accent); }
.lab-gthumb.out img { opacity: .3; }
.lab-gthumb.wait { display: flex; align-items: center; justify-content: center; font: var(--fs-2xs) var(--font-mono); color: var(--muted); background: var(--well); cursor: default; }
.lab-gthumb.err { color: var(--bad); }
.lab-gpick { position: absolute; top: 2px; right: 2px; width: 18px; height: 18px; border-radius: var(--radius); border: 1px solid var(--line-strong);
  background: var(--surface); color: var(--ok); font-size: var(--fs-sm); line-height: 16px; text-align: center; padding: 0; cursor: pointer; }
.lab-gthumb.out .lab-gpick { color: var(--bad); }
.lab-multigrid { display: flex; flex-wrap: wrap; gap: 8px; justify-content: center; align-content: center; max-height: 100%; overflow: auto; }
.lab-multigrid img { width: 180px; height: 180px; object-fit: contain; background: #fff; border-radius: var(--radius); }
.lab-check { display: flex; align-items: center; gap: 6px; font-size: var(--fs-sm2); cursor: pointer; }
.lab-go-busy { display: inline-flex; align-items: center; justify-content: center; gap: 8px; }
.lab-go-busy .ql-loader { color: currentColor; }
/* responsive: 3 columns → narrower sidebars → queue under the stage → one scrolling column */
@media (max-width: 1400px) { .lab-body { grid-template-columns: 280px 1fr 390px; } }
@media (max-width: 1150px) { .lab-body { grid-template-columns: 280px 1fr; grid-template-rows: minmax(0, 1fr) auto; }
  .lab-left { grid-row: 1 / 3; }
  .lab-queue { border-left: 0; border-top: 1px solid var(--line); max-height: 38vh; } }
@media (max-width: 760px) { .lab-body { display: block; overflow-y: auto; }
  .lab-left { overflow: visible; border-right: 0; border-bottom: 1px solid var(--line); }
  .lab-main { min-height: 0; }
  .lab-stageview { height: 62vh; min-height: 260px; flex: none; }
  .lab-queue { overflow: visible; max-height: none; border-left: 0; border-top: 1px solid var(--line); } }
`;
  if (!document.getElementById('lab-css')) {
    const style = h('style', { id: 'lab-css' });
    style.textContent = CSS;
    document.head.appendChild(style);
  }

  // ── last-mode memory (replaces the old IndexedDB slot) ───────────────────────────────────────
  function lastGet() {
    try { return JSON.parse(localStorage.getItem('zwerk-lab-last') || 'null') || {}; } catch (e) { return {}; }
  }
  function lastSet(o) {
    try { localStorage.setItem('zwerk-lab-last', JSON.stringify(o)); } catch (e) { /* private mode */ }
  }

  // ── the single open cockpit (null = closed) ──────────────────────────────────────────────────
  let U = null;

  // A page never closes on Esc (ADR 0029; in a utility window the kernel's Esc / ⌘W close the window).
  // P flips the stage between a result and its original; ⌘/Strg+A selects every product image (not while typing)
  function escKey(e) {
    if ((e.key === 'a' || e.key === 'A') && (e.ctrlKey || e.metaKey) && !e.altKey && U && U.selectAll) {
      const t = e.target;
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
      e.preventDefault();
      U.selectAll();
      return;
    }
    if ((e.key === 'p' || e.key === 'P') && !e.ctrlKey && !e.metaKey && !e.altKey && U && U.toggle) {
      const t = e.target;
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
      e.preventDefault();
      U.toggle();
      return;
    }
    const dir = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[e.key];
    if (dir && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && U && U.step) {
      const t = e.target;
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
      e.preventDefault();
      U.step(dir);
    }
  }

  // The page is left when another page / entity takes #view (the kernel calls the next page's show):
  // stop the poll, the key handler and the undo listener — nothing may keep running after the page.
  function teardown() {
    const st = U; if (!st) return;
    U = null;
    clearInterval(st.timer);
    if (st.mo) st.mo.disconnect();
    document.removeEventListener('keydown', escKey);
    if (st.onUndone) document.removeEventListener('zw:undone', st.onUndone);
    if (st.el && st.el.isConnected) st.el.remove();
  }
  const onLabPage = () => S.review && S.page === 'lab' && !S.start && !S.hist && !S.doc;

  function openByRow(rowId, image, opts) {
    api('/api/rows/products/' + rowId).then(row => openLab(row, image, opts)).catch(fail);
  }

  // Table selection → one cockpit over a SET of products: the source strip shows only the cover
  // thumbnail of each selected product; clicking one makes that product the active one (its runs,
  // apply, AD number). set entry: {id, nr, name, cover}; products without an AD number are left out.
  async function openSet(ids) {
    let rows;
    try { rows = await Promise.all(ids.map(id => api('/api/rows/products/' + id))); } catch (e) { fail(e); return; }
    const set = [];
    rows.forEach(r => {
      const v = r.values || {};
      const nr = Number(r.artikel_no ?? v.artikel_no);
      if (!Number.isFinite(nr) || nr <= 0) return;
      set.push({ id: r.id, nr, name: r.name ?? v.name ?? r.title ?? '', cover: (r.images || [])[0] ? r.images[0].name : null, row: r });
    });
    const skipped = rows.length - set.length;
    if (!set.length) { toast('Image Lab: keines der Produkte hat eine Artikel-Nr.', 'err'); return; }
    if (skipped) toast('Image Lab: ' + skipped + ' Produkt(e) ohne Artikel-Nr. ausgelassen', 'warn');
    openLab(set[0].row, 0, { set });
  }

  // row: {id, artikel_no, name, images:[{id,name,w,h,alt}]} (images [] when from the deep-link helper)
  // image: optional source position to preselect (lightbox → Image Lab)
  // opts (set tool only): {set, tool} — carried across product switches inside the set
  function openLab(row, image, opts) {
    opts = opts || {};
    const set = opts.set || null;
    if (!onLabPage()) return;   // the user left the page while the row loaded
    if (U) teardown();
    // GET /api/rows/{entity}/{id} nests the fields under `values` (title = name); flatten them here
    // or artikel_no is undefined and POST /runs is rejected (422 "Error", 2026-11-10).
    const v = row.values || {};
    // Upload cockpit (bare #lab, on any surface — surface = rows | page | rows+page, ADR 0026 §5 /
    // 0037): no product row at all — the only source is the user's upload and every run is an
    // upload run (artikel_no 0, subject 'upload').
    const pageMode = !!opts.upload;
    if (pageMode) {
      row = Object.assign({}, row, { artikel_no: 0, name: '' });
    } else {
      row = Object.assign({}, row, { artikel_no: row.artikel_no ?? v.artikel_no, name: row.name ?? v.name ?? row.title });
      const n = Number(row.artikel_no);
      if (!Number.isFinite(n) || n <= 0) { toast('Image Lab: Produkt hat keine Artikel-Nr.', 'err'); return; }
    }
    const nr = Number(row.artikel_no) || 0;
    const last = lastGet();
    const st = {
      el: null, timer: 0, busy: false, productId: row.id, nr, upload: pageMode,
      images: pageMode ? [] : (row.images || []), uploads: [],
      source: { i: Number.isInteger(image) && image >= 0 && image < (row.images || []).length ? image : 0 },   // {i: position} or {sha, ext} (uploaded file)
      tool: MODE_LABEL[opts.tool] ? opts.tool : MODE_LABEL[last.tool] ? last.tool : (LAB_TOOLS[0] || {}).id,
      runs: [], status: null, selected: null,
      peek: null,                 // P on a result: {run, key} — the result whose original is shown, P again returns to it
      multi: [],                  // ⌘/Strg-click: several product image positions → one multi-image run
      excluded: new Set(),        // run ids of a group left out of Bild ersetzen (malformed outliers)
      box: null, boxKey: null,   // drawn region [top, left, bottom, right] on the 0–1000 grid of the source
    };
    U = st;

    // ── header: #title + #bar of the app frame (the page header) ──
    const pill = h('span', { class: 'lab-pill', title: K('lab.prev') + '/' + K('lab.next') + ': vorheriges/nächstes Bild · ' + K('lab.flip') + ': Ergebnis ↔ sein Original · ' + K('lab.select_all') + ': alle Bilder wählen' }, '…');
    const title = pageMode
      ? 'Image Lab'
      : 'Image Lab — AD-' + nr + (row.name ? ' ' + row.name : '') + (set ? ' · ' + (set.findIndex(x => x.id === row.id) + 1) + '/' + set.length + ' ausgewählt' : '');
    // product-bound: a link back to the record (opens it over this page; modifier clicks via data-href)
    const recHref = () => baseHash() + '&re=products&row=' + st.productId;
    const back = pageMode ? null : h('a', { class: 'btn sm lab-back', href: recHref(), 'data-href': recHref(), 'data-title': 'AD-' + nr, title: t('crumb.back_to', { title: 'AD-' + nr }),
      onclick: ev => { if (ev.button || ev.metaKey || ev.ctrlKey || ev.shiftKey) return; ev.preventDefault(); openDetail('products', st.productId, false, 'AD-' + nr); } }, '→ AD-' + nr);

    // ── left: sources ──
    const strip = h('div', { class: 'lab-strip' });
    const fileIn = h('input', { class: 'lab-filein', type: 'file', accept: 'image/*,.glb,.gltf,.obj,model/gltf-binary' });
    const DROP_HINT = 'Eigenes Bild oder 3D-Modell (.glb/.gltf/.obj) hierher ziehen oder klicken';
    const drop = h('div', { class: 'lab-drop', tabindex: 0 }, DROP_HINT);
    fileIn.onchange = () => { const f = fileIn.files && fileIn.files[0]; if (f) upload(f); fileIn.value = ''; };
    drop.onclick = () => fileIn.click();
    ['dragenter', 'dragover'].forEach(ev => drop.addEventListener(ev, e => { e.preventDefault(); drop.classList.add('over'); }));
    drop.addEventListener('dragleave', () => drop.classList.remove('over'));
    drop.addEventListener('drop', e => {
      e.preventDefault(); drop.classList.remove('over');
      const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (f) upload(f);
    });

    // the kernel caps every request body at 40 MB; /upload raises it to this (mod-lab MAX_UPLOAD)
    const MAX_UPLOAD = 512 * 1024 * 1024;
    const mb = n => (n >= 104857600 ? Math.round(n / 1048576) : (n / 1048576).toFixed(1)) + ' MB';
    const isModel = f => /\.(glb|gltf|obj|fbx|stl)$/i.test(f.name || '') || /(model|gltf)/.test(f.type || '');
    let uploading = false;

    async function upload(f) {
      if (uploading) { warn('Es lädt noch eine Datei.'); return; }
      if (!f.size) { warn('Die Datei ist leer (0 Bytes).'); return; }
      if (f.size > MAX_UPLOAD) { warn('Zu groß: ' + f.name + ' hat ' + mb(f.size) + ' — erlaubt sind höchstens ' + mb(MAX_UPLOAD) + ' je Datei.'); return; }
      const model = isModel(f);
      uploading = true;
      const paintPct = t => { const p = Math.round(t * 100); drop.textContent = 'Wird hochgeladen … ' + p + ' %'; say(f.name + ' (' + mb(f.size) + ') — ' + p + ' %'); };
      drop.textContent = 'Wird hochgeladen … 0 %';
      say((model ? 'Modell ' : 'Bild ') + f.name + ' (' + mb(f.size) + ') wird hochgeladen …', '');
      try {
        const d = await uploadXHR(f, paintPct);
        st.uploads.push({ sha: d.sha, ext: d.ext, name: f.name, size: f.size, model });
        st.source = { sha: d.sha, ext: d.ext };
        st.selected = null;
        paintSources(); paintStage();
        say(f.name + ' hochgeladen (' + mb(f.size) + ')' + (model ? ' — unten „Faktorisieren" starten.' : ''), 'ok');
        toast((model ? 'Modell ' : 'Bild ') + f.name + ' hochgeladen (' + mb(f.size) + ')');
      } catch (e) {
        const why = 'Hochladen fehlgeschlagen: ' + ((e && e.message) || e);
        say(why, 'err');
        toast(why, 'err');
      } finally { uploading = false; drop.textContent = DROP_HINT; }
    }

    // XHR, not the shared api(): only XHR reports upload progress, and a 150 MB model that runs for a
    // minute without a moving number looks like a frozen cockpit — the reason this went unnoticed.
    function uploadXHR(f, onProgress) {
      return new Promise((resolve, reject) => {
        const fd = new FormData();
        fd.append('image', f, f.name);
        const xhr = new XMLHttpRequest();
        xhr.open('POST', '/api/m/lab/upload');
        xhr.setRequestHeader('x-csrf', (M && M.csrf) || '');
        xhr.upload.onprogress = ev => { if (ev.lengthComputable) onProgress(ev.loaded / ev.total); };
        xhr.onload = () => {
          if (xhr.status === 401) { location.href = '/login'; reject(new Error('nicht angemeldet')); return; }
          let j = {};
          try { j = JSON.parse(xhr.responseText); } catch (err) { /* a plain-text error page */ }
          if (xhr.status >= 400) { reject(new Error(j.error || xhr.statusText || ('HTTP ' + xhr.status))); return; }
          resolve(j);
        };
        xhr.onerror = () => reject(new Error('Netzwerkfehler — Server nicht erreichbar'));
        xhr.onabort = () => reject(new Error('abgebrochen'));
        xhr.send(fd);
      });
    }

    const srcKey = () => st.source.sha ? 'u' + st.source.sha : 'p' + st.source.i;
    // tool switch: hand the current tab to the next product in the set (same set, same hash)
    function switchTo(e) {
      if (e.id === st.productId) { st.multi = []; st.source = { i: 0 }; st.selected = null; paintSources(); paintStage(); return; }
      openByRow(e.id, 0, { set, tool: st.tool });
    }
    function paintSources() {
      strip.textContent = '';
      if (set) {
        set.forEach(e => {
          const on = e.id === st.productId;
          const cover = on ? (st.images[0] && st.images[0].name) : e.cover;
          const cell = h('div', { class: 'lab-src' + (on && srcKey() === 'p0' ? ' sel' : '') + (on ? ' cur' : ''), title: 'AD-' + e.nr + (e.name ? ' ' + e.name : '') },
            cover ? h('img', { src: '/f/' + cover + '?w=160', alt: '' }) : h('div', { class: 'lab-src-none' }, 'kein Bild'),
            h('div', { class: 'lab-src-nr' }, 'AD-' + e.nr));
          cell.onclick = () => switchTo(e);
          strip.appendChild(cell);
        });
      } else st.images.forEach((im, i) => {
        const inMulti = st.multi.includes(i);
        const cell = h('div', { class: 'lab-src' + (st.multi.length ? (inMulti ? ' sel multi' : '') : srcKey() === 'p' + i ? ' sel' : ''), title: im.name + ' · ' + (KEYS ? KEYS.MOD : '⌘/Strg') + '-Klick: mehrere Bilder wählen · ' + K('lab.select_all') + ': alle' },
          h('img', { src: '/f/' + im.name + '?w=160', alt: '' }));
        cell.onclick = e => {
          if (e.metaKey || e.ctrlKey) {
            // start the set with the current single source, then toggle the clicked one
            if (!st.multi.length && !st.source.sha) st.multi = [st.source.i];
            st.multi = st.multi.includes(i) ? st.multi.filter(x => x !== i) : st.multi.concat(i).sort((a, b) => a - b);
            if (st.multi.length === 1) { st.source = { i: st.multi[0] }; st.multi = []; }
            else if (!st.multi.length) st.source = { i };
          } else { st.multi = []; st.source = { i }; }
          st.selected = null; st.box = null;
          paintSources(); paintStage();
        };
        strip.appendChild(cell);
      });
      if (st.multi.length > 1) strip.appendChild(h('div', { class: 'lab-multi' }, st.multi.length + ' Bilder gewählt — Starten rechnet jedes einzeln, rechts als eine Karte. Klick ohne ' + (KEYS ? KEYS.MOD : '⌘/Strg') + ' = wieder ein Bild.'));
      st.uploads.forEach(u => {
        const label = (u.name || u.sha.slice(0, 8)) + (u.size ? ' · ' + mb(u.size) : '');
        const cell = h('div', { class: 'lab-src' + (srcKey() === 'u' + u.sha ? ' sel' : '') + (u.model ? ' model' : ''), title: (u.model ? '3D-Modell: ' : 'Eigenes Bild: ') + label },
          u.model ? h('div', { class: 'lab-src-3d' }, '3D') : h('img', { src: '/f/' + u.sha + '.' + u.ext + '?w=160', alt: '' }),
          u.model ? h('div', { class: 'lab-src-nr' }, u.size ? mb(u.size) : 'Modell') : null);
        cell.onclick = () => { st.multi = []; st.source = u; st.selected = null; paintSources(); paintStage(); };
        strip.appendChild(cell);
      });
      if (!set && !st.images.length && !st.uploads.length) {
        strip.appendChild(h('div', { class: 'lab-stage-empty' }, st.upload ? 'Eigenes Bild oben hochladen — dann Freisteller starten.' : 'Dieses Produkt hat keine Bilder — oben eigenes Bild hochladen.'));
      }
    }

    // ── left: tools (registry) + fields ──
    const tabs = {};
    const tabBar = h('div', { class: 'lab-tabs' });

    // per product (localStorage): a dolly hidden under the plinth shows only its wheels → remove them too
    const wheelKey = 'zwerk-lab-nowheels-' + nr;
    const wheelIn = h('input', { type: 'checkbox' });
    try { wheelIn.checked = localStorage.getItem(wheelKey) === '1'; } catch (e) { /* private mode */ }
    wheelIn.onchange = () => { try { if (wheelIn.checked) localStorage.setItem(wheelKey, '1'); else localStorage.removeItem(wheelKey); } catch (e) { /* private mode */ } };
    const wheelRow = h('label', { class: 'lab-check', title: 'Für Möbel auf einem versteckten Rollbrett, bei dem nur die Rollen zu sehen sind. Wird pro Produkt gemerkt.' },
      wheelIn, ' Rollen gehören nicht zum Produkt (entfernen)');
    // per product too: mirror glass shows the shoot (camera, tripod, lights) → reflect an empty white studio
    const mirrorKey = 'zwerk-lab-mirror-' + nr;
    const mirrorIn = h('input', { type: 'checkbox' });
    try { mirrorIn.checked = localStorage.getItem(mirrorKey) === '1'; } catch (e) { /* private mode */ }
    mirrorIn.onchange = () => { try { if (mirrorIn.checked) localStorage.setItem(mirrorKey, '1'); else localStorage.removeItem(mirrorKey); } catch (e) { /* private mode */ } };
    const mirrorRow = h('label', { class: 'lab-check', title: 'Für Möbel mit Spiegel oder Spiegelglas: statt Kamera, Stativ und Studio spiegelt es nur noch hellen, leeren Raum. Tönung und Rahmen bleiben. Wird pro Produkt gemerkt.' },
      mirrorIn, ' Spiegel neutralisieren (Studio nicht spiegeln)');
    const fixIn = h('textarea', { class: 'lab-ta', rows: 2, placeholder: 'optional, z. B. remove the floor shadow on the left' });
    const hintNobg = h('div', { class: 'lab-field' },
      h('p', { class: 'lab-hint' }, 'Stellt das Produkt frei auf reines Weiß (FLUX 3 Klein). Ergebnis ist ein Bild auf weißem Grund, keine Transparenz.'),
      wheelRow, mirrorRow,
      h('label', {}, 'Nachbessern: was ist im Bereich falsch?'), fixIn,
      h('p', { class: 'lab-hint' }, 'Nachbessern: ein fertiges Ergebnis rechts auswählen und dort einen Bereich aufziehen, wo der Hintergrund nicht sauber entfernt ist. Nur dieser Bereich wird neu gerechnet — alles außerhalb bleibt pixelgenau wie im Ergebnis.'));

    const ta = h('textarea', { class: 'lab-ta', rows: 3, placeholder: 'Was soll sich am Bild ändern? (Englisch funktioniert am besten)' });
    const editField = h('div', { class: 'lab-field' }, h('label', {}, 'Bild bearbeiten'), ta,
      h('p', { class: 'lab-hint' }, 'Optional: im Bild einen Bereich aufziehen — die Änderung bezieht sich dann auf diesen Bereich.'));

    const targetIn = h('input', { class: 'lab-in', placeholder: 'z. B. die Tischplatte / the desk top' });
    const valueIn = h('input', { class: 'lab-in', placeholder: 'z. B. Salbeigrün (optional)' });
    const hexIn = h('input', { class: 'lab-in', placeholder: '#8a9a5b (optional, für exakten Farbton)' });
    const extraIn = h('textarea', { class: 'lab-ta', rows: 2, placeholder: 'optional' });
    const swatch = h('span', { class: 'lab-swatch', title: 'Farbvorschau' });
    const swDrop = h('div', { class: 'lab-drop' }, 'Farbkarte hierher ziehen oder klicken — Farbe wird gemittelt');
    const swIn = h('input', { class: 'lab-filein', type: 'file', accept: 'image/*' });
    if (last.hex) hexIn.value = last.hex;
    if (last.target) targetIn.value = last.target;
    if (last.value) valueIn.value = last.value;
    function paintSwatch() { const v = (hexIn.value || '').trim(); swatch.style.background = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.test(v) ? v : 'transparent'; }
    hexIn.oninput = paintSwatch;
    swDrop.onclick = () => swIn.click();
    swIn.onchange = () => { const f = swIn.files && swIn.files[0]; if (f) swatchFile(f); swIn.value = ''; };
    ['dragenter', 'dragover'].forEach(ev => swDrop.addEventListener(ev, e => { e.preventDefault(); e.stopPropagation(); swDrop.classList.add('over'); }));
    swDrop.addEventListener('dragleave', () => swDrop.classList.remove('over'));
    swDrop.addEventListener('drop', e => {
      e.preventDefault(); e.stopPropagation(); swDrop.classList.remove('over');
      const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (f) swatchFile(f);
    });
    function swatchFile(f) {
      if (!f.type || f.type.indexOf('image/') !== 0) { toast('Das ist kein Bild.', 'warn'); return; }
      const url = URL.createObjectURL(f);
      const img = new Image();
      img.onload = () => {
        let hex = null;
        try { hex = swatchHex(img); } catch (e) { /* cross-origin canvas — cannot happen with objectURL */ }
        URL.revokeObjectURL(url);
        if (!hex) { toast('Aus diesem Bild ist keine Farbe zu lesen.', 'warn'); return; }
        hexIn.value = hex;
        paintSwatch();
      };
      img.onerror = () => { URL.revokeObjectURL(url); toast('Dieses Bild konnte nicht gelesen werden.', 'warn'); };
      img.src = url;
    }
    // Mean colour of the central 60 % of the swatch, skipping transparent pixels (from imagelab.js).
    function swatchHex(img) {
      const w = img.naturalWidth, ht = img.naturalHeight;
      const c = document.createElement('canvas');
      c.width = w; c.height = ht;
      const g = c.getContext('2d');
      g.drawImage(img, 0, 0);
      const x0 = Math.floor(w * 0.2), y0 = Math.floor(ht * 0.2);
      const cw = Math.max(1, Math.floor(w * 0.6)), ch = Math.max(1, Math.floor(ht * 0.6));
      const px = g.getImageData(x0, y0, cw, ch).data;
      let r = 0, gg = 0, b = 0, n = 0;
      for (let i = 0; i < px.length; i += 4) {
        if (px[i + 3] === 0) continue;
        r += px[i]; gg += px[i + 1]; b += px[i + 2]; n += 1;
      }
      if (!n) return null;
      const h2 = v => { const s = Math.round(v / n).toString(16); return s.length < 2 ? '0' + s : s; };
      return ('#' + h2(r) + h2(gg) + h2(b)).toUpperCase();
    }
    const colorField = h('div', { class: 'lab-field' },
      h('label', {}, 'Was umfärben?'), targetIn,
      h('label', {}, 'Farbname (optional)'), valueIn,
      h('label', {}, 'Farbe (Hex)'),
      h('div', { class: 'lab-colorrow' }, swatch, hexIn), swDrop,
      h('label', {}, 'Zusatz (optional)'), extraIn);

    const colorHint = h('p', { class: 'lab-hint' }, 'Mit Hex: Klein markiert die Fläche, die Farbe wird exakt auf die Originalpixel gerechnet. Nur Farbname: Klein färbt direkt um (Farbton ungefähr). Tipp: im Bild einen Bereich aufziehen — mit Hex bleibt alles außerhalb garantiert unverändert.');

    // factorize: a headless Blender run (no ComfyUI) — the uploaded 3D model is the source, not a product
    const dirIn = h('select', { class: 'lab-in' },
      h('option', { value: '1' }, '1 Ansicht'), h('option', { value: '8' }, '8 Ansichten (rundum)'));
    const pxIn = h('input', { class: 'lab-in', type: 'number', min: 16, max: 1024, value: 256 });
    const postIn = h('select', { class: 'lab-in' },
      h('option', { value: 'off' }, 'Keine'), h('option', { value: 'palette' }, 'Palette'));
    const factorizeField = h('div', { class: 'lab-field' },
      h('p', { class: 'lab-hint' }, 'Faktorisiert ein hochgeladenes 3D-Modell (.glb/.gltf/.obj) mit Blender zu Sprites — lokal, ohne ComfyUI. Oben das Modell hochladen (bis 512 MB); ein großes Modell lädt ein paar Sekunden, der Fortschritt steht am Ablagefeld.'),
      h('label', {}, 'Ansichten'), dirIn,
      h('label', {}, 'Kachelgröße (Pixel)'), pxIn,
      h('label', {}, 'Nachbearbeitung'), postIn);

    const stepsIn = h('input', { class: 'lab-in', type: 'number', min: 1, max: 60, value: 16 });
    const seedIn = h('input', { class: 'lab-in', type: 'number', placeholder: 'zufällig' });
    const adv = h('details', { class: 'lab-adv' },
      h('summary', {}, 'Erweitert'),
      h('div', { class: 'lab-advrow' }, h('label', {}, 'Steps'), stepsIn),
      h('div', { class: 'lab-advrow' }, h('label', {}, 'Seed'), seedIn));

    const go = h('button', { class: 'btn primary', 'data-submit': '', title: 'Starten (' + K('dialog.submit') + ')', onclick: start }, 'Starten');
    // feedback right under the button — visible even if the toast is missed
    const goMsg = h('p', { class: 'lab-gomsg' });
    // Starten shows the loader while a run of this product is queued/running (or the POST is in flight)
    let posting = false;
    function paintGo() {
      const active = posting || st.runs.some(r => r.status === 'pending' || r.status === 'running');
      if (active === go.disabled && go.firstChild) return;
      go.disabled = active;
      go.textContent = '';
      if (active) go.appendChild(h('span', { class: 'lab-go-busy' }, loader('sm'), posting ? 'Wird eingereiht …' : 'Läuft …'));
      else go.appendChild(document.createTextNode('Starten'));
    }
    const say = (msg, kind) => { goMsg.textContent = msg; goMsg.className = 'lab-gomsg' + (kind ? ' ' + kind : ''); };

    // one field block per tool id in the registry; a tool the registry gains without a block here gets
    // the plain edit field, so a new entry can never crash the cockpit.
    const fields = { freisteller: h('div', { class: 'lab-field' }, hintNobg), bearbeiten: editField, umfaerben: h('div', { class: 'lab-field' }, colorField, colorHint), factorize: factorizeField };
    const fieldBox = h('div', {}, fields[st.tool] || editField);
    function setMode(m) {
      if (!MODE_LABEL[m]) m = (LAB_TOOLS[0] || {}).id;   // an unknown/legacy id was never in the registry
      st.tool = m;
      Object.keys(tabs).forEach(k => tabs[k].classList.toggle('on', k === m));
      fieldBox.textContent = '';
      fieldBox.appendChild(fields[m] || editField);
      if (stageView && stageView.isConnected) paintStage();   // the box tool is on for Bearbeiten / Umfärben only
    }
    // (re)build the tool tabs from the registry — also called again when the /tools fetch lands late
    function rebuildTabs() {
      tabBar.textContent = '';
      LAB_TOOLS.forEach(t => {
        tabs[t.id] = h('button', { class: 'btn', onclick: () => setMode(t.id) }, MODE_LABEL[t.id] || t.id);
        tabBar.appendChild(tabs[t.id]);
      });
      setMode(st.tool);
    }
    st.rebuildTabs = rebuildTabs;

    const left = h('div', { class: 'lab-left' }, strip, drop, fileIn, tabBar, fieldBox, adv, go, goMsg);

    // ── right: stage + queue ──
    const stageBar = h('div', { class: 'lab-stagebar' });
    const stageView = h('div', { class: 'lab-stageview' });
    const infoLine = h('div', { class: 'lab-info' });
    const queue = h('div', { class: 'lab-queue' });
    const main = h('div', { class: 'lab-main' }, stageBar, stageView, infoLine);

    // ── pixel + data size of what the stage shows (GET /info; a stale answer is dropped) ──
    const fmtBytes = n => n >= 1048576 ? (n / 1048576).toLocaleString('de-DE', { maximumFractionDigits: 1 }) + ' MB'
      : Math.max(1, Math.round(n / 1024)).toLocaleString('de-DE') + ' KB';
    let infoSeq = 0;
    function paintInfo(q) {
      const seq = ++infoSeq;
      infoLine.textContent = q ? '…' : '';
      if (!q) return;
      api('/api/m/lab/info?' + q).then(d => {
        if (seq !== infoSeq || !U || U !== st) return;
        let t = d.w + ' × ' + d.h + ' px · ' + fmtBytes(d.bytes) + ' ' + String(d.format || '').toUpperCase();
        if (d.jpg_bytes != null) t += ' · als JPG (Übernehmen) ' + fmtBytes(d.jpg_bytes);
        infoLine.textContent = '';
        infoLine.appendChild(h('div', {}, t));
        if (d.name) infoLine.appendChild(h('div', { class: 'lab-info-file' }, h('b', {}, d.name), d.path ? ' — ' + d.path : ''));
      }).catch(() => { if (seq === infoSeq) infoLine.textContent = ''; });
    }

    // ── instant mirror: on the shown result (chains edits) or on the selected source ──
    async function mirror(op) {
      const body = { artikel_no: nr, op };
      const shown = st.selected != null && st.runs.find(r => r.run_id === st.selected && r.status === 'done');
      if (shown) body.run_id = shown.run_id;
      else if (st.multi.length > 1) body.images = st.multi.slice();
      else if (st.source.sha) body.upload_sha = st.source.sha;
      else if (st.images[st.source.i]) body.image = st.source.i;
      else { warn('Kein Bild ausgewählt.'); return; }
      try {
        const d = await api('/api/m/lab/transform', { body });
        st.selected = d.run_id;
        await refresh();
      } catch (e) { fail(e); }
    }
    const mirrorBtns = () => [
      h('span', { class: 'lab-sp' }),
      h('button', { class: 'btn sm', title: 'Links ↔ rechts spiegeln', onclick: () => mirror('flip_h') }, '⇋ Horizontal spiegeln'),
      h('button', { class: 'btn sm', title: 'Oben ↕ unten spiegeln', onclick: () => mirror('flip_v') }, '⇵ Vertikal spiegeln')];

    // ── region box: drag on the SOURCE picture (Bearbeiten / Umfärben); sent as bbox on 0–1000 ──
    const boxEl = h('div', { class: 'lab-box' });
    let boxImg = null;
    function placeBox() {
      const img = boxImg;
      if (!st.box || !img || !img.isConnected || !img.naturalWidth) { boxEl.remove(); return; }
      const r = img.getBoundingClientRect(), p = stageView.getBoundingClientRect();
      const [t, l, b, rr] = st.box;
      boxEl.style.left = (r.left - p.left + l / 1000 * r.width) + 'px';
      boxEl.style.top = (r.top - p.top + t / 1000 * r.height) + 'px';
      boxEl.style.width = ((rr - l) / 1000 * r.width) + 'px';
      boxEl.style.height = ((b - t) / 1000 * r.height) + 'px';
      if (!boxEl.isConnected) stageView.appendChild(boxEl);
    }
    if (window.ResizeObserver) new ResizeObserver(() => placeBox()).observe(stageView);
    function armBox(img, key) {
      boxImg = img;
      img.classList.add('boxable');
      img.draggable = false;
      img.title = 'Bereich aufziehen (optional)';
      img.addEventListener('load', placeBox);
      img.addEventListener('pointerdown', e => {
        if (e.button !== 0) return;
        e.preventDefault();
        const r = img.getBoundingClientRect();
        const g = (x, y) => [Math.round(Math.min(1000, Math.max(0, (y - r.top) / r.height * 1000))),
          Math.round(Math.min(1000, Math.max(0, (x - r.left) / r.width * 1000)))];
        const [y0, x0] = g(e.clientX, e.clientY);
        img.setPointerCapture(e.pointerId);
        const move = ev => {
          const [y1, x1] = g(ev.clientX, ev.clientY);
          st.box = [Math.min(y0, y1), Math.min(x0, x1), Math.max(y0, y1), Math.max(x0, x1)];
          st.boxKey = key;
          placeBox();
        };
        const up = () => {
          img.removeEventListener('pointermove', move); img.removeEventListener('pointerup', up);
          if (st.box && (st.box[2] - st.box[0] < 10 || st.box[3] - st.box[1] < 10)) st.box = null;   // a click is no box
          paintStage();
        };
        img.addEventListener('pointermove', move); img.addEventListener('pointerup', up);
      });
    }

    function paintStage() {
      stageBar.textContent = '';
      stageView.textContent = '';
      boxImg = null;
      let run = null;
      if (st.selected != null) run = st.runs.find(r => r.run_id === st.selected && r.status === 'done') || null;
      st.painted = run ? run.run_id : null;
      // a box belongs to the picture it was drawn on: the source ('p0', 'u<sha>') or a result ('r<id>')
      if (st.box && st.boxKey !== (run ? 'r' + run.run_id : srcKey())) st.box = null;
      if (run) {
        const img = h('img', { class: 'lab-stage-img on-white', src: '/api/m/lab/view/' + run.run_id, alt: '' });
        // Nachbessern: a box on the RESULT → Starten re-renders only that box from this result
        stageBar.appendChild(h('span', { class: 'lab-hint' }, st.box ? 'Nachbessern: Bereich gesetzt — Starten rechnet nur ihn neu' : 'Nachbessern: Bereich im Ergebnis aufziehen'));
        if (st.box) stageBar.appendChild(h('button', { class: 'btn sm', onclick: () => { st.box = null; paintStage(); } }, 'Bereich löschen'));
        mirrorBtns().forEach(b => stageBar.appendChild(b));
        if (!st.upload) stageBar.appendChild(replaceBtn(run));
        stageView.appendChild(img);
        armBox(img, 'r' + run.run_id); placeBox();
        paintInfo('run=' + run.run_id);
        return;
      }
      if (st.multi.length > 1) {
        mirrorBtns().forEach(b => stageBar.appendChild(b));
        stageView.appendChild(h('div', { class: 'lab-multigrid' }, ...st.multi.filter(i => st.images[i]).map(i =>
          h('img', { src: '/f/' + st.images[i].name + '?w=480', alt: '', title: 'Bild ' + (i + 1) }))));
        infoLine.textContent = st.multi.length + ' Bilder gewählt';
        infoSeq++;
        return;
      }
      let url = null, sha = null;
      if (st.source.sha) { url = '/f/' + st.source.sha + '.' + st.source.ext; sha = st.source.sha; }
      else if (st.images[st.source.i]) { url = '/f/' + st.images[st.source.i].name; sha = st.images[st.source.i].name.split('.')[0]; }
      if (url) {
        if (st.tool !== 'freisteller') {
          stageBar.appendChild(h('span', { class: 'lab-hint' }, st.box ? 'Bereich gesetzt' : 'Bereich: im Bild aufziehen (optional)'));
          if (st.box) stageBar.appendChild(h('button', { class: 'btn sm', onclick: () => { st.box = null; paintStage(); } }, 'Bereich löschen'));
        }
        mirrorBtns().forEach(b => stageBar.appendChild(b));
        const img = h('img', { class: 'lab-stage-img on-white', src: url, alt: '' });
        stageView.appendChild(img);
        if (st.tool !== 'freisteller') { armBox(img, srcKey()); placeBox(); }
      } else stageView.appendChild(h('div', { class: 'lab-stage-empty' }, 'Kein Bild ausgewählt.'));
      paintInfo(sha ? 'sha=' + encodeURIComponent(sha) : null);
    }

    async function deleteRun(id, btn) {
      if (!await ask('Lauf #' + id + ' und sein Bild löschen?', 'Löschen')) return;
      // visible at once: button busy, tile dimmed — the DELETE can take a moment while the worker is busy
      const tile = btn?.closest('.lab-tile');
      if (btn) { btn.disabled = true; btn.textContent = 'Löscht …'; }
      tile?.classList.add('deleting');
      try {
        await api('/api/m/lab/runs/' + id, { method: 'DELETE' });
        st.runs = st.runs.filter(r => r.run_id !== id);
        if (st.selected === id) st.selected = null;
        paintStage(); paintQueue(); tick();
        pushUndo(() => api('/api/m/lab/runs/' + id + '/restore', { body: {} }), 'Lauf #' + id + ' gelöscht');
      } catch (e) {
        if (btn) { btn.disabled = false; btn.textContent = 'Löschen'; }
        tile?.classList.remove('deleting');
        fail(e);
      }
    }
    async function deleteGroup(runs, btn) {
      if (!await ask(runs.length + ' Läufe (' + runs.map(r => '#' + r.run_id).join(', ') + ') und ihre Bilder löschen?', 'Löschen')) return;
      const tile = btn?.closest('.lab-tile');
      if (btn) { btn.disabled = true; btn.textContent = 'Löscht …'; }
      tile?.classList.add('deleting');
      let failed = null;
      for (const r of runs) {
        try { await api('/api/m/lab/runs/' + r.run_id, { method: 'DELETE' }); st.runs = st.runs.filter(x => x.run_id !== r.run_id); if (st.selected === r.run_id) st.selected = null; }
        catch (e) { failed = e; }
      }
      if (failed) { tile?.classList.remove('deleting'); if (btn) { btn.disabled = false; btn.textContent = 'Löschen'; } fail(failed); }
      else {
        const gone = runs.map(r => r.run_id);
        pushUndo(async () => { for (const rid of gone) await api('/api/m/lab/runs/' + rid + '/restore', { body: {} }); }, runs.length + ' Läufe gelöscht');
      }
      paintStage(); paintQueue(); tick();
    }
    // several runs of one group → one batch (Undo restores all of them)
    async function applyMany(ids, as) {
      if (!ids.length) { warn('Kein Ergebnis ausgewählt.'); return; }
      try {
        const d = ids.length === 1 ? await api('/api/m/lab/runs/' + ids[0] + '/apply', { body: { as } })
          : await api('/api/m/lab/apply-many', { body: { run_ids: ids, as } });
        pushUndo(d.batch, ids.length + (ids.length === 1 ? ' Bild' : ' Bilder') + (as === 'replace' ? ' ersetzt' : ' hinzugefügt') + ' (AD-' + d.artikel_no + ')');
        try {
          const row2 = await api('/api/rows/products/' + st.productId);
          st.images = row2.images || [];
          paintSources();
        } catch (e) { /* strip refresh is best effort */ }
        tick();
      } catch (e) { fail(e); }
    }
    async function stopRun(id) {
      try { await api('/api/m/lab/runs/' + id + '/cancel', { body: {} }); tick(); } catch (e) { fail(e); }
    }
    async function applyRun(id, as) {
      try {
        const d = await api('/api/m/lab/runs/' + id + '/apply', { body: { as } });
        pushUndo(d.batch, 'Bild übernommen (AD-' + d.artikel_no + ')');
        try {
          const row2 = await api('/api/rows/products/' + st.productId);
          st.images = row2.images || [];
          paintSources();
        } catch (e) { /* strip refresh is best effort */ }
        tick();
      } catch (e) { fail(e); }
    }
    async function newProduct(id) {
      if (!await ask('Neues Produkt aus Lauf #' + id + ' anlegen?', 'Anlegen', false)) return;
      try {
        const d = await api('/api/m/lab/runs/' + id + '/new-product', { body: {} });
        pushUndo(d.batch, 'AD-' + d.artikel_no + ' angelegt');
        openDetail('products', d.product_id, false, `AD-${d.artikel_no}`);
      } catch (e) { fail(e); }
    }

    // replaces the product image this run was made from (an upload source → server refuses with a hint)
    const replaceBtn = run => h('button', { class: 'btn sm primary', title: 'Ersetzt das Ausgangsbild dieses Laufs (' + K('edit.undo') + ' macht es rückgängig)', onclick: ev => { ev.stopPropagation(); applyRun(run.run_id, 'replace'); } }, 'Bild ersetzen');

    function tile(run) {
      const kids = [];
      if (run.status === 'done') {
        kids.push(h('div', { class: 'lab-thumb' }, h('img', { src: '/api/m/lab/view/' + run.run_id, alt: '' })));
      }
      let lbl = run.tool === 'flip' ? 'Gespiegelt ' + (OP_LABEL[run.params && run.params.op] || '') : (RUN_LABEL[run.tool] || run.tool);
      if (run.tool !== 'flip' && run.params && run.params.from_run) lbl += ' · Nachbessern #' + run.params.from_run;
      const top = [h('b', {}, lbl),
        h('span', { class: 'lab-time' }, (run.created_at || '').slice(11, 16)),
        h('span', { class: 'lab-chip lab-st-' + run.status }, STATUS_LABEL[run.status] || run.status)];
      if ((run.actor || '').indexOf('mcp:') === 0) top.push(h('span', { class: 'lab-mcp' }, 'via MCP'));
      const info = [h('div', { class: 'lab-trow' }, ...top)];
      // the words that drove the run: the user's own prompt/note; older runs: the edit text or colour pick
      const pp = run.params || {};
      const used = pp.user_prompt || (run.tool === 'bearbeiten' ? pp.prompt : null) ||
        (run.tool === 'umfaerben' && pp.target ? pp.target + ' → ' + (pp.value || pp.hex || '') : null);
      if (used) info.push(h('div', { class: 'lab-prompt', title: used }, used));
      if (pp.no_wheels) info.push(h('div', { class: 'lab-phase' }, 'ohne Rollen'));
      if (pp.mirror_clean) info.push(h('div', { class: 'lab-phase' }, 'Spiegel neutral'));
      if (run.phase && run.status !== 'done') info.push(h('div', { class: 'lab-phase' }, run.phase));
      if (run.error) info.push(h('div', { class: 'lab-err' }, run.error));
      const acts = [];
      if (run.status === 'pending' || run.status === 'running') {
        acts.push(h('button', { class: 'btn sm danger', onclick: () => stopRun(run.run_id) }, 'Stopp'));
      }
      const dls = [];
      if (run.status === 'done') {
        // no product target on a page-shaped instance: the output file itself is the result
        if (!st.upload) {
          acts.push(h('button', { class: 'btn sm', onclick: () => applyRun(run.run_id, 'append') }, 'Zu den Bildern hinzufügen'));
          if (run.tool === 'umfaerben') acts.push(h('button', { class: 'btn sm', onclick: () => newProduct(run.run_id) }, 'Als neues Produkt anlegen'));
          acts.push(replaceBtn(run));
        }
        const fbase = (run.artikel_no ? 'AD-' + run.artikel_no : 'image') + '-lab-' + run.run_id;
        dls.push(h('a', { class: 'btn sm', href: '/api/m/lab/view/' + run.run_id + '?dl=jpg', download: fbase + '.jpg' }, 'JPG'));
        dls.push(h('a', { class: 'btn sm', href: '/api/m/lab/view/' + run.run_id + '?dl=png', download: fbase + '.png' }, 'PNG'));
      }
      if (run.status !== 'pending' && run.status !== 'running') {
        dls.push(h('span', { class: 'lab-sp' }));
        dls.push(h('button', { class: 'btn sm danger', title: 'Lauf und Bild löschen', onclick: ev => { ev.stopPropagation(); deleteRun(run.run_id, ev.currentTarget); } }, 'Löschen'));
      }
      if (acts.length) info.push(h('div', { class: 'lab-tacts' }, ...acts));
      if (dls.length) info.push(h('div', { class: 'lab-tacts' }, ...dls));
      kids.push(h('div', { class: 'lab-tinfo' }, ...info));
      // pipette (Q): `@zwerk/lab_run:<id>` → MCP lab_run {run_id}
      const t = h('div', { class: 'lab-tile ' + run.status + (st.selected === run.run_id ? ' sel' : ''), 'data-q': qPay({ k: 'token', t: '@' + (M.app?.name || 'zwerk') + '/lab_run:' + run.run_id }) }, ...kids);
      if (run.status === 'done') t.onclick = () => { st.selected = run.run_id; paintStage(); paintQueue(); };
      return t;
    }
    // one card per multi-image run: a thumb per image (click = inspect on the stage, ✓/✕ = in/out of Bild ersetzen)
    function groupTile(runs) {
      runs = runs.slice().sort((a, b) => a.run_id - b.run_id);
      const r0 = runs[0];
      const done = runs.filter(r => r.status === 'done');
      const active = runs.filter(r => r.status === 'pending' || r.status === 'running');
      const picked = done.filter(r => !st.excluded.has(r.run_id));
      let lbl = r0.tool === 'flip' ? 'Gespiegelt ' + (OP_LABEL[r0.params && r0.params.op] || '') : (RUN_LABEL[r0.tool] || r0.tool);
      lbl += ' · ' + runs.length + ' Bilder';
      const stat = active.length ? 'running' : done.length === runs.length ? 'done' : done.length ? 'done' : (runs.find(r => r.status === 'error') ? 'error' : 'cancelled');
      const top = [h('b', {}, lbl), h('span', { class: 'lab-time' }, (r0.created_at || '').slice(11, 16)),
        h('span', { class: 'lab-chip lab-st-' + stat }, done.length + '/' + runs.length + ' fertig')];
      if ((r0.actor || '').indexOf('mcp:') === 0) top.push(h('span', { class: 'lab-mcp' }, 'via MCP'));
      const kids = [h('div', { class: 'lab-trow' }, ...top)];
      const pp = r0.params || {};
      const used = pp.user_prompt || (r0.tool === 'bearbeiten' ? pp.prompt : null) || (r0.tool === 'umfaerben' && pp.target ? pp.target + ' → ' + (pp.value || pp.hex || '') : null);
      if (used) kids.push(h('div', { class: 'lab-prompt', title: used }, used));
      if (pp.no_wheels) kids.push(h('div', { class: 'lab-phase' }, 'ohne Rollen'));
      if (pp.mirror_clean) kids.push(h('div', { class: 'lab-phase' }, 'Spiegel neutral'));
      const run1 = active.find(r => r.status === 'running') || active[0];
      if (run1 && run1.phase) kids.push(h('div', { class: 'lab-phase' }, 'Bild ' + (runs.indexOf(run1) + 1) + ': ' + run1.phase));
      const thumbs = runs.map((r, k) => {
        const nrTxt = 'Bild ' + ((r.params && Number.isInteger(r.params.image) ? r.params.image : k) + 1);
        if (r.status !== 'done') {
          return h('div', { class: 'lab-gthumb wait' + (r.status === 'error' ? ' err' : ''), title: nrTxt + ' · ' + (STATUS_LABEL[r.status] || r.status) + (r.error ? ': ' + r.error : '') },
            r.status === 'error' ? 'Fehler' : r.status === 'cancelled' ? 'ab' : '…');
        }
        const out = st.excluded.has(r.run_id);
        const pick = h('button', { class: 'lab-gpick', title: out ? 'Ausgeschlossen — Klick: wieder mit ersetzen' : 'Wird ersetzt — Klick: ausschließen' }, out ? '✕' : '✓');
        pick.onclick = ev => { ev.stopPropagation(); if (out) st.excluded.delete(r.run_id); else st.excluded.add(r.run_id); paintQueue(); };
        const th = h('div', { class: 'lab-gthumb' + (st.selected === r.run_id ? ' sel' : '') + (out ? ' out' : ''), title: nrTxt + ' · Lauf #' + r.run_id + ' — Klick: groß ansehen' },
          h('img', { src: '/api/m/lab/view/' + r.run_id, alt: '' }), pick);
        th.onclick = ev => { ev.stopPropagation(); st.selected = r.run_id; paintStage(); paintQueue(); };
        return th;
      });
      kids.push(h('div', { class: 'lab-gthumbs' }, ...thumbs));
      const errs = runs.filter(r => r.error);
      if (errs.length) kids.push(h('div', { class: 'lab-err' }, errs.map(r => '#' + r.run_id + ': ' + r.error).join(' · ')));
      const acts = [];
      if (active.length) acts.push(h('button', { class: 'btn sm danger', onclick: async () => { for (const r of active) await stopRun(r.run_id); } }, 'Alle stoppen'));
      if (done.length && !st.upload) {
        const ids = picked.map(r => r.run_id);
        acts.push(h('button', { class: 'btn sm', disabled: !ids.length, onclick: () => applyMany(ids, 'append') }, 'Zu den Bildern hinzufügen (' + ids.length + ')'));
        acts.push(h('button', { class: 'btn sm primary', disabled: !ids.length, title: 'Ersetzt die Ausgangsbilder aller ✓-Ergebnisse auf einmal (ein Rückgängig stellt alle wieder her)', onclick: ev => { ev.stopPropagation(); applyMany(ids, 'replace'); } }, 'Bild ersetzen (' + ids.length + ')'));
      }
      if (acts.length) kids.push(h('div', { class: 'lab-tacts' }, ...acts));
      if (!active.length) kids.push(h('div', { class: 'lab-tacts' }, h('span', { class: 'lab-sp' }),
        h('button', { class: 'btn sm danger', title: 'Alle Läufe dieser Karte und ihre Bilder löschen', onclick: ev => { ev.stopPropagation(); deleteGroup(runs, ev.currentTarget); } }, 'Löschen')));
      return h('div', { class: 'lab-tile lab-gtile ' + stat + (runs.some(r => r.run_id === st.selected) ? ' sel' : '') }, ...kids);
    }
    function paintQueue() {
      queue.textContent = '';
      if (!st.runs.length) { queue.appendChild(h('div', { class: 'lab-queue-empty' }, 'Noch keine Läufe für dieses Produkt.')); return; }
      // runs arrive newest first; a group is placed where its newest member is
      const groups = {};
      st.runs.forEach(r => { const g = r.params && r.params.group; if (g) (groups[g] = groups[g] || []).push(r); });
      const seen = new Set();
      st.runs.forEach(r => {
        const g = r.params && r.params.group;
        if (!g || groups[g].length < 2) { queue.appendChild(tile(r)); return; }
        if (seen.has(g)) return;
        seen.add(g);
        queue.appendChild(groupTile(groups[g]));
      });
    }

    function paintStatus() {
      const s = st.status;
      pill.classList.remove('off', 'on', 'busy');
      if (!s) return;
      if (!s.enabled) { pill.textContent = 'Engine aus'; pill.classList.add('off'); return; }
      const gpu = s.comfy_up ? ' · ' + (s.device || 'GPU') + ' · ' + (s.vram_free_gb != null ? s.vram_free_gb : '?') + '/' + (s.vram_total_gb != null ? s.vram_total_gb : '?') + ' GB frei' : '';
      if (s.running > 0) { pill.textContent = 'läuft' + gpu; pill.classList.add('busy'); }
      else { pill.textContent = (s.worker_alive ? 'bereit' : 'Engine startet') + gpu; pill.classList.add('on'); }
    }

    async function start() {
      const body = { artikel_no: nr, tool: st.tool };
      // a box drawn on a shown result = Nachbessern from that result (only the box changes)
      const fix = st.box && /^r\d+$/.test(st.boxKey || '') && st.selected === Number(st.boxKey.slice(1));
      // page-shaped cockpit: there is no product image to fall back on — the upload is the source
      if (st.upload && !fix && !st.source.sha && st.multi.length <= 1) { warn('Erst ein Bild hochladen.'); return; }
      if (fix) { body.from_run = st.selected; body.bbox = st.box; }
      else if (st.multi.length > 1) body.images = st.multi.slice();
      else if (st.source.sha) body.upload_sha = st.source.sha; else body.image = st.source.i;
      if (st.tool === 'freisteller' && fix && fixIn.value.trim()) body.prompt = fixIn.value.trim();
      if (st.tool === 'freisteller' && !fix && wheelIn.checked) body.no_wheels = true;
      if (st.tool === 'freisteller' && !fix && mirrorIn.checked) body.mirror_clean = true;
      if (st.tool === 'bearbeiten') {
        if (!ta.value.trim()) { warn('Was soll sich am Bild ändern? (Prompt fehlt)'); return; }
        body.prompt = ta.value.trim();
      }
      if (st.tool === 'umfaerben') {
        if (!targetIn.value.trim()) { warn('Sag zuerst, was umgefärbt werden soll.'); return; }
        if (!hexIn.value.trim() && !valueIn.value.trim()) { warn('Eine Farbe fehlt: Hex oder Farbname.'); return; }
        body.target = targetIn.value.trim();
        body.value = valueIn.value.trim();
        body.hex = hexIn.value.trim();
        body.extra = extraIn.value.trim();
      }
      if (st.tool === 'factorize') {
        if (!st.source.sha) { warn('Erst ein 3D-Modell (.glb/.gltf/.obj) oben hochladen.'); return; }
        const up = st.uploads.find(u => u.sha === st.source.sha);
        if (up && !up.model) { warn('Das ist kein 3D-Modell (' + (up.name || 'Bild') + ') — bitte eine .glb/.gltf/.obj-Datei hochladen.'); return; }
        body.directions = parseInt(dirIn.value, 10) === 8 ? 8 : 1;
        const px = parseInt(pxIn.value, 10);
        body.target_px = (px >= 16 && px <= 1024) ? px : 256;
        body.post = postIn.value === 'palette' ? 'palette' : 'off';
      }
      if (!fix && st.tool !== 'freisteller' && st.box && st.boxKey === srcKey()) body.bbox = st.box;
      const steps = parseInt(stepsIn.value, 10);
      if (steps >= 1 && steps <= 60) body.steps = steps;
      const seed = parseInt(seedIn.value, 10);
      if (Number.isFinite(seed)) body.seed = seed;
      posting = true; go.disabled = false; paintGo();
      say('Wird eingereiht …', ''); notifyAsk();
      try {
        const d = await api('/api/m/lab/runs', { body });
        const what = d.run_ids && d.run_ids.length > 1 ? d.run_ids.length + ' Bilder (Läufe #' + d.run_ids[0] + '–#' + d.run_ids[d.run_ids.length - 1] + ')' : 'Lauf #' + d.run_id;
        say(what + ' eingereiht (Position ' + d.queue_position + ') — Fortschritt rechts in der Warteschlange.', 'ok');
        toast(what + ' eingereiht (Position ' + d.queue_position + ')');
        lastSet({ tool: st.tool, target: body.target || '', value: body.value || '', hex: body.hex || '' });
        await refresh();
      } catch (e) {
        // a non-JSON error body (e.g. 422 from the JSON extractor) leaves e.message empty → an empty toast
        const why = 'Nicht gestartet: ' + (e.message && e.message !== 'Error' ? e.message : 'Server antwortete ' + (e.status || '?'));
        say(why, 'err');
        toast(why, 'err');
      } finally { posting = false; go.disabled = false; paintGo(); }
    }
    function warn(msg) { say(msg, 'warn'); toast(msg, 'warn'); }

    async function tick() {
      if (!U || U !== st || st.busy) return;
      st.busy = true;
      try {
        const both = await Promise.all([
          api('/api/m/lab/status'),
          api('/api/m/lab/runs?artikel_no=' + nr + '&limit=100'),
        ]);
        st.status = both[0];
        const wasActive = new Set(st.runs.filter(r => r.status === 'pending' || r.status === 'running').map(r => r.run_id));
        st.runs = both[1].runs || [];
        // a generation that just finished becomes the main image
        const fin = st.runs.find(r => r.status === 'done' && wasActive.has(r.run_id));
        if (fin) st.selected = fin.run_id;
        // finished runs → system notification when zwerk is not in front (desktop app + browser, sysNotify in app.js)
        st.runs.filter(r => wasActive.has(r.run_id) && (r.status === 'done' || r.status === 'error')).forEach(r => {
          const what = RUN_LABEL[r.tool] || r.tool;
          sysNotify(r.status === 'done' ? '🎨 Image Lab fertig' : '🎨 Image Lab Fehler', (st.upload ? 'Image Lab' : 'AD-' + nr) + ' · ' + what + ' #' + r.run_id);
        });
        paintStatus();
        paintGo();
        paintQueue();
        // a selected run that only now arrived (e.g. a mirror result) → show it
        if (st.selected != null && st.painted !== st.selected && st.runs.some(r => r.run_id === st.selected && r.status === 'done')) paintStage();
      } catch (e) { /* keep the last paint; next tick retries */ } finally { st.busy = false; }
    }
    // Cmd/Ctrl+Z (app.js) undid something → reload the product's pictures and the queue
    st.onUndone = async () => {
      if (U !== st) return;
      if (!st.upload) { try { const row2 = await api('/api/rows/products/' + st.productId); st.images = row2.images || []; paintSources(); } catch (e) { /* best effort */ } }
      refresh();
    };
    document.addEventListener('zw:undone', st.onUndone);
    // tick() skips while a poll is in flight; refresh() waits for it, then repaints for sure.
    async function refresh() {
      for (let i = 0; i < 20 && st.busy; i++) await new Promise(r => setTimeout(r, 100));
      await tick();
      paintStage(); paintQueue();
    }

    // the source picture a run was made from (chains keep the original source_sha) → st.source, or null
    function sourceOf(run) {
      const sha = run.source_sha || '';
      const i = st.images.findIndex(im => im.name.split('.')[0] === sha);
      if (i >= 0) return { i };
      const u = st.uploads.find(x => x.sha === sha);
      if (u) return u;
      const pos = run.params && run.params.image;
      if (!(run.params && run.params.upload_sha) && Number.isInteger(pos) && st.images[pos]) return { i: pos };
      return null;
    }
    // P key: a shown result → ITS original (e.g. Bild 2 of a 7-image card → product image 2); P again →
    // back to that result. Nothing shown → newest finished run (runs arrive newest first).
    st.toggle = () => {
      const done = id => st.runs.some(r => r.run_id === id && r.status === 'done');
      if (st.selected != null) {
        const run = st.runs.find(r => r.run_id === st.selected);
        const src = run && sourceOf(run);
        if (src) { st.multi = []; st.source = src; st.peek = { run: st.selected, key: srcKey() }; }
        st.selected = null;
      } else if (st.peek && st.peek.key === srcKey() && !st.multi.length && done(st.peek.run)) {
        st.selected = st.peek.run; st.peek = null;
      } else {
        const n = st.runs.find(r => r.status === 'done'); if (!n) return;
        st.selected = n.run_id; st.peek = null;
      }
      paintSources(); paintStage(); paintQueue();
    };
    // Arrow keys: step from the ACTIVE image (the one on the stage) to its neighbour in the same list —
    // a shown result walks the finished results in queue order (group cards expanded), a source walks
    // the left strip (product images, then uploads; in a set: the products). ←/↑ back, →/↓ forward.
    st.step = d => {
      if (st.selected != null) {
        const order = [];
        const groups = {};
        st.runs.forEach(r => { const g = r.params && r.params.group; if (g) (groups[g] = groups[g] || []).push(r); });
        const seen = new Set();
        st.runs.forEach(r => {
          const g = r.params && r.params.group;
          if (!g || groups[g].length < 2) { order.push(r); return; }
          if (seen.has(g)) return;
          seen.add(g);
          groups[g].slice().sort((a, b) => a.run_id - b.run_id).forEach(x => order.push(x));
        });
        const ids = order.filter(r => r.status === 'done').map(r => r.run_id);
        const k = ids.indexOf(st.selected);
        if (k < 0 || !ids[k + d]) return;
        st.selected = ids[k + d]; st.box = null; st.peek = null;
        paintStage(); paintQueue();
        const el = queue.querySelector('.lab-gthumb.sel, .lab-tile.sel');
        if (el) el.scrollIntoView({ block: 'nearest' });
        return;
      }
      if (set) {
        const k = set.findIndex(x => x.id === st.productId);
        if (set[k + d]) switchTo(set[k + d]);
        return;
      }
      const list = st.images.map((_, i) => ({ i })).concat(st.uploads);
      const cur = st.multi.length ? 'p' + st.multi[0] : srcKey();
      const k = list.findIndex(s => (s.sha ? 'u' + s.sha : 'p' + s.i) === cur);
      if (k < 0 || !list[k + d]) return;
      st.multi = []; st.source = list[k + d]; st.box = null; st.peek = null;
      paintSources(); paintStage();
      const el = strip.querySelector('.lab-src.sel');
      if (el) el.scrollIntoView({ block: 'nearest' });
    };
    // ⌘/Strg+A: every product image → one multi-image run (product mode only, not in a set)
    st.selectAll = () => {
      if (set || st.images.length < 2) return;
      st.multi = st.images.map((_, i) => i);
      st.selected = null; st.box = null; st.peek = null;
      paintSources(); paintStage(); paintQueue();
    };

    // ── mount into the app frame: #title, #bar, #view (ADR 0029 §4 — a page, never a fixed overlay) ──
    pageTitle('lab', title); $('#title').title = title;   // kernel: the lab's icon (header image or glyph) + text, then the crumbs
    $('#bar').replaceChildren(...[back, pill].filter(Boolean));
    // data-submit-scope: the kernel's ⌘↩ (dialog.submit) clicks this page's [data-submit] button
    st.el = h('div', { class: 'lab-page', 'data-keys-own': '', 'data-submit-scope': '' }, h('div', { class: 'lab-body' }, left, main, queue));
    $('#view').replaceChildren(st.el);
    st.mo = new MutationObserver(() => { if (!st.el.isConnected) { if (U === st) teardown(); } });
    st.mo.observe($('#view'), { childList: true });
    document.addEventListener('keydown', escKey);
    // build the tool tabs now: when the /tools fetch landed before this cockpit opened (the normal case
    // after any navigation), its late rebuildTabs() call found no cockpit and the tab strip stayed empty
    rebuildTabs();   // also runs setMode(st.tool)
    paintSwatch();
    paintSources();
    paintStage();
    paintQueue();
    tick();
    // the poll ends itself once the page is gone (a view that rendered into #view without replacing it)
    st.timer = setInterval(() => { if (U !== st || !st.el.isConnected || !onLabPage()) { if (U === st) teardown(); return; } tick(); }, 2000);
  }

  // ── the page (ADR 0029): #lab · #lab&nr=<AD>[&img=<i>] · #lab&ids=<row ids> ─────────────────────
  // Every instance has the page; the app lists it in its nav when its surface has a page (ADR 0037).
  // Upload cockpit: no product row — the source is the user's upload and every run is an upload run.
  function openLabUpload() { openLab({ id: 0, artikel_no: 0, name: '' }, 0, { upload: true }); }
  // the page's own address (without a record opened over it / the window flag): what baseHash() returns
  function labAddr(hash) {
    const q = new URLSearchParams(/^#lab(&|$)/.test(hash || '') ? hash.slice(4) : '');
    const o = new URLSearchParams();
    ['nr', 'ids', 'img'].forEach(k => { if (q.get(k)) o.set(k, q.get(k)); });
    const s = o.toString().replace(/%2C/gi, ',');
    return '#lab' + (s ? '&' + s : '');
  }
  let curAddr = '#lab';
  function showLabPage() {
    const addr = labAddr(location.hash);
    if (U) teardown();
    // synchronously a page (the kernel's hashchange reads S right after show() returns)
    if (S.detail || $('#detail').classList.contains('open')) closeDetail();   // like showQueue: before S changes
    S.review = true; S.page = 'lab'; S.start = false; S.hist = false; S.doc = null; curAddr = addr; renderSide();
    // address: a lab address stays (a record opened over it keeps its &re=…&row=); any other → push #lab
    if (!/^#lab(&|$)/.test(location.hash)) pageHash(addr);
    else if (!/(^#|&)row=/.test(location.hash) && location.hash !== addr) history.replaceState(history.state, '', addr);
    pageTitle('lab'); $('#title').title = ''; $('#tabs').innerHTML = ''; $('#bar').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = true;
    $('#view').replaceChildren(waitBox());
    const q = new URLSearchParams(addr.slice(4));
    const ids = (q.get('ids') || '').split(',').map(Number).filter(n => n > 0), nr = Number(q.get('nr')), img = Number(q.get('img')) || 0;
    if (ids.length > 1) openSet(ids);
    else if (ids.length === 1) openByRow(ids[0], img);
    else if (nr > 0) api('/api/m/lab/product/' + nr).then(p => api('/api/rows/products/' + p.id)).then(row => openLab(row, img))
      .catch(e => { if (onLabPage() && curAddr === addr) $('#view').replaceChildren(h('div', { class: 'lab-stage-empty' }, 'AD-' + nr + ': ' + (e && e.message || e))); });
    else openLabUpload();
  }
  zw.pages.lab = { title: 'Image Lab', icon: '🎨', show: showLabPage, addr: () => curAddr };
  // surface "rows" reaches the page from its row actions only: not listed in the ⌘O switcher (ADR 0037)
  api('/api/m/lab/surface').then(d => { if (d && d.surface === 'rows') zw.pages.lab.search = false; }).catch(() => {});
  // another lab address while the page is open (typed / pasted / a row action) → show it; the kernel only
  // calls show() when the page itself changes
  addEventListener('hashchange', () => {
    // a legacy #lab=<nr> pasted into an open app (no reload): the same redirect as at script load.
    // This listener is registered before the kernel's (module scripts run before boot), so the kernel sees the new form.
    const legacy = (location.hash || '').match(/^#lab=(\d+)$/);
    if (legacy) { history.replaceState(null, '', '#lab&nr=' + legacy[1]); if (onLabPage()) { showLabPage(); return; } }
    if (!onLabPage() || !/^#lab(&|$)/.test(location.hash) || /(^#|&)row=/.test(location.hash)) return;
    if (labAddr(location.hash) !== curAddr) showLabPage();
  });
  // Row actions (row-shaped instance): go to the page address, honouring the window rules (openIn).
  function goRow(rowId, image) {
    api('/api/rows/products/' + rowId).then(r => {
      const n = Number(r.artikel_no ?? (r.values || {}).artikel_no);
      if (!Number.isFinite(n) || n <= 0) { toast('Image Lab: Produkt hat keine Artikel-Nr.', 'err'); return; }
      openIn('#lab&nr=' + n + (Number.isInteger(image) && image > 0 ? '&img=' + image : ''), 'here');
    }).catch(fail);
  }

  zw.registerModule({
    id: 'lab',
    actions: {
      // ctx.ids[0] is the product ROW id (not the AD number) — resolve the row, then open.
      lab: c => {
        const id = c && c.ids && c.ids[0];
        if (id == null) return;
        goRow(id, c.image);
      },
      // selection action: ctx.ids = the selected product row ids (getter, read at click time)
      'lab-set': c => {
        const ids = (c && c.ids) || [];
        if (!ids.length) return;
        if (ids.length === 1) goRow(ids[0]); else openIn('#lab&ids=' + ids.join(','), 'here');
      },
    },
  });

}());
