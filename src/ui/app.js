'use strict';
/* MacSweep UI. Talks to the Rust backend via window.ipc (wry). Without ipc (plain browser),
   a small mock backend is used so the UI can be previewed. */

const byId = id => document.getElementById(id);
const darkMedia = window.matchMedia('(prefers-color-scheme: dark)');

// ---------------------------------------------------------------- DOM helper
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k === 'html') el.innerHTML = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') el.style.cssText = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}
const fmtN = n => Number(n || 0).toLocaleString('en-US');
const fmtMB = b => (Number(b || 0) / 1048576).toFixed(1) + ' MB';
const pct = (a, b) => (b ? Math.round((a * 100) / b) : 0) + '%';

const icons = {
  brand: '<rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="m3.5 7 8.5 6 8.5-6"/>',
  overview: '<path d="M12 14l4-4"/><path d="M3.3 17a9 9 0 1 1 17.4 0"/>',
  senders: '<path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87M16 3.13a4 4 0 0 1 0 7.75"/>',
  clean: '<path d="m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72Z"/><path d="m14 7 3 3"/><path d="M5 6v4M19 14v4M10 2v2M7 8H3M21 16h-4M11 3H9"/>',
  history: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  ai: '<rect x="5" y="5" width="14" height="14" rx="2"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M9 2v3M15 2v3M9 19v3M15 19v3M2 9h3M2 15h3M19 9h3M19 15h3"/>',
  settings: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.08a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"/>',
};
const icon = name => '<svg class="od-icon" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">' + icons[name] + '</svg>';

// ---------------------------------------------------------------- RPC
let rpcSeq = 0;
const pending = new Map();
function rpc(cmd, args = {}) {
  const id = ++rpcSeq;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    const msg = JSON.stringify({ id, cmd, ...args });
    if (window.ipc && typeof window.ipc.postMessage === 'function') window.ipc.postMessage(msg);
    else mockBackend(JSON.parse(msg));
  });
}
function send(cmd, args = {}) {
  const msg = JSON.stringify({ cmd, ...args });
  if (window.ipc && typeof window.ipc.postMessage === 'function') window.ipc.postMessage(msg);
}

window.__ms = function (ev) {
  if (!ev || !ev.type) return;
  if (ev.type === 'reply') {
    const p = pending.get(ev.id);
    if (!p) return;
    pending.delete(ev.id);
    ev.ok ? p.resolve(ev.data) : p.reject(new Error(ev.error || 'failed'));
  } else if (ev.type === 'progress') {
    onProgress(ev);
  } else if (ev.type === 'job') {
    if (ev.running) jobs[ev.job] = jobs[ev.job] || { done: 0, total: 0 };
    else delete jobs[ev.job];
    paintJobs();
  }
};

// ---------------------------------------------------------------- state
const app = {
  section: 'overview',
  state: null,
  senders: null,
  plan: null,
  planExclude: new Set(),
  autoOnly: false,
  lastRun: null,
  cleanLog: [],
  history: null,
  ai: null,
  aiTest: null,
  filter: 'clean',
  search: '',
  sort: 'count',
  shown: 120,
  expanded: new Set(),
};
const jobs = {};

const sections = {
  overview: { title: 'Overview', desc: 'Scan your inbox and see what is cluttering it.', kbd: '⌘1' },
  senders: { title: 'Senders', desc: 'Every sender, why it is still here, and what MacSweep recommends.', kbd: '⌘2' },
  clean: { title: 'Clean', desc: 'Unsubscribe and archive. Old mail moves to All Mail; nothing is deleted.', kbd: '⌘3' },
  history: { title: 'History', desc: 'Everything MacSweep did, with undo.', kbd: '⌘4' },
  ai: { title: 'AI', desc: 'Jev decides; a cheap analyst model steps in only when Jev is unsure.', kbd: '⌘5', dividerBefore: true },
  settings: { title: 'Settings', desc: 'Appearance, account and data.', kbd: '⌘6' },
};

function toast(text) {
  const f = byId('feedback');
  f.textContent = text;
  clearTimeout(toast.t);
  toast.t = setTimeout(() => (f.textContent = ''), 6000);
}

function applyTheme(surface, tone) {
  document.documentElement.dataset.surface = surface === 'frosted' ? 'frosted' : 'liquid';
  const t = tone === 'light' || tone === 'dark' ? tone : darkMedia.matches ? 'dark' : 'light';
  document.documentElement.dataset.tone = t;
}
darkMedia.addEventListener('change', () => {
  if (!app.state || app.state.tone === 'auto') applyTheme(app.state?.surface, 'auto');
});

async function refreshState() {
  try {
    app.state = await rpc('state');
  } catch (e) {
    toast(e.message);
    return;
  }
  applyTheme(app.state.surface, app.state.tone);
  paintChrome();
}
async function loadSenders() {
  try { app.senders = await rpc('senders'); } catch (e) { app.senders = []; toast(e.message); }
}
async function loadPlan() {
  try {
    app.plan = await rpc('plan', { autoOnly: app.autoOnly });
  } catch (e) { app.plan = []; toast(e.message); }
}

// ---------------------------------------------------------------- chrome (sidebar, footer)
function paintChrome() {
  const s = app.state || {};
  const ready = s.gmailReady && s.aiReady;
  byId('brand-dot').className = 'status-dot ' + (jobs.scan || jobs.clean || jobs.classify ? 'accent' : ready ? 'live' : 'warn');
  byId('brand-subtext').textContent = jobs.scan ? 'Scanning…' : jobs.clean ? 'Cleaning…' : jobs.classify ? 'Classifying…'
    : !s.email ? 'Not set up' : s.stats ? `${fmtN(s.stats.senders)} senders` : 'Ready to scan';
  byId('acct-dot').className = 'status-dot ' + (s.gmailReady ? 'live' : 'warn');
  byId('acct-tag').textContent = s.gmailReady ? 'Gmail' : 'Not connected';
  byId('acct-email').textContent = s.email || 'Not connected';
  byId('acct-desc').textContent = s.lastScan ? `Last scan ${s.lastScan}` : s.email ? 'No scan yet' : 'Connect Gmail to start.';
  const caps = byId('acct-caps');
  caps.replaceChildren(
    h('span', { class: 'cap-chip', text: 'IMAP' }),
    h('span', { class: 'cap-chip', text: 'Keychain' }),
    s.aiReady ? h('span', { class: 'cap-chip', text: 'Jev' }) : h('span', { class: 'cap-chip', text: 'AI off' }),
  );
  const c = s.cleaned || {};
  byId('footer-status').textContent = c.archived
    ? `${fmtN(c.archived)} emails archived (${fmtMB(c.bytes)}) · ${fmtN(s.stats?.unsubscribed || 0)} unsubscribed · stored locally`
    : 'Stored locally · secrets in macOS Keychain';
  for (const b of byId('navigation').querySelectorAll('button')) {
    b.setAttribute('aria-current', String(b.dataset.section === app.section));
  }
}

