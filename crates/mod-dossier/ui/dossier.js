/* mod-dossier UI (tower-modules/crates/mod-dossier, ADR 0027). The kernel renders all three entities (views,
   filter, sort, detail, audit, undo, trash); this script only adds what the kernel has no slot for:
   - the dossier page: under a dossier's title (hook detailTop) the current facts grouped by section in key order,
     with a History toggle for ended values (GET /api/m/dossier/page/<id>); a fact opens its own record;
     the newest events under the facts (ADR 0031); an event opens its own record;
   - the documents strip (kernel, images as thumbnails) and the child dossiers (kernel linked list) on that page;
   - one bar button each way between dossiers and facts/events, and facts ↔ keys (ADR 0025 §4, hunt pattern; kernel
     doorBtn: the entity's icon + label);
   - door rows (ADR 0043): a dossier whose `opens` is an internal address (`#e=parts`) opens that address on a plain
     open in this window instead of its record. The record entry is REPLACED (closeDetail + location.replace), so
     Back returns to the list and never re-enters the redirect; a record window (double click / ⌘-click) still
     shows the row itself, so it stays editable.
   Strings: own DE/EN table by the app language (ADR 0018). No inline handlers (CSP script-src 'self'). */
(function () {
  'use strict';
  const T = {
    en: { facts_t: 'Every fact of every dossier: current, history, unverified', dossiers_t: 'Back to the dossiers',
      keys_t: 'The fixed key vocabulary — the only place a new key is added', history: 'History', hide_history: 'Hide history',
      none: 'No facts yet — add one in Facts (+ New) or with the MCP tool fact_set.', ended: '{n} ended', since: 'since {d}', until: '{a} – {b}',
      verified: 'verified {d}', unverified: 'unverified', children: 'Child dossiers', copy: 'Copy', copied: 'Copied', doc: 'document',
      events_t: 'Dated context of every dossier', recent: 'Recent', no_events: 'No events yet — add one in Events (+ New) or with the MCP tool dossier_event.' },
    de: { facts_t: 'Alle Fakten aller Dossiers: aktuell, Verlauf, ungeprüft', dossiers_t: 'Zurück zu den Dossiers',
      keys_t: 'Die feste Schlüsselliste — nur hier kommt ein neuer Schlüssel dazu', history: 'Verlauf', hide_history: 'Verlauf ausblenden',
      none: 'Noch keine Fakten — in Fakten (+ Neu) anlegen oder mit dem MCP-Werkzeug fact_set.', ended: '{n} beendet', since: 'seit {d}', until: '{a} – {b}',
      verified: 'geprüft {d}', unverified: 'ungeprüft', children: 'Untergeordnete Dossiers', copy: 'Kopieren', copied: 'Kopiert', doc: 'Dokument',
      events_t: 'Datierter Kontext aller Dossiers', recent: 'Zuletzt', no_events: 'Noch keine Ereignisse — in Ereignisse (+ Neu) anlegen oder mit dem MCP-Werkzeug dossier_event.' },
  };
  const dt = (k, v) => {
    let lang; try { lang = M?.lang; } catch { /* before boot */ }
    lang = lang || document.documentElement.lang || 'en';
    const s = (T[lang] || T.en)[k] ?? T.en[k] ?? k;
    return v ? s.replace(/\{(\w+)\}/g, (_, x) => v[x] ?? '') : s;
  };

  // kernel record-page data: the documents strip is on by default (kernel ≥ 0.8.19) — facts and keys opt out (the
  // documents backing a fact hang on its dossier); the child dossiers as a linked list, first on the page (another
  // module may add its own list to LINKED.dossier — e.g. an app's parts with a `dossier` relation — so never assign)
  for (const ek of ['dossier_fact', 'dossier_key', 'dossier_event']) if (!NO_DOCS.includes(ek)) NO_DOCS.push(ek);
  (LINKED.dossier ||= []).unshift(['dossier', 'parent', dt('children'), ['slug', 'kind', 'facts']]);

  // bar buttons: dossiers ↔ facts, facts ↔ keys
  const jump = (ek, title) => doorBtn(ek, 'data-dossier', title);
  function decorate() {
    const bar = $('#bar'); if (!bar || S.review || detailWin() || bar.querySelector('[data-dossier]')) return;
    const bs = S.entity === 'dossier' ? [jump('dossier_fact', dt('facts_t')), jump('dossier_event', dt('events_t'))]
      : S.entity === 'dossier_fact' ? [jump('dossier', dt('dossiers_t')), jump('dossier_key', dt('keys_t'))]
      : S.entity === 'dossier_key' ? [jump('dossier_fact', dt('facts_t'))]
      : S.entity === 'dossier_event' ? [jump('dossier', dt('dossiers_t'))] : [];
    for (const b of bs.reverse()) bar.prepend(b);
  }
  new MutationObserver(decorate).observe(document.getElementById('bar') || document.body, { childList: true });

  // the dossier page (facts by section) under the record title
  const showHist = new Set();
  function factLine(f) {
    const meta = [f.current ? (f.valid_from ? dt('since', { d: f.valid_from }) : '') : dt('until', { a: f.valid_from || '…', b: f.valid_to }),
      f.source || '', f.verified ? dt('verified', { d: f.verified }) : dt('unverified'), f.document ? `📎 ${dt('doc')} #${f.document}` : ''].filter(Boolean).join(' · ');
    const copy = h('button', { class: 'pcopy', type: 'button', title: dt('copy'), onclick: ev => { ev.stopPropagation(); navigator.clipboard?.writeText(f.value); toast(dt('copied'), '', null, false); } }, '⧉');
    return h('div', { class: `pk-row dossier-fact${f.current ? '' : ' ended'}`, 'data-href': addrOf('dossier_fact', f.id), 'data-title': f.key,
      style: `display:grid;grid-template-columns:minmax(9em,14em) 1fr;gap:.2em 1em;padding:.25em 0;cursor:pointer;${f.current ? '' : 'opacity:.55;'}`,
      onclick: ev => { if (!ev.target.closest('button')) openDetail('dossier_fact', f.id, false, f.key, { chain: true }); } },
      h('span', { class: 'muted', title: f.key }, f.label),
      h('span', {}, h('span', { style: 'white-space:pre-wrap' + (f.current ? '' : ';text-decoration:line-through') }, f.value), ' ', copy, h('div', { class: 'muted small' }, meta)));
  }
  async function fill(box, id) {
    const hist = showHist.has(id);
    const p = await api(`/api/m/dossier/page/${id}${hist ? '?history=1' : ''}`).catch(() => null);
    if (!p) { box.remove(); return; }
    const kids = [];
    if (!p.sections.length) kids.push(h('div', { class: 'muted' }, dt('none')));
    for (const s of p.sections) kids.push(h('div', { class: 'section-h' }, s.label), ...s.facts.map(factLine));
    kids.push(h('div', { class: 'section-h' }, dt('recent')));
    if (!(p.events || []).length) kids.push(h('div', { class: 'muted' }, dt('no_events')));
    for (const e of p.events || []) kids.push(h('div', { class: 'pk-row dossier-event', 'data-href': addrOf('dossier_event', e.id), 'data-title': e.title,
      style: 'display:grid;grid-template-columns:minmax(9em,14em) 1fr;gap:.2em 1em;padding:.25em 0;cursor:pointer',
      onclick: () => openDetail('dossier_event', e.id, false, e.title, { chain: true }) },
      h('span', { class: 'muted' }, [e.at, e.type].filter(Boolean).join(' · ')), h('span', {}, e.title)));
    if (p.ended || hist) kids.push(h('div', { style: 'margin-top:.4em' }, h('button', { class: 'btn sm', onclick: () => { hist ? showHist.delete(id) : showHist.add(id); fill(box, id); } },
      hist ? dt('hide_history') : `${dt('history')} · ${dt('ended', { n: p.ended })}`)));
    box.replaceChildren(...kids);
  }
  // door rows. Runs after openDetailPanel has pushed the record entry (detailTop is called before that), and only
  // while that record is still the one shown. The record entry must not survive: closeDetail turns it into the list
  // address, history.back() drops that duplicate, and only then the target opens — as the kernel's nav does it
  // (selectEntity pushes the one `#e=<key>&v=<view>` entry), so Back from the target is the list, in one step.
  // Landing on a record address (the door was opened by a direct link) replaces it with the list, so Back never
  // re-enters the door.
  function openDoor(id, to) {
    setTimeout(() => {
      if (S.detail?.entity !== 'dossier' || S.detail.id !== id) return;
      const list = baseHash(), pushed = !!history.state?.zwd;
      const go = () => {
        if (/(^#|&)row=/.test(location.hash)) history.replaceState(null, '', list);
        const q = new URLSearchParams(to.slice(1)), ek = q.get('e');
        if (ek && ENT(ek)) { S.review = false; selectEntity(ek, +q.get('v') || null); } else location.hash = to.slice(1);
      };
      closeDetail();
      if (!pushed) { go(); return; }
      addEventListener('popstate', go, { once: true });
      history.back();
    }, 0);
  }
  zw.registerModule({
    id: 'dossier',
    detailTop: (ek, d, id) => {
      if (ek !== 'dossier') return null;
      const to = (d.values?.opens || '').trim();
      if (to.startsWith('#') && !detailWin()) { openDoor(id, to); return null; }
      const box = h('div', { class: 'dossier-page', 'data-dossier-page': String(id), style: 'margin:.5em 0 1em' });
      fill(box, id);
      return box;
    },
  });
})();
