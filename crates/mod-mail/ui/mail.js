/* mod-mail page (tower-modules/crates/mod-mail, ADR 0022) — the kernel page #mail with tabs.
   Tabs: Overview + Follow-up (zwerk instance only, feature flags), Custom (import → review → preview → send with
   digest), Newsletter (subscriber CSVs, writer, real send with digest + opt-outs) and Sent Out (ledger + provider evidence).
   Plain JS (ADR 0003), DOM via the shell's h(); no inline handlers or <script> (CSP). Strings: the module's own
   DE/EN table below, picked by the app's language (ADR 0018: zwerk German, TriebWerk English). */

const MAIL_T = {
  de: {
    title: 'Mail', 'tab.custom': 'Eigene Mails', 'tab.sent': 'Gesendet',
    'tab.overview': 'Übersicht', 'tab.followup': 'Follow-up', 'tab.newsletter': 'Newsletter',
    'o.intro': 'Übersicht: Kunden und Aufträge aus zwerk, dazu das Versand-Ledger. Kein Spiegel mehr — die Zahlen sind live.',
    'o.clients': 'Kunden', 'o.with_email': 'mit E-Mail', 'o.good': 'good_customer', 'o.mail_sent': 'mail_sent', 'o.ledger': 'Ledger-Zeilen',
    'o.repairs': 'Rückschreiben offen', 'o.last_send': 'letzter Versand', 'o.kinds': 'Art des Auftrags', 'o.years': 'Käufe pro Jahr',
    'o.matrix': 'good_customer × mail_sent', 'o.dups': 'doppelte E-Mails', 'o.queue': 'Eigene Mails', 'o.empty': '(leer)',
    'f.intro': 'Follow-up: eine persönliche Mail pro abgeschlossenem Auftrag, ab 12 Tage nach dem Kauf. Gesendet wird nur über „Jetzt senden“ — es gibt keinen automatischen Lauf.',
    'f.rule': 'Regel', 'f.due': '{n} fällig', 'f.near': '{n} noch nicht fällig', 'f.filter': 'Filter Name / E-Mail / Kunden-Nr …', 'f.csv': 'CSV herunterladen',
    'f.send': 'Jetzt senden', 'f.stop': 'Stopp', 'f.test_to': 'Testmail an', 'f.test': 'Testmail', 'f.limit': 'höchstens {n} pro Lauf (ältester Auftrag zuerst)',
    'f.col.name': 'Name', 'f.col.email': 'E-Mail', 'f.col.no': 'Kunden-Nr.', 'f.col.sale': 'Kauf', 'f.col.days': 'Tage', 'f.col.kinds': 'Art des Auftrags', 'f.col.hand': 'von Hand gesendet',
    'f.copy': 'kopieren', 'f.copied': 'kopiert', 'f.hand_q': 'Follow-up an {name} als von Hand gesendet erfassen? (Ledger + mail_sent)',
    'f.empty': 'Gerade ist kein Follow-up fällig.', 'f.none_match': 'Kein Eintrag passt zum Filter.',
    'f.confirm': 'Bis zu {n} Follow-up-Mail(s) jetzt wirklich senden (älteste zuerst)?', 'f.started': 'Follow-up-Lauf gestartet',
    'f.last': 'letzter Lauf {at}: {sent} gesendet · {failed} fehlgeschlagen · {unknown} unklar · {skipped} übersprungen · {queued} noch offen',
    'f.never': 'noch kein Lauf', 'f.tpl': 'Mailtext', 'f.tpl_hint': 'Erste Zeile ist der Betreff. Platzhalter: {first_name} {last_name} {discount_link} {review_link} {logo}; [[review]]…[[/review]] fällt ohne Bewertungslink weg. Speichern behält die vorige Fassung.',
    'f.tpl_save': 'Vorlage speichern', 'f.preview': 'Vorschau', 'f.variant': 'Vorlage',
    'n.intro': 'Newsletter: Empfänger aus der Kundenliste (oder dem Mailchimp-Export, wenn keine hinterlegt ist), Entwurf per Schreiber, Betreff + Text, Prüfen, dann echtes Senden über Resend — eine Mail pro Adresse, jede als Zeile unter „Gesendet“.',
    'n.subs': 'Abonnenten', 'n.none': 'Für diese Instanz ist keine Empfängerliste hinterlegt — die Liste ist leer.', 'n.samples': 'Beispiel-Empfänger',
    'n.brief': '1 · Briefing', 'n.process': 'Verarbeiten', 'n.no_writer': 'Kein Schreiber konfiguriert.', 'n.writing': 'Schreiber läuft … (bis zu 15 min)',
    'n.editor': '2 · Betreff + Text', 'n.subject': 'Betreff', 'n.chars': '{n} Zeichen', 'n.save': 'Als Vorlage speichern', 'n.saved': 'Vorlage gespeichert', 'n.preview': '3 · Vorschau (mit Signatur und Abmelde-Hinweis)',
    'n.send': '4 · Testen und senden', 'n.send_btn': 'Prüfen und senden', 'n.empty': 'Betreff oder Text ist leer.', 'n.test': 'Testmail', 'n.test_ok': 'Testmail an {to} gesendet',
    'n.list': 'Empfänger: {n}', 'n.excl': 'ausgeschlossen: {opted} abgemeldet (lokal) · {blocked} abgemeldet/bereinigt (Mailchimp) · {dup} doppelt · {inv} ungültig',
    'n.confirm': 'Newsletter „{subject}“ jetzt wirklich senden?\n\nVon: {from}\nEmpfänger: {n} (davon {skip} haben genau diesen Newsletter schon — sie werden übersprungen)\nNeu zu senden: {todo}\n\nErste: {first}\n\nEine Mail pro Adresse, 1 s Abstand. Läuft im Hintergrund, Stopp jederzeit.',
    'n.confirm_ok': 'Jetzt senden', 'n.nothing': 'Alle Empfänger haben diesen Newsletter schon.', 'n.started': 'Senden gestartet ({n})', 'n.running': 'Sendet … {sent} gesendet', 'n.stopping': 'Stoppt vor der nächsten Mail …',
    'n.done': 'Fertig: {sent} gesendet, {failed} fehlgeschlagen, {skipped} übersprungen{more}', 'n.stop': 'Stopp',
    'n.open_rate': '5 · Kampagnen und Öffnungsrate', 'n.history': '{n} Kampagnen', 'n.rate': 'Öffnungsrate {pct} % ({opened} von {sent}, laut Resend-Ereignissen)', 'n.tpl_dot': 'Vorlage gespeichert', 'n.tpl_none': 'keine Vorlage',
    'n.unsub': '6 · Abmeldungen', 'n.unsub_hint': '„Abmelden“-Antworten hier eintragen — diese Adressen bekommen nie wieder einen Newsletter.', 'n.unsub_host': 'Ein bekannter Kunde wird dabei auf „Abgemeldet“ gesetzt; eine unbekannte Adresse kommt in die lokale Sperrliste.', 'n.source': 'Quelle: {s}', 'n.unsub_done_host': '{e}: Kunde abgemeldet', 'n.unsub_add': 'Abmelden', 'n.unsub_rm': 'entfernen', 'n.unsub_none': 'Keine lokalen Abmeldungen.',
    'n.h_when': 'Gestartet', 'n.h_subject': 'Betreff', 'n.h_state': 'Status', 'n.h_sent': 'Gesendet', 'n.h_failed': 'Fehler', 'n.h_opens': 'Öffnungen',
    'c.intro': 'Eigene Mails: JSON-Datei ablegen (oder einfügen) — die Mails landen in einer Warteschlange, die du prüfst, ansiehst und von Hand sendest. Importieren sendet nie etwas. Automationen nutzen dieselbe Schlange über POST /api/m/mail/custom/import oder das MCP-Werkzeug mail_draft.',
    'c.drop': 'JSON-Datei hier ablegen', 'c.or': 'oder', 'c.pick': 'Datei wählen …', 'c.paste': '… oder JSON einfügen:',
    'c.import_paste': 'Eingefügtes JSON importieren', 'c.load_sample': 'Beispiel laden', 'c.download_sample': 'Beispiel herunterladen',
    'c.contract': 'Import-Vertrag', 'c.contract_hint': 'was zu liefern ist (auch unter /api/m/mail/custom/schema)',
    'c.send': 'Jetzt senden', 'c.stop': 'Stopp', 'c.test_to': 'Testmail an', 'c.test': 'Testmail',
    'c.filter': 'Filter Name / Empfänger / ID …', 'c.reload': 'Neu laden',
    'c.col.name': 'Name', 'c.col.to': 'An', 'c.col.subject': 'Betreff', 'c.col.identity': 'Absender', 'c.col.state': 'Status',
    'c.preview': 'Vorschau', 'c.remove': 'Entfernen', 'c.rearm': 'Freigeben', 'c.block': 'Sperren',
    'c.empty': 'Die Warteschlange ist leer. Importiere eine JSON-Datei, um zu beginnen.', 'c.none_match': 'Keine Mail passt zum Filter.',
    'c.tpl': 'Mailtext (Vorlage)', 'c.tpl_hint': 'Erste Zeile ist der Betreff (Subject: …), alles danach der Text. Platzhalter: {first_name}, {last_name}, {email}, {to} und jedes eigene {token} aus placeholders. Jedes Token muss sich auflösen, sonst landet die Zeile in error. Speichern behält die vorige Fassung.',
    'c.tpl_new': 'neuer Vorlagenname', 'c.tpl_save': 'Vorlage speichern', 'c.tpl_saved': 'Vorlage {name} gespeichert',
    'c.tpl_prev': 'vorige Fassung gespeichert ({n} Zeichen)',
    'c.imported': '{i} importiert, {u} aktualisiert, {s} schon gesendet, {x} ungültig',
    'c.pick_rows': 'Wähle mindestens eine bereite Mail aus.', 'c.not_ready': '{id} ist nicht bereit ({state}).',
    'c.confirm': '{n} Mail(s) jetzt wirklich senden an:\n{list}', 'c.started': 'Senden gestartet ({n})',
    'c.run': 'Lauf: {sent} gesendet · {failed} fehlgeschlagen · {unknown} unklar · {blocked} blockiert · {skipped} übersprungen',
    'c.running': 'Sendet …', 'c.stopping': 'Stoppt vor der nächsten Mail …',
    'c.send_off': 'Senden ist auf diesem Server aus ({env}=on fehlt). Import, Vorschau und Gesendet funktionieren.',
    'c.bad_to': 'Bitte eine gültige Testadresse eingeben.', 'c.test_ok': 'Testmail an {to} gesendet', 'c.test_unknown': 'Testmail an {to}: Ergebnis unklar',
    'c.remove_q': 'Mail {id} aus der Warteschlange entfernen?', 'c.removed': '{id} entfernt',
    'c.from': 'Von', 'c.cc': 'Cc', 'c.bcc': 'Bcc', 'c.files': 'Anhänge', 'c.preview_of': 'Vorschau: {id}',
    'state.ready': 'bereit', 'state.sent': 'gesendet', 'state.error': 'Fehler', 'state.total': 'gesamt',
    's.intro': 'Gesendet: jede Mail im Versand-Ledger, neueste zuerst, mit dem, was Resend tatsächlich damit getan hat. Das Ledger heißt nur angenommen; erst das last_event des Anbieters macht daraus zugestellt. „Mit Resend prüfen“ liest nur — es sendet nie erneut.',
    's.show': 'Zeige', 's.all': 'Alle', 's.followup': 'Follow-up', 's.newsletter': 'Newsletter', 's.custom': 'Eigene Mails',
    's.filter': 'Filter Name / E-Mail / Ref …', 's.verify': 'Mit Resend prüfen', 's.verify_off': 'Prüfen ist auf diesem Server aus',
    's.checking': 'prüfe bei Resend …', 's.checked': 'geprüft {c}, frisch {k}, übersprungen {s}', 's.errors': ' · {n} Fehler',
    's.unavailable': 'Anbieter-Abfrage nicht möglich (Schlüssel ohne Leserecht?)',
    's.in_ledger': '{n} Mails im Ledger', 's.showing': 'angezeigt {n}', 's.rows': 'Zeilen {a}–{b} von {n}',
    's.newer': '‹ Neuer', 's.older': 'Älter ›',
    's.col.status': 'Status', 's.col.recipient': 'Empfänger', 's.col.subject': 'Betreff', 's.col.kind': 'Funktion', 's.col.to': 'An',
    's.col.id': 'Resend-ID', 's.col.sent': 'Gesendet', 's.col.check': 'Letzte Prüfung', 's.never': 'nie', 's.repair': 'Rückschreiben offen',
    's.empty': 'Noch nichts gesendet. Zeilen erscheinen, sobald eine Mail im Ledger beansprucht wird.', 's.none_match': 'Keine Mail passt zu diesem Filter.',
  },
  en: {
    title: 'Mail', 'tab.custom': 'Custom', 'tab.sent': 'Sent Out',
    'tab.overview': 'Overview', 'tab.followup': 'Follow-up', 'tab.newsletter': 'Newsletter',
    'o.intro': 'Overview: clients and orders from this app plus the send ledger. No mirror any more — the numbers are live.',
    'o.clients': 'Clients', 'o.with_email': 'with e-mail', 'o.good': 'good_customer', 'o.mail_sent': 'mail_sent', 'o.ledger': 'Ledger rows',
    'o.repairs': 'writebacks pending', 'o.last_send': 'last send', 'o.kinds': 'Order kinds', 'o.years': 'Purchases by year',
    'o.matrix': 'good_customer × mail_sent', 'o.dups': 'duplicate e-mails', 'o.queue': 'Custom', 'o.empty': '(empty)',
    'f.intro': 'Follow-up: one personal mail per completed order, 12 days after the sale. Mails go out only from “Send now” — there is no scheduled run.',
    'f.rule': 'Rule', 'f.due': '{n} due', 'f.near': '{n} not yet due', 'f.filter': 'Filter name / e-mail / client no …', 'f.csv': 'Download CSV',
    'f.send': 'Send now', 'f.stop': 'Stop', 'f.test_to': 'Test mail to', 'f.test': 'Test mail', 'f.limit': 'at most {n} per run (oldest order first)',
    'f.col.name': 'Name', 'f.col.email': 'E-mail', 'f.col.no': 'Client no', 'f.col.sale': 'Sale', 'f.col.days': 'Days', 'f.col.kinds': 'Order kinds', 'f.col.hand': 'sent by hand',
    'f.copy': 'copy', 'f.copied': 'copied', 'f.hand_q': 'Record the follow-up to {name} as sent by hand? (ledger + mail_sent)',
    'f.empty': 'No follow-up is due right now.', 'f.none_match': 'Nothing matches the filter.',
    'f.confirm': 'Really send up to {n} follow-up mail(s) now (oldest first)?', 'f.started': 'Follow-up run started',
    'f.last': 'last run {at}: {sent} sent · {failed} failed · {unknown} unknown · {skipped} skipped · {queued} still queued',
    'f.never': 'no run yet', 'f.tpl': 'Mail text', 'f.tpl_hint': 'First line is the subject. Placeholders: {first_name} {last_name} {discount_link} {review_link} {logo}; [[review]]…[[/review]] is dropped without a review link. Saving keeps the previous version.',
    'f.tpl_save': 'Save template', 'f.preview': 'Preview', 'f.variant': 'Template',
    'n.intro': 'Newsletter: recipients from the host contact list (or the Mailchimp export when there is none), draft by the writer, subject + text, check, then a real send through Resend — one mail per address, each one a row under “Sent Out”.',
    'n.subs': 'Subscribers', 'n.none': 'No recipient list is configured for this instance — the list is empty.', 'n.samples': 'Sample recipients',
    'n.brief': '1 · Brief', 'n.process': 'Process', 'n.no_writer': 'No writer configured.', 'n.writing': 'Writer running … (up to 15 min)',
    'n.editor': '2 · Subject + text', 'n.subject': 'Subject', 'n.chars': '{n} chars', 'n.save': 'Save as template', 'n.saved': 'Template saved', 'n.preview': '3 · Preview (with signature and opt-out note)',
    'n.send': '4 · Test and send', 'n.send_btn': 'Check and send', 'n.empty': 'Subject or text is empty.', 'n.test': 'Test mail', 'n.test_ok': 'Test mail sent to {to}',
    'n.list': 'Recipients: {n}', 'n.excl': 'excluded: {opted} opted out (local) · {blocked} unsubscribed/cleaned (Mailchimp) · {dup} duplicate · {inv} invalid',
    'n.confirm': 'Really send the newsletter “{subject}” now?\n\nFrom: {from}\nRecipients: {n} ({skip} already got exactly this newsletter — they are skipped)\nNew sends: {todo}\n\nFirst: {first}\n\nOne mail per address, 1 s apart. Runs in the background, Stop at any time.',
    'n.confirm_ok': 'Send now', 'n.nothing': 'Every recipient already got this newsletter.', 'n.started': 'Send started ({n})', 'n.running': 'Sending … {sent} sent', 'n.stopping': 'Stopping before the next mail …',
    'n.done': 'Done: {sent} sent, {failed} failed, {skipped} skipped{more}', 'n.stop': 'Stop',
    'n.open_rate': '5 · Campaigns and open rate', 'n.history': '{n} campaigns', 'n.rate': 'Open rate {pct} % ({opened} of {sent}, from Resend events)', 'n.tpl_dot': 'template saved', 'n.tpl_none': 'no template',
    'n.unsub': '6 · Opt-outs', 'n.unsub_hint': 'Enter “unsubscribe” replies here — these addresses never get a newsletter again.', 'n.unsub_host': 'A known contact is marked unsubscribed in the host list; an unknown address goes to the local block list.', 'n.source': 'Source: {s}', 'n.unsub_done_host': '{e}: contact unsubscribed', 'n.unsub_add': 'Opt out', 'n.unsub_rm': 'remove', 'n.unsub_none': 'No local opt-outs.',
    'n.h_when': 'Started', 'n.h_subject': 'Subject', 'n.h_state': 'State', 'n.h_sent': 'Sent', 'n.h_failed': 'Failed', 'n.h_opens': 'Opens',
    'c.intro': 'Custom — bring your own mails. Drop a JSON file (or paste it) and the mails land in a queue you review, preview and send by hand. Importing never sends anything. Automations use the same queue through POST /api/m/mail/custom/import or the MCP tool mail_draft.',
    'c.drop': 'Drop a JSON file here', 'c.or': 'or', 'c.pick': 'Choose file…', 'c.paste': '…or paste JSON:',
    'c.import_paste': 'Import pasted JSON', 'c.load_sample': 'Load sample', 'c.download_sample': 'Download sample',
    'c.contract': 'Import contract', 'c.contract_hint': 'what to supply (also at /api/m/mail/custom/schema)',
    'c.send': 'Send now', 'c.stop': 'Stop', 'c.test_to': 'Test mail to', 'c.test': 'Test mail',
    'c.filter': 'Filter name / recipient / id …', 'c.reload': 'Reload queue',
    'c.col.name': 'Name', 'c.col.to': 'To', 'c.col.subject': 'Subject', 'c.col.identity': 'Identity', 'c.col.state': 'State',
    'c.preview': 'Preview', 'c.remove': 'Remove', 'c.rearm': 'Re-arm', 'c.block': 'Block',
    'c.empty': 'The queue is empty. Import a JSON file to start.', 'c.none_match': 'No mail matches the filter.',
    'c.tpl': 'Mail text (template)', 'c.tpl_hint': 'First line is the subject (Subject: …), everything after it the body. Placeholders: {first_name}, {last_name}, {email}, {to}, plus any custom {token} supplied per mail in placeholders. Every token must resolve, or the row lands in error. Saving keeps the previous version.',
    'c.tpl_new': 'new template name', 'c.tpl_save': 'Save template', 'c.tpl_saved': 'Template {name} saved',
    'c.tpl_prev': 'previous version kept ({n} chars)',
    'c.imported': '{i} imported, {u} updated, {s} already sent, {x} invalid',
    'c.pick_rows': 'Select at least one ready mail.', 'c.not_ready': '{id} is not ready ({state}).',
    'c.confirm': 'Really send {n} mail(s) now to:\n{list}', 'c.started': 'Send started ({n})',
    'c.run': 'Run: {sent} sent · {failed} failed · {unknown} unknown · {blocked} blocked · {skipped} skipped',
    'c.running': 'Sending…', 'c.stopping': 'Stopping before the next mail…',
    'c.send_off': 'Sending is off on this server ({env}=on is not set). Import, preview and Sent Out work.',
    'c.bad_to': 'Enter a valid test address.', 'c.test_ok': 'Test mail sent to {to}', 'c.test_unknown': 'Test mail to {to}: outcome unknown',
    'c.remove_q': 'Remove mail {id} from the queue?', 'c.removed': '{id} removed',
    'c.from': 'From', 'c.cc': 'Cc', 'c.bcc': 'Bcc', 'c.files': 'Attachments', 'c.preview_of': 'Preview: {id}',
    'state.ready': 'ready', 'state.sent': 'sent', 'state.error': 'error', 'state.total': 'total',
    's.intro': 'Sent Out — every mail in the send ledger, newest first, with what Resend actually did with it. The ledger means a mail was accepted; only the provider\'s own last_event upgrades that to delivered. “Verify with Resend” only reads — it never re-sends anything.',
    's.show': 'Show', 's.all': 'All', 's.followup': 'Follow-up', 's.newsletter': 'Newsletter', 's.custom': 'Custom',
    's.filter': 'Filter name / e-mail / ref …', 's.verify': 'Verify with Resend', 's.verify_off': 'Provider checks are off on this server',
    's.checking': 'checking Resend …', 's.checked': 'checked {c}, cached {k}, skipped {s}', 's.errors': ' · {n} error(s)',
    's.unavailable': 'provider lookup unavailable (key has no read scope?)',
    's.in_ledger': '{n} mails in ledger', 's.showing': 'showing {n}', 's.rows': 'rows {a}–{b} of {n}',
    's.newer': '‹ Newer', 's.older': 'Older ›',
    's.col.status': 'Status', 's.col.recipient': 'Recipient', 's.col.subject': 'Subject', 's.col.kind': 'Functionality', 's.col.to': 'To',
    's.col.id': 'Resend id', 's.col.sent': 'Sent', 's.col.check': 'Last check', 's.never': 'never', 's.repair': 'writeback pending',
    's.empty': 'Nothing has been sent yet. Rows appear the moment a mail is claimed in the ledger.', 's.none_match': 'No mail matches this filter.',
  },
};
function mt(key, vars) {
  let lang; try { lang = S.lang; } catch { /* before boot */ }
  lang = lang || document.documentElement.lang || 'en';
  const s = (MAIL_T[lang] || MAIL_T.en)[key] ?? MAIL_T.en[key] ?? key;
  return vars ? s.replace(/\{(\w+)\}/g, (_, v) => vars[v] ?? `{${v}}`) : s;
}