function paintJobs() {
  paintChrome();
  render(false);
}

function onProgress(ev) {
  jobs[ev.job] = { ...(jobs[ev.job] || {}), ...ev };
  if (ev.job === 'clean') {
    const who = ev.name || ev.address;
    const line = ev.error
      ? { cls: 'err', text: `✗ ${who}: ${ev.error}` }
      : { cls: ev.outcome === 'failed' ? 'warn' : ev.outcome === 'needs_user' ? 'warn' : 'ok',
          text: `${ev.outcome === 'unsubscribed' ? '✓ unsubscribed' : ev.outcome === 'requested' ? '✓ email sent' : ev.outcome === 'needs_user' ? '→ needs you' : ev.outcome === 'blocked' ? '■ blocked' : ev.outcome === 'failed' ? '! unsubscribe failed' : ev.outcome} · ${who} · archived ${ev.archived}` };
    app.cleanLog.push(line);
  }
  // cheap in-place progress update; full render on job end
  const bar = document.querySelector(`[data-progress="${ev.job}"]`);
  const label = document.querySelector(`[data-progress-label="${ev.job}"]`);
  if (bar) {
    bar.classList.toggle('indeterminate', !ev.total);
    bar.firstChild.style.width = ev.total ? pct(ev.done, ev.total) : '';
  }
  if (label) label.textContent = progressText(ev.job);
  const log = byId('clean-log');
  if (log && ev.job === 'clean') {
    const l = app.cleanLog[app.cleanLog.length - 1];
    log.append(h('div', { class: l.cls, text: l.text }));
    log.scrollTop = log.scrollHeight;
  }
  const ring = byId('ring-fill');
  if (ring && ev.job === 'scan') setRing(ev.total ? ev.done / ev.total : 0.08);
  paintChrome();
}

function progressText(job) {
  const j = jobs[job] || {};
  if (job === 'scan') {
    const phase = { listed: 'Listing inbox', headers: 'Reading headers', bodies: 'Sampling one email per sender', sent: 'Reading Sent Mail', saving: 'Building sender profiles' }[j.phase] || 'Connecting to Gmail';
    return j.total ? `${phase} · ${fmtN(j.done)}/${fmtN(j.total)}` : `${phase}…`;
  }
  if (job === 'classify') return j.total ? `Classifying ${fmtN(j.done)}/${fmtN(j.total)} · ${j.address || ''}` : 'Starting…';
  if (job === 'clean') return j.total ? `${fmtN(j.done)}/${fmtN(j.total)} senders · ${j.name || j.address || ''}` : 'Connecting to Gmail…';
  return 'Working…';
}

function progressBar(job) {
  const j = jobs[job] || {};
  const bar = h('div', { class: 'progress' + (j.total ? '' : ' indeterminate'), 'data-progress': job }, h('i', { style: j.total ? `width:${pct(j.done, j.total)}` : '' }));
  return h('div', { class: 'od-stack', style: '--od-gap:6px' }, bar, h('small', { class: 'mono-path', 'data-progress-label': job, text: progressText(job) }));
}

// ---------------------------------------------------------------- layout helpers
function group(title, scope, dot, ...rows) {
  const hdr = h('div', { class: 'group-header' },
    h('div', { class: 'group-title-wrap' }, h('h2', { text: title }),
      scope ? h('span', { class: 'group-scope' }, h('span', { class: 'status-dot ' + (dot || '') }), h('span', { text: scope })) : null));
  return h('div', { class: 'setting-group' }, hdr, h('div', { class: 'setting-list' }, ...rows));
}
function row(title, hint, control) {
  return h('div', { class: 'setting od-row' },
    h('div', { class: 'od-field od-fill' }, h('label', { text: title }), hint ? h('small', { html: hint }) : null),
    h('div', { class: 'setting-control od-fixed' }, control));
}
function btn(text, onclick, cls = 'btn', disabled = false) {
  return h('button', { type: 'button', class: cls, onclick, disabled }, text);
}
function seg(options, value, onpick, mini = false) {
  return h('div', { class: 'segmented' + (mini ? ' seg-mini' : ''), role: 'group' },
    options.map(([v, label]) => h('button', {
      type: 'button', class: 'seg-btn', 'data-v': v, 'aria-pressed': String(v === value),
      onclick: e => { e.stopPropagation(); onpick(v); },
    }, label)));
}
function setActions(...els) { byId('section-actions').replaceChildren(...els.filter(Boolean)); }
function setBanner(el) { byId('banner-slot').replaceChildren(...(el ? [el] : [])); }
function anyJob() { return Object.keys(jobs).length > 0; }

// ---------------------------------------------------------------- pages
function render(animate) {
  const sec = sections[app.section];
  byId('section-title').textContent = sec.title;
  byId('section-description').textContent = sec.desc;
  setBanner(null);
  setActions();
  const content = byId('content');
  const pages = { overview: pageOverview, senders: pageSenders, clean: pageClean, history: pageHistory, ai: pageAi, settings: pageSettings };
  content.replaceChildren(...[].concat(pages[app.section]() || []));
  if (animate) {
    const shell = byId('section-shell');
    shell.classList.remove('section-animate');
    void shell.offsetWidth;
    shell.classList.add('section-animate');
    byId('main-scroll').scrollTop = 0;
  }
  paintChrome();
}

function go(section) {
  if (!sections[section]) return;
  app.section = section;
  if (section === 'senders' && !app.senders) loadSenders().then(() => app.section === 'senders' && render(false));
  if (section === 'clean' && !jobs.clean) loadPlan().then(() => app.section === 'clean' && render(false));
  if (section === 'history') rpc('history').then(d => { app.history = d; app.section === 'history' && render(false); }).catch(e => toast(e.message));
  if (section === 'ai') rpc('aiConfig').then(d => { app.ai = d; app.section === 'ai' && render(false); }).catch(e => toast(e.message));
  render(true);
}

// ---- Overview
function setRing(frac) {
  const r = byId('ring-fill');
  if (!r) return;
  const C = 2 * Math.PI * 70;
  r.style.strokeDasharray = C;
  r.style.strokeDashoffset = C * (1 - Math.max(0, Math.min(1, frac)));
}

function startScan() {
  if (anyJob()) return;
  jobs.scan = { done: 0, total: 0 };
  render(false);
  rpc('scan').then(async r => {
    toast(`Scan complete · ${fmtN(r.messages)} emails · ${fmtN(r.senders)} senders`);
    app.senders = null; app.plan = null;
    await refreshState();
    render(false);
  }).catch(e => { toast(e.message); render(false); });
}

function startClassify(all = false) {
  if (anyJob()) return;
  jobs.classify = { done: 0, total: 0 };
  render(false);
  rpc('classify', { all, limit: 5000 }).then(async r => {
    toast(`Classified ${fmtN(r.classified)} senders · ${r.escalated} escalated · $${r.cost.toFixed(4)}${r.stopped_by_budget ? ' · stopped by budget guard' : ''}`);
    app.senders = null; app.plan = null;
    await refreshState();
    render(false);
  }).catch(e => { toast(e.message); render(false); });
}

