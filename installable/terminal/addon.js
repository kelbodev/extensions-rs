// Add-on facoltativo di due estensioni (lo stesso modulo, ctx.host dice quale):
// - NPM (punto script-actions): "Esegui nella shell" sulla riga di ogni script apre un terminale
//   nella cartella del progetto e ci lancia lo script (npm run …), dove si può interagire,
//   interromperlo con Ctrl+C e rilanciarlo con ↑; prima avvia i tunnel del progetto
// - Editor (punti dock e actions): il terminale del progetto sotto il codice e gli agenti
//   decisi dall'utente (nome e comando, scritti nella shell come li scriverebbe lui), a cui
//   mandare il riferimento al file e alle righe selezionate
// Qui anche ciò che il pannello Terminale condivide (xterm.js, colori del tema).

const ANSI = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];

// colori dal tema attivo (variabili --terminal-* e --ansi-*)
export function termTheme() {
  const cs = getComputedStyle(document.documentElement);
  const v = name => cs.getPropertyValue(name).trim();
  const th = { background: v('--terminal-bg') || '#0d1117', foreground: v('--terminal-text') || '#e6edf3', cursor: v('--accent') || '#388bfd', selectionBackground: 'rgba(56,139,253,.35)' };
  for (const c of ANSI) {
    const cap = c[0].toUpperCase() + c.slice(1);
    th[c] = v(`--ansi-${c}`) || undefined;
    th[`bright${cap}`] = v(`--ansi-bright-${c}`) || undefined;
  }
  return th;
}
export const termFont = () => getComputedStyle(document.documentElement).getPropertyValue('--font').trim() || 'ui-monospace, Menlo, Consolas, monospace';

// xterm.js dal backend dell'estensione (stesso server: CSP rispettata, niente CDN)
let xtermLoading = null;
export function loadXterm() {
  if (!document.getElementById('kelbo-xterm-css')) {
    const link = document.createElement('link');
    link.id = 'kelbo-xterm-css'; link.rel = 'stylesheet'; link.href = '/api/ext/terminal/vendor/xterm.css';
    document.head.appendChild(link);
  }
  xtermLoading ||= Promise.all([import('/api/ext/terminal/vendor/xterm.mjs'), import('/api/ext/terminal/vendor/addon-fit.mjs')])
    .then(([{ Terminal }, { FitAddon }]) => ({ Terminal, FitAddon }))
    .catch(e => { xtermLoading = null; throw e; });
  return xtermLoading;
}

// riferimento al file per un agente: {path} {line} {start} {end} nel modello dell'agente
export function mentionFor(agent, target) {
  const sel = target.selection;
  const tpl = sel && agent.mentionLines ? agent.mentionLines : agent.mention || '@{path}';
  const vals = { path: target.path, line: target.line ?? 1, start: sel?.start ?? target.line ?? 1, end: sel?.end ?? target.line ?? 1 };
  return tpl.replace(/\{(path|line|start|end)\}/g, (_, k) => String(vals[k]));
}

function npmAddon(ctx, npm) {
  npm.addScriptAction({
    icon: 'square-terminal',
    label: ctx.t('addon.runInShell'),
    title: target => ctx.t('addon.runInShellTitle', { command: target.command }),
    run: async target => {
      // prima, come "Esegui" di NPM: i tunnel collegati al progetto (NPM ≥ 1.2); uno che non
      // parte non blocca lo script, ma lo si dice
      if (target.prepare) {
        try {
          const { failed } = await target.prepare();
          for (const reason of failed || []) ctx.ui.toast(ctx.t('addon.tunnelFailed', { reason }), 'error');
        } catch (e) { ctx.ui.toast(ctx.t('addon.tunnelFailed', { reason: e.message }), 'error'); }
      }
      ctx.open('terminal', { project: target.projectId, command: target.command });
    },
  });
}