const MAIL_API = '/api/m/mail';
const ML = { tab: null, cfg: null, queue: null, sel: new Set(), q: '', so: { category: 'all', q: '', offset: 0, limit: 50 }, poll: null, soPoll: null, tpl: 'default' };

zw.pages.mail = { title: mt('title'), icon: '✉️', show: showMail };

/* ── shared bits ──────────────────────────────────────────────────────────────────────────────── */
const mlTd = (...k) => h('td', { style: 'padding:4px 8px;border-bottom:1px solid var(--line);vertical-align:top' }, ...k);
const mlTh = k => h('th', { style: 'padding:4px 8px;text-align:left;border-bottom:1px solid var(--line-strong);font-weight:600;white-space:nowrap' }, k);
const mlTable = (heads, rows) => h('table', { style: 'border-collapse:collapse;width:100%;font-size:var(--fs-sm)' }, h('thead', {}, h('tr', {}, heads.map(mlTh))), h('tbody', {}, rows));
const mlRow = (...k) => h('div', { style: 'display:flex;gap:8px;align-items:center;flex-wrap:wrap;margin:10px 0' }, ...k);
const mlHint = (...k) => h('span', { class: 'muted', style: 'font-size:var(--fs-sm)' }, ...k);
const mlP = txt => h('p', { class: 'muted', style: 'max-width:820px;margin:4px 0 12px' }, txt);
const mlH = txt => h('h3', { style: 'margin:26px 0 6px;font-size:1em' }, txt);
const mlValid = a => /^[^@\s<>,;]+@[^@\s<>,;]+\.[A-Za-z]{2,}$/.test((a || '').trim());