function pageOverview() {
  const s = app.state || {};
  const st = s.stats;
  setActions(btn('Scan inbox', startScan, 'btn btn-primary', anyJob() || !s.gmailReady));
  if (!s.gmailReady) {
    setBanner(h('div', { class: 'banner info' }, h('div', {}, h('strong', { text: 'Connect Gmail to begin. ' }), 'MacSweep uses a Gmail App Password: your Google password is never shared.'), btn('Set up', () => openOnboarding(), 'btn btn-small btn-primary')));
  } else if (st && st.classified < st.senders && !jobs.classify) {
    setBanner(h('div', { class: 'banner info' }, h('div', {}, h('strong', { text: `${fmtN(st.senders - st.classified)} senders not classified yet. ` }), 'Jev reads subjects + a short preview to decide (≈ $0.0001 per sender).'), btn('Classify with AI', () => startClassify(false), 'btn btn-small btn-primary', !s.aiReady || anyJob())));
  }

  const scanning = !!jobs.scan;
  const ring = h('div', { class: 'ring' });
  ring.innerHTML = '<svg viewBox="0 0 160 160"><defs><linearGradient id="ringGrad" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#3b82f6"/><stop offset="1" stop-color="#10b981"/></linearGradient></defs><circle class="track" cx="80" cy="80" r="70" fill="none" stroke-width="9"/><circle id="ring-fill" class="fill" cx="80" cy="80" r="70" fill="none" stroke-width="9" stroke-linecap="round"/></svg>';
  ring.append(h('button', { type: 'button', class: 'ring-btn', onclick: startScan, disabled: anyJob() || !s.gmailReady },
    h('div', {}, h('b', { text: scanning ? 'Scanning' : st ? 'Rescan' : 'Scan' }), h('small', { text: scanning ? 'read-only' : st ? `last ${s.lastScan || '—'}` : 'read-only, ~2 min' }))));

  const tiles = h('div', { class: 'tiles' },
    h('div', { class: 'tile' }, h('b', { text: st ? fmtN(st.emails) : '—' }), h('span', { text: 'emails in inbox (scanned)' })),
    h('div', { class: 'tile' }, h('b', { text: st ? fmtN(st.senders) : '—' }), h('span', { text: 'senders' })),
    h('div', { class: 'tile' }, h('b', { text: st ? fmtMB(st.bytes) : '—' }), h('span', { text: 'inbox size' })),
    h('div', { class: 'tile ok' }, h('b', { text: fmtN(s.cleaned?.archived || 0) }), h('span', { text: `archived · ${fmtMB(s.cleaned?.bytes || 0)}` })));
  const hero = h('div', { class: 'hero' }, ring,
    h('div', { class: 'hero-copy' },
      h('h3', { text: scanning ? 'Scanning your inbox…' : st ? 'Inbox health' : 'Find what is cluttering your inbox' }),
      scanning ? progressBar('scan') : h('p', { text: 'Read-only: nothing is marked read, moved or clicked during a scan. Mail stays on Gmail; only metadata is stored in local SQLite.' }),
      tiles));
  setTimeout(() => setRing(scanning ? (jobs.scan.total ? jobs.scan.done / jobs.scan.total : 0.08) : st ? 1 : 0), 30);

  const out = [hero];
  if (jobs.classify) out.push(group('Classifying', 'Jev + analyst', 'accent', h('div', { class: 'setting' }, progressBar('classify'))));
  if (st) {
    const recTile = (k, label, cls) => h('button', { type: 'button', class: 'tile ' + cls, onclick: () => { app.filter = k; go('senders'); } }, h('b', { text: fmtN(st[k] ?? 0) }), h('span', { text: label }));
    out.push(group('Recommendations', `${fmtN(st.classified)}/${fmtN(st.senders)} classified`, st.classified === st.senders ? 'live' : 'warn',
      h('div', { class: 'setting' }, h('div', { class: 'tiles' },
        recTile('unsubscribe', 'unsubscribe', 'accent'), recTile('block', 'block · no safe unsubscribe', 'warn'),
        recTile('review', 'review · AI unsure', ''), recTile('keep', 'keep · receipts, banks, people', 'ok')))));
    const ready = (st.unsubscribe || 0) + (st.block || 0);
    if (ready > 0) {
      out.push(h('div', { class: 'banner info' }, h('div', {}, h('strong', { text: `${fmtN(ready)} senders ready to clean. ` }), `${fmtN(st.auto)} meet every auto-unsubscribe rule.`), btn('Review clean plan →', () => go('clean'), 'btn btn-small btn-primary')));
    }
    const max = Math.max(1, ...(s.methods || []).map(m => m.senders));
    out.push(group('Can it be unsubscribed?', `${pct((s.methods || []).filter(m => m.method === 'oneclick' || m.method === 'mailto').reduce((a, m) => a + m.senders, 0), st.senders)} without a browser`, 'live',
      ...(s.methods || []).map(m => h('div', { class: 'setting bar-row' },
        h('label', { text: m.label }),
        h('div', { class: 'bar' + (m.method === 'none' ? ' muted' : '') }, h('i', { style: `width:${(m.senders * 100) / max}%` })),
        h('span', { class: 'bar-num', text: `${fmtN(m.senders)} · ${fmtN(m.emails)} emails` })))));
    out.push(group('Safety', 'deterministic, never decided by AI', 'live',
      row('Suspect senders', 'Failed sender authentication or non-HTTPS link → archived only, never clicked.', h('span', { class: 'pill' + (st.suspect ? ' warn' : ''), text: fmtN(st.suspect) })),
      row('Never-touch senders', 'People you wrote to, starred mail, receipts / OTP / banks.', h('span', { class: 'pill live', text: fmtN(st.locked) }))));
  }
  return out;
}

// ---- Senders
function senderMatches(s) {
  const q = app.search.trim().toLowerCase();
  if (q && !((s.name || '').toLowerCase().includes(q) || s.address.includes(q) || (s.domain || '').includes(q))) return false;
  const active = s.status === 'active';
  switch (app.filter) {
    case 'clean': return active && (s.decision === 'unsubscribe' || s.decision === 'block');
    case 'unsubscribe': return active && s.decision === 'unsubscribe';
    case 'block': return active && s.decision === 'block';
    case 'review': return active && (s.decision === 'review' || s.decision === 'unclassified');
    case 'keep': return s.decision === 'keep';
    case 'done': return !active;
    default: return true;
  }
}

async function decide(s, decision) {
  const v = decision === (s.userDecision || '') ? 'auto' : decision;
  try {
    const updated = await rpc('decide', { senderId: s.id, decision: v });
    Object.assign(s, updated);
    app.plan = null;
    toast(v === 'auto' ? `${s.name || s.address}: back to AI recommendation (${updated.decision})` : `${s.name || s.address} → ${v}`);
    refreshState();
    render(false);
  } catch (e) { toast(e.message); }
}

