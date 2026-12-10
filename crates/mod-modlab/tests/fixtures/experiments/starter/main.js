// Experiment entry: the shell imports this module when #modlab&x=starter opens and calls mount(root, ctx).
// root = the element holding index.html; ctx = { slug, root, asset, api, kv, onLeave } (see the crate README).
// Return a cleanup function, or register several with ctx.onLeave: the shell runs them when the experiment closes.
import { plural } from './util.js';

export function mount(root, ctx) {
  const $ = sel => root.querySelector(sel);
  // a file of the folder by URL: the icon, painted in the text colour through a CSS mask
  $('.st-icon').style.maskImage = `url(${ctx.asset('icon.svg')})`;

  // a counter kept in the experiment's KV namespace: survives reloads and machines
  // (the button waits for the stored value, so an early click never overwrites it)
  let n = 0;
  const inc = $('[data-act=inc]');
  const show = () => { $('.st-count').textContent = plural(n, 'click', 'clicks') + ' stored'; };
  inc.disabled = true;
  ctx.kv.get('count', 0).then(v => { n = v; show(); inc.disabled = false; });
  inc.addEventListener('click', async () => { n += 1; show(); await ctx.kv.put('count', n); });

  // the experiment's own backend (server.rs), under /api/m/modlab/x/starter
  $('[data-act=ping]').addEventListener('click', async () => {
    const r = await ctx.api('/ping');
    $('.st-ping').textContent = `${r.slug} answered at ${r.now}`;
  });

  // a timer and a document listener: both must stop when the experiment closes
  window.__mlStarterTicks = 0;
  const iv = setInterval(() => { window.__mlStarterTicks += 1; $('.st-ticks').textContent = `open for ${plural(Math.floor(window.__mlStarterTicks / 4), 'second', 'seconds')}`; }, 250);
  const onKey = e => { if (e.key === '+' && !e.target.closest('input, textarea')) $('[data-act=inc]').click(); };
  document.addEventListener('keydown', onKey);
  ctx.onLeave(() => document.removeEventListener('keydown', onKey));
  return () => clearInterval(iv);
}