function mlStopPolls() { clearTimeout(ML.poll); ML.poll = null; clearInterval(ML.soPoll); ML.soPoll = null; clearTimeout(ML.nlPoll); ML.nlPoll = null; clearTimeout(ML.nlRun); ML.nlRun = null; }

async function showMail() {
  if (S.detail || $('#detail').classList.contains('open')) closeDetail();
  S.review = true; S.page = 'mail'; S.start = false; S.hist = false; S.doc = null; renderSide();
  pageHash('#mail');
  pageTitle('mail'); $('#bar').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = true;
  const v = $('#view'); v.innerHTML = ''; v.append(waitBox());
  ML.cfg = await api(`${MAIL_API}/config`).catch(fail); if (!ML.cfg) return;
  const f = ML.cfg.features || {};
  if (!ML.tab || !mlTabList().some(([id]) => id === ML.tab)) ML.tab = f.overview ? 'overview' : 'custom';
  mlTabs();
  mlOpen(ML.tab);
}

function mlTabList() {
  const f = (ML.cfg && ML.cfg.features) || {};
  return [f.overview && ['overview', mt('tab.overview')], f.followup && ['followup', mt('tab.followup')], ['custom', mt('tab.custom')],
    f.newsletter && ['newsletter', mt('tab.newsletter')], ['sent', mt('tab.sent')]].filter(Boolean);
}