function statusPill(s) {
  const map = { unsubscribed: ['live', 'unsubscribed'], needs_user: ['warn', 'finish on site'], blocked: ['', 'blocked'], unsub_failed: ['bad', 'unsubscribe failed'], ignored_unsub: ['bad', 'ignored unsubscribe'] };
  const m = map[s.status];
  return m ? h('span', { class: 'pill ' + m[0], text: m[1] }) : null;
}

function senderRow(s) {
  const open = app.expanded.has(s.id);
  const pills = [
    h('span', { class: 'pill', text: `${Math.round((s.readRate || 0) * 100)}% opened` }),
    h('span', { class: 'pill' + (s.method === 'oneclick' || s.method === 'mailto' ? ' accent' : ''), text: s.methodLabel }),
    s.safety === 'suspect' ? h('span', { class: 'pill bad', text: 'suspect' }) : null,
    s.locked ? h('span', { class: 'pill lock', text: '🔒 ' + (s.lockReason || 'locked') }) : null,
    s.auto && s.status === 'active' ? h('span', { class: 'pill live', text: 'auto ✓' }) : null,
    s.userDecision ? h('span', { class: 'pill warn', text: 'your choice' }) : null,
    statusPill(s),
  ];
  const decisionCtl = seg([['unsubscribe', 'Unsubscribe'], ['block', 'Block'], ['keep', 'Keep']], s.decision, v => decide(s, v), true);
  const r = h('div', { class: 'setting od-row srow', onclick: () => { open ? app.expanded.delete(s.id) : app.expanded.add(s.id); render(false); } },
    h('div', { class: 'count od-fixed' }, fmtN(s.count), h('small', { text: 'emails' })),
    h('div', { class: 'who od-fill' },
      h('b', { text: s.name || s.address }),
      h('span', { class: 'addr', text: s.address }),
      s.why ? h('span', { class: 'why', text: s.why }) : null,
      h('div', { class: 'meta' }, pills)),
    h('div', { class: 'od-fixed' }, decisionCtl));
  if (!open) return r;
  const det = h('div', { class: 'detail' },
    h('div', {}, h('b', { text: 'Safety: ' }), s.safetyReason || '—'),
    s.target ? h('div', {}, h('b', { text: 'Unsubscribe target: ' }), h('code', { text: s.target })) : null,
    s.snippet ? h('div', {}, h('b', { text: 'Latest email: ' }), s.snippet) : null,
    h('div', {}, h('b', { text: 'AI: ' }), s.category ? `${s.category}${s.prob != null ? ` (${Math.round(s.prob * 100)}%)` : ''} · relevant ${s.relevant != null ? s.relevant.toFixed(2) : '—'} · salesiness ${s.salesiness != null ? s.salesiness.toFixed(1) : '—'} · decided by ${s.decidedBy || '—'}` : 'not classified'),
    h('div', {}, h('b', { text: 'Gmail tab: ' }), `${s.tab || '—'} · last email ${s.lastSeen} · ${fmtMB(s.bytes)}`),
    s.userDecision ? h('div', {}, btn('Use AI recommendation again', e => { e.stopPropagation(); decide(s, s.userDecision); }, 'btn btn-small')) : null);
  return h('div', {}, r, det);
}

function pageSenders() {
  if (!app.senders) return [h('div', { class: 'empty', text: 'Loading senders…' })];
  const counts = { clean: 0, unsubscribe: 0, block: 0, review: 0, keep: 0, done: 0, all: app.senders.length };
  for (const s of app.senders) {
    const active = s.status === 'active';
    if (active && (s.decision === 'unsubscribe' || s.decision === 'block')) counts.clean++;
    if (active && s.decision === 'unsubscribe') counts.unsubscribe++;
    if (active && s.decision === 'block') counts.block++;
    if (active && (s.decision === 'review' || s.decision === 'unclassified')) counts.review++;
    if (s.decision === 'keep') counts.keep++;
    if (!active) counts.done++;
  }
  const search = h('input', { class: 'text search', type: 'search', placeholder: 'Search sender, domain…', value: app.search,
    oninput: e => { app.search = e.target.value; app.shown = 120; paintSenderList(); } });
  const sortSel = h('select', { onchange: e => { app.sort = e.target.value; paintSenderList(); } },
    [['count', 'Most emails'], ['size', 'Largest'], ['unread', 'Least opened'], ['recent', 'Most recent']].map(([v, l]) => h('option', { value: v, selected: app.sort === v }, l)));
  setActions(btn('Clean plan →', () => go('clean'), 'btn btn-primary'));
  const filters = seg([['clean', `To clean ${counts.clean}`], ['review', `Review ${counts.review}`], ['keep', `Keep ${counts.keep}`], ['done', `Done ${counts.done}`], ['all', `All ${counts.all}`]],
    app.filter === 'unsubscribe' || app.filter === 'block' ? 'clean' : app.filter, v => { app.filter = v; app.shown = 120; render(false); });
  const list = h('div', { class: 'setting-list', id: 'sender-list' });
  setTimeout(paintSenderList, 0);
  return [h('div', { class: 'toolbar' }, filters, h('div', { class: 'od-cluster' }, search, sortSel)), list];
}

function paintSenderList() {
  const list = byId('sender-list');
  if (!list || !app.senders) return;
  const sorters = {
    count: (a, b) => b.count - a.count,
    size: (a, b) => b.bytes - a.bytes,
    unread: (a, b) => a.readRate - b.readRate || b.count - a.count,
    recent: (a, b) => (b.lastSeen || '').localeCompare(a.lastSeen || ''),
  };
  const rows = app.senders.filter(senderMatches).sort(sorters[app.sort]);
  const kids = rows.slice(0, app.shown).map(senderRow);
  if (!rows.length) kids.push(h('div', { class: 'empty', text: 'No senders here.' }));
  if (rows.length > app.shown) kids.push(h('div', { class: 'more' }, btn(`Show ${Math.min(120, rows.length - app.shown)} more of ${rows.length - app.shown}`, () => { app.shown += 120; paintSenderList(); }, 'btn btn-small')));
  list.replaceChildren(...kids);
}

// ---- Clean
const groupsDef = [
  ['oneclick', 'One-click unsubscribe + archive', 'no browser · RFC 8058'],
  ['mailto', 'Unsubscribe by email + archive', 'sent from your Gmail'],
  ['page', 'Unsubscribe page + archive', 'you finish on their site'],
  ['block', 'Block · archive only', 'no safe unsubscribe'],
  ['sweep', 'Sweep new mail', 'senders handled before'],
];