// ---- comandi rapidi degli agenti: tasti inviati subito, testi scritti e inviati (Alt+clic: solo
// scritti). Senza una lista propria un agente ha quella del suo tipo, riconosciuto dal comando ----
const KEY_SEQ = {
  esc: '\x1b', 'shift-tab': '\x1b[Z', tab: '\t', enter: '\r', 'ctrl-c': '\x03', 'ctrl-d': '\x04', 'ctrl-l': '\x0c',
  'ctrl-o': '\x0f', 'ctrl-r': '\x12', 'ctrl-t': '\x14', 'ctrl-y': '\x19', up: '\x1b[A', down: '\x1b[B',
};
const slash = list => list.map(c => ({ label: c, text: c }));
const PRESETS = {
  claude: t => [{ label: t('ed.cmdMode'), key: 'shift-tab' }, { label: t('ed.cmdStop'), key: 'esc' },
    ...slash(['/clear', '/compact', '/model', '/permissions', '/resume', '/review', '/init', '/cost'])],
  codex: t => [{ label: t('ed.cmdStop'), key: 'esc' }, ...slash(['/model', '/approvals', '/new', '/compact', '/diff', '/status', '/init'])],
  gemini: t => [{ label: 'YOLO', key: 'ctrl-y' }, { label: t('ed.cmdStop'), key: 'esc' }, ...slash(['/clear', '/compress', '/chat', '/memory', '/tools', '/stats'])],
};
function agentKind(command) {
  const first = String(command || '').trim().split(/\s+/).find(w => !/^[A-Za-z_][A-Za-z0-9_]*=/.test(w) && w !== 'npx' && w !== 'exec') || '';
  const base = first.split(/[\\/]/).pop().replace(/\.(cmd|exe|ps1)$/i, '').toLowerCase();
  return Object.keys(PRESETS).find(k => base === k || base.startsWith(`${k}-`)) || null;
}
const presetsOf = (agent, t) => { const k = agentKind(agent?.command); return k ? PRESETS[k](t) : []; };
const commandsOf = (agent, t) => (Array.isArray(agent?.commands) ? agent.commands : presetsOf(agent, t));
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

