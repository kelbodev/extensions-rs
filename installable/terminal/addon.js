// Add-on facoltativo di due estensioni (lo stesso modulo, ctx.host dice quale):
// - NPM (punto script-actions): "Esegui nella shell" sulla riga di ogni script apre un terminale
//   nella cartella del progetto e ci lancia lo script (npm run …), dove si può interagire,
//   interromperlo con Ctrl+C e rilanciarlo con ↑; prima avvia i tunnel del progetto
// - Editor (punti dock e actions): il terminale del progetto sotto il codice
// Qui anche ciò che il pannello Terminale condivide con le altre estensioni (xterm.js, colori del
// tema, attachSession: TERMINAL.md).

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

// Una sessione del Terminale mostrata in un elemento (TERMINAL.md): xterm.js collegato alle rotte
// della sessione, input mandato in ordine, dimensioni che seguono l'elemento (fit()).
// api: ctx.apiFor('terminal') per un'altra estensione (ctx.api qui)
export async function attachSession({ api, info, el, fontSize = 13, exitedText = code => `exit ${code ?? '?'}`, onInfo, onExit, onGone }) {
  const xt = await loadXterm();
  const term = new xt.Terminal({ fontSize, fontFamily: termFont(), theme: termTheme(), cursorBlink: true, scrollback: 5000, macOptionIsMeta: true });
  const fit = new xt.FitAddon();
  term.loadAddon(fit);
  term.open(el);
  const path = `/sessions/${encodeURIComponent(info.id)}`;
  let queue = '', sending = false, resizeTimer = null, closeStream = null, disposed = false;
  const s = { info, term, el };
  const gone = () => { if (disposed) return; s.dispose(); onGone?.(s); };
  const pump = async () => {
    if (sending || !queue) return;
    sending = true;
    const data = queue; queue = '';
    try { await api.post(`${path}/input`, { data }); } catch (e) { if (e.status === 404) gone(); }
    sending = false;
    if (queue) pump();
  };
  s.write = d => { if (s.info.exited || disposed) return; queue += d; pump(); };
  s.fit = () => { try { fit.fit(); } catch { /* elemento nascosto */ } };
  s.focus = () => term.focus();
  s.setTheme = () => { term.options.theme = termTheme(); };
  s.dispose = () => { if (disposed) return; disposed = true; closeStream?.(); term.dispose(); };
  // chiude la sessione nel backend (il programma è terminato)
  s.close = async () => { try { await api.post(`${path}/close`, {}); } catch { /* già chiusa */ } gone(); };
  term.onData(d => s.write(d));
  term.onResize(({ cols, rows }) => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => api.post(`${path}/resize`, { cols, rows }).catch(() => {}), 80);
  });
  // copia e incolla anche con Ctrl+Shift+C / Ctrl+Shift+V (Linux e Windows)
  term.attachCustomKeyEventHandler(ev => {
    if (ev.type !== 'keydown' || !ev.ctrlKey || !ev.shiftKey) return true;
    if (ev.code === 'KeyC') { const sel = term.getSelection(); if (sel) navigator.clipboard?.writeText(sel); return false; }
    if (ev.code === 'KeyV') { navigator.clipboard?.readText().then(text => term.paste(text)).catch(() => {}); return false; }
    return true;
  });
  closeStream = api.events(`${path}/stream`, ev => {
    if (ev.type === 'data') term.write(ev.data);
    else if (ev.type === 'init') { s.info = ev.data; onInfo?.(s); }
    else if (ev.type === 'exit') {
      s.info.exited = true; s.info.exitCode = ev.data;
      term.write(`\r\n\x1b[2m[${exitedText(ev.data)}]\x1b[0m\r\n`);
      onExit?.(s);
    } else if (ev.type === 'closed') gone();
  }, () => { closeStream = null; });
  return s;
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