function startClean() {
  if (anyJob() || !app.plan) return;
  const chosen = app.plan.filter(p => !app.planExclude.has(p.address));
  if (!chosen.length) return;
  const exclude = [...app.planExclude];
  app.cleanLog = [];
  app.lastRun = null;
  jobs.clean = { done: 0, total: chosen.length };
  render(false);
  rpc('clean', { autoOnly: app.autoOnly, exclude }).then(async sum => {
    app.lastRun = sum;
    app.plan = null; app.senders = null; app.planExclude.clear();
    toast(`Done · archived ${fmtN(sum.archived)} emails`);
    await refreshState();
    await loadPlan();
    render(false);
  }).catch(e => { toast(e.message); render(false); });
}

function confirmClean() {
  const chosen = app.plan.filter(p => !app.planExclude.has(p.address));
  const unsub = chosen.filter(p => p.group === 'oneclick' || p.group === 'mailto').length;
  const emails = chosen.reduce((a, p) => a + p.emails, 0);
  openSheet(() => [
    h('h2', { text: `Clean ${fmtN(chosen.length)} senders?` }),
    h('p', { text: `${fmtN(unsub)} automatic unsubscribes will be sent, and ~${fmtN(emails)} emails (plus older ones from the same senders) will move from the Inbox to All Mail. Starred mail is never moved. You can undo the archive from History; unsubscribes themselves can't be undone.` }),
    h('div', { class: 'sheet-actions' }, btn('Cancel', closeSheet), btn(`Unsubscribe & archive`, () => { closeSheet(); startClean(); }, 'btn btn-primary'))]);
}

function pageClean() {
  const out = [];
  if (jobs.clean || app.cleanLog.length) {
    const log = h('div', { class: 'log', id: 'clean-log' }, app.cleanLog.map(l => h('div', { class: l.cls, text: l.text })));
    setTimeout(() => { log.scrollTop = log.scrollHeight; }, 0);
    out.push(group(jobs.clean ? 'Cleaning…' : 'Last run', jobs.clean ? 'do not close the window' : 'finished', jobs.clean ? 'accent' : 'live',
      jobs.clean ? h('div', { class: 'setting' }, progressBar('clean')) : null, log));
  }
  if (app.lastRun && !jobs.clean) {
    const r = app.lastRun;
    out.push(h('div', { class: 'banner info' },
      h('div', {}, h('strong', { text: `Run #${r.run_id} done. ` }), `${Object.entries(r.outcomes).map(([k, v]) => `${v} ${k}`).join(' · ')} · archived ${fmtN(r.archived)} emails (${fmtMB(r.archived_bytes)})${r.skipped_starred ? ` · kept ${r.skipped_starred} starred` : ''}`),
      btn('Undo this run', () => undoRun(r.run_id), 'btn btn-small')));
    if (r.pages.length) {
      out.push(group('Finish on their website', `${r.pages.length} pages`, 'warn',
        ...r.pages.map(([addr, url]) => row(addr, `<span class="mono">${escapeHtml(url.slice(0, 90))}</span>`, btn('Open', () => rpc('openUrl', { url }), 'btn btn-small')))));
    }
  }
  if (jobs.clean) return out;
  if (!app.plan) return [...out, h('div', { class: 'empty', text: 'Building plan…' })];
  const chosen = app.plan.filter(p => !app.planExclude.has(p.address));
  setActions(
    h('label', { class: 'od-row', style: 'font-size:12.5px;font-weight:600;gap:8px' },
      h('input', { type: 'checkbox', class: 'toggle', checked: app.autoOnly, onchange: e => { app.autoOnly = e.target.checked; app.plan = null; render(false); loadPlan().then(() => render(false)); } }),
      'Auto-eligible only'),
    btn(`Clean ${fmtN(chosen.length)} senders`, confirmClean, 'btn btn-primary', !chosen.length || anyJob() || !app.state?.gmailReady));
  if (!app.plan.length) return [...out, h('div', { class: 'notice', text: 'Nothing to clean. Every sender is kept, under review or already handled. Change decisions in Senders.' })];
  for (const [key, title, scope] of groupsDef) {
    const items = app.plan.filter(p => p.group === key);
    if (!items.length) continue;
    const on = items.filter(p => !app.planExclude.has(p.address));
    const allBox = h('input', { type: 'checkbox', checked: on.length === items.length, onchange: e => { for (const p of items) e.target.checked ? app.planExclude.delete(p.address) : app.planExclude.add(p.address); render(false); } });
    out.push(group(`${title}`, `${on.length}/${items.length} · ${fmtN(on.reduce((a, p) => a + p.emails, 0))} emails · ${scope}`, key === 'block' ? 'warn' : 'live',
      h('div', { class: 'setting od-row plan-row' }, allBox, h('div', { class: 'who od-fill' }, h('b', { text: 'Select all' }))),
      ...items.slice(0, 400).map(p => h('div', { class: 'setting od-row plan-row' + (app.planExclude.has(p.address) ? ' off' : '') },
        h('input', { type: 'checkbox', checked: !app.planExclude.has(p.address), onchange: e => { e.target.checked ? app.planExclude.delete(p.address) : app.planExclude.add(p.address); render(false); } }),
        h('div', { class: 'who od-fill' }, h('b', { text: p.name || p.address }), h('span', { text: p.note ? `${p.address} · ${p.note}` : p.address })),
        p.auto ? h('span', { class: 'pill live', text: 'auto ✓' }) : null,
        p.userChoice ? h('span', { class: 'pill warn', text: 'your choice' }) : null,
        h('span', { class: 'pill', text: `${fmtN(p.emails)} emails` })))));
  }
  return out;
}

function escapeHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }

function undoRun(runId) {
  openSheet(() => [
    h('h2', { text: `Undo run #${runId}?` }),
    h('p', { text: 'Archived emails go back to the Inbox and those senders are marked Keep so they are not archived again. Unsubscribes can\'t be undone (re-subscribe on the sender\'s site if needed).' }),
    h('div', { class: 'sheet-actions' }, btn('Cancel', closeSheet), btn('Put mail back', () => {
      closeSheet();
      jobs.undo = {};
      rpc('undo', { runId }).then(async r => {
        toast(`Restored ${fmtN(r.restored)}/${fmtN(r.expected)} emails for ${r.senders} senders`);
        app.history = await rpc('history'); app.senders = null; app.plan = null; app.lastRun = null;
        await refreshState(); render(false);
      }).catch(e => { toast(e.message); render(false); });
    }, 'btn btn-primary'))]);
}

