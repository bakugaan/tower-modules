/* Repositories (shared crate tower-modules/mod-repos, one instance per app) — the version badge in the sidebar
   (#side .brand .ver). Tooltip text follows the app's UI language (ADR 0018: zwerk German, TriebWerk English);
   the wiki pages stay English (the wiki's default language).
   Hover → tooltip with the version of every related repository (GET /api/m/repos/summary, cached 60 s).
   Click → the wiki on "repos" (overview); each repo slot there opens "repo:<name>" = its git history.
   The kernel wiki has no module hook for extra entries, so this file wraps api() for the
   wiki's own calls: /api/wiki/index gains the entries (tab Platform), /api/wiki/repos + /api/wiki/repo:<name>
   are answered from /api/m/repos/wiki/<key>. Every other call passes through untouched. No inline JS (CSP). */
const RP = { sum: null, at: 0, busy: null };
const RP_KEY = k => k === 'repos' || /^repo:[a-z0-9_-]+$/.test(k);
const RP_T = {
  en: { unreach: 'not reachable', notfound: 'not found', uncommitted: 'uncommitted', click: 'Click: repositories + git history' },
  de: { unreach: 'nicht erreichbar', notfound: 'nicht gefunden', uncommitted: 'nicht committet', click: 'Klick: Repositories + Git-Verlauf' },
};
function rpT(k, s) {
  let lang; try { lang = S.lang; } catch { /* before boot */ }
  lang = s?.lang || lang || document.documentElement.lang || 'en';
  return (RP_T[lang] || RP_T.en)[k];
}

async function rpSummary() {
  if (RP.sum && Date.now() - RP.at < 60000) return RP.sum;
  RP.busy ||= fetch('/api/m/repos/summary').then(r => r.ok ? r.json() : null).catch(() => null)
    .then(j => { RP.busy = null; if (j) { RP.sum = j; RP.at = Date.now(); } return RP.sum; });
  return RP.busy;
}
/* Kernel tooltip (tower-core v0.5.0, ADR 0020): an 'object' spec with one row per repo — the same information the
   old title string carried. The badge is rendered by the kernel's renderSide() (app.js), which has no module hook
   for a tip: prop on its h() call — so this file fills the very slot h(…, { tip: spec }) fills (el.__tip), plus the
   data-tip anchor marker tooltip.js needs, stamped on capture-pointerover before the kernel's own handler sees it.
   The spec is the rpSummary() promise: tooltip.js shows the provisional head (data-tip) and repaints when it lands. */
function rpSpec(s) {
  if (!s) return { kind: 'object', head: 'Repositories', body: rpT('unreach') };
  const val = r => !r.found ? rpT('notfound', s)
    : `${r.version}${r.version === r.head ? '' : `  (HEAD ${r.head}${r.dirty ? `, ${r.dirty} ${rpT('uncommitted', s)}` : ''})`}`;
  return { kind: 'object', head: 'Repositories', body: rpT('click', s),
    sections: [{ head: 'Repositories', rows: s.repos.map(r => [r.name, val(r)]) }] };
}
/* capture:true: fires before tooltip.js's bubble pointerover, so the first hover already works; renderSide()
   rebuilds the brand on every navigation, hence per-element stamping instead of a one-shot init */
document.addEventListener('pointerover', e => {
  const v = e.target.closest?.('#side .brand .ver'); if (!v || v.__tip) return;
  v.style.cursor = 'pointer';
  v.setAttribute('data-tip', 'Repositories');
  v.__tip = rpSummary().then(rpSpec);
}, true);
document.addEventListener('click', e => {
  const v = e.target.closest?.('#side .brand .ver'); if (!v || e.button !== 0) return;
  e.preventDefault(); e.stopPropagation();
  zw.wiki?.open('repos');
}, true);

/* wiki: the entries + pages of this module, through the wiki's own api() calls */
const rpApi = api;
api = async function (path, opt = {}) {
  const m = /^\/api\/wiki\/([^?]+)/.exec(path);
  if (!m || (opt.method && opt.method !== 'GET')) return rpApi(path, opt);
  const key = decodeURIComponent(m[1]);
  if (key === 'index') {
    const r = await rpApi(path, opt);
    const s = await rpSummary();
    if (s && Array.isArray(r.entries) && !r.entries.some(x => x.key === 'repos')) {
      r.entries.push({ key: 'repos', name: 'Repositories', icon: '🗂', category: 'platform', subgroup: 'Repositories' });
      for (const x of s.repos) r.entries.push({ key: `repo:${x.name}`, name: x.name, icon: x.icon, category: 'platform', subgroup: 'Repositories' });
    }
    return r;
  }
  if (RP_KEY(key)) return rpApi(`/api/m/repos/wiki/${encodeURIComponent(key)}`);
  return rpApi(path, opt);
};