function mlTabs() {
  const tabs = mlTabList();
  $('#tabs').innerHTML = '';
  for (const [id, label] of tabs) $('#tabs').append(h('div', { class: `tab ${ML.tab === id ? 'on' : ''}`, 'data-tab': id, onclick: () => mlOpen(id) }, h('span', { class: 'nm' }, label)));
}

function mlOpen(tab) {
  ML.tab = tab; mlStopPolls();
  $$('#tabs .tab').forEach(e => e.classList.toggle('on', e.dataset.tab === tab));
  const v = $('#view'); v.innerHTML = '';
  const sc = h('div', { class: 'scroll' }); v.append(sc);
  ({ sent: mlSent, overview: mlOverview, followup: mlFollowup, newsletter: mlNewsletter }[tab] || mlCustom)(sc);
}

/* ── Custom ──────────────────────────────────────────────────────────────────────────────────── */
function mlCustom(sc) {
  const status = mlHint(); const importStatus = mlHint();
  const file = h('input', { type: 'file', accept: 'application/json,.json', style: 'display:none' });
  const paste = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:110px;font:var(--fs-sm)/1.5 var(--font-mono)',
    placeholder: '{"template":"default","mails":[{"id":"a1","name":"Anna Müller","to":"anna@example.com","placeholders":{"gutschein":"ZW-2026-4711"}}]}' });
  const doImport = async text => {
    let payload; try { payload = JSON.parse(text); } catch (e) { toast(`JSON: ${e.message}`, 'err'); return; }
    const r = await api(`${MAIL_API}/custom/import`, { body: payload }).catch(fail); if (!r) return;
    importStatus.textContent = mt('c.imported', { i: r.imported, u: r.updated, s: r.skipped_duplicates, x: (r.invalid || []).length });
    if ((r.invalid || []).length) toast(r.invalid.map(x => `#${x.index}: ${x.error}`).join('\n'), 'warn');
    await mlLoadQueue(body);
  };
  file.onchange = async () => { const f = file.files[0]; if (f) await doImport(await f.text()); file.value = ''; };
  const drop = h('div', { style: 'border:1px dashed var(--line-strong);border-radius:var(--radius);padding:14px;max-width:820px' },
    h('div', {}, h('b', {}, mt('c.drop')), ' ', mlHint(mt('c.or')), ' ', h('button', { class: 'btn sm', onclick: () => file.click() }, mt('c.pick')), file),
    h('div', { class: 'muted', style: 'margin:8px 0 4px;font-size:var(--fs-sm)' }, mt('c.paste')), paste,
    mlRow(h('button', { class: 'btn primary', onclick: () => doImport(paste.value) }, mt('c.import_paste')),
      h('button', { class: 'btn', onclick: async () => { const s = await api(`${MAIL_API}/custom/schema`).catch(fail); if (s) paste.value = JSON.stringify(s.sample, null, 2); } }, mt('c.load_sample')),
      h('a', { class: 'btn', href: `${MAIL_API}/custom/sample.json`, download: 'custom-sample.json' }, mt('c.download_sample')), importStatus));
  drop.addEventListener('dragover', e => { e.preventDefault(); drop.style.borderColor = 'var(--accent)'; });
  drop.addEventListener('dragleave', () => { drop.style.borderColor = ''; });
  drop.addEventListener('drop', async e => { e.preventDefault(); drop.style.borderColor = ''; const f = e.dataTransfer.files[0]; if (f) await doImport(await f.text()); });

  const contract = h('pre', { class: 'mono', style: 'white-space:pre-wrap;font-size:var(--fs-sm);max-width:820px;max-height:360px;overflow:auto;margin:6px 0' });
  const det = h('details', { style: 'margin:12px 0;max-width:820px' }, h('summary', { style: 'cursor:pointer' }, h('b', {}, mt('c.contract')), ' — ', mlHint(mt('c.contract_hint'))), contract);
  det.addEventListener('toggle', async () => {
    if (!det.open || contract.textContent) return;
    const s = await api(`${MAIL_API}/custom/schema`).catch(fail);
    if (s) contract.textContent = JSON.stringify({ payload: s.payload, fields: s.fields, identities: s.identities, notes: s.notes }, null, 2);
  });

  const off = !ML.cfg.send_enabled;
  const sendBtn = h('button', { class: 'btn primary', disabled: off, onclick: () => mlSendOrStop(sendBtn, status, body) }, mt('c.send'));
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.test_to || '' });
  const testBtn = h('button', { class: 'btn', disabled: off, onclick: () => mlTest({ to: testTo.value, template: ML.tpl }) }, mt('c.test'));
  ML.testTo = testTo;
  const filter = h('input', { class: 'inp', placeholder: mt('c.filter'), style: 'max-width:330px', value: ML.q, oninput: () => { ML.q = filter.value; mlRenderQueue(body); } });
  const legend = h('span', {});
  const body = h('div', {}); body._legend = legend; body._status = status;

  sc.append(mlP(mt('c.intro')), drop, det,
    off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
    mlRow(sendBtn, mlHint(mt('c.test_to')), testTo, testBtn, status),
    mlRow(filter, legend, h('button', { class: 'btn sm', onclick: () => mlLoadQueue(body) }, mt('c.reload'))),
    body, h('div', { id: 'ml-preview' }), mlTemplateEditor());
  mlLoadQueue(body);
  mlWatchRun(sendBtn, status, body, true);
}

async function mlLoadQueue(body) {
  const r = await api(`${MAIL_API}/custom/queue`).catch(fail); if (!r) return;
  ML.queue = r;
  const ids = new Set(r.rows.map(x => x.id)); for (const id of [...ML.sel]) if (!ids.has(id)) ML.sel.delete(id);
  mlRenderQueue(body);
}

function mlRenderQueue(body) {
  const r = ML.queue; if (!r) return;
  const st = r.stats || {};
  body._legend.innerHTML = '';
  for (const k of ['ready', 'error', 'sent', 'total']) body._legend.append(h('span', { class: 'chip' }, `${mt(`state.${k}`)} `, h('b', {}, String(st[k] || 0))));
  const q = ML.q.trim().toLowerCase();
  const rows = r.rows.filter(x => !q || [x.id, x.name, x.to_email, x.preview_subject].some(s => (s || '').toLowerCase().includes(q)));
  body.innerHTML = '';
  if (!r.rows.length) { body.append(h('div', { class: 'empty-state' }, mt('c.empty'))); return; }
  if (!rows.length) { body.append(h('div', { class: 'empty-state' }, mt('c.none_match'))); return; }
  const tr = rows.map(x => {
    const cb = h('input', { type: 'checkbox', disabled: x.state !== 'ready' });
    cb.checked = ML.sel.has(x.id);
    cb.onchange = () => { if (cb.checked) ML.sel.add(x.id); else ML.sel.delete(x.id); };
    const color = x.state === 'ready' ? 'var(--ok)' : x.state === 'error' ? 'var(--bad)' : 'var(--muted)';
    const stateCell = mlTd(h('b', { style: `color:${color}` }, mt(`state.${x.state}`)),
      (x.errors || []).length && x.state !== 'sent' ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs);max-width:360px' }, x.errors.join('; ')) : null,
      x.note ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs);max-width:360px' }, x.note) : null);
    const acts = mlTd(h('span', { style: 'display:flex;gap:4px;flex-wrap:wrap' },
      h('button', { class: 'btn sm', onclick: () => mlPreview(x.id) }, mt('c.preview')),
      h('button', { class: 'btn sm', disabled: !ML.cfg.send_enabled, onclick: () => mlTest({ to: ML.testTo?.value, id: x.id }) }, mt('c.test')),
      x.state === 'error' ? h('button', { class: 'btn sm', onclick: () => mlAct(x.id, 'ready', body) }, mt('c.rearm')) : null,
      x.state === 'ready' ? h('button', { class: 'btn sm', onclick: () => mlAct(x.id, 'error', body) }, mt('c.block')) : null,
      h('button', { class: 'btn sm danger', onclick: async () => { if (await ask(mt('c.remove_q', { id: x.id }), mt('c.remove'))) mlAct(x.id, 'remove', body); } }, mt('c.remove'))));
    const row = h('tr', { style: x.state === 'ready' ? 'cursor:pointer' : '', 'data-q': qPay({ k: 'token', t: `@${M.app?.name || ''}/mail:${x.id}` }) }, mlTd(cb), mlTd(x.name || '—', h('div', { class: 'muted mono', style: 'font-size:var(--fs-xs)' }, x.id)),
      mlTd(x.to_email, x.cc ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `cc ${x.cc}`) : null, x.bcc ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `bcc ${x.bcc}`) : null),
      mlTd(x.preview_subject || h('span', { class: 'muted' }, '—'), (x.attachments || []).length ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `📎 ${x.attachments.map(a => a.filename).join(', ')}`) : null),
      mlTd(x.identity || ''), stateCell, acts);
    // whole row toggles the checkbox (dev-guide); buttons and inputs keep their own action
    row.addEventListener('click', e => { if (e.target.closest('input, button, a') || cb.disabled) return; cb.click(); });
    return row;
  });
  body.append(mlTable(['', mt('c.col.name'), mt('c.col.to'), mt('c.col.subject'), mt('c.col.identity'), mt('c.col.state'), ''], tr));
}