// ---- History
function pageHistory() {
  const d = app.history;
  if (!d) return [h('div', { class: 'empty', text: 'Loading…' })];
  if (!d.runs.length && !d.attempts.length) return [h('div', { class: 'notice', text: 'Nothing yet. Your clean runs and unsubscribes will be listed here, with undo.' })];
  const out = [];
  out.push(group('Clean runs', 'archive can be undone', 'live', ...d.runs.map(r => row(
    `Run #${r.runId} · ${r.date}`,
    `${fmtN(r.archived)} emails archived from ${r.senders.length} senders${r.undoable < r.archived ? ` · ${fmtN(r.archived - r.undoable)} restored` : ''}`,
    r.undoable > 0 ? btn('Undo run', () => undoRun(r.runId), 'btn btn-small', !!jobs.undo) : h('span', { class: 'pill', text: 'undone' })))));
  const label = o => ({ unsubscribed: ['live', 'unsubscribed'], requested: ['live', 'email sent'], needs_user: ['warn', 'needs you'], failed: ['bad', 'failed'], blocked: ['', 'blocked'] }[o] || ['', o]);
  out.push(group('Unsubscribe attempts', `${d.attempts.length} total`, 'accent', ...d.attempts.slice(0, 300).map(a => {
    const [cls, text] = label(a.outcome);
    return h('div', { class: 'setting od-row srow' },
      h('div', { class: 'who od-fill' }, h('b', { text: a.address }), h('span', { class: 'addr', text: `run #${a.runId} · ${a.date} · ${a.method}${a.http ? ` · HTTP ${a.http}` : ''}${a.outcome === 'failed' && a.detail ? ` · ${a.detail}` : ''}` })),
      a.outcome === 'needs_user' && a.target ? btn('Open page', () => rpc('openUrl', { url: a.target }), 'btn btn-small') : null,
      h('span', { class: 'pill ' + cls, text }));
  })));
  return out;
}

// ---- AI
function pageAi() {
  const s = app.state || {};
  const d = app.ai;
  setActions(btn('Test AI', () => {
    jobs.aiTest = {}; render(false);
    rpc('aiTest').then(r => { app.aiTest = r; render(false); }).catch(e => { toast(e.message); render(false); });
  }, 'btn', anyJob() || !s.aiReady), btn('Change key', () => openOnboarding('ai'), 'btn'));
  const out = [];
  if (!s.aiReady) setBanner(h('div', { class: 'banner warn' }, h('div', {}, h('strong', { text: 'No OpenRouter key. ' }), 'Create a free account and a key in about 3 minutes.'), btn('Set up AI', () => openOnboarding('ai'), 'btn btn-small btn-primary')));
  if (app.aiTest) {
    const t = app.aiTest;
    const line = (name, r) => row(name, escapeHtml(r.msg) + (r.warnings?.length ? '<br>' + r.warnings.map(escapeHtml).join('<br>') : ''), h('span', { class: 'pill ' + (r.ok ? 'live' : 'bad'), text: r.ok ? 'ok' : 'failed' }));
    out.push(group('Test results', '', t.key.ok && t.jev.ok && t.analyst.ok ? 'live' : 'warn', line('OpenRouter key', t.key), line('Jev', t.jev), line('Analyst', t.analyst)));
  }
  const st = s.stats;
  out.push(group('Classification', st ? `${fmtN(st.classified)}/${fmtN(st.senders)} senders` : '', 'accent',
    jobs.classify ? h('div', { class: 'setting' }, progressBar('classify')) :
      row('Classify senders', 'New senders appear after each scan. Re-classify all after changing models or thresholds.',
        h('div', { class: 'od-cluster' }, btn('Classify new', () => startClassify(false), 'btn btn-primary', anyJob() || !s.aiReady), btn('Re-classify all', () => startClassify(true), 'btn', anyJob() || !s.aiReady)))));
  if (!d) return out;
  out.push(group('OpenRouter', d.keyMasked || 'no key', d.keyMasked ? 'live' : 'warn',
    row('API key', d.keyMasked ? `<span class="mono">${escapeHtml(d.keyMasked)}</span> · stored in macOS Keychain` : 'Not set', btn('Change', () => openOnboarding('ai'), 'btn btn-small'))));
  const inputs = d.fields.map(f => {
    const input = h('input', { class: 'text mono', value: f.value, style: f.key.endsWith('model') ? 'width:260px' : 'width:90px' });
    const save = btn('Save', async () => {
      try { app.ai = await rpc('aiSet', { key: f.key, value: input.value }); toast(`${f.key} = ${input.value}`); render(false); } catch (e) { toast(e.message); }
    }, 'btn btn-small');
    return row(f.key + (f.isDefault ? '' : ' •'), escapeHtml(f.help), h('div', { class: 'od-cluster' }, input, save));
  });
  out.push(group('Models & thresholds', '• = changed from default', 'accent', ...inputs,
    row('Reset', 'Restore every AI setting to its default.', btn('Reset to defaults', async () => { app.ai = await rpc('aiReset'); render(false); }, 'btn btn-small'))));
  return out;
}

// ---- Settings
function pageSettings() {
  const s = app.state || {};
  const setLook = (surface, tone) => {
    s.surface = surface; s.tone = tone;
    applyTheme(surface, tone);
    send('applyAppearance', { surface, tone });
    if (!window.ipc) rpc('setAppearance', { surface, tone });
    render(false);
  };
  return [
    group('Appearance', 'same glass as MacMouse', 'accent',
      row('Glass style', 'Luminous Liquid Glass or classic satin Frosted Glass.', seg([['liquid', 'Liquid Glass'], ['frosted', 'Frosted Glass']], s.surface, v => setLook(v, s.tone))),
      row('Appearance', 'Follow macOS or pin a tone.', seg([['auto', 'Auto'], ['light', 'Light'], ['dark', 'Dark']], s.tone, v => setLook(s.surface, v)))),
    group('Account', s.gmailReady ? 'connected' : 'not connected', s.gmailReady ? 'live' : 'warn',
      row('Gmail', s.email ? `${escapeHtml(s.email)} · App Password in Keychain` : 'Not connected', btn(s.email ? 'Reconnect' : 'Connect', () => openOnboarding('gmail'), 'btn btn-small')),
      row('Remove secrets', 'Deletes the App Password and OpenRouter key from the Keychain. Also revoke the App Password on Google.', btn('Forget…', () => openSheet(() => [
        h('h2', { text: 'Remove MacSweep secrets?' }),
        h('p', { text: 'The Gmail App Password and OpenRouter key will be deleted from the macOS Keychain. Your local scan data stays.' }),
        h('div', { class: 'sheet-actions' }, btn('Cancel', closeSheet), btn('Remove', async () => {
          const r = await rpc('forget'); closeSheet(); toast('Secrets removed. Revoke the App Password on Google too.'); rpc('openUrl', { url: r.revokeAt }); refreshState().then(() => render(false));
        }, 'btn btn-primary'))]), 'btn btn-small'))),
    group('Data', 'local only', 'live',
      row('Database', `<span class="mono">${escapeHtml(s.dbPath || '')}</span>`, null),
      row('Command line', 'Everything here is also available as <span class="mono">macsweep</span> commands (scan, classify, clean, undo, history).', null)),
  ];
}

// ---------------------------------------------------------------- sheets & onboarding
function openSheet(build) {
  const root = byId('sheet-root');
  const paint = () => root.replaceChildren(h('div', { class: 'sheet-backdrop' }, h('div', { class: 'sheet' }, ...build())));
  paint();
  openSheet.repaint = paint;
}
function closeSheet() { byId('sheet-root').replaceChildren(); openSheet.repaint = null; }

