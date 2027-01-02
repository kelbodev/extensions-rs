// Agenti: add-on facoltativo dell'editor (punti dock e actions) e openAgent per le altre sezioni
// (CONTRACT.md). Un agente è un programma avviato dal backend nel terminale dell'estensione
// terminal (servizio openSession), mostrato qui con attachSession del terminale: nell'editor nel
// riquadro a destra, altrove in un pannello laterale. Sopra il terminale i comandi rapidi.

const T = () => window.I18n.scoped('agents');

// ---- comandi rapidi: tasti inviati subito, testi scritti e inviati (Alt+clic: solo scritti).
// Senza una lista propria un agente ha quella del suo tipo ----
const KEY_SEQ = {
  esc: '\x1b', 'shift-tab': '\x1b[Z', tab: '\t', enter: '\r', 'ctrl-c': '\x03', 'ctrl-d': '\x04', 'ctrl-l': '\x0c',
  'ctrl-o': '\x0f', 'ctrl-r': '\x12', 'ctrl-t': '\x14', 'ctrl-y': '\x19', up: '\x1b[A', down: '\x1b[B',
};
const slash = list => list.map(c => ({ label: c, text: c }));
const PRESETS = {
  claude: t => [{ label: t('cmdMode'), key: 'shift-tab' }, { label: t('cmdStop'), key: 'esc' },
    ...slash(['/clear', '/compact', '/model', '/permissions', '/resume', '/review', '/init', '/cost'])],
  codex: t => [{ label: t('cmdStop'), key: 'esc' }, ...slash(['/model', '/approvals', '/new', '/compact', '/diff', '/status', '/init'])],
  gemini: t => [{ label: 'YOLO', key: 'ctrl-y' }, { label: t('cmdStop'), key: 'esc' }, ...slash(['/clear', '/compress', '/chat', '/memory', '/tools', '/stats'])],
  copilot: t => [{ label: t('cmdMode'), key: 'shift-tab' }, { label: t('cmdStop'), key: 'esc' }, ...slash(['/clear', '/compact', '/model', '/resume', '/diff', '/mcp', '/instructions'])],
};
const PROFILES = ['claude', 'codex', 'gemini', 'copilot', 'other'];
// il tipo dal nome del programma (come il backend, per proporlo mentre si scrive il comando)
function guessProfile(command) {
  const words = String(command || '').trim().split(/\s+/).filter(w => !/^[A-Za-z_][A-Za-z0-9_]*=/.test(w));
  const first = words.find(w => w !== 'npx' && w !== 'exec' && !w.startsWith('-')) || '';
  const base = first.replace(/^['"]|['"]$/g, '').split(/[\\/]/).pop().replace(/\.(cmd|exe|ps1)$/i, '').toLowerCase();
  return PROFILES.find(p => p !== 'other' && (base === p || base.startsWith(`${p}-`))) || 'other';
}
const presetsOf = (profile, t) => (PRESETS[profile] ? PRESETS[profile](t) : []);
const commandsOf = (agent, t) => (Array.isArray(agent?.commands) ? agent.commands : presetsOf(agent?.profile, t));
// una riga per comando: "etichetta = valore" (valore [tasto] o testo), oppure solo il testo
const commandsToText = list => list.map(c => (c.key ? `${c.label} = [${c.key}]` : c.label === c.text ? c.text : `${c.label} = ${c.text}`)).join('\n');
function textToCommands(text) {
  return String(text).split('\n').map(l => l.trim()).filter(Boolean).map(l => {
    const i = l.indexOf(' = ');
    const label = i > 0 ? l.slice(0, i).trim() : l, value = i > 0 ? l.slice(i + 3).trim() : l;
    const key = /^\[([a-z-]+)\]$/.exec(value)?.[1];
    return key ? { label, key } : { label, text: value };
  });
}

// riferimento al file per un agente: {path} {line} {start} {end} nel modello dell'agente
export function mentionFor(agent, target) {
  const sel = target.selection;
  const tpl = sel && agent.mentionLines ? agent.mentionLines : agent.mention || '@{path}';
  const vals = { path: target.path, line: target.line ?? 1, start: sel?.start ?? target.line ?? 1, end: sel?.end ?? target.line ?? 1 };
  return tpl.replace(/\{(path|line|start|end)\}/g, (_, k) => String(vals[k]));
}

// ---- stato condiviso dalla pagina: agenti configurati (uno scaricamento, aggiornato al
// salvataggio). Sta su window: il modulo si carica più volte con indirizzi diversi (add-on con
// ?v=, import di altre sezioni, pagina dell'estensione) e ogni copia deve vedere lo stesso elenco ----
const store = (window.__kelboAgents ||= { list: null, loading: null, terminalReady: true, listeners: new Set() });
const listeners = store.listeners;
async function loadAgents(api, force = false) {
  if (store.list && !force) return store.list;
  store.loading ||= api.get('/agents').then(r => { store.list = r.agents || []; store.terminalReady = r.terminalReady !== false; }).catch(() => { store.list ||= []; }).finally(() => { store.loading = null; });
  await store.loading;
  for (const fn of listeners) fn();
  return store.list;
}
const tagOf = (agent, section) => (section ? `agents:${agent.id}:${section}` : `agents:${agent.id}`);
const agentOfTag = tag => (tag?.startsWith('agents:') ? store.list?.find(a => a.id === tag.split(':')[1]) || null : null);

// ---- una vista degli agenti (riquadro dell'editor o pannello laterale): le sessioni, una alla
// volta, con la barra dei comandi rapidi ----
function agentView({ ui, tapi, api, body, onChange = () => {} }) {
  const t = T();
  const sessions = new Map(); // id → sessione di attachSession
  let shown = null, term = null;
  const area = document.createElement('div');
  area.className = 'agents-area';
  const bar = document.createElement('div');
  bar.className = 'agents-cmds';
  bar.hidden = true;
  body.append(bar, area);
  const alive = s => s && !s.info.exited;

  function sendCommand(s, c, pasteOnly = false) {
    if (!alive(s)) return;
    if (c.key) s.write(KEY_SEQ[c.key] || '');
    else {
      s.write(c.text);
      // l'Invio a parte: scritto insieme al testo, alcune CLI lo prendono come un incolla (a capo)
      if (!pasteOnly) setTimeout(() => s.write('\r'), 120);
    }
    s.focus();
  }
  // i comandi che non ci stanno finiscono nel menu ⋯ (che c'è solo se serve)
  function layoutBar() {
    if (bar.hidden) return;
    const btns = [...bar.querySelectorAll('[data-cmd]')], more = bar.querySelector('[data-more]');
    for (const b of btns) b.hidden = false;
    more.hidden = true;
    if (bar.scrollWidth <= bar.clientWidth) return;
    more.hidden = false;
    for (let i = btns.length - 1; i >= 0 && bar.scrollWidth > bar.clientWidth; i--) btns[i].hidden = true;
  }
  new ResizeObserver(() => layoutBar()).observe(bar);
  function renderBar() {
    const s = shown;
    const agent = agentOfTag(s?.info.tag);
    const list = agent && alive(s) ? commandsOf(agent, t) : [];
    bar.hidden = !list.length;
    area.classList.toggle('agents-with-cmds', !bar.hidden);
    const btn = (c, i) => `<button type="button" class="btn btn-ghost btn-sm agents-cmd" data-cmd="${i}" title="${ui.esc(c.key ? t('cmdKey', { key: c.key }) : t('cmdText', { text: c.text }))}">${ui.esc(c.label)}</button>`;
    bar.innerHTML = list.map(btn).join('')
      + `<button type="button" class="btn btn-ghost btn-sm agents-more" data-more title="${ui.esc(t('cmdMore'))}" aria-label="${ui.esc(t('cmdMore'))}">${ui.icon('ellipsis')}</button>`;
    layoutBar();
    bar.onclick = e => {
      const b = e.target.closest('[data-cmd]');
      if (b) { sendCommand(s, list[Number(b.dataset.cmd)], e.altKey); return; }
      const more = e.target.closest('[data-more]');
      if (more) {
        const r = more.getBoundingClientRect();
        const hidden = [...bar.querySelectorAll('[data-cmd]')].filter(x => x.hidden).map(x => list[Number(x.dataset.cmd)]);
        ui.contextMenu(r.left, r.bottom + 2, hidden.map(c => ({ label: c.label, action: () => sendCommand(s, c) })));
      }
    };
  }

  async function attach(info) {
    if (sessions.has(info.id)) return sessions.get(info.id);
    term ||= await import('/ext/terminal/addon.js');
    const el = document.createElement('div');
    el.className = 'agents-pane';
    el.hidden = true;
    area.appendChild(el);
    const s = await term.attachSession({
      api: tapi, info, el, exitedText: code => t('exited', { code: code ?? '?' }),
      onInfo: x => { if (shown === x) { renderBar(); onChange(); } },
      onExit: x => { if (shown === x) renderBar(); onChange(); },
      onGone: x => gone(x),
    });
    sessions.set(info.id, s);
    return s;
  }
  function gone(s) {
    s.el.remove();
    sessions.delete(s.info.id);
    if (shown === s) { shown = null; renderBar(); }
    onChange({ gone: s });
  }
  function show(s, focus = true) {
    shown = s;
    for (const x of sessions.values()) x.el.hidden = x !== s;
    renderBar();
    requestAnimationFrame(() => { s.fit(); if (focus) s.focus(); });
    onChange();
  }
  new MutationObserver(() => setTimeout(() => { for (const s of sessions.values()) s.setTheme(); }, 50))
    .observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  listeners.add(() => renderBar());
  return {
    sessions, attach, show, renderBar,
    get shown() { return shown; },
    fit: () => { if (shown && !shown.el.hidden) shown.fit(); },
    size: () => ({ cols: Math.max(20, Math.floor((area.clientWidth || 600) / 8)), rows: Math.max(5, Math.floor((area.clientHeight || 300) / 16)) }),
    async close(s) {
      if (!s.info.exited && !await askConfirm(ui, t('closeSession'), t('closeRunning', { title: s.info.title }), t('closeOk'))) return;
      // chiusa qui: dopo un riavvio di Kelbo non si riapre
      api?.post('/closed', { session: s.info.id }).catch(() => {});
      await s.close();
    },
  };
}

// sessione dell'agente aperta (nel progetto, con la stessa etichetta) o una nuova dal backend
async function startIn(view, { api, tapi, agent, project, section = null, prompt = null, context = null, title = null, fresh = false, ui }) {
  const t = T();
  const tag = tagOf(agent, section);
  if (!fresh) {
    const open = [...view.sessions.values()].filter(s => s.info.tag === tag && s.info.projectId === project && !s.info.exited).at(-1);
    if (open) { view.show(open); return open; }
    try {
      const other = (await tapi.get('/sessions')).sessions.filter(s => s.tag === tag && s.projectId === project && !s.exited).at(-1);
      if (other) { const s = await view.attach(other); view.show(s); return s; }
    } catch { /* nessuna */ }
  }
  const r = await api.post('/start', { agent: agent.id, project, section, prompt, context, title, ...view.size() });
  if (!r.mcp && agent.mcp !== false) ui.toast(t('noMcp'), 'info');
  const s = await view.attach(r.session);
  view.show(s);
  // tipo "altro": il pre-prompt incollato quando il programma è pronto, senza inviarlo
  if (r.input) setTimeout(() => { if (!s.info.exited) { s.term.paste(r.input); s.focus(); } }, 1500);
  return s;
}

// ---- conferma nel dialog di Kelbo (non in quello del browser) ----
function askConfirm(ui, title, message, ok) {
  return new Promise(resolve => {
    let done = false;
    const finish = v => { if (done) return; done = true; document.removeEventListener('ui:modal', onModal); resolve(v); };
    const onModal = e => { if (!e.detail?.open) finish(false); };
    ui.openModal(title, `<p class="agents-help">${ui.esc(message)}</p>`,
      `<button class="btn btn-ghost" data-ask-cancel>${ui.esc(T()('cancel'))}</button><button class="btn btn-danger" data-ask-ok>${ui.esc(ok)}</button>`);
    const root = document.getElementById('modal');
    const okBtn = root?.querySelector('[data-ask-ok]');
    if (!okBtn) { finish(false); return; }
    root.querySelector('[data-ask-cancel]').addEventListener('click', () => ui.closeModal());
    okBtn.addEventListener('click', () => { finish(true); ui.closeModal(); });
    okBtn.focus();
    setTimeout(() => document.addEventListener('ui:modal', onModal));
  });
}

// ---- conversazioni precedenti di un progetto (dai file degli agenti): riprese in una vista ----
const when = ms => { try { return new Intl.DateTimeFormat(document.documentElement.lang || undefined, { dateStyle: 'short', timeStyle: 'short' }).format(new Date(ms)); } catch { return ''; } };
async function pastItems({ ui, api, tapi, view, project, section, onShown = () => {} }) {
  const t = T();
  let list = [];
  try { list = (await api.get(`/history?project=${encodeURIComponent(project)}`)).conversations || []; } catch (e) { ui.toast(e.message, 'error'); return []; }
  const agents = store.list || [];
  const name = id => agents.find(a => a.id === id)?.name || '';
  return list.slice(0, 25).map(c => ({
    icon: c.session ? 'sparkles' : 'history',
    label: `${name(c.agent)} · ${c.title} · ${when(c.updated)}`,
    action: async () => {
      try {
        let info = null;
        if (c.session) info = ((await tapi.get('/sessions')).sessions || []).find(x => x.id === c.session) || null;
        if (!info) info = (await api.post('/resume', { agent: c.agent, project, id: c.id, section: section ?? c.section ?? null, title: c.title, ...view.size() })).session;
        view.show(await view.attach(info));
        onShown();
      } catch (e) { ui.toast(e.message, 'error'); }
    },
  }));
}

// ---- configurazione degli agenti ----
// comando di ogni tipo, quando il campo è vuoto
const DEFAULT_COMMAND = { claude: 'claude', codex: 'codex', gemini: 'gemini', copilot: 'copilot' };
const newId = () => Math.random().toString(36).slice(2, 10).padEnd(8, '0');
// nel dialog di Kelbo (da qualunque punto, anche dal pulsante nell'header) o dove dice mount (show:
// dove disegnare, close: dopo il salvataggio o l'annullamento). Sempre sull'elenco del server, mai
// su quello in memoria: salvare sostituisce tutti gli agenti
export async function configure(ui, api, onSaved = () => {}, mount = null) {
  const t = T();
  const { esc } = ui;
  let agents;
  try { agents = await loadAgents(api, true); } catch (e) { ui.toast(e.message, 'error'); return; }
  const place = mount || {
    show: (title, body, footer) => { ui.openModal(title, body, footer); const m = document.getElementById('modal'); m?.classList.add('modal-wide'); return m; },
    close: () => ui.closeModal(),
  };
  const opt = (p, cur) => `<option value="${p}"${p === cur ? ' selected' : ''}>${esc(t(`profile.${p}`))}</option>`;
  const row = a => `<div class="agents-agent" data-id="${esc(a.id)}">
      <div class="agents-agent-main">
        <input class="form-input form-input-sm" data-f="name" value="${esc(a.name || '')}" placeholder="${esc(t('agentName'))}" aria-label="${esc(t('agentName'))}" maxlength="40">
        <input class="form-input form-input-sm agents-mono" data-f="command" value="${esc(a.command || '')}" placeholder="${esc(t('agentCommand'))}" aria-label="${esc(t('agentCommand'))}" maxlength="2000" spellcheck="false">
        <button type="button" class="btn btn-ghost btn-sm" data-del title="${esc(t('remove'))}" aria-label="${esc(t('remove'))}">${ui.icon('trash-2')}</button>
      </div>
      <label class="agents-agent-profile">${esc(t('agentProfile'))}
        <select class="form-input form-input-sm" data-f="profile" ${a.profile ? 'data-picked' : ''}>${PROFILES.map(p => opt(p, a.profile || guessProfile(a.command))).join('')}</select>
      </label>
      <label class="agents-check"><input type="checkbox" data-f="mcp"${a.mcp === false ? '' : ' checked'}> ${esc(t('mcp'))}</label>
      <div class="agents-agent-refs">
        <label>${esc(t('mention'))} <input class="form-input form-input-sm agents-mono" data-f="mention" value="${esc(a.mention ?? '@{path}')}" maxlength="200" spellcheck="false"></label>
        <label>${esc(t('mentionLines'))} <input class="form-input form-input-sm agents-mono" data-f="mentionLines" value="${esc(a.mentionLines ?? '@{path}#{start}-{end}')}" maxlength="200" spellcheck="false"></label>
      </div>
      <label class="agents-agent-cmds">${esc(t('cmds'))}
        <textarea class="form-input form-input-sm agents-mono" data-f="commands" rows="4" spellcheck="false"${Array.isArray(a.commands) ? ' data-own' : ''}>${esc(commandsToText(commandsOf({ ...a, profile: a.profile || guessProfile(a.command) }, t)))}</textarea>
        <button type="button" class="btn btn-ghost btn-sm" data-presets>${ui.icon('rotate-ccw')} ${esc(t('cmdsPresets'))}</button>
      </label>
    </div>`;
  const root = place.show(t('configureTitle'), `${store.terminalReady ? '' : `<p class="agents-warn">${esc(t('terminalOld'))}</p>`}<div class="agents-config">
      <p class="agents-help">${esc(t('configureHelp'))}</p>
      <div data-agents>${agents.map(row).join('')}</div>
      <button type="button" class="btn btn-ghost btn-sm" data-add>${ui.icon('plus')} ${esc(t('add'))}</button>
      <p class="agents-help">${esc(t('profileHelp'))}</p>
      <p class="agents-help">${esc(t('mcpHelp'))}</p>
      <p class="agents-help">${esc(t('mentionHelp'))}</p>
      <p class="agents-help">${esc(t('cmdsHelp', { keys: Object.keys(KEY_SEQ).join(', ') }))}</p>
    </div>`,
  `<button class="btn btn-ghost" data-cancel-agents>${esc(t('cancel'))}</button><button class="btn btn-primary" data-save-agents>${ui.icon('save')} ${esc(t('save'))}</button>`);
  const box = root?.querySelector('.agents-config');
  if (!box) return; // un dialog del core è aperto: questo aspetta dietro di lui
  const list = box.querySelector('[data-agents]');
  if (!agents.length) list.insertAdjacentHTML('beforeend', row({ id: newId() }));
  root.querySelector('[data-cancel-agents]').addEventListener('click', () => place.close());
  box.addEventListener('click', e => {
    if (e.target.closest('[data-add]')) { list.insertAdjacentHTML('beforeend', row({ id: newId() })); list.lastElementChild.querySelector('[data-f="name"]').focus(); }
    const del = e.target.closest('[data-del]');
    if (del) del.closest('.agents-agent').remove();
    const pre = e.target.closest('[data-presets]');
    if (pre) {
      const el = pre.closest('.agents-agent');
      const ta = el.querySelector('[data-f="commands"]');
      ta.value = commandsToText(presetsOf(el.querySelector('[data-f="profile"]').value, t));
      ta.removeAttribute('data-own');
    }
  });
  // il tipo segue il comando finché non lo si sceglie; i comandi rapidi seguono il tipo finché
  // non li si cambia (poi sono una lista dell'agente)
  const follow = el => {
    const ta = el.querySelector('[data-f="commands"]');
    if (!ta.hasAttribute('data-own')) ta.value = commandsToText(presetsOf(el.querySelector('[data-f="profile"]').value, t));
  };
  box.addEventListener('input', e => {
    const el = e.target.closest('.agents-agent');
    if (e.target.dataset.f === 'commands') e.target.setAttribute('data-own', '');
    if (e.target.dataset.f !== 'command') return;
    const sel = el.querySelector('[data-f="profile"]');
    if (!sel.hasAttribute('data-picked')) { sel.value = guessProfile(e.target.value); follow(el); }
  });
  // il tipo scelto compila nome e comando, se sono vuoti
  box.addEventListener('change', e => {
    if (e.target.dataset.f !== 'profile') return;
    const el = e.target.closest('.agents-agent');
    e.target.setAttribute('data-picked', '');
    const p = e.target.value;
    const name = el.querySelector('[data-f="name"]'), command = el.querySelector('[data-f="command"]');
    if (!name.value.trim() && p !== 'other') name.value = t(`profile.${p}`);
    if (!command.value.trim() && DEFAULT_COMMAND[p]) command.value = DEFAULT_COMMAND[p];
    follow(el);
  });
  root.querySelector('[data-save-agents]').addEventListener('click', async () => {
    const next = [...list.querySelectorAll('.agents-agent')].map(el => {
      const v = f => el.querySelector(`[data-f="${f}"]`).value;
      const command = v('command').trim(), profile = v('profile'), commands = textToCommands(v('commands'));
      // non cambiati o uguali a quelli del suo tipo: nessuna lista propria (seguono i predefiniti)
      const same = !el.querySelector('[data-f="commands"]').hasAttribute('data-own') || JSON.stringify(commands) === JSON.stringify(presetsOf(profile, t));
      return { id: el.dataset.id, name: v('name').trim(), command, profile, mcp: el.querySelector('[data-f="mcp"]').checked, mention: v('mention'), mentionLines: v('mentionLines'), ...(same ? {} : { commands }) };
    }).filter(a => a.name || a.command);
    try {
      store.list = (await api.put('/agents', { agents: next })).agents;
      for (const fn of listeners) fn();
      place.close();
      ui.toast(t('saved'), 'success');
      onSaved();
    } catch (e) { ui.toast(e.message, 'error'); }
  });
}

// ---- istruzioni di una sezione per un progetto: quelle scritte qui o le predefinite ----
async function editInstructions(ui, api, { project, projectLabel, section, sectionLabel, defaults = '' }) {
  const t = T();
  const { esc } = ui;
  let own = '';
  try { own = (await api.get(`/prompts?project=${encodeURIComponent(project)}`)).prompts?.[section] || ''; } catch (e) { ui.toast(e.message, 'error'); return; }
  ui.openModal(t('instructionsTitle', { section: sectionLabel || section, project: projectLabel || project }), `<div class="agents-config">
      <p class="agents-help">${esc(t('instructionsHelp'))}</p>
      <textarea class="form-input agents-prompt" data-prompt rows="12" maxlength="20000" placeholder="${esc(defaults)}">${esc(own || defaults)}</textarea>
    </div>`,
  `<button class="btn btn-ghost" data-prompt-default>${ui.icon('rotate-ccw')} ${esc(t('instructionsDefault'))}</button><span style="flex:1"></span>
   <button class="btn btn-ghost" data-prompt-cancel>${esc(t('cancel'))}</button><button class="btn btn-primary" data-prompt-save>${ui.icon('save')} ${esc(t('save'))}</button>`);
  const ta = document.querySelector('[data-prompt]');
  const save = async text => {
    try {
      // uguali alle predefinite: nessuna propria (seguono quelle della sezione)
      await api.put('/prompts', { project, section, prompt: text.trim() === defaults.trim() ? '' : text });
      ui.closeModal();
      ui.toast(t('instructionsSaved'), 'success');
    } catch (e) { ui.toast(e.message, 'error'); }
  };
  document.querySelector('[data-prompt-cancel]').addEventListener('click', () => ui.closeModal());
  document.querySelector('[data-prompt-default]').addEventListener('click', () => save(''));
  document.querySelector('[data-prompt-save]').addEventListener('click', () => save(ta.value));
}

// ---- openAgent: dalle altre sezioni (CONTRACT.md), in un pannello laterale della pagina ----
// uno solo per la pagina, anche tra le copie del modulo
// il pannello sta dentro la sezione che lo apre (sotto le sue tab, nascosto con lei); fuori da
// una sezione, sotto l'header della pagina
function placeDrawer(d, opts = {}) {
  const host = opts.anchor?.closest?.('.ext-panel')
    || (opts.section && document.getElementById(`ext-panel-${opts.section}`))
    || [...document.querySelectorAll('.ext-panel')].find(p => p.offsetParent !== null)
    || document.body;
  if (host !== document.body && getComputedStyle(host).position === 'static') host.style.position = 'relative';
  d.el.classList.toggle('agents-in', host !== document.body);
  if (d.el.parentElement !== host) { host.appendChild(d.el); requestAnimationFrame(() => d.view.fit()); }
  d.host = host;
}

function getDrawer(ctx) {
  if (store.drawer?.el.isConnected) return store.drawer;
  const t = T();
  const ui = ctx.ui;
  const el = document.createElement('aside');
  el.className = 'agents-drawer';
  el.hidden = true;
  el.innerHTML = `<div class="agents-drawer-head"><span class="agents-drawer-icon">${ui.icon('sparkles')}</span><span class="agents-drawer-title" data-title></span>
      <span class="agents-drawer-actions" data-actions></span>
      <button type="button" class="btn btn-ghost btn-sm" data-hide title="${ui.esc(t('hide'))}" aria-label="${ui.esc(t('hide'))}">${ui.icon('x')}</button></div>
    <div class="agents-drawer-body" data-body></div>`;
  document.body.appendChild(el);
  const d = { el, host: document.body, ui, api: ctx.apiFor('agents'), tapi: ctx.apiFor('terminal'), call: null };
  d.view = agentView({ ui, tapi: d.tapi, api: d.api, body: el.querySelector('[data-body]'), onChange: () => header(d) });
  el.querySelector('[data-hide]').addEventListener('click', () => { el.hidden = true; });
  // con un dialog aperto (istruzioni, configurazione) il pannello si abbassa sotto di lui
  document.addEventListener('ui:modal', e => el.classList.toggle('agents-under', !!e.detail?.open));
  new ResizeObserver(() => d.view.fit()).observe(el);
  store.drawer = d;
  return d;
}
function header(d) {
  const t = T();
  const s = d.view.shown;
  d.el.querySelector('[data-title]').textContent = s ? `${s.info.title}${s.info.exited ? ` · ${t('ended')}` : ''}` : t('pane');
  const c = d.call;
  const acts = [
    ...(c?.section ? [{ icon: 'file-text', title: t('instructions'), run: () => editInstructions(d.ui, d.api, c) }] : []),
    ...(c ? [{ icon: 'plus', title: t('newSession', { agent: c.agent.name }), run: () => startIn(d.view, { ...c, api: d.api, tapi: d.tapi, ui: d.ui, fresh: true }).catch(e => d.ui.toast(e.message, 'error')) }] : []),
    { icon: 'list', title: t('allSessions'), run: e => sessionsMenu(d, e.currentTarget) },
    { icon: 'settings', title: t('configure'), run: () => configure(d.ui, d.api) },
    ...(s ? [{ icon: 'trash-2', title: t('closeSession'), run: () => d.view.close(s).then(() => { if (!d.view.shown) d.el.hidden = true; }) }] : []),
  ];
  const box = d.el.querySelector('[data-actions]');
  box.replaceChildren(...acts.map(a => {
    const b = document.createElement('button');
    b.type = 'button'; b.className = 'btn btn-ghost btn-sm'; b.title = a.title; b.setAttribute('aria-label', a.title);
    b.innerHTML = d.ui.icon(a.icon);
    b.addEventListener('click', a.run);
    return b;
  }));
}

// sessioni degli agenti aperte da tutte le sezioni tranne l'editor (che ha le sue nel riquadro),
// anche terminate finché non si chiudono: una scelta si mostra nel pannello
async function sessionsMenu(d, anchor) {
  const t = T();
  let list = [];
  try { list = ((await d.tapi.get('/sessions')).sessions || []).filter(x => x.tag?.startsWith('agents:') && !x.tag.endsWith(':editor')); } catch (e) { d.ui.toast(e.message, 'error'); return; }
  const r = anchor.getBoundingClientRect();
  const open = list.map(x => ({ icon: 'sparkles', label: `${x.title}${x.exited ? ` · ${t('ended')}` : ''}`, action: async () => { try { d.view.show(await d.view.attach(x)); } catch (e) { d.ui.toast(e.message, 'error'); } header(d); } }));
  // le precedenti del progetto mostrato (escluse quelle già aperte)
  const project = d.call?.project || d.view.shown?.info.projectId || null;
  const past = project ? (await pastItems({ ui: d.ui, api: d.api, tapi: d.tapi, view: d.view, project, section: d.call?.section ?? null, onShown: () => header(d) })).filter(i => i.icon === 'history') : [];
  d.ui.contextMenu(r.left, r.bottom + 2, [
    ...(open.length ? open : [{ label: t('noSessions'), disabled: true }]),
    ...(past.length ? ['separator', { label: t('past'), disabled: true }, ...past] : []),
  ]);
}

/**
 * Apre un agente nel progetto, con le istruzioni e il contesto di una sezione (CONTRACT.md).
 * opts: { project, section?, sectionLabel?, prompt?, context?, title?, agent?, anchor? }
 */
export async function openAgent(ctx, opts = {}) {
  const t = T();
  const d = getDrawer(ctx);
  const agents = await loadAgents(d.api);
  if (!agents.length) { configure(d.ui, d.api); return null; }
  const pick = opts.agent ? agents.find(a => a.id === opts.agent) : agents.length === 1 ? agents[0] : null;
  if (!pick) {
    // più agenti: si sceglie (menu accanto al pulsante che lo apre, se c'è)
    const r = opts.anchor?.getBoundingClientRect?.() || { left: innerWidth / 2 - 100, bottom: innerHeight / 3 };
    return new Promise(resolve => d.ui.contextMenu(r.left, r.bottom + 2, [
      ...agents.map(a => ({ icon: 'sparkles', label: a.name, action: () => resolve(openAgent(ctx, { ...opts, agent: a.id })) })),
      'separator', { icon: 'settings', label: t('configure'), action: () => { configure(d.ui, d.api); resolve(null); } },
    ]));
  }
  let projectLabel = opts.project;
  try { projectLabel = (await ctx.projects.load()).projects.find(p => p.id === opts.project)?.label || projectLabel; } catch { /* solo l'id */ }
  placeDrawer(d, opts);
  d.call = { agent: pick, project: opts.project, projectLabel, section: opts.section || null, sectionLabel: opts.sectionLabel || null, defaults: opts.prompt || '', prompt: opts.prompt || null, context: opts.context || null, title: opts.title || null };
  d.el.hidden = false;
  try { return await startIn(d.view, { ...d.call, api: d.api, tapi: d.tapi, ui: d.ui }); } catch (e) { d.ui.toast(e.message, 'error'); return null; } finally { header(d); }
}

// ---- add-on dell'editor: il riquadro a destra, il pulsante nella barra di stato, il
// riferimento al file dal menu del codice ----
function editorAddon(ctx, editor) {
  const t = ctx.t;
  const ui = ctx.ui;
  const tapi = ctx.apiFor('terminal');
  const pane = editor.dockPane({ id: 'agent', title: t('pane'), icon: 'sparkles', side: 'right' });
  pane.body.classList.add('agents-dock');
  const view = agentView({ ui, tapi, api: ctx.api, body: pane.body, onChange: ev => { if (ev?.gone && !view.shown) pane.close(); header(); editor.refresh(); } });
  pane.onResize(() => view.fit());
  pane.onClose(() => editor.refresh());
  let agents = [];
  const reload = async force => { agents = await loadAgents(ctx.api, force); editor.refresh(); view.renderBar(); };
  listeners.add(() => { agents = store.list || []; editor.refresh(); });
  const projectName = async id => { try { return (await ctx.projects.load()).projects.find(p => p.id === id)?.label || id; } catch { return id; } };

  function header() {
    const s = view.shown;
    pane.title(s ? `${s.info.title}${s.info.exited ? ` · ${t('ended')}` : ''}` : t('pane'));
    const project = s?.info.projectId ?? editor.target()?.project ?? null;
    const list = [...view.sessions.values()].filter(x => x.info.projectId === project);
    pane.actions([
      ...(list.length > 1 ? [{ icon: 'list', label: String(list.length), title: t('sessions'), action: a => ui.contextMenu(a.x, a.y, list.map(x => ({ icon: 'sparkles', label: `${x.info.title}${x.info.exited ? ` · ${t('ended')}` : ''}`, action: () => { pane.show(); view.show(x); } }))) }] : []),
      { icon: 'sparkles', title: t('agents'), action: a => agentMenu(a) },
      ...(project ? [{ icon: 'file-text', title: t('instructions'), action: async () => editInstructions(ui, ctx.api, { project, projectLabel: await projectName(project), section: 'editor', sectionLabel: t('section.editor') }) }] : []),
      ...(s ? [{ icon: 'trash-2', title: t('closeSession'), action: () => view.close(s) }] : []),
    ]);
  }
  async function run(agent, target = editor.target(), fresh = false) {
    if (!target?.project) return;
    try {
      pane.show();
      const label = await projectName(target.project);
      await startIn(view, { api: ctx.api, tapi, ui, agent, project: target.project, section: 'editor', title: label, fresh, context: target.path ? { file: target.path } : null });
    } catch (e) { ui.toast(e.message, 'error'); }
    header();
  }
  function agentMenu(anchor, target = editor.target()) {
    ui.contextMenu(anchor.x, anchor.bottom ?? anchor.y, [
      ...agents.map(a => ({ icon: 'sparkles', label: a.name, action: () => run(a, target) })),
      ...(agents.length && target?.project ? [{ icon: 'history', label: t('past'), action: () => pastMenu(anchor, target.project) }] : []),
      ...(agents.length ? ['separator'] : []),
      { icon: 'settings', label: t('configure'), action: () => configure(ui, ctx.api) },
    ]);
  }
  async function pastMenu(anchor, project) {
    const items = await pastItems({ ui, api: ctx.api, tapi, view, project, section: 'editor', onShown: () => { pane.show(); header(); } });
    ui.contextMenu(anchor.x, anchor.bottom ?? anchor.y, items.length ? items : [{ label: t('noPast'), disabled: true }]);
  }
  // l'agente a cui mandare i riferimenti: quello mostrato, altrimenti l'ultimo aperto nel progetto
  function currentAgent(project) {
    const pick = s => { const a = s && !s.info.exited && s.info.projectId === project ? agentOfTag(s.info.tag) : null; return a ? { agent: a, session: s } : null; };
    return pick(view.shown) || [...view.sessions.values()].reverse().map(pick).find(Boolean) || null;
  }
  // riferimento al file (e alle righe selezionate) scritto nell'agente, senza inviarlo
  function sendRef(target) {
    const cur = target?.path && currentAgent(target.project);
    if (!cur) return;
    if (target.dirty) ui.toast(t('unsaved'), 'info');
    cur.session.write(`${mentionFor(cur.agent, target)} `);
    pane.show();
    view.show(cur.session);
  }
  // sessioni aperte prima di ricaricare la pagina (dell'editor: etichetta con la sezione "editor")
  async function sync() {
    try {
      for (const si of (await tapi.get('/sessions')).sessions) if (si.tag?.startsWith('agents:') && si.tag.endsWith(':editor')) await view.attach(si);
    } catch { /* nessuna */ }
    editor.refresh();
  }

  editor.addStatusAction({
    id: 'agent', icon: 'sparkles',
    label: () => (agents.length === 1 ? agents[0].name : t('pane')),
    title: () => (agents.length === 1 ? t('runAgent', { agent: agents[0].name }) : agents.length ? t('agentsTitle') : t('configureTitle')),
    when: target => !!target?.project,
    active: target => pane.open && view.shown?.info.projectId === target.project,
    run: (target, anchor) => {
      if (!agents.length) configure(ui, ctx.api);
      else if (agents.length === 1) run(agents[0], target);
      else agentMenu(anchor, target);
    },
  });
  editor.addCodeAction({
    id: 'agent-ref', icon: 'at-sign',
    label: target => t(target.selection ? 'sendLines' : 'sendFile', { agent: currentAgent(target.project)?.agent.name || '' }),
    when: target => !!target?.path && !!currentAgent(target.project),
    run: target => sendRef(target),
  });
  reload().then(sync);
}

// ---- add-on del Database (db-client, punti database-menu e table-menu): "Chiedi all'agente"
// nel menu di un database e di una tabella, nel progetto della connessione (o in uno scelto) ----
function dbAddon(ctx, db) {
  const t = ctx.t;
  async function ask(target, anchor = null) {
    const conn = db.connections().find(c => c.id === target.connection);
    let project = conn?.projectId || null;
    if (!project) {
      let list = [];
      try { list = (await ctx.projects.load()).projects || []; } catch { /* nessuno */ }
      if (!list.length) { ctx.ui.toast(t('db.noProjects'), 'error'); return; }
      project = list.length === 1 ? list[0].id : await new Promise(resolve => ctx.ui.contextMenu(innerWidth / 2 - 120, innerHeight / 3, [
        { label: t('db.pickProject'), disabled: true },
        ...list.map(p => ({ icon: 'folder', label: p.label, action: () => resolve(p.id) })),
      ]));
      if (!project) return;
    }
    const context = { connection: conn?.label || target.connection, engine: target.engine || conn?.engine || '', database: target.database, ...(target.table ? { [target.view ? 'view' : 'table']: target.table } : {}), ...(target.readOnly || conn?.readOnly ? { readOnly: true } : {}) };
    await openAgent(ctx, {
      project, section: 'db-client', sectionLabel: t('db.section'), prompt: t('db.prompt'), context,
      title: target.table ? `${target.database}.${target.table}` : target.database || conn?.label || target.connection, anchor,
    });
  }
  const item = { icon: 'sparkles', label: () => t('db.ask'), run: target => { ask(target).catch(e => ctx.ui.toast(e.message, 'error')); } };
  db.addMenuItem('database', item);
  db.addMenuItem('table', item);
  // pulsante nell'intestazione della connessione (db-client 1.5 e successivi)
  db.addButton?.({ icon: 'sparkles', label: () => t('db.ask'), title: () => t('db.askTitle'), run: (target, button) => { ask(target, button).catch(e => ctx.ui.toast(e.message, 'error')); } });
}

export default {
  activate(ctx, host) {
    if (ctx.host === 'editor') editorAddon(ctx, host);
    else if (ctx.host === 'db-client') dbAddon(ctx, host);
  },
};