async function mlAct(id, action, body) {
  const r = await api(`${MAIL_API}/custom/row/${encodeURIComponent(id)}`, { body: { action } }).catch(fail); if (!r) return;
  if (action === 'remove') { ML.sel.delete(id); toast(mt('c.removed', { id })); }
  await mlLoadQueue(body);
}

async function mlPreview(id) {
  const box = $('#ml-preview'); if (!box) return;
  const r = await api(`${MAIL_API}/custom/preview?id=${encodeURIComponent(id)}`).catch(fail); if (!r) return;
  box.innerHTML = '';
  const head = (k, v) => v ? h('div', {}, h('span', { class: 'muted', style: 'display:inline-block;width:90px' }, k), v) : null;
  box.append(mlH(mt('c.preview_of', { id })),
    r.ok ? h('div', { style: 'max-width:820px;border-top:1px solid var(--line);border-bottom:1px solid var(--line);padding:8px 0' },
      head(mt('c.from'), r.identity), head(mt('c.col.to'), r.to), head(mt('c.cc'), r.cc), head(mt('c.bcc'), r.bcc),
      head(mt('c.files'), (r.attachments || []).map(a => a.filename).join(', ')),
      head(mt('c.col.subject'), h('b', {}, r.subject)),
      h('pre', { style: 'white-space:pre-wrap;font:var(--fs-sm2)/1.55 var(--font-sans, inherit);margin:10px 0 0' }, r.text))
      : h('p', { style: 'color:var(--bad)' }, r.error));
  box.scrollIntoView({ behavior: 'smooth', block: 'start' });
}

async function mlTest({ to, id, template }) {
  to = (to || '').trim();
  if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
  const body = { to }; if (id) body.id = id; else if (template) body.template = template;
  const r = await api(`${MAIL_API}/custom/test`, { body }).catch(fail); if (!r) return;
  if (r.ok) toast(mt('c.test_ok', { to })); else toast(r.unknown ? mt('c.test_unknown', { to }) : r.error, r.unknown ? 'warn' : 'err');
}

/* Send now → Stop while the run goes (dev-guide: the start control turns into Stop and really stops it). */
async function mlSendOrStop(btn, status, body) {
  if (btn.dataset.running === '1') {
    await api(`${MAIL_API}/custom/stop`, { body: {} }).catch(fail);
    status.textContent = mt('c.stopping'); return;
  }
  const rows = (ML.queue?.rows || []).filter(x => ML.sel.has(x.id));
  if (!rows.length) { toast(mt('c.pick_rows'), 'warn'); return; }
  const bad = rows.find(x => x.state !== 'ready' || !x.digest);
  if (bad) { toast(mt('c.not_ready', { id: bad.id, state: bad.state }), 'warn'); return; }
  const list = rows.slice(0, 12).map(x => `· ${x.to_email}${x.name ? ` (${x.name})` : ''}`).join('\n') + (rows.length > 12 ? `\n· … +${rows.length - 12}` : '');
  if (!(await ask(mt('c.confirm', { n: rows.length, list }), mt('c.send'), false))) return;
  const r = await api(`${MAIL_API}/custom/send`, { body: { ids: rows.map(x => x.id), digests: Object.fromEntries(rows.map(x => [x.id, x.digest])) } }).catch(async e => { fail(e); await mlLoadQueue(body); });
  if (!r) return;
  toast(mt('c.started', { n: r.count }));
  ML.sel.clear();
  mlWatchRun(btn, status, body, false);
}