const ob = { step: 'welcome', busy: false, msg: null, copy: null, haveKey: null, keyResult: null, gmailResult: null };

async function openOnboarding(start) {
  if (!ob.copy) { try { ob.copy = await rpc('onboardingCopy'); } catch { ob.copy = { steps: [], openrouterGuide: [] }; } }
  const s = app.state || {};
  ob.step = start || (!s.gmailReady ? 'welcome' : !s.aiReady ? 'ai' : 'done');
  ob.msg = null; ob.busy = false;
  openSheet(onboardingView);
}

function obStepIndex() { return ['welcome', 'gmail', 'ai', 'done'].indexOf(ob.step); }
function dots() { return h('div', { class: 'steps-dots' }, [0, 1, 2, 3].map(i => h('i', { class: i <= obStepIndex() ? 'on' : '' }))); }
function msgBox() { return ob.msg ? h('div', { class: 'msg ' + ob.msg.cls, text: ob.msg.text }) : null; }
function linkBtn(link) { return link ? btn(link.label, () => rpc('openUrl', { url: link.url }), 'btn btn-small') : null; }

function onboardingView() {
  const copy = ob.copy || { steps: [], openrouterGuide: [] };
  const stepCopy = i => copy.steps[i] || { title: '', body: '' };
  if (ob.step === 'welcome') {
    const c = stepCopy(0);
    return [dots(), h('h2', { text: c.title || 'Welcome to MacSweep' }), ...c.body.split('\n').map(p => h('p', { text: p })),
      h('div', { class: 'sheet-actions' }, btn('Later', closeSheet), btn('Connect Gmail →', () => { ob.step = 'gmail'; ob.msg = null; openSheet.repaint(); }, 'btn btn-primary'))];
  }
  if (ob.step === 'gmail') {
    const twoStep = stepCopy(1), appPw = stepCopy(2);
    const email = h('input', { class: 'text wide', type: 'email', placeholder: 'you@gmail.com', value: app.state?.email || '' });
    const pw = h('input', { class: 'text wide mono', type: 'password', placeholder: 'abcd efgh ijkl mnop', autocomplete: 'off' });
    const connect = async () => {
      ob.busy = true; ob.msg = null; openSheet.repaint();
      try {
        const r = await rpc('onboardGmail', { email: email.value, appPassword: pw.value });
        ob.gmailResult = r; ob.msg = null; ob.step = app.state?.aiReady ? 'done' : 'ai';
        await refreshState();
      } catch (e) { ob.msg = { cls: 'err', text: e.message }; }
      ob.busy = false; openSheet.repaint();
    };
    return [dots(), h('h2', { text: 'Connect Gmail with an App Password' }),
      h('p', { text: 'MacSweep never sees your Google password. An App Password is a 16-letter code that only works for mail, only MacSweep has it, and you can revoke it any time.' }),
      h('div', { class: 'guide' },
        h('div', { class: 'guide-step' }, h('span', { class: 'num', text: '1' }), h('div', {}, h('b', { text: twoStep.title }), h('p', { text: twoStep.body })), linkBtn(twoStep.link)),
        h('div', { class: 'guide-step' }, h('span', { class: 'num', text: '2' }), h('div', {}, h('b', { text: appPw.title }), h('p', { text: appPw.body })), linkBtn(appPw.link))),
      h('div', { class: 'field' }, h('label', { text: 'Gmail address' }), email),
      h('div', { class: 'field' }, h('label', { text: '16-letter App Password' }), pw),
      msgBox(),
      h('div', { class: 'sheet-actions' }, btn('Back', () => { ob.step = 'welcome'; openSheet.repaint(); }),
        h('button', { type: 'button', class: 'btn btn-primary', disabled: ob.busy, onclick: connect }, ob.busy ? h('span', { class: 'spin' }) : null, ob.busy ? ' Testing…' : 'Test & save'))];
  }
  if (ob.step === 'ai') {
    const key = h('input', { class: 'text wide mono', type: 'password', placeholder: 'sk-or-v1-…', autocomplete: 'off' });
    const verify = async () => {
      ob.busy = true; ob.msg = null; openSheet.repaint();
      try {
        const r = await rpc('onboardKey', { key: key.value });
        ob.keyResult = r;
        ob.msg = { cls: r.warnings.length ? 'warn' : 'ok', text: `✓ ${r.masked} · ${r.summary}${r.warnings.length ? '\n! ' + r.warnings.join('\n! ') : ''}` };
        await refreshState();
        ob.step = 'done';
      } catch (e) { ob.msg = { cls: 'err', text: e.message }; }
      ob.busy = false; openSheet.repaint();
    };
    const guide = ob.haveKey === false ? h('div', { class: 'guide' }, copy.openrouterGuide.map((g, i) =>
      h('div', { class: 'guide-step' }, h('span', { class: 'num', text: String(i + 1) }), h('div', {}, h('b', { text: g.title.replace(/^\d+ · /, '') }), h('p', { text: g.body })), linkBtn(g.link)))) : null;
    return [dots(), h('h2', { text: 'Connect the AI (OpenRouter)' }),
      h('p', { text: 'One OpenRouter account and key gives MacSweep Jev (typed decisions, ≈ $0.02 per full scan) and a cheap analyst model for unsure cases.' }),
      ob.haveKey === null ? h('div', { class: 'od-cluster' }, btn('I have a key', () => { ob.haveKey = true; openSheet.repaint(); }, 'btn'), btn('I need an account', () => { ob.haveKey = false; openSheet.repaint(); }, 'btn btn-primary')) : guide,
      ob.haveKey !== null ? h('div', { class: 'field' }, h('label', { text: 'OpenRouter API key' }), key) : null,
      msgBox(),
      h('div', { class: 'sheet-actions' }, btn(app.state?.aiReady ? 'Close' : 'Skip for now', () => { ob.step = 'done'; ob.msg = null; openSheet.repaint(); }),
        ob.haveKey !== null ? h('button', { type: 'button', class: 'btn btn-primary', disabled: ob.busy, onclick: verify }, ob.busy ? h('span', { class: 'spin' }) : null, ob.busy ? ' Checking…' : 'Verify & save') : h('span'))];
  }
  // done
  const s = app.state || {};
  return [dots(), h('h2', { text: "You're set" }),
    h('p', { text: s.gmailReady ? `Gmail connected${ob.gmailResult ? ` · ${fmtN(ob.gmailResult.inbox)} emails in INBOX` : ''}.` : 'Gmail not connected yet.' }),
    h('p', { text: s.aiReady ? 'AI connected.' : 'AI not connected: you can scan, but senders won\'t be classified until you add a key (AI section).' }),
    msgBox(),
    h('div', { class: 'sheet-actions' }, btn('Close', closeSheet), btn('Scan inbox now', () => { closeSheet(); go('overview'); startScan(); }, 'btn btn-primary', !s.gmailReady))];
}