function editorAddon(ctx, editor) {
  const { t } = ctx;
  const { esc, toast } = ctx.ui;
  let agents = [];
  const sessions = new Map(); // id → { info, term, fit, el, closeStream, queue, sending }
  let xt = null;
  // due riquadri: le shell sotto il codice, gli agenti a destra (con un editor che non ha il lato
  // destro finiscono anche loro sotto); ognuno mostra una sessione alla volta
  const isAgent = s => !!s?.info.tag?.startsWith('agent:');
  const mkPane = (id, title, ic, side) => {
    const pane = editor.dockPane({ id, title, icon: ic, side });
    const area = document.createElement('div');
    area.className = 'term-ed';
    pane.body.appendChild(area);
    return { pane, area, shown: null, agent: side === 'right' };
  };
  const shellP = mkPane('terminal', t('ed.pane'), 'terminal');
  const agentP = mkPane('agent', t('ed.agent'), 'bot', 'right');
  // barra dei comandi rapidi sopra il terminale dell'agente
  const bar = document.createElement('div');
  bar.className = 'term-ed-cmds';
  bar.hidden = true;
  agentP.pane.body.prepend(bar);
  function sendCommand(s, c, pasteOnly = false) {
    if (!alive(s)) return;
    if (c.key) s.write(KEY_SEQ[c.key] || '');
    else {
      s.write(c.text);
      // l'Invio a parte: scritto insieme al testo, alcune CLI lo prendono come un incolla (a capo)
      if (!pasteOnly) setTimeout(() => s.write('\r'), 120);
    }
    s.term.focus();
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
    const s = agentP.shown;
    const id = s?.info.tag?.startsWith('agent:') ? s.info.tag.slice(6) : null;
    const agent = id && agents.find(a => a.id === id);
    const list = agent && alive(s) ? commandsOf(agent, t) : [];
    bar.hidden = !list.length;
    agentP.area.classList.toggle('term-ed-with-cmds', !bar.hidden);
    const btn = (c, i) => `<button type="button" class="btn btn-ghost btn-sm term-ed-cmd" data-cmd="${i}" title="${esc(c.key ? t('ed.cmdKey', { key: c.key }) : t('ed.cmdText', { text: c.text }))}">${esc(c.label)}</button>`;
    bar.innerHTML = list.map(btn).join('')
      + `<button type="button" class="btn btn-ghost btn-sm term-ed-more" data-more title="${esc(t('ed.cmdMore'))}" aria-label="${esc(t('ed.cmdMore'))}">${ctx.ui.icon('ellipsis')}</button>`;
    layoutBar();
    bar.onclick = e => {
      const b = e.target.closest('[data-cmd]');
      if (b) { sendCommand(s, list[Number(b.dataset.cmd)], e.altKey); return; }
      const more = e.target.closest('[data-more]');
      if (more) {
        const r = more.getBoundingClientRect();
        const hidden = [...bar.querySelectorAll('[data-cmd]')].filter(b => b.hidden).map(b => list[Number(b.dataset.cmd)]);
        ctx.ui.contextMenu(r.left, r.bottom + 2, hidden.map(c => ({ label: c.label, action: () => sendCommand(s, c) })));
      }
    };
    requestAnimationFrame(() => { if (alive(s) && !s.el.hidden) fitNow(s); });
  }
  const paneOf = s => (isAgent(s) ? agentP : shellP);

  const loadAgents = async () => { try { agents = (await ctx.api.get('/agents')).agents || []; } catch { agents = []; } editor.refresh(); renderBar(); };
  loadAgents();
  const alive = s => s && !s.info.exited;
  const ofProject = (project, test = () => true) => [...sessions.values()].filter(s => s.info.projectId === project && alive(s) && test(s));
  const agentSession = (project, agent) => ofProject(project, s => s.info.tag === `agent:${agent.id}`).at(-1) || null;
  // l'agente a cui mandare i riferimenti: quello mostrato, altrimenti l'ultimo aperto nel progetto
  function currentAgent(project) {
    const pick = s => { const id = s?.info.tag?.startsWith('agent:') ? s.info.tag.slice(6) : null; const a = id && agents.find(x => x.id === id); return a ? { agent: a, session: s } : null; };
    const shown = agentP.shown;
    if (alive(shown) && shown.info.projectId === project) { const p = pick(shown); if (p) return p; }
    for (const s of ofProject(project).reverse()) { const p = pick(s); if (p) return p; }
    return null;
  }

  // ---- sessioni (le stesse del pannello Terminale: stesso backend) ----
  function attach(si) {
    if (sessions.has(si.id)) return sessions.get(si.id);
    const el = document.createElement('div');
    el.className = 'term-ed-pane';
    el.hidden = true;
    paneOf({ info: si }).area.appendChild(el);
    const term = new xt.Terminal({ fontSize: 13, fontFamily: termFont(), theme: termTheme(), cursorBlink: true, scrollback: 5000, macOptionIsMeta: true });
    const fit = new xt.FitAddon();
    term.loadAddon(fit);
    term.open(el);
    const s = { info: si, term, fit, el, closeStream: null, queue: '', sending: false, resizeTimer: null };
    sessions.set(si.id, s);
    const pump = async () => {
      if (s.sending || !s.queue) return;
      s.sending = true;
      const data = s.queue; s.queue = '';
      try { await ctx.api.post(`/sessions/${encodeURIComponent(si.id)}/input`, { data }); } catch (e) { if (e.status === 404) gone(s); }
      s.sending = false;
      if (s.queue) pump();
    };
    s.write = d => { if (s.info.exited) return; s.queue += d; pump(); };
    term.onData(d => s.write(d));
    term.onResize(({ cols, rows }) => {
      clearTimeout(s.resizeTimer);
      s.resizeTimer = setTimeout(() => ctx.api.post(`/sessions/${encodeURIComponent(si.id)}/resize`, { cols, rows }).catch(() => {}), 80);
    });
    term.attachCustomKeyEventHandler(ev => {
      if (ev.type !== 'keydown' || !ev.ctrlKey || !ev.shiftKey) return true;
      if (ev.code === 'KeyC') { const sel = term.getSelection(); if (sel) navigator.clipboard?.writeText(sel); return false; }
      if (ev.code === 'KeyV') { navigator.clipboard?.readText().then(text => term.paste(text)).catch(() => {}); return false; }
      return true;
    });
    s.closeStream = ctx.api.events(`/sessions/${encodeURIComponent(si.id)}/stream`, ev => {
      if (ev.type === 'data') term.write(ev.data);
      else if (ev.type === 'init') { s.info = ev.data; if (paneOf(s).shown === s) { header(paneOf(s)); if (paneOf(s) === agentP) renderBar(); } }
      else if (ev.type === 'exit') {
        s.info.exited = true;
        term.write(`\r\n\x1b[2m[${t('exited', { code: ev.data ?? '?' })}]\x1b[0m\r\n`);
        if (paneOf(s).shown === s) { header(paneOf(s)); if (paneOf(s) === agentP) renderBar(); }
        editor.refresh();
      } else if (ev.type === 'closed') gone(s);
    }, () => { s.closeStream = null; });
    return s;
  }
  function gone(s) {
    s.closeStream?.(); s.term.dispose(); s.el.remove();
    sessions.delete(s.info.id);
    const P = paneOf(s);
    if (P.shown === s) { P.shown = null; const next = [...sessions.values()].filter(x => x.info.projectId === s.info.projectId && paneOf(x) === P).at(-1); if (next) show(next); else P.pane.close(); }
    editor.refresh();
  }
  const fitNow = s => { try { s.fit.fit(); } catch { /* riquadro nascosto */ } };
  function show(s, focus = true) {
    const P = paneOf(s);
    P.shown = s;
    for (const x of sessions.values()) if (paneOf(x) === P) x.el.hidden = x !== s;
    P.pane.show();
    header(P);
    if (P === agentP) renderBar();
    requestAnimationFrame(() => { fitNow(s); if (focus) s.term.focus(); });
    editor.refresh();
  }
  // sessioni già aperte (anche dal pannello Terminale o prima di ricaricare la pagina)
  let synced = false;
  async function sync() {
    xt ||= await loadXterm();
    if (synced) return;
    synced = true;
    try { for (const si of (await ctx.api.get('/sessions')).sessions) attach(si); } catch { /* nessuna */ }
  }
  async function create(target, extra = {}) {
    const area = (extra.tag?.startsWith('agent:') ? agentP : shellP).area;
    const cols = Math.max(20, Math.floor((area.clientWidth || 800) / 8)), rows = Math.max(5, Math.floor((area.clientHeight || 200) / 16));
    const r = await ctx.api.post('/sessions', { projectId: target.project, cols, rows, ...extra });
    return attach(r.session);
  }

  // ---- intestazione del riquadro: sessione, nuove, agenti, pannello Terminale ----
  function header(P) {
    const s = P.shown;
    P.pane.title(s ? `${s.info.title}${s.info.exited ? ` · ${t('ed.ended')}` : ''}` : t(P.agent ? 'ed.agent' : 'ed.pane'));
    const project = s?.info.projectId ?? editor.target()?.project ?? null;
    const list = [...sessions.values()].filter(x => x.info.projectId === project && paneOf(x) === P);
    P.pane.actions([
      ...(list.length > 1 ? [{ icon: 'list', label: String(list.length), title: t('ed.sessions'), action: a => ctx.ui.contextMenu(a.x, a.y, list.map(x => ({ icon: x.info.tag?.startsWith('agent:') ? 'bot' : 'square-terminal', label: `${x.info.title}${x.info.exited ? ` · ${t('ed.ended')}` : ''}`, action: () => show(x) }))) }] : []),
      { icon: 'plus', title: t('ed.newShell'), action: () => newShell() },
      { icon: 'bot', title: t('ed.agents'), action: a => agentMenu(a) },
      { icon: 'external-link', title: t('ed.openSection'), action: () => ctx.open('terminal') },
      ...(s ? [{ icon: 'trash-2', title: t('ed.closeSession'), action: () => closeSession(s) }] : []),
    ]);
  }
  for (const P of [shellP, agentP]) {
    P.pane.onResize(() => { if (P.shown && !P.shown.el.hidden) fitNow(P.shown); });
    P.pane.onClose(() => editor.refresh());
  }
  new MutationObserver(() => setTimeout(() => { const th = termTheme(); for (const s of sessions.values()) s.term.options.theme = th; }, 50))
    .observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

  async function closeSession(s) {
    if (!s.info.exited && !confirm(t('closeRunning', { title: s.info.title }))) return;
    try { await ctx.api.post(`/sessions/${encodeURIComponent(s.info.id)}/close`, {}); } catch { /* già chiusa */ }
    gone(s);
  }
  async function newShell(target = editor.target()) {
    if (!target?.project) return;
    try { await sync(); show(await create(target, { tag: 'shell' })); } catch (e) { toast(e.message, 'error'); }
  }
  // Terminale: mostra (o crea) la shell del progetto; di nuovo, chiude il riquadro
  async function toggleShell(target) {
    if (!target?.project) return;
    if ((shellP.pane.visible ?? shellP.pane.open) && shellP.shown?.info.projectId === target.project) { shellP.pane.close(); return; }
    try {
      await sync();
      const s = ofProject(target.project, x => !x.info.tag?.startsWith('agent:')).at(-1);
      show(s || await create(target, { tag: 'shell' }));
    } catch (e) { toast(e.message, 'error'); }
  }
  // agente: la sua sessione nel progetto se è aperta, altrimenti una shell nuova con il suo comando
  async function runAgent(agent, target = editor.target()) {
    if (!target?.project) return;
    try {
      await sync();
      let label = null;
      try { label = (await ctx.projects.load()).projects.find(p => p.id === target.project)?.label || null; } catch { /* solo il nome */ }
      show(agentSession(target.project, agent) || await create(target, { command: agent.command, title: label ? `${agent.name} · ${label}` : agent.name, tag: `agent:${agent.id}` }));
    } catch (e) { toast(e.message, 'error'); }
  }
  function agentMenu(anchor, target = editor.target()) {
    ctx.ui.contextMenu(anchor.x, anchor.bottom ?? anchor.y, [
      ...agents.map(a => ({ icon: 'bot', label: a.name, action: () => runAgent(a, target) })),
      ...(agents.length ? ['separator'] : []),
      { icon: 'settings', label: t('ed.configure'), action: () => configure() },
    ]);
  }
  // riferimento al file (e alle righe selezionate) scritto nell'agente, senza inviarlo
  async function sendRef(target) {
    const cur = target?.path && currentAgent(target.project);
    if (!cur) return;
    if (target.dirty) toast(t('ed.unsaved'), 'info');
    cur.session.write(`${mentionFor(cur.agent, target)} `);
    show(cur.session);
  }

  // ---- configurazione degli agenti ----
  const newId = () => Math.random().toString(36).slice(2, 10).padEnd(8, '0');
  const row = a => `<div class="term-agent" data-id="${esc(a.id)}">
      <div class="term-agent-main">
        <input class="form-input form-input-sm" data-f="name" value="${esc(a.name || '')}" placeholder="${esc(t('ed.agentName'))}" aria-label="${esc(t('ed.agentName'))}" maxlength="40">
        <input class="form-input form-input-sm term-mono" data-f="command" value="${esc(a.command || '')}" placeholder="${esc(t('ed.agentCommand'))}" aria-label="${esc(t('ed.agentCommand'))}" maxlength="2000" spellcheck="false">
        <button type="button" class="btn btn-ghost btn-sm" data-del title="${esc(t('ed.remove'))}" aria-label="${esc(t('ed.remove'))}">${ctx.ui.icon('trash-2')}</button>
      </div>
      <div class="term-agent-refs">
        <label>${esc(t('ed.mention'))} <input class="form-input form-input-sm term-mono" data-f="mention" value="${esc(a.mention ?? '@{path}')}" maxlength="200" spellcheck="false"></label>
        <label>${esc(t('ed.mentionLines'))} <input class="form-input form-input-sm term-mono" data-f="mentionLines" value="${esc(a.mentionLines ?? '@{path}#{start}-{end}')}" maxlength="200" spellcheck="false"></label>
      </div>
      <label class="term-agent-cmds">${esc(t('ed.cmds'))}
        <textarea class="form-input form-input-sm term-mono" data-f="commands" rows="4" spellcheck="false">${esc(commandsToText(commandsOf(a, t)))}</textarea>
        <button type="button" class="btn btn-ghost btn-sm" data-presets>${ctx.ui.icon('rotate-ccw')} ${esc(t('ed.cmdsPresets'))}</button>
      </label>
    </div>`;
  function configure() {
    ctx.ui.openModal(t('ed.configureTitle'), `<div class="term-agents">
        <p class="term-agents-help">${esc(t('ed.configureHelp'))}</p>
        <div data-agents>${agents.map(row).join('')}</div>
        <button type="button" class="btn btn-ghost btn-sm" data-add>${ctx.ui.icon('plus')} ${esc(t('ed.add'))}</button>
        <p class="term-agents-help">${esc(t('ed.mentionHelp'))}</p>
        <p class="term-agents-help">${esc(t('ed.cmdsHelp', { keys: Object.keys(KEY_SEQ).join(', ') }))}</p>
      </div>`,
    `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(t('ed.cancel'))}</button><button class="btn btn-primary" data-save-agents>${ctx.ui.icon('save')} ${esc(t('ed.save'))}</button>`);
    const box = document.querySelector('.term-agents');
    const list = box.querySelector('[data-agents]');
    if (!agents.length) list.insertAdjacentHTML('beforeend', row({ id: newId() }));
    box.addEventListener('click', e => {
      if (e.target.closest('[data-add]')) { list.insertAdjacentHTML('beforeend', row({ id: newId() })); list.lastElementChild.querySelector('[data-f="name"]').focus(); }
      const del = e.target.closest('[data-del]');
      if (del) del.closest('.term-agent').remove();
      const pre = e.target.closest('[data-presets]');
      if (pre) {
        const el = pre.closest('.term-agent');
        el.querySelector('[data-f="commands"]').value = commandsToText(presetsOf({ command: el.querySelector('[data-f="command"]').value }, t));
      }
    });
    document.querySelector('[data-save-agents]').addEventListener('click', async () => {
      const next = [...list.querySelectorAll('.term-agent')].map(el => {
        const v = f => el.querySelector(`[data-f="${f}"]`).value;
        const command = v('command').trim(), commands = textToCommands(v('commands'));
        // uguali a quelli del suo tipo: nessuna lista propria (seguono i predefiniti)
        const same = JSON.stringify(commands) === JSON.stringify(presetsOf({ command }, t));
        return { id: el.dataset.id, name: v('name').trim(), command, mention: v('mention'), mentionLines: v('mentionLines'), ...(same ? {} : { commands }) };
      }).filter(a => a.name || a.command);
      try {
        agents = (await ctx.api.put('/agents', { agents: next })).agents;
        renderBar();
        ctx.ui.closeModal();
        toast(t('ed.saved'), 'success');
        editor.refresh();
      } catch (e) { toast(e.message, 'error'); }
    });
  }

  // ---- barra di stato e menu del codice ----
  editor.addStatusAction({
    id: 'terminal', icon: 'terminal', // square-terminal è già l'output degli script npm
    title: t('ed.terminal'),
    when: target => !!target?.project,
    active: target => shellP.pane.open && shellP.shown?.info.projectId === target.project,
    run: target => toggleShell(target),
  });
  editor.addStatusAction({
    id: 'agent', icon: 'bot',
    label: () => (agents.length === 1 ? agents[0].name : t('ed.agent')),
    title: () => (agents.length === 1 ? t('ed.runAgent', { agent: agents[0].name }) : agents.length ? t('ed.agentsTitle') : t('ed.configureTitle')),
    when: target => !!target?.project,
    active: target => agentP.pane.open && agentP.shown?.info.projectId === target.project,
    run: (target, anchor) => {
      if (!agents.length) configure();
      else if (agents.length === 1) runAgent(agents[0], target);
      else agentMenu(anchor, target);
    },
  });
  editor.addCodeAction({
    id: 'agent-ref', icon: 'at-sign',
    label: target => t(target.selection ? 'ed.sendLines' : 'ed.sendFile', { agent: currentAgent(target.project)?.agent.name || '' }),
    when: target => !!target?.path && !!currentAgent(target.project),
    run: target => sendRef(target),
  });
  // sessioni aperte prima di ricaricare la pagina: il pulsante dell'agente sa che c'è
  sync().then(() => editor.refresh()).catch(() => {});
}

export default {
  activate(ctx, host) {
    if (ctx.host === 'editor') editorAddon(ctx, host);
    else npmAddon(ctx, host);
  },
};