/* Poll /custom/status while a run is going; repaint the queue when it ends. */
async function mlWatchRun(btn, status, body, quiet) {
  clearTimeout(ML.poll);
  const s = await fetch(`${MAIL_API}/custom/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (!btn.isConnected) return;
  const last = s?.last;
  if (s?.running) {
    btn.dataset.running = '1'; btn.disabled = false; btn.textContent = mt('c.stop'); btn.classList.remove('primary'); btn.classList.add('danger');
    if (!status.textContent.startsWith(mt('c.stopping'))) status.textContent = mt('c.running');
    ML.poll = setTimeout(() => mlWatchRun(btn, status, body, false), 1200);
    return;
  }
  const was = btn.dataset.running === '1';
  btn.dataset.running = ''; btn.textContent = mt('c.send'); btn.classList.add('primary'); btn.classList.remove('danger'); btn.disabled = !ML.cfg.send_enabled;
  if (last && (was || quiet)) {
    status.textContent = last.error ? last.error : mt('c.run', { sent: last.sent || 0, failed: last.failed || 0, unknown: last.unknown || 0, blocked: last.blocked || 0, skipped: last.skipped || 0 }) + (s.finished_at ? ` (${s.finished_at.replace('T', ' ')})` : '');
    status.title = (last.results || []).map(x => `${x.status} ${x.to}${x.error ? ` — ${x.error}` : ''}`).join('\n');
  }
  if (was) await mlLoadQueue(body);
}

function mlTemplateEditor() {
  const box = h('div', {});
  const sel = h('select', { class: 'inp', style: 'max-width:220px' });
  const newName = h('input', { class: 'inp', placeholder: mt('c.tpl_new'), style: 'max-width:200px' });
  const hint = mlHint();
  const text = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:320px;font:var(--fs-sm)/1.55 var(--font-mono)' });
  const saveStatus = mlHint();
  const load = async name => {
    const r = await api(`${MAIL_API}/custom/templates?name=${encodeURIComponent(name || ML.tpl)}`).catch(fail); if (!r) return;
    ML.tpl = r.name;
    sel.innerHTML = ''; for (const n of r.names) sel.append(h('option', { value: n, selected: n === r.name }, n));
    text.value = r.text;
    hint.textContent = r.prev_text ? mt('c.tpl_prev', { n: r.prev_text.length }) : '';
  };
  sel.onchange = () => load(sel.value);
  const save = h('button', { class: 'btn', onclick: async () => {
    const name = newName.value.trim() || sel.value;
    const r = await api(`${MAIL_API}/custom/templates/${encodeURIComponent(name)}`, { body: { name, text: text.value } }).catch(fail); if (!r) return;
    saveStatus.textContent = mt('c.tpl_saved', { name: r.name }); newName.value = ''; await load(r.name);
  } }, mt('c.tpl_save'));
  box.append(mlH(mt('c.tpl')), mlP(mt('c.tpl_hint')), mlRow(sel, newName, hint), text, mlRow(save, saveStatus));
  load(ML.tpl);
  return box;
}

/* ── Sent Out ────────────────────────────────────────────────────────────────────────────────── */
function mlSent(sc) {
  const filters = h('span', { style: 'display:inline-flex;gap:4px;flex-wrap:wrap' });
  const q = h('input', { class: 'inp', placeholder: mt('s.filter'), style: 'max-width:260px', value: ML.so.q });
  let deb; q.oninput = () => { clearTimeout(deb); deb = setTimeout(() => { ML.so.q = q.value; ML.so.offset = 0; mlLoadSent(parts); }, 250); };
  const status = mlHint();
  const verify = h('button', { class: 'btn', disabled: !ML.cfg.verify_enabled, title: ML.cfg.verify_enabled ? '' : mt('s.verify_off'), onclick: async () => {
    verify.disabled = true; status.textContent = mt('s.checking');
    const d = await api(`${MAIL_API}/sent-out/refresh`, { body: { limit: 25 } }).catch(e => { fail(e); return null; });
    verify.disabled = false;
    if (d) status.textContent = d.unavailable ? mt('s.unavailable') : mt('s.checked', { c: d.checked, k: d.cached, s: d.skipped }) + (d.errors ? mt('s.errors', { n: d.errors }) : '');
    mlLoadSent(parts);
  } }, mt('s.verify'));
  const summary = h('div', { style: 'margin:6px 0' });
  const table = h('div', {});
  const prev = h('button', { class: 'btn', onclick: () => { ML.so.offset = Math.max(0, ML.so.offset - ML.so.limit); mlLoadSent(parts); } }, mt('s.newer'));
  const next = h('button', { class: 'btn', onclick: () => { ML.so.offset += ML.so.limit; mlLoadSent(parts); } }, mt('s.older'));
  const page = mlHint();
  const parts = { filters, summary, table, prev, next, page };
  sc.append(mlP(mt('s.intro')), mlRow(mlHint(mt('s.show')), filters, q, verify, status), summary, table, mlRow(prev, next, page));
  mlLoadSent(parts);
  // the server re-checks every 60 s; keep the open tab in step (plain fetch: never a login redirect)
  ML.soPoll = setInterval(() => { if (!sc.isConnected) { mlStopPolls(); return; } if (!document.hidden) mlLoadSent(parts, true); }, 60000);
}

async function mlLoadSent(p, quiet) {
  const qs = new URLSearchParams({ category: ML.so.category, q: ML.so.q, limit: ML.so.limit, offset: ML.so.offset });
  const d = quiet ? await fetch(`${MAIL_API}/sent-out?${qs}`).then(x => (x.ok ? x.json() : null)).catch(() => null) : await api(`${MAIL_API}/sent-out?${qs}`).catch(fail);
  if (!d) return;
  const bc = d.by_category || {}; const total = Object.values(bc).reduce((a, b) => a + b, 0);
  p.filters.innerHTML = '';
  for (const c of ['all', 'followup', 'newsletter', 'custom']) {
    p.filters.append(h('button', { class: `btn sm ${ML.so.category === c ? 'on' : ''}`, onclick: () => { ML.so.category = c; ML.so.offset = 0; mlLoadSent(p); } }, `${mt(`s.${c}`)} `, h('b', {}, String(c === 'all' ? total : bc[c] || 0))));
  }
  p.summary.innerHTML = '';
  p.summary.append(h('span', { class: 'chip' }, mt('s.in_ledger', { n: d.total })));
  const counts = d.by_status_page || {};
  for (const c of Object.keys(counts).sort()) { const m = d.legend[c] || { emoji: '', label: c }; p.summary.append(h('span', { class: 'chip' }, `${m.emoji} ${m.label} `, h('b', {}, String(counts[c])))); }
  p.summary.append(h('span', { class: 'chip' }, mt('s.showing', { n: d.count })));
  p.page.textContent = d.count ? mt('s.rows', { a: d.offset + 1, b: d.offset + d.count, n: d.total }) : '';
  p.prev.disabled = d.offset <= 0; p.next.disabled = d.offset + d.count >= d.total;
  p.table.innerHTML = '';
  if (!d.total && ML.so.category === 'all' && !ML.so.q) { p.table.append(h('div', { class: 'empty-state' }, mt('s.empty'))); return; }
  if (!d.count) { p.table.append(h('div', { class: 'empty-state' }, mt('s.none_match'))); return; }
  const when = s => (s || '').replace('T', ' ');
  p.table.append(mlTable([mt('s.col.status'), mt('s.col.recipient'), mt('s.col.subject'), mt('s.col.kind'), mt('s.col.to'), mt('s.col.id'), mt('s.col.sent'), mt('s.col.check')],
    d.rows.map(r => h('tr', {},
      mlTd(h('b', {}, r.emoji), ' ', r.label, r.repair ? h('div', {}, h('span', { class: 'chip' }, mt('s.repair'))) : null),
      mlTd(r.customer || ''),
      mlTd(r.subject_known ? r.subject : h('span', { class: 'muted' }, r.subject)),
      mlTd(r.category_label),
      mlTd(r.to_email || ''),
      mlTd(r.resend_id ? h('code', { class: 'mono', style: 'font-size:var(--fs-xs)' }, r.resend_id) : h('span', { class: 'muted' }, '—')),
      mlTd(when(r.when)),
      mlTd(r.checked_at ? when(r.checked_at) : h('span', { class: 'muted' }, mt('s.never')),
        r.send_error || r.check_error ? h('div', { style: 'color:var(--bad);font-size:var(--fs-xs)' }, r.send_error || r.check_error) : null)))));
}

/* ── Overview (zwerk) ────────────────────────────────────────────────────────────────────────── */
async function mlOverview(sc) {
  sc.append(mlP(mt('o.intro')));
  const d = await api(`${MAIL_API}/overview`).catch(fail); if (!d) return;
  const c = d.customers || {}; const l = d.ledger || {};
  const card = (k, v) => h('div', { class: 'chip', style: 'padding:8px 12px;font-size:var(--fs-sm)' }, `${k} `, h('b', {}, String(v ?? '—')));
  sc.append(mlRow(card(mt('o.clients'), c.clients), card(mt('o.with_email'), c.with_email), card(mt('o.good'), c.good_customer), card(mt('o.mail_sent'), c.mail_sent),
    card(mt('o.ledger'), l.total), card(mt('o.repairs'), l.pending_repairs), card(mt('o.last_send'), (l.last_send || '—').replace('T', ' ')),
    card(mt('o.queue'), (d.queue || {}).total)));
  const panel = (title, heads, rows) => h('div', { style: 'flex:1 1 280px;min-width:260px' }, mlH(title), mlTable(heads, rows));
  const wrap = h('div', { style: 'display:flex;gap:24px;flex-wrap:wrap;max-width:1100px' });
  wrap.append(
    panel(mt('o.kinds'), ['', 'n'], (c.order_kinds || []).map(x => h('tr', {}, mlTd(x.value || mt('o.empty')), mlTd(String(x.n))))),
    panel(mt('o.years'), ['', 'n'], (c.purchases_by_year || []).map(x => h('tr', {}, mlTd(x.year || mt('o.empty')), mlTd(String(x.n))))),
    panel(mt('o.matrix'), ['good_customer', 'mail_sent', 'n'], (c.matrix || []).map(x => h('tr', {}, mlTd(String(x.good_customer)), mlTd(String(x.mail_sent)), mlTd(String(x.n))))));
  sc.append(wrap, mlRow(card(mt('o.dups'), c.duplicate_emails)));
}

/* ── Follow-up (zwerk) ───────────────────────────────────────────────────────────────────────── */
function mlFollowup(sc) {
  const rule = h('div', { class: 'mono', style: 'font-size:var(--fs-sm);max-width:900px;margin:4px 0 10px;padding:8px;border:1px solid var(--line);border-radius:var(--radius)' });
  const counts = h('span', {}); const status = mlHint(); const last = mlHint();
  const off = !ML.cfg.send_enabled;
  const sendBtn = h('button', { class: 'btn primary', disabled: off, onclick: () => mlFuSendOrStop(sendBtn, status, last, body) }, mt('f.send'));
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.followup_test_to || '' });
  const testBtn = h('button', { class: 'btn', disabled: off, onclick: async () => {
    const to = testTo.value.trim(); if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
    const r = await api(`${MAIL_API}/followup/test`, { body: { to } }).catch(fail); if (!r) return;
    if (r.ok) { ML.cfg.followup_test_to = to; toast(mt('c.test_ok', { to })); } else toast(r.unknown ? mt('c.test_unknown', { to }) : r.error, r.unknown ? 'warn' : 'err');
  } }, mt('f.test'));
  const filter = h('input', { class: 'inp', placeholder: mt('f.filter'), style: 'max-width:300px', value: ML.fq || '' });
  let deb; filter.oninput = () => { clearTimeout(deb); deb = setTimeout(() => { ML.fq = filter.value; mlFuLoad(body); }, 250); };
  const body = h('div', {}); body._rule = rule; body._counts = counts; body._limit = mlHint();
  sc.append(mlP(mt('f.intro')), h('div', {}, h('b', {}, mt('f.rule'))), rule,
    off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
    mlRow(sendBtn, body._limit, status), mlRow(last), mlRow(mlHint(mt('f.test_to')), testTo, testBtn),
    mlRow(filter, counts, h('a', { class: 'btn sm', href: `${MAIL_API}/followup.csv`, download: '' }, mt('f.csv')), h('button', { class: 'btn sm', onclick: () => mlFuLoad(body) }, mt('c.reload'))),
    body, mlFuTemplateEditor());
  mlFuLoad(body);
  mlFuWatch(sendBtn, status, last, body, true);
}

async function mlFuLoad(body) {
  const d = await api(`${MAIL_API}/followup?q=${encodeURIComponent(ML.fq || '')}`).catch(fail); if (!d) return;
  body._rule.textContent = d.rule;
  body._limit.textContent = mt('f.limit', { n: d.cfg?.daily_limit ?? '?' });
  ML.fuLimit = d.cfg?.daily_limit;
  body._counts.innerHTML = '';
  body._counts.append(h('span', { class: 'chip' }, mt('f.due', { n: d.total })), ' ', h('span', { class: 'chip' }, mt('f.near', { n: d.near_miss })));
  body.innerHTML = '';
  if (!d.total) { body.append(h('div', { class: 'empty-state' }, mt('f.empty'))); return; }
  if (!d.count) { body.append(h('div', { class: 'empty-state' }, mt('f.none_match'))); return; }
  const rows = d.rows.map(r => {
    const hand = h('input', { type: 'checkbox', title: mt('f.col.hand') });
    hand.onchange = async () => {
      if (!(await ask(mt('f.hand_q', { name: r.name || r.email }), mt('f.col.hand')))) { hand.checked = false; return; }
      const x = await api(`${MAIL_API}/followup/manual`, { body: { order_id: r.order_id } }).catch(fail);
      if (x) { toast(x.message); mlFuLoad(body); } else hand.checked = false;
    };
    const copy = h('button', { class: 'btn sm', onclick: async () => { try { await navigator.clipboard.writeText(r.email); toast(mt('f.copied')); } catch { /* no clipboard */ } } }, mt('f.copy'));
    return h('tr', {}, mlTd(hand), mlTd(r.name || '—', h('div', { class: 'muted mono', style: 'font-size:var(--fs-xs)' }, `#${r.order_id}`)),
      mlTd(r.email, ' ', copy), mlTd(r.kunden_nr || ''), mlTd(r.sale_date), mlTd(String(r.days_since)), mlTd((r.order_kinds || []).join(', ')));
  });
  body.append(mlTable([mt('f.col.hand'), mt('f.col.name'), mt('f.col.email'), mt('f.col.no'), mt('f.col.sale'), mt('f.col.days'), mt('f.col.kinds')], rows));
}