// ---------------------------------------------------------------- boot
byId('brand-icon').innerHTML = icon('brand');
for (const [name, sec] of Object.entries(sections)) {
  if (sec.dividerBefore) byId('navigation').append(h('div', { class: 'nav-divider', 'aria-hidden': 'true' }));
  const b = h('button', { type: 'button', 'data-section': name, onclick: () => app.section !== name && go(name) });
  b.innerHTML = icon(name);
  b.append(h('span', { text: sec.title }), h('span', { class: 'nav-kbd', text: sec.kbd }));
  byId('navigation').append(b);
}
document.addEventListener('keydown', e => {
  if (e.metaKey && /^[1-6]$/.test(e.key)) { e.preventDefault(); go(Object.keys(sections)[Number(e.key) - 1]); }
  if (e.key === 'Escape' && openSheet.repaint && !ob.busy) closeSheet();
});
const sidebarEl = byId('sidebar');
sidebarEl.addEventListener('mousemove', e => {
  if (document.documentElement.dataset.surface !== 'liquid') return;
  const r = sidebarEl.getBoundingClientRect();
  sidebarEl.style.setProperty('--mx', (((e.clientX - r.left) / r.width) * 100).toFixed(1) + '%');
  sidebarEl.style.setProperty('--my', (((e.clientY - r.top) / r.height) * 100).toFixed(1) + '%');
});
for (const id of ['brand-drag', 'top-drag-strip']) {
  byId(id).addEventListener('mousedown', e => { if (e.button === 0) send('dragWindow'); });
}

(async () => {
  await refreshState();
  render(true);
  const s = app.state || {};
  if (!s.gmailReady || !s.aiReady) openOnboarding();
})();

// ---------------------------------------------------------------- browser preview mock
function mockBackend(m) {
  const reply = data => setTimeout(() => window.__ms({ type: 'reply', id: m.id, ok: true, data }), 60);
  const mk = (i, name, addr, count, dec, method, extra = {}) => ({
    id: i, name, address: addr, domain: addr.split('@')[1], count, unread: Math.round(count * 0.97), readRate: 0.03, bytes: count * 70000,
    lastSeen: '2026-11-28', lastOpened: null, tab: 'promotions', method, methodLabel: { oneclick: 'one-click unsubscribe', mailto: 'unsubscribe by email', body_link: 'unsubscribe link in body', none: 'no unsubscribe option' }[method],
    target: 'https://example.com/u', safety: 'safe', safetyReason: 'authenticated (DMARC pass); unsubscribe via email service klaviyo.com', locked: false, lockReason: null,
    snippet: 'Black Friday deals up to 70% off…', category: 'marketing', prob: 0.97, relevant: 0.05, salesiness: 2.8, decidedBy: 'jev',
    why: `Marketing (97%) · ${count} emails, opened 1 (3%) · never opened · one-click unsubscribe · salesiness 2.8/3`, rec: dec, auto: dec === 'unsubscribe', decision: dec, userDecision: null, status: 'active', ...extra });
  const senders = [
    mk(1, 'Northwind Outlet', 'deals@mail.northwind-outlet.example', 87, 'unsubscribe', 'oneclick'),
    mk(2, 'Contoso Electronics', 'news@e.contoso.example', 61, 'unsubscribe', 'oneclick'),
    mk(3, 'Fabrikam Games', 'noreply@fabrikam-games.example', 48, 'unsubscribe', 'body_link', { auto: false }),
    mk(4, 'Tailspin Apparel', 'hello@tailspin-apparel.example', 22, 'block', 'none', { auto: false }),
    mk(5, 'Woodgrove Bank', 'alerts@woodgrove-bank.example', 140, 'keep', 'none', { category: 'transactional', locked: true, lockReason: 'classified as transactional', auto: false, readRate: 0.62 }),
    mk(6, 'Code Forge', 'notifications@codeforge.example', 120, 'review', 'oneclick', { category: 'social', auto: false, relevant: 0.43, readRate: 0.22 }),
    mk(7, 'Adventure Works', 'promo@adventure-works.example', 95, 'unsubscribe', 'oneclick', { status: 'unsubscribed' }),
  ];
  switch (m.cmd) {
    case 'state': return reply({ email: 'you@gmail.com', gmailReady: true, aiReady: true, keyMasked: 'sk-or-v1-…b1c2', surface: 'liquid', tone: 'auto', dbPath: '~/Library/Application Support/MacSweep/macsweep.sqlite', lastScan: '2026-11-29',
      stats: { senders: 480, emails: 4200, bytes: 268_000_000, classified: 480, unsubscribe: 241, block: 29, review: 22, keep: 188, auto: 41, suspect: 4, locked: 176, unsubscribed: 1, needsUser: 0, blocked: 0, failed: 0 },
      methods: [{ method: 'oneclick', label: 'one-click unsubscribe', senders: 251, emails: 2890, bytes: 1 }, { method: 'none', label: 'no unsubscribe option', senders: 162, emails: 930, bytes: 1 }, { method: 'body_link', label: 'unsubscribe link in body', senders: 39, emails: 260, bytes: 1 }, { method: 'mailto', label: 'unsubscribe by email', senders: 15, emails: 70, bytes: 1 }, { method: 'http', label: 'unsubscribe page (header)', senders: 13, emails: 50, bytes: 1 }],
      cleaned: { archived: 312, bytes: 24_600_000 } });
    case 'senders': return reply(senders);
    case 'plan': return reply(senders.filter(s => s.status === 'active' && (s.decision === 'unsubscribe' || s.decision === 'block')).map(s => ({ id: s.id, address: s.address, name: s.name, group: s.method === 'oneclick' ? 'oneclick' : s.method === 'body_link' ? 'page' : 'block', step: '', auto: s.auto, userChoice: false, emails: s.count, note: null })));
    case 'history': return reply({ runs: [{ runId: 1, date: '2026-11-29', archived: 312, undoable: 312, senders: [{ address: 'promo@adventure-works.example', emails: 312 }] }], attempts: [{ runId: 1, date: '2026-11-29', address: 'promo@adventure-works.example', method: 'oneclick', outcome: 'unsubscribed', http: 200 }] });
    case 'onboardingCopy': return reply({ steps: [{ title: 'Welcome to MacSweep', body: 'Preview mode.' }, { title: 'Turn on 2-Step Verification', body: 'Required by Google for App Passwords.', link: { label: 'Open', url: '#' } }, { title: 'Create an App Password', body: 'Name it MacSweep.', link: { label: 'Open', url: '#' } }], openrouterGuide: [] });
    case 'aiConfig': return reply({ keyMasked: 'sk-or-v1-…b1c2', fields: [{ key: 'jev_model', value: 'typesafe/jev-1.13', help: 'Jev slug', isDefault: true }, { key: 'analyst_model', value: 'anthropic/claude-haiku-5.5', help: 'Cheap chat model', isDefault: true }, { key: 'max_cost_per_run', value: '0.5', help: 'Budget guard (USD)', isDefault: true }] });
    default: return reply({});
  }
}