function editorAddon(ctx, editor) {
  const { t } = ctx;
  const { toast } = ctx.ui;
  const sessions = new Map(); // id → sessione di attachSession
  // solo le shell: le sessioni aperte da altre estensioni (con la loro etichetta) le mostrano loro
  const isShell = si => !si.tag || si.tag === 'shell';
  const pane = editor.dockPane({ id: 'terminal', title: t('ed.pane'), icon: 'terminal' });
  const area = document.createElement('div');
  area.className = 'term-ed';
  pane.body.appendChild(area);
  let shown = null;
  const alive = s => s && !s.info.exited;
  const ofProject = project => [...sessions.values()].filter(s => s.info.projectId === project && alive(s));

  async function attach(si) {
    if (sessions.has(si.id)) return sessions.get(si.id);
    const el = document.createElement('div');
    el.className = 'term-ed-pane';
    el.hidden = true;
    area.appendChild(el);
    const s = await attachSession({
      api: ctx.api, info: si, el, exitedText: code => t('exited', { code: code ?? '?' }),
      onInfo: x => { if (shown === x) header(); },
      onExit: x => { if (shown === x) header(); editor.refresh(); },
      onGone: x => gone(x),
    });
    sessions.set(si.id, s);
    return s;
  }
  function gone(s) {
    s.el.remove();
    sessions.delete(s.info.id);
    if (shown === s) {
      shown = null;
      const next = [...sessions.values()].filter(x => x.info.projectId === s.info.projectId).at(-1);
      if (next) show(next); else pane.close();
    }
    editor.refresh();
  }
  function show(s, focus = true) {
    shown = s;
    for (const x of sessions.values()) x.el.hidden = x !== s;
    pane.show();
    header();
    requestAnimationFrame(() => { s.fit(); if (focus) s.focus(); });
    editor.refresh();
  }
  // sessioni già aperte (anche dal pannello Terminale o prima di ricaricare la pagina)
  let synced = false;
  async function sync() {
    if (synced) return;
    synced = true;
    try { for (const si of (await ctx.api.get('/sessions')).sessions) if (isShell(si)) await attach(si); } catch { /* nessuna */ }
  }
  async function create(target) {
    const cols = Math.max(20, Math.floor((area.clientWidth || 800) / 8)), rows = Math.max(5, Math.floor((area.clientHeight || 200) / 16));
    const r = await ctx.api.post('/sessions', { projectId: target.project, cols, rows, tag: 'shell' });
    return attach(r.session);
  }

  // ---- intestazione del riquadro: sessione, nuove, pannello Terminale ----
  function header() {
    const s = shown;
    pane.title(s ? `${s.info.title}${s.info.exited ? ` · ${t('ed.ended')}` : ''}` : t('ed.pane'));
    const project = s?.info.projectId ?? editor.target()?.project ?? null;
    const list = [...sessions.values()].filter(x => x.info.projectId === project);
    pane.actions([
      ...(list.length > 1 ? [{ icon: 'list', label: String(list.length), title: t('ed.sessions'), action: a => ctx.ui.contextMenu(a.x, a.y, list.map(x => ({ icon: 'square-terminal', label: `${x.info.title}${x.info.exited ? ` · ${t('ed.ended')}` : ''}`, action: () => show(x) }))) }] : []),
      { icon: 'plus', title: t('ed.newShell'), action: () => newShell() },
      { icon: 'external-link', title: t('ed.openSection'), action: () => ctx.open('terminal') },
      ...(s ? [{ icon: 'trash-2', title: t('ed.closeSession'), action: () => closeSession(s) }] : []),
    ]);
  }
  pane.onResize(() => { if (shown && !shown.el.hidden) shown.fit(); });
  pane.onClose(() => editor.refresh());
  new MutationObserver(() => setTimeout(() => { for (const s of sessions.values()) s.setTheme(); }, 50))
    .observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

  async function closeSession(s) {
    if (!s.info.exited && !confirm(t('closeRunning', { title: s.info.title }))) return;
    await s.close();
  }
  async function newShell(target = editor.target()) {
    if (!target?.project) return;
    try { await sync(); show(await create(target)); } catch (e) { toast(e.message, 'error'); }
  }
  // Terminale: mostra (o crea) la shell del progetto; di nuovo, chiude il riquadro
  async function toggleShell(target) {
    if (!target?.project) return;
    if ((pane.visible ?? pane.open) && shown?.info.projectId === target.project) { pane.close(); return; }
    try {
      await sync();
      show(ofProject(target.project).at(-1) || await create(target));
    } catch (e) { toast(e.message, 'error'); }
  }

  editor.addStatusAction({
    id: 'terminal', icon: 'terminal', // square-terminal è già l'output degli script npm
    title: t('ed.terminal'),
    when: target => !!target?.project,
    active: target => pane.open && shown?.info.projectId === target.project,
    run: target => toggleShell(target),
  });
  sync().then(() => editor.refresh()).catch(() => {});
}

export default {
  activate(ctx, host) {
    if (ctx.host === 'editor') editorAddon(ctx, host);
    else npmAddon(ctx, host);
  },
};