async function mlFuSendOrStop(btn, status, last, body) {
  if (btn.dataset.running === '1') { await api(`${MAIL_API}/followup/stop`, { body: {} }).catch(fail); status.textContent = mt('c.stopping'); return; }
  if (!(await ask(mt('f.confirm', { n: ML.fuLimit ?? '?' }), mt('f.send'), false))) return;
  const r = await api(`${MAIL_API}/followup/send`, { body: {} }).catch(fail); if (!r) return;
  toast(mt('f.started'));
  mlFuWatch(btn, status, last, body, false);
}

async function mlFuWatch(btn, status, last, body, quiet) {
  clearTimeout(ML.poll);
  const s = await fetch(`${MAIL_API}/followup/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (!btn.isConnected) return;
  if (s?.running) {
    btn.dataset.running = '1'; btn.disabled = false; btn.textContent = mt('f.stop'); btn.classList.remove('primary'); btn.classList.add('danger');
    if (!status.textContent.startsWith(mt('c.stopping'))) status.textContent = mt('c.running');
    ML.poll = setTimeout(() => mlFuWatch(btn, status, last, body, false), 1200); return;
  }
  const was = btn.dataset.running === '1';
  btn.dataset.running = ''; btn.textContent = mt('f.send'); btn.classList.add('primary'); btn.classList.remove('danger'); btn.disabled = !ML.cfg.send_enabled;
  status.textContent = '';
  const l = s?.last;
  last.textContent = l ? (l.error ? `${mt('f.never')}: ${l.error}` : mt('f.last', { at: (s.finished_at || '').replace('T', ' '), sent: l.sent || 0, failed: l.failed || 0, unknown: l.unknown || 0, skipped: l.skipped || 0, queued: l.queued || 0 })) : mt('f.never');
  last.title = (l?.results || []).map(x => `${x.status} ${x.name || ''} <${x.email}>${x.error ? ` — ${x.error}` : ''}`).join('\n');
  if (was) await mlFuLoad(body);
}

function mlFuTemplateEditor() {
  const box = h('div', {});
  const sel = h('select', { class: 'inp', style: 'max-width:200px' });
  const hint = mlHint(); const st = mlHint();
  const text = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:340px;font:var(--fs-sm)/1.55 var(--font-mono)' });
  const prev = h('div', {});
  const load = async name => {
    const r = await api(`${MAIL_API}/followup/templates?name=${encodeURIComponent(name || 'de')}`).catch(fail); if (!r) return;
    sel.innerHTML = ''; for (const n of r.names) sel.append(h('option', { value: n, selected: n === r.name }, n));
    text.value = r.text; hint.textContent = r.prev_text ? mt('c.tpl_prev', { n: r.prev_text.length }) : '';
  };
  sel.onchange = () => load(sel.value);
  const save = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/followup/templates/${encodeURIComponent(sel.value)}`, { body: { text: text.value } }).catch(fail); if (!r) return;
    st.textContent = mt('c.tpl_saved', { name: r.name }); await load(r.name);
  } }, mt('f.tpl_save'));
  const pv = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/followup/preview?template=${encodeURIComponent(sel.value)}`).catch(fail); if (!r) return;
    prev.innerHTML = ''; prev.append(h('div', { style: 'max-width:820px;border-top:1px solid var(--line);padding:8px 0' }, h('div', {}, h('b', {}, r.subject)),
      h('pre', { style: 'white-space:pre-wrap;font:var(--fs-sm2)/1.55 var(--font-sans, inherit);margin:10px 0 0' }, r.text)));
  } }, mt('f.preview'));
  box.append(mlH(mt('f.tpl')), mlP(mt('f.tpl_hint')), mlRow(mlHint(mt('f.variant')), sel, hint), text, mlRow(save, pv, st), prev);
  load('de');
  return box;
}

/* ── Newsletter (both) ───────────────────────────────────────────────────────────────────────── */
async function mlNewsletter(sc) {
  sc.append(mlP(mt('n.intro')));
  const d = await api(`${MAIL_API}/newsletter`).catch(fail); if (!d) return;
  const subs = d.subscribers || {}; const rl = d.recipients || { count: 0, excluded: {} }; const ex = rl.excluded || {};
  const chips = h('div', {});
  if (!subs.configured) chips.append(h('div', { class: 'empty-state' }, mt('n.none')));
  else {
    if (subs.host && subs.source) chips.append(mlRow(mlHint(mt('n.source', { s: subs.source }))));
    chips.append(mlRow(...Object.entries(subs.counts || {}).map(([k, v]) => h('span', { class: 'chip' }, `${k} `, h('b', {}, String(v))))));
    chips.append(mlRow(h('b', {}, mt('n.list', { n: rl.count })), mlHint(mt('n.excl', { opted: ex.opted_out || 0, blocked: ex.blocked || 0, dup: ex.duplicate || 0, inv: ex.invalid || 0 }))));
    if ((subs.samples || []).length) chips.append(h('details', { style: 'margin:4px 0 10px' }, h('summary', { style: 'cursor:pointer' }, mt('n.samples')),
      h('ul', { style: 'margin:6px 0' }, subs.samples.map(x => h('li', {}, x.name ? `${x.name} <${x.email}>` : x.email)))));
  }
  const brief = h('textarea', { class: 'inp', style: 'width:100%;max-width:820px;height:110px' });
  const wst = mlHint();
  const process = h('button', { class: 'btn primary', disabled: !d.writer_configured, title: d.writer_configured ? '' : mt('n.no_writer') }, mt('n.process'));
  const ids = d.identities || [];
  const ident = h('select', { class: 'inp', style: 'max-width:180px' }, ids.map(k => h('option', { value: k }, k)));
  const subject = h('input', { class: 'inp', placeholder: mt('n.subject'), style: 'width:100%;max-width:820px;margin-bottom:6px', value: d.template?.subject || '' });
  const text = h('textarea', { class: 'inp', spellcheck: 'true', style: 'width:100%;max-width:820px;height:320px;font:var(--fs-sm2)/1.55 var(--font-sans, inherit)' });
  const chars = mlHint(); const tdot = mlHint();
  const upd = () => { chars.textContent = mt('n.chars', { n: text.value.length }); };
  text.oninput = upd;
  const setTpl = t => { tdot.textContent = t?.saved ? `● ${mt('n.tpl_dot')}${t.saved_at ? ` (${String(t.saved_at).replace('T', ' ')})` : ''}` : `○ ${mt('n.tpl_none')}`; };
  if (d.template?.saved) text.value = d.template.text; upd(); setTpl(d.template);
  const draft = () => ({ subject: subject.value.trim(), text: text.value, identity: ident.value || undefined });
  const save = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/newsletter/template`, { body: { text: text.value } }).catch(fail); if (!r) return;
    await api(`${MAIL_API}/newsletter/subject`, { body: { subject: subject.value } }).catch(fail);
    toast(mt('n.saved')); setTpl({ saved: true, saved_at: r.saved_at });
  } }, mt('n.save'));
  const frame = h('div', { style: 'max-width:680px;border:1px solid var(--line);border-radius:var(--radius);padding:4px;background:#fff;color:#111' });
  const pv = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/newsletter/preview`, { body: draft() }).catch(fail); if (!r) return;
    const f = h('iframe', { sandbox: '', style: 'width:100%;height:480px;border:0' }); f.srcdoc = r.html; frame.innerHTML = '';
    if (r.full) frame.append(h('div', { style: 'padding:6px 10px;font-size:13px;border-bottom:1px solid #ddd' }, h('b', {}, r.subject), ` · ${r.from}`));
    frame.append(f);
  } }, mt('f.preview'));
  const off = !ML.cfg.send_enabled;
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.test_to || '' });
  const test = h('button', { class: 'btn', disabled: off, onclick: async () => {
    const to = testTo.value.trim(); if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
    if (!subject.value.trim() || !text.value.trim()) { toast(mt('n.empty'), 'warn'); return; }
    const r = await api(`${MAIL_API}/newsletter/test`, { body: { ...draft(), to } }).catch(fail); if (!r) return;
    if (r.ok) toast(mt('n.test_ok', { to })); else toast(r.error || 'error', 'err');
  } }, mt('n.test'));
  const status = mlHint();
  const send = h('button', { class: 'btn primary', disabled: off || !rl.count }, mt('n.send_btn'));
  const watch = async quiet => {
    clearTimeout(ML.nlRun);
    const s = await fetch(`${MAIL_API}/newsletter/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
    if (!send.isConnected || !s) return;
    if (s.running) {
      send.dataset.running = '1'; send.disabled = false; send.textContent = mt('n.stop'); send.classList.remove('primary'); send.classList.add('danger');
      if (!status.textContent.startsWith(mt('n.stopping'))) status.textContent = mt('n.running', { sent: '…' });
      ML.nlRun = setTimeout(() => watch(false), 1500); return;
    }
    const was = send.dataset.running === '1';
    send.dataset.running = ''; send.textContent = mt('n.send_btn'); send.classList.add('primary'); send.classList.remove('danger'); send.disabled = off || !rl.count;
    const l = s.last;
    if (l && (was || !quiet)) {
      status.textContent = l.error ? l.error : mt('n.done', { sent: l.sent || 0, failed: l.failed || 0, skipped: l.skipped || 0, more: l.note ? ` — ${l.note}` : '' });
      if (was) mlOpen('newsletter');
    }
  };
  send.onclick = async () => {
    if (send.dataset.running === '1') { await api(`${MAIL_API}/newsletter/stop`, { body: {} }).catch(fail); status.textContent = mt('n.stopping'); return; }
    if (!subject.value.trim() || !text.value.trim()) { toast(mt('n.empty'), 'warn'); return; }
    const ck = await api(`${MAIL_API}/newsletter/check`, { body: draft() }).catch(fail); if (!ck) return;
    if (!ck.to_send) { toast(mt('n.nothing'), 'warn'); return; }
    const msg = mt('n.confirm', { subject: ck.subject, from: ck.from, n: ck.recipients, skip: ck.already_sent, todo: ck.to_send, first: (ck.first || []).join(', ') });
    if (!(await ask(msg, mt('n.confirm_ok'), false))) return;
    const r = await api(`${MAIL_API}/newsletter/send`, { body: { ...draft(), digest: ck.digest } }).catch(fail); if (!r) return;
    toast(mt('n.started', { n: r.to_send })); watch(false);
  };
  const pollWriter = async () => {
    clearTimeout(ML.nlPoll);
    const w = await fetch(`${MAIL_API}/newsletter/writer`).then(x => (x.ok ? x.json() : null)).catch(() => null);
    if (!process.isConnected || !w) return;
    if (w.state === 'running') { wst.textContent = mt('n.writing'); process.disabled = true; ML.nlPoll = setTimeout(pollWriter, 3000); return; }
    process.disabled = !d.writer_configured;
    if (w.state === 'done' && ML.nlWaiting) { text.value = w.text || ''; upd(); wst.textContent = mt('n.chars', { n: w.chars || 0 }); }
    else if (w.state === 'error' && ML.nlWaiting) { wst.textContent = w.error || 'error'; toast(w.error || 'error', 'err'); }
    ML.nlWaiting = false;
  };
  process.onclick = async () => {
    if (!brief.value.trim()) { toast(mt('n.empty'), 'warn'); return; }
    const r = await api(`${MAIL_API}/newsletter/generate`, { body: { brief: brief.value } }).catch(fail); if (!r) return;
    ML.nlWaiting = true; pollWriter();
  };
  const camp = (d.recent || []).length ? mlTable([mt('n.h_when'), mt('n.h_subject'), mt('n.h_state'), mt('n.h_sent'), mt('n.h_failed'), mt('n.h_opens')],
    d.recent.map(k => h('tr', {}, mlTd(String(k.sent_at || '').replace('T', ' ').slice(0, 16)), mlTd(k.subject, k.note ? h('div', { class: 'muted', style: 'font-size:var(--fs-sm)' }, k.note) : null),
      mlTd(k.state), mlTd(`${k.sent} / ${k.recipients}`), mlTd(String(k.failed + k.unknown)), mlTd(String(k.opens))))) : mlHint(mt('n.history', { n: 0 }));
  const unEmail = h('input', { class: 'inp', type: 'email', placeholder: 'name@example.com', style: 'max-width:260px' });
  const unsub = async (email, remove) => {
    const r = await api(`${MAIL_API}/newsletter/unsub`, { body: { email, remove } }).catch(fail); if (!r) return;
    if (r.host) toast(mt('n.unsub_done_host', { e: r.email })); mlOpen('newsletter');
  };
  const unList = (d.unsubs || []).length ? h('ul', { style: 'margin:6px 0' }, d.unsubs.map(u => h('li', {}, `${u.email} `, mlHint(String(u.created_at || '').slice(0, 10)), ' ',
    h('button', { class: 'btn sm', onclick: () => unsub(u.email, true) }, mt('n.unsub_rm'))))) : mlHint(mt('n.unsub_none'));
  sc.append(mlH(`${mt('n.subs')}: ${subs.subscribed || 0}`), chips,
    mlH(mt('n.brief')), brief, mlRow(process, d.writer_configured ? null : mlHint(mt('n.no_writer')), wst),
    mlH(mt('n.editor')), subject, text, mlRow(chars, tdot, save),
    mlH(mt('n.preview')), mlRow(pv), frame,
    mlH(mt('n.send')), off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
    mlRow(ids.length > 1 ? ident : null, testTo, test), mlRow(send, mlHint(`→ ${rl.count}`), status),
    mlH(mt('n.open_rate')), h('p', {}, h('b', {}, mt('n.rate', { pct: d.open_rate_pct || 0, opened: d.opened_total || 0, sent: d.sent_total || 0 }))), camp,
    mlH(mt('n.unsub')), mlP(mt('n.unsub_hint')), subs.host ? mlP(mt('n.unsub_host')) : null, mlRow(unEmail, h('button', { class: 'btn', onclick: () => { if (mlValid(unEmail.value)) unsub(unEmail.value.trim(), false); else toast(mt('c.bad_to'), 'warn'); } }, mt('n.unsub_add'))), unList);
  pollWriter(); watch(true);
}
