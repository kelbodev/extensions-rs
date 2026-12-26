// Editor: nella sidebar il progetto e le sue cartelle (caricate una alla volta), nel pannello i
// file aperti in schede. Il testo è in CodeMirror 6 (vendor/codemirror.min.js, servito dal backend,
// fatto da scripts/codemirror del repository): uno stato per scheda, con la sua cronologia di
// annulla, e una sola vista che mostra quello della scheda attiva.

// ---- linguaggi ----

const BY_EXT = {
  js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'javascript',
  ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'typescript',
  json: 'json', jsonc: 'json', map: 'json', webmanifest: 'json',
  html: 'html', htm: 'html', vue: 'vue', svelte: 'vue',
  xml: 'xml', svg: 'xml', xsl: 'xml', plist: 'xml', csproj: 'xml',
  css: 'css', scss: 'scss', sass: 'sass', less: 'less',
  php: 'php', phtml: 'php',
  md: 'markdown', markdown: 'markdown',
  yml: 'yaml', yaml: 'yaml',
  sql: 'sql',
  sh: 'bash', bash: 'bash', zsh: 'bash', ksh: 'bash',
  ps1: 'powershell', psm1: 'powershell',
  py: 'python', rb: 'ruby', go: 'go', rs: 'rust', java: 'java', kt: 'kotlin', kts: 'kotlin',
  c: 'c', h: 'c', cpp: 'cpp', cc: 'cpp', hpp: 'cpp', cs: 'csharp', swift: 'swift', m: 'objectivec',
  ini: 'ini', conf: 'ini', cfg: 'ini', properties: 'ini', editorconfig: 'ini', toml: 'toml',
  http: 'http', rest: 'http',
  diff: 'diff', patch: 'diff', lua: 'lua', pl: 'perl', r: 'r', cmake: 'cmake',
};
const BY_NAME = {
  '.env': 'ini', '.npmrc': 'ini', '.gitconfig': 'ini', '.bashrc': 'bash', '.zshrc': 'bash', '.profile': 'bash',
  dockerfile: 'dockerfile', 'cmakelists.txt': 'cmake', 'nginx.conf': 'nginx',
};
// nomi da mostrare nella barra di stato (nomi propri, uguali in tutte le lingue)
export const LANG_NAMES = {
  javascript: 'JavaScript', typescript: 'TypeScript', json: 'JSON', html: 'HTML', vue: 'HTML', xml: 'XML',
  css: 'CSS', scss: 'SCSS', sass: 'Sass', less: 'Less', php: 'PHP', markdown: 'Markdown', yaml: 'YAML',
  sql: 'SQL', bash: 'Shell', powershell: 'PowerShell', python: 'Python', ruby: 'Ruby', go: 'Go', rust: 'Rust',
  java: 'Java', kotlin: 'Kotlin', c: 'C', cpp: 'C++', csharp: 'C#', swift: 'Swift', objectivec: 'Objective-C',
  ini: 'INI', toml: 'TOML', diff: 'Diff', lua: 'Lua', perl: 'Perl', r: 'R', cmake: 'CMake', dockerfile: 'Dockerfile', nginx: 'Nginx', http: 'HTTP',
};

export function languageOf(file) {
  const name = String(file).split('/').pop().toLowerCase();
  if (BY_NAME[name]) return BY_NAME[name];
  if (name.startsWith('.env')) return 'ini';
  if (name.startsWith('dockerfile.')) return 'dockerfile';
  const dot = name.lastIndexOf('.');
  return dot > 0 || (dot === 0 && BY_EXT[name.slice(1)]) ? BY_EXT[name.slice(dot + 1)] || null : null;
}

// Rientro da usare con Tab: tabulazione se il file rientra con le tabulazioni, altrimenti gli
// spazi del rientro più piccolo trovato (2 se il file non ne ha)
export function indentUnit(text) {
  let tabs = 0, spaces = 0, min = 0;
  for (const line of String(text).split('\n', 2000)) {
    const m = /^([ \t]+)\S/.exec(line);
    if (!m) continue;
    if (m[1][0] === '\t') tabs++;
    else { spaces++; const n = m[1].length; if (n >= 2 && (!min || n < min)) min = n; }
  }
  if (tabs > spaces) return '\t';
  return ' '.repeat(min && min <= 8 ? min : 2);
}

// Stato git di un file o di una cartella dall'elenco di git status: esatto, ereditato da una
// cartella non tracciata o ignorata per intero ("dir/"), o (cartelle) il più importante dei file dentro
const GIT_RANK = { conflict: 5, modified: 4, deleted: 4, renamed: 4, added: 3, untracked: 2 };
export function gitIndex(files) {
  const exact = new Map(), whole = [], dirs = new Map();
  for (const [p, st] of Object.entries(files || {})) {
    if (p.endsWith('/')) whole.push([p, st]);
    else exact.set(p, st);
    if (st === 'ignored') continue;
    // le cartelle che contengono il file prendono il suo stato (il più importante)
    const parts = p.replace(/\/$/, '').split('/');
    for (let i = 1; i < parts.length + (p.endsWith('/') ? 1 : 0); i++) {
      const d = parts.slice(0, i).join('/');
      if ((GIT_RANK[st] || 0) > (GIT_RANK[dirs.get(d)] || 0)) dirs.set(d, st);
    }
  }
  return (p, isDir) => {
    if (exact.has(p)) return exact.get(p);
    for (const [w, st] of whole) if (`${p}/`.startsWith(w)) return st;
    return isDir ? dirs.get(p) || null : null;
  };
}

// ---- apertura rapida: punteggio di un percorso per quello che si è scritto ----

// { score, hits } (posizioni dei caratteri trovati) o null; prima il nome del file, poi il
// percorso intero; bonus per i caratteri di fila e per quelli all'inizio di una parola
export function fuzzyScore(query, file) {
  const q = query.toLowerCase().replace(/\s+/g, '');
  if (!q) return { score: 0, hits: [] };
  const p = file.toLowerCase();
  const base = p.lastIndexOf('/') + 1;
  const run = from => {
    const hits = [];
    let qi = 0, score = 0, prev = -2;
    for (let i = from; i < p.length && qi < q.length; i++) {
      if (p[i] !== q[qi]) continue;
      score += 1;
      if (i === prev + 1) score += 5;
      if (i === 0 || '/._-'.includes(p[i - 1]) || (file[i] !== p[i] && file[i - 1] === p[i - 1])) score += 8;
      if (i >= base) score += 4;
      hits.push(i); prev = i; qi++;
    }
    return qi === q.length ? { score, hits } : null;
  };
  const r = run(base) || run(0);
  if (!r) return null;
  if (p.slice(base).startsWith(q)) r.score += 20;
  r.score -= p.length * 0.2;
  return r;
}

// ---- righe cambiate rispetto all'ultimo commit ----

const DIFF_CELLS = 4e6; // oltre (parte centrale molto cambiata): un solo blocco
// Blocchi di righe diverse tra `a` (HEAD) e `b` (editor), con indici da 0:
// [{ type: add|mod|gone, start, count, oldStart, oldCount }] — start/count nelle righe di b
export function lineDiff(a, b) {
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let suf = 0;
  while (suf < a.length - pre && suf < b.length - pre && a[a.length - 1 - suf] === b[b.length - 1 - suf]) suf++;
  const n = a.length - pre - suf, m = b.length - pre - suf;
  const hunks = [];
  const push = (oldStart, oldCount, start, count) => {
    if (!oldCount && !count) return;
    hunks.push({ type: !oldCount ? 'add' : !count ? 'gone' : 'mod', start, count, oldStart, oldCount });
  };
  if (!n || !m || (n + 1) * (m + 1) > DIFF_CELLS) { push(pre, n, pre, m); return hunks; }
  // sottosequenza comune più lunga sulla parte centrale
  const w = m + 1;
  const L = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      L[i * w + j] = a[pre + i] === b[pre + j] ? L[(i + 1) * w + j + 1] + 1 : Math.max(L[(i + 1) * w + j], L[i * w + j + 1]);
    }
  }
  let i = 0, j = 0, oi = 0, oj = 0;
  while (i < n || j < m) {
    if (i < n && j < m && a[pre + i] === b[pre + j]) {
      push(pre + oi, i - oi, pre + oj, j - oj);
      i++; j++; oi = i; oj = j;
    } else if (j < m && (i >= n || L[i * w + j + 1] >= L[(i + 1) * w + j])) j++;
    else i++;
  }
  push(pre + oi, i - oi, pre + oj, j - oj);
  return hunks;
}

// Testo minimo da cambiare per passare da `a` a `b` (stessa parte iniziale e finale tenute):
// { from, to, insert } su a — la formattazione cambia solo dove serve, il cursore resta
export function minimalChange(a, b) {
  let pre = 0;
  const max = Math.min(a.length, b.length);
  while (pre < max && a.charCodeAt(pre) === b.charCodeAt(pre)) pre++;
  let suf = 0;
  while (suf < max - pre && a.charCodeAt(a.length - 1 - suf) === b.charCodeAt(b.length - 1 - suf)) suf++;
  return { from: pre, to: a.length - suf, insert: b.slice(pre, b.length - suf) };
}

// Problema di ESLint (righe e colonne da 1) → posizioni nel documento: [from, to], mai vuoto se la
// riga ha testo. doc come il Text di CodeMirror: { lines, line(n) → { from, to } }
export function diagnosticRange(doc, d) {
  const line = n => doc.line(Math.min(Math.max(1, n | 0), doc.lines));
  const at = (n, col) => { const l = line(n); return Math.min(l.from + Math.max(0, (col | 0) - 1), l.to); };
  const from = at(d.line, d.column);
  let to = d.endLine ? at(d.endLine, d.endColumn) : from;
  if (to <= from) to = Math.min(from + 1, line(d.line).to);
  return [from, Math.max(from, to)];
}

const FIND_MAX = 20000; // risultati contati al massimo nella barra di ricerca

export default {
  async mount(ctx) {
    const { esc, toast, fmt, icon } = ctx.ui;
    const t = ctx.t;
    const $ = (root, role) => root.querySelector(`[data-role="${role}"]`);
    // la sidebar è nativa (ui.json): quella di prima resta, nascosta, perché il codice comune la
    // aggiorna e ne legge i campi; la nativa riceve una fotografia (publish) e manda le azioni (message)
    if (!$(ctx.sidebar, 'tree')) {
      try {
        ctx.sidebar.innerHTML = await (await fetch(`/ext/${ctx.code}/sidebar.html`)).text();
        window.I18n?.apply(ctx.sidebar, ctx.code);
      } catch { /* resta vuota: solo la sidebar nativa */ }
    }
    const STORE = 'kelbo.editor.project';

    let projects = [];
    let projectId = null;
    const dirs = new Map();       // percorso cartella → { entries, truncated } | 'loading' | { error }
    const expanded = new Set();   // cartelle aperte
    let tabs = [];                // { path, kind: text|binary|tooLarge|loading|error, state (CodeMirror), savedDoc, crlf, mtime, writable, lang, scroll, sel, size, error }
    let current = -1;
    let editor = null;            // { view (EditorView), tab }
    let langStamp = 0;            // lingua di Kelbo cambiata: frasi di CodeMirror da rifare
    let gitInfo = null;           // { repo, branch, files } del progetto
    let outline = { tab: null, doc: null, list: [], filter: '' }, outlineTimer = null, outlineSeq = 0;
    // breadcrumb sopra il codice (prima di ogni renderTabs)
    const CRUMBS_STORE = 'kelbo.editor.crumbs';
    let crumbsOn = localStorage.getItem(CRUMBS_STORE) !== '0';
    let crumbsHtml = '';
    let gitOf = () => null;       // percorso → stato git
    let gitSeq = 0;
    let locked = false;           // master password bloccata: niente albero, schede né testo a vista

    // Chiamata al backend sotto master password: bloccata → (se l'ha chiesta l'utente) password e
    // nuovo tentativo, altrimenti tutto nascosto finché non si sblocca
    async function guarded(fn, prompt) {
      try {
        const r = await fn();
        if (locked) setLocked(false);
        return r;
      } catch (e) {
        if (!ctx.vault.isVaultError(e)) throw e;
        if (prompt && await ctx.vault.ensure()) { setLocked(false); return fn(); }
        setLocked(true);
        throw Object.assign(new Error(t('vault.locked')), { vault: true });
      }
    }
    function setLocked(value) {
      if (locked === value) return;
      if (value) keepEditorState();
      locked = value;
      ctx.root.querySelector('.ed').classList.toggle('ed-is-locked', value);
      renderBranch(); renderTree(); renderTabs(); renderEditor(); renderFind(); renderOutline();
      if (!value) {
        loadGit();
        reloadTree();
        for (const tb of tabs) if (tb.retry) loadInto(tb);
      }
    }
    async function unlock() {
      if (await ctx.vault.ensure()) setLocked(false);
    }
    const lockedHtml = () => `<div class="ed-locked">${icon('lock')}<p>${esc(t('vault.locked'))}</p><button class="btn btn-primary btn-sm" data-unlock>${icon('key-round')} ${esc(t('vault.unlock'))}</button></div>`;

    const dirty = tb => { if (tb.kind !== 'text') return false; const st = (editor?.tab === tb ? editor.view.state : tb.state); return !!st && !st.doc.eq(tb.savedDoc); };
    const baseName = p => p.split('/').pop();
    const api = {
      tree: (dir, prompt = true) => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/tree?path=${encodeURIComponent(dir)}`), prompt),
      stat: paths => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/stat`, { paths }), false),
      read: (file, prompt = true) => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/file?path=${encodeURIComponent(file)}`), prompt),
      head: file => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/head?path=${encodeURIComponent(file)}`), false),
      write: body => guarded(() => ctx.api.put(`/projects/${encodeURIComponent(projectId)}/file`, body), true),
      git: () => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/git`), false),
      create: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/entries`, body), true),
      rename: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/rename`, body), true),
      remove: file => guarded(() => ctx.api.del(`/projects/${encodeURIComponent(projectId)}/entries?path=${encodeURIComponent(file)}`), true),
      files: () => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/files`), true),
      blame: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/blame`, body), false),
      commit: sha => guarded(() => ctx.api.get(`/projects/${encodeURIComponent(projectId)}/commit?sha=${encodeURIComponent(sha)}`)),
      replace: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/replace`, body)),
      search: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/search`, body), true),
      format: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/format`, body), true),
      lint: body => guarded(() => ctx.api.post(`/projects/${encodeURIComponent(projectId)}/lint`, body), false),
      locate: body => guarded(() => ctx.api.post('/locate', body), true),
    };
    // elenco dei file del progetto per l'apertura rapida (tenuto 30 s, rifatto dopo ogni modifica all'albero)
    let fileList = null;
    async function projectFiles() {
      if (fileList && fileList.project === projectId && Date.now() - fileList.at < 30000) return fileList;
      const r = await api.files();
      fileList = { project: projectId, at: Date.now(), ...r };
      return fileList;
    }

    // ---- progetti e albero ----

    async function loadProjects() {
      try { projects = (await ctx.projects.load()).projects; } catch { projects = []; }
      const saved = (() => { try { return localStorage.getItem(STORE); } catch { return null; } })();
      if (!projects.some(p => p.id === projectId)) projectId = projects.some(p => p.id === saved) ? saved : projects[0]?.id || null;
      renderProjects();
      if (projectId && !dirs.has('')) { loadGit(); await loadDir('', false); restoreTabs(); }
      else renderTree();
    }
    function renderProjects() {
      const sel = $(ctx.sidebar, 'project');
      sel.innerHTML = projects.length
        ? projects.map(p => `<option value="${esc(p.id)}" ${p.id === projectId ? 'selected' : ''}>${esc(p.label)}</option>`).join('')
        : `<option value="">${esc(t('sidebar.noProjects'))}</option>`;
      sel.disabled = !projects.length;
      publish();
    }
    async function selectProject(id) {
      if (id === projectId) return;
      const unsaved = tabs.filter(dirty);
      if (unsaved.length) {
        const writable = unsaved.every(tb => tb.writable);
        const choice = await askChoice(t('dialog.unsavedTitle'), [t('editor.confirmLeave', { count: unsaved.length }), unsaved.map(tb => tb.path).join(', ')], [
          { id: 'discard', label: t('dialog.discardSwitch'), cls: 'btn-danger' },
          ...(writable ? [{ id: 'save', label: t('dialog.saveSwitch'), cls: 'btn-primary', icon: 'save' }] : []),
        ]);
        if (choice === 'save') { for (const tb of unsaved) if (!(await save(tb))) { renderProjects(); return; } }
        else if (choice !== 'discard') { renderProjects(); return; }
      }
      persistTabs(); // posizioni del progetto che si lascia
      projectId = id;
      try { localStorage.setItem(STORE, id); } catch { /* solo per questa pagina */ }
      dirs.clear(); expanded.clear(); targetDir = ''; fileList = null; searchState.results = null; renderResults();
      tabs = []; current = -1;
      gitInfo = null; gitOf = () => null;
      renderTabs(); renderEditor();
      loadGit();
      await loadDir('');
      restoreTabs();
    }

    // Schede aperte di ogni progetto, riaperte al ricaricamento della pagina (nel browser solo
    // percorsi e posizioni: il testo si rilegge dal disco)
    const TABS_STORE = 'kelbo.editor.tabs';
    // progetto le cui schede salvate sono già state lette: prima di allora non si salva niente, se no
    // l'elenco vuoto del momento del cambio di progetto (o dell'avvio) cancellerebbe quello salvato
    let tabsLoadedFor = null;
    const readTabsStore = () => { try { const v = JSON.parse(localStorage.getItem(TABS_STORE)); return v && typeof v === 'object' ? v : {}; } catch { return {}; } };
    function persistTabs() {
      if (!projectId || locked || tabsLoadedFor !== projectId) return;
      keepEditorState();
      const all = readTabsStore();
      const list = tabs.filter(tb => tb.kind !== 'error').slice(0, 30).map(tb => ({ p: tb.path, s: tb.sel, r: tb.scroll }));
      if (list.length) all[projectId] = { tabs: list, current: tabs[current]?.path ?? null };
      else delete all[projectId];
      try { localStorage.setItem(TABS_STORE, JSON.stringify(all)); } catch { /* niente ripristino */ }
    }
    async function restoreTabs() {
      const saved = readTabsStore()[projectId];
      const id = projectId;
      if (tabsLoadedFor === id) return;
      tabsLoadedFor = id;
      if (!Array.isArray(saved?.tabs) || !saved.tabs.length) { persistTabs(); return; }
      // file aperti prima che il ripristino arrivasse (un link dalle uscite): restano, dopo quelli salvati
      const opened = tabs.filter(tb => !saved.tabs.some(x => x?.p === tb.path));
      const pair = v => (Array.isArray(v) && v.length === 2 && v.every(Number.isFinite) ? v : [0, 0]);
      const active = opened.length ? tabs[current]?.path : saved.current;
      const restored = saved.tabs.filter(x => typeof x?.p === 'string' && x.p).map(x => ({ path: x.p, kind: 'loading', lang: languageOf(x.p), scroll: pair(x.r), sel: pair(x.s), restored: true }));
      tabs = [...restored, ...opened];
      current = tabs.length ? Math.max(0, tabs.findIndex(tb => tb.path === active)) : -1;
      renderTabs(); renderEditor();
      await Promise.all(restored.map(tb => loadInto(tb)));
      if (id !== projectId || !tabs.some(tb => tb.gone)) return;
      // spariti dal disco nel frattempo: via, senza messaggi
      const cur = tabs[current];
      tabs = tabs.filter(tb => !tb.gone);
      current = tabs.length ? Math.max(0, tabs.indexOf(cur)) : -1;
      renderTabs(); renderEditor(); renderTree();
    }

    // stato git del progetto: colori dell'albero, stato del file e diff (git assente: niente)
    async function loadGit() {
      if (!projectId) return;
      const seq = ++gitSeq, id = projectId;
      let info;
      try { info = await api.git(); } catch (e) { if (e.vault) return; info = { repo: false }; }
      if (seq !== gitSeq || id !== projectId) return;
      const same = JSON.stringify(info) === JSON.stringify(gitInfo);
      const headMoved = !gitInfo || gitInfo.head !== info.head || gitInfo.repo !== info.repo;
      gitInfo = info;
      if (headMoved) { for (const tb of tabs) delete tb.head; if (editor) ensureHead(editor.tab); }
      else if (!same) scheduleChanges();
      gitOf = info.repo ? gitIndex(info.files) : () => null;
      if (same) return;
      renderBranch(); renderTree(); renderStatus();
    }
    function renderBranch() {
      const el = $(ctx.sidebar, 'branch');
      el.hidden = locked || !gitInfo?.repo;
      el.innerHTML = gitInfo?.repo ? `${icon('git-branch')} <span>${esc(gitInfo.branch || 'HEAD')}</span>` : '';
      publish();
    }

    async function loadDir(dir, prompt = true) {
      dirs.set(dir, 'loading');
      renderTree();
      try { dirs.set(dir, await api.tree(dir, prompt)); }
      catch (e) { if (e.vault) dirs.delete(dir); else dirs.set(dir, { error: e.message }); }
      renderTree();
    }

    function renderTree() {
      queueWatch();
      publish();
      const el = $(ctx.sidebar, 'tree');
      if (locked) { el.innerHTML = lockedHtml(); return; }
      if (!projectId) { el.innerHTML = `<div class="ed-tree-msg">${esc(t(projects.length ? 'sidebar.choose' : 'sidebar.noProjects'))}</div>`; return; }
      const open = tabs[current]?.path;
      const level = (dir, depth) => {
        const d = dirs.get(dir);
        const pad = `style="--depth:${depth}"`;
        if (!d || d === 'loading') return `<div class="ed-tree-msg" ${pad}>${esc(t('sidebar.loading'))}</div>`;
        if (d.error) return `<div class="ed-tree-msg ed-tree-err" ${pad}>${esc(d.error)}</div>`;
        if (!d.entries.length) return `<div class="ed-tree-msg" ${pad}>${esc(t('sidebar.empty'))}</div>`;
        return d.entries.map(e => {
          const p = dir ? `${dir}/${e.name}` : e.name;
          if (e.type === 'dir') {
            const isOpen = expanded.has(p);
            const gs = gitOf(p, true);
            return `<button class="ed-node ed-dir ${gs ? `ed-git-${gs}` : ''}" data-dir="${esc(p)}" ${pad} title="${esc(p)}">${icon(isOpen ? 'chevron-down' : 'chevron-right', { cls: 'ed-chev' })}${icon(isOpen ? 'folder-open' : 'folder')}<span>${esc(e.name)}</span></button>${isOpen ? level(p, depth + 1) : ''}`;
          }
          const tab = tabs.find(x => x.path === p);
          const gs = gitOf(p, false);
          return `<button class="ed-node ed-file ${p === open ? 'active' : ''} ${gs ? `ed-git-${gs}` : ''}" data-file="${esc(p)}" ${pad} title="${esc(gs ? `${p} · ${t(`git.${gs}`)}` : p)}"><span class="ed-chev-space"></span>${icon('file')}<span>${esc(e.name)}</span>${tab && dirty(tab) ? '<span class="ed-dot"></span>' : ''}</button>`;
        }).join('') + (d.truncated ? `<div class="ed-tree-msg" ${pad}>${esc(t('sidebar.truncated', { count: fmt.number(d.entries.length) }))}</div>` : '');
      };
      ctx.ui.patch(el, level('', 0));
    }

    // ---- sidebar nativa: la fotografia di progetto, albero, ricerca e outline ----
    const GIT_TONE = { modified: 'warning', added: 'success', untracked: 'success', deleted: 'danger', conflict: 'danger', renamed: 'accent', ignored: 'muted' };
    let publishTimer = null;
    function publish() {
      if (!window.kelbo?.reply) return;
      clearTimeout(publishTimer);
      publishTimer = setTimeout(() => window.kelbo.reply({ set: { side: snapshot(), project: projectId || '' } }), 30);
    }
    function treeRows() {
      if (locked || !projectId) return [];
      const open = tabs[current]?.path;
      const rows = [];
      const msg = (depth, text, tone = 'muted') => rows.push({ kind: 'msg', depth, text, tone });
      const level = (dir, depth) => {
        const d = dirs.get(dir);
        if (!d || d === 'loading') return msg(depth, t('sidebar.loading'));
        if (d.error) return msg(depth, d.error, 'danger');
        if (!d.entries.length) return msg(depth, t('sidebar.empty'));
        for (const e of d.entries) {
          const p = dir ? `${dir}/${e.name}` : e.name;
          if (e.type === 'dir') {
            const isOpen = expanded.has(p);
            const gs = gitOf(p, true);
            rows.push({ kind: 'dir', depth, path: p, name: e.name, open: isOpen, icon: isOpen ? 'folder-open' : 'folder', tone: GIT_TONE[gs] || 'muted', tip: p });
            if (isOpen) level(p, depth + 1);
          } else {
            const tab = tabs.find(x => x.path === p);
            const gs = gitOf(p, false);
            rows.push({ kind: 'file', depth, path: p, name: e.name, active: p === open, dirty: !!(tab && dirty(tab)) ? '●' : '',
              tone: GIT_TONE[gs] || 'muted', tip: gs ? `${p} · ${t(`git.${gs}`)}` : p });
          }
        }
        if (d.truncated) msg(depth, t('sidebar.truncated', { count: fmt.number(d.entries.length) }));
      };
      level('', 0);
      return rows;
    }
    function resultRows() {
      const r = searchState.results;
      if (!r) return [{ kind: 'msg', text: t('search.hint'), tone: 'muted' }];
      if (r.loading) return [{ kind: 'msg', text: t('search.running'), tone: 'muted' }];
      if (r.error) return [{ kind: 'msg', text: r.error, tone: 'danger' }];
      const rows = [{ kind: 'sum', text: r.results.length ? t('search.summary', { count: r.results.length, files: fmt.number(new Set(r.results.map(h => h.path)).size) }) : t('search.none') }];
      if (r.truncated) rows.push({ kind: 'msg', text: t('search.truncated', { count: fmt.number(r.results.length) }), tone: 'muted' });
      if (r.timedOut) rows.push({ kind: 'msg', text: t('search.timedOut'), tone: 'muted' });
      const rep = replacing() && searchState.query && searchState.query.q === searchForm.q.value;
      let last = null;
      r.results.forEach((h, i) => {
        if (h.path !== last) {
          last = h.path;
          rows.push({ kind: 'file', file: h.path, name: baseName(h.path), dir: parentOf(h.path), count: String(r.results.filter(x => x.path === h.path).length), rep });
        }
        const skipped = searchState.skip.has(i);
        const after = rep && !skipped ? previewOf(h) : null;
        rows.push({ kind: 'hit', i, line: String(h.line), before: `${h.offset > 6 ? '…' : ''}${h.text.slice(Math.max(0, h.offset - 6), h.offset).trimStart()}`,
          match: h.text.slice(h.offset, h.offset + h.length), after: h.text.slice(h.offset + h.length, h.offset + h.length + 80),
          preview: after ?? '', previewing: after !== null, rep, skipped, tip: `${h.path}:${h.line}:${h.column}`,
          title: `${h.offset > 6 ? '…' : ''}${h.text.slice(Math.max(0, h.offset - 6), h.offset).trimStart()}${h.text.slice(h.offset, h.offset + h.length + 120)}`,
          sub: after !== null ? `${h.text.slice(h.offset, h.offset + h.length)} → ${after}` : '' });
      });
      return rows;
    }
    function outlineRows() {
      if (!outline.tab) return { msg: t('outline.noFile'), rows: [], count: '' };
      const f = outline.filter.trim().toLowerCase();
      const line = editor && outline.tab === editor.tab ? editor.view.state.doc.lineAt(editor.view.state.selection.main.head).number - 1 : -1;
      const rows = [];
      let total = 0, best = -1, size = Infinity;
      const walk = (arr, depth) => {
        for (const sy of arr) {
          total++;
          if (!f || sy.name.toLowerCase().includes(f)) {
            const [, ic] = SYMBOL_KINDS[sy.kind] || ['symbol', 'dot'];
            const a = sy.range.start.line, z = sy.range.end.line;
            if (line >= a && line <= z && z - a <= size) { best = rows.length; size = z - a; }
            rows.push({ at: `${sy.at.line}:${sy.at.character}`, name: sy.name, detail: sy.detail || '', icon: ic, depth: f ? 0 : depth, active: false });
          }
          walk(sy.children || [], depth + 1);
        }
      };
      walk(outline.list, 0);
      if (best >= 0) rows[best].active = true;
      return { msg: rows.length ? '' : t(f ? 'outline.noMatch' : 'outline.empty'), rows, count: fmt.number(total) };
    }
    function snapshot() {
      const rep = replacing() && searchState.query && searchState.query.q === searchForm.q.value;
      const r = searchState.results;
      const active = r?.results ? r.results.length - [...searchState.skip].filter(i => i < r.results.length).length : 0;
      return {
        locked, ready: !!projectId && !locked,
        projects: projects.map(p => ({ value: p.id, label: p.label })), noProjects: !projects.length,
        choose: !locked && !projectId ? t(projects.length ? 'sidebar.choose' : 'sidebar.noProjects') : '',
        branch: !locked && gitInfo?.repo ? gitInfo.branch || 'HEAD' : '',
        search: searchState.open, matchCase: searchState.matchCase, word: searchState.word, regex: searchState.regex,
        canReplaceAll: !!(rep && active > 0 && !r?.truncated),
        rows: treeRows(), results: searchState.open ? resultRows() : [],
        outlineOpen, outline: outlineRows(),
      };
    }

    $(ctx.sidebar, 'outline-filter').addEventListener('input', e => { outline.filter = e.target.value; renderOutline(); });
    ctx.sidebar.addEventListener('click', e => {
      if (e.target.closest('[data-action="quick-open"]')) { quickOpen(); return; }
      if (e.target.closest('[data-action="search"]')) { toggleSearch(); return; }
      if (e.target.closest('[data-action="outline-toggle"]')) {
        outlineOpen = !outlineOpen;
        try { localStorage.setItem(OUTLINE_STORE, outlineOpen ? '1' : '0'); } catch { /* solo per questa pagina */ }
        renderOutline(); if (outlineOpen) scheduleOutline(0);
        return;
      }
      const sym = e.target.closest('[data-sym]');
      if (sym && editor) {
        const [line, ch] = sym.dataset.sym.split(':').map(Number);
        const v = editor.view;
        const at = fromLsp(v.state.doc, { line, character: ch });
        v.dispatch({ selection: { anchor: at }, effects: CM.EditorView.scrollIntoView(at, { y: 'center' }) });
        v.focus();
        return;
      }
      if (e.target.closest('[data-action="new-file"]')) { newEntry('file', targetDir); return; }
      if (e.target.closest('[data-action="new-dir"]')) { newEntry('dir', targetDir); return; }
      const d = e.target.closest('[data-dir]');
      if (d) {
        const p = d.dataset.dir;
        targetDir = p;
        if (expanded.has(p)) { expanded.delete(p); renderTree(); }
        else { expanded.add(p); if (!dirs.has(p) || dirs.get(p).error) loadDir(p); else renderTree(); }
        return;
      }
      const f = e.target.closest('[data-file]');
      if (f) { targetDir = parentOf(f.dataset.file); openFile(f.dataset.file); }
      if (e.target.closest('[data-action="reload-tree"]')) reloadTree();
    });
    // tasto destro: nuovo file o cartella, rinomina, elimina
    $(ctx.sidebar, 'tree').addEventListener('contextmenu', e => {
      if (locked || !projectId) return;
      e.preventDefault();
      const node = e.target.closest('[data-dir], [data-file]');
      const isDir = !!node?.dataset.dir;
      const p = node ? node.dataset.dir || node.dataset.file : '';
      const into = node ? (isDir ? p : parentOf(p)) : '';
      const items = [
        { label: t('sidebar.newFile'), icon: 'file-plus', action: () => newEntry('file', into) },
        { label: t('sidebar.newDir'), icon: 'folder-plus', action: () => newEntry('dir', into) },
      ];
      if (node) items.push('separator',
        { label: t('sidebar.rename'), icon: 'pencil', action: () => renameEntry(p) },
        { label: t('sidebar.delete'), icon: 'trash-2', danger: true, action: () => deleteEntry(p, isDir) });
      ctx.ui.contextMenu(e.clientX, e.clientY, items);
    });
    $(ctx.sidebar, 'project').addEventListener('change', e => selectProject(e.target.value));

    async function reloadTree() {
      if (!projectId) return;
      loadGit();
      const open = ['', ...expanded];
      dirs.clear();
      await Promise.all(open.map(async dir => {
        try { dirs.set(dir, await api.tree(dir, false)); } catch (err) { if (err.vault) return; if (dir) expanded.delete(dir); else dirs.set('', { error: err.message }); }
      }));
      renderTree();
    }

    // ---- file e cartelle: nuovi, rinomina, eliminazione ----

    let targetDir = '';           // cartella dei pulsanti "nuovo": quella scelta per ultima nell'albero
    const parentOf = p => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');
    const under = (p, base) => p === base || p.startsWith(`${base}/`);

    // nome chiesto in una finestra di Kelbo; null se annullata
    function askName(title, value, okLabel, { placeholder = '', selectAll = false } = {}) {
      return new Promise(done => {
        let result = null;
        const onSubmit = e => {
          if (e.target.id !== 'ed-name-form') return;
          e.preventDefault();
          const v = e.target.querySelector('input').value.trim();
          if (!v) return;
          result = v;
          ctx.ui.closeModal();
        };
        const onModal = e => {
          if (e.detail?.open || e.detail?.ext !== 'editor') return;
          document.removeEventListener('submit', onSubmit, true);
          document.removeEventListener('ui:modal', onModal);
          done(result);
        };
        document.addEventListener('submit', onSubmit, true);
        document.addEventListener('ui:modal', onModal);
        ctx.ui.openModal(title,
          `<form id="ed-name-form" class="ed-name-form"><input class="form-input" name="name" value="${esc(value)}" placeholder="${esc(placeholder)}" spellcheck="false" autocomplete="off" maxlength="1024" aria-label="${esc(title)}"></form>`,
          `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.cancel'))}</button>
           <button class="btn btn-primary" type="submit" form="ed-name-form">${esc(okLabel)}</button>`);
        setTimeout(() => {
          const input = document.querySelector('#ed-name-form input');
          if (!input) return;
          input.focus();
          // nome selezionato senza l'estensione, come nei file manager
          const dot = value.lastIndexOf('.');
          input.setSelectionRange(0, !selectAll && dot > 0 && !value.includes('/', dot) ? dot : value.length);
        }, 0);
      });
    }

    // Scelta in una finestra di Kelbo: id del pulsante premuto, null se annullata (✕, Esc, Annulla)
    function askChoice(title, paragraphs, buttons, { html = null, cancel = 'core.action.cancel' } = {}) {
      return new Promise(done => {
        let result = null;
        const onClick = e => {
          const b = e.target.closest('[data-ed-choice]');
          if (!b) return;
          result = b.dataset.edChoice;
          ctx.ui.closeModal();
        };
        const onModal = e => {
          if (e.detail?.open || e.detail?.ext !== 'editor') return;
          document.removeEventListener('click', onClick, true);
          document.removeEventListener('ui:modal', onModal);
          done(result);
        };
        document.addEventListener('click', onClick, true);
        document.addEventListener('ui:modal', onModal);
        ctx.ui.openModal(title,
          html ?? [].concat(paragraphs).filter(Boolean).map(p => `<p class="ed-dialog-text">${esc(p)}</p>`).join(''),
          `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t(cancel))}</button>
           ${buttons.map(b => `<button class="btn ${b.cls || 'btn-ghost'}" data-ed-choice="${esc(b.id)}">${b.icon ? `${icon(b.icon)} ` : ''}${esc(b.label)}</button>`).join('')}`);
        // Invio sceglie il pulsante principale (l'ultimo)
        setTimeout(() => { const all = document.querySelectorAll('[data-ed-choice]'); all[all.length - 1]?.focus(); }, 0);
      });
    }

    async function reloadDirs(...list) {
      fileList = null;
      for (const dir of new Set(list)) {
        if (dir && !expanded.has(dir)) continue;
        try { dirs.set(dir, await api.tree(dir, false)); } catch { dirs.delete(dir); expanded.delete(dir); }
      }
      renderTree();
      loadGit();
    }

    async function newEntry(type, dir) {
      const name = await askName(t(type === 'dir' ? 'sidebar.newDirTitle' : 'sidebar.newFileTitle', { dir: dir || '/' }), '', t('sidebar.create'));
      if (!name) return;
      const p = dir ? `${dir}/${name}` : name;
      try { await api.create({ path: p, type }); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      // cartelle fino alla nuova voce aperte (anche quelle create con un nome come "a/b/c.ts")
      for (let d = parentOf(p); d; d = parentOf(d)) expanded.add(d);
      await reloadDirs('', ...expanded);
      if (type === 'file') { targetDir = parentOf(p); openFile(p); } else targetDir = p;
    }

    async function renameEntry(from) {
      const to = await askName(t('sidebar.renameTitle', { name: baseName(from) }), from, t('sidebar.rename'));
      if (!to || to === from) return;
      try { await api.rename({ from, to }); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      // schede, cartelle aperte e cartella scelta seguono il nuovo percorso
      const move = p => (under(p, from) ? to + p.slice(from.length) : p);
      for (const tb of tabs) { tb.path = move(tb.path); tb.lang = languageOf(tb.path); }
      for (const d of [...expanded]) if (under(d, from)) { expanded.delete(d); expanded.add(move(d)); }
      for (const d of [...dirs.keys()]) if (d && under(d, from)) dirs.delete(d);
      targetDir = move(targetDir);
      for (let d = parentOf(to); d; d = parentOf(d)) expanded.add(d);
      renderTabs(); renderEditor();
      await reloadDirs('', ...expanded);
    }

    async function deleteEntry(p, isDir) {
      const open = tabs.filter(tb => under(tb.path, p));
      const choice = await askChoice(t(isDir ? 'sidebar.deleteDirTitle' : 'sidebar.deleteTitle'), [
        t(isDir ? 'sidebar.confirmDeleteDir' : 'sidebar.confirmDelete', { name: p }),
        open.some(dirty) ? t('sidebar.deleteUnsaved') : '',
      ], [{ id: 'delete', label: t('sidebar.delete'), cls: 'btn-danger', icon: 'trash-2' }]);
      if (choice !== 'delete') return;
      try { await api.remove(p); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      keepEditorState();
      const active = tabs[current];
      for (const tb of tabs) if (under(tb.path, p)) lspClose(tb);
      tabs = tabs.filter(tb => !under(tb.path, p));
      current = active && tabs.includes(active) ? tabs.indexOf(active) : tabs.length ? Math.min(Math.max(current, 0), tabs.length - 1) : -1;
      for (const d of [...expanded]) if (under(d, p)) expanded.delete(d);
      for (const d of [...dirs.keys()]) if (d && under(d, p)) dirs.delete(d);
      if (under(targetDir, p)) targetDir = parentOf(p);
      renderTabs(); renderEditor();
      toast(t('sidebar.deleted', { name: baseName(p) }), 'success');
      await reloadDirs(parentOf(p));
    }

    // ---- schede ----

    // pos: { line, column, length } da selezionare (ricerca, uscite, vai alla riga)
    async function openFile(file, pos = null) {
      const i = tabs.findIndex(x => x.path === file);
      if (i >= 0) {
        if (pos) tabs[i].pendingPos = pos;
        if (i === current && editor) { applyPending(); return; }
        activate(i);
        return;
      }
      // riaperto: dal punto in cui era stato chiuso (se non si chiede una riga precisa)
      const last = pos ? null : lastPosition(file);
      const tab = { path: file, kind: 'loading', lang: languageOf(file), scroll: last?.r || [0, 0], sel: last?.s || [0, 0], pendingPos: pos };
      tabs.push(tab);
      activate(tabs.length - 1);
      await loadInto(tab);
    }
    async function loadInto(tab) {
      try {
        const r = await api.read(tab.path, !tab.restored);
        Object.assign(tab, { size: r.size, mtime: r.mtime, writable: r.writable !== false, formatter: !!r.formatter, linter: !!r.linter, languageServer: !!r.languageServer });
        if (r.binary) tab.kind = 'binary';
        else if (r.tooLarge) { tab.kind = 'tooLarge'; tab.limit = r.limit; }
        else {
          delete tab.diskChanged;
          Object.assign(tab, { kind: 'text', content: r.content, crlf: r.content.includes('\r\n'), indent: indentUnit(r.content), wasDirty: false, lintError: null });
          // testo nuovo: stato (e cronologia di annulla) rifatto; la posizione resta
          if (editor?.tab === tab) { editor.view.destroy(); editor = null; }
          delete tab.state; delete tab.cfg; delete tab.eslintCache;
          if (tab.lsp) tab.lsp.dead = true; // riaperto con il testo nuovo
          ensureState(tab);
        }
        tab.retry = false;
      } catch (e) {
        if (e.vault) tab.retry = true; // aperto di nuovo quando si sblocca
        else Object.assign(tab, { kind: 'error', error: e.message, gone: !!tab.restored && e.status === 404 });
      }
      if (!tab.retry) tab.restored = false;
      delete tab.head;
      if (tabs[current] === tab) renderEditor();
      renderTabs();
    }
    function activate(i) {
      keepEditorState();
      current = i;
      renderTabs(); renderEditor(); renderTree();
      revealInTree(tabs[i]?.path);
    }
    // file della scheda attiva nell'albero: cartelle aperte fino a lui (lette se serve) e riga in vista
    let revealSeq = 0;
    async function revealInTree(file) {
      if (!file || !projectId || locked) return;
      const seq = ++revealSeq;
      const chain = [];
      for (let d = parentOf(file); d; d = parentOf(d)) chain.unshift(d);
      for (const d of chain) {
        expanded.add(d);
        if (!dirs.has(d) || dirs.get(d)?.error) {
          try { dirs.set(d, await api.tree(d, false)); } catch { break; }
          if (seq !== revealSeq) return; // nel frattempo un'altra scheda
        }
      }
      renderTree();
      requestAnimationFrame(() => {
        if (seq !== revealSeq) return;
        const node = [...$(ctx.sidebar, 'tree').querySelectorAll('[data-file]')].find(n => n.dataset.file === file);
        node?.scrollIntoView({ block: 'nearest' });
      });
    }
    async function closeTab(i) {
      const tab = tabs[i];
      if (dirty(tab)) {
        const choice = await askChoice(t('dialog.unsavedTitle'), t('editor.confirmClose', { file: tab.path }), [
          { id: 'discard', label: t('dialog.discardClose'), cls: 'btn-danger' },
          ...(tab.writable ? [{ id: 'save', label: t('dialog.saveClose'), cls: 'btn-primary', icon: 'save' }] : []),
        ]);
        if (choice === 'save') { if (!(await save(tab))) return false; }
        else if (choice !== 'discard') return false;
      }
      i = tabs.indexOf(tab); // nel frattempo le schede possono essere cambiate
      if (i < 0) return true;
      keepEditorState();
      rememberPosition(tab);
      lspClose(tab);
      tabs.splice(i, 1);
      if (current >= tabs.length || i < current) current = Math.max(0, current - (i <= current ? 1 : 0));
      if (!tabs.length) current = -1;
      renderTabs(); renderEditor(); renderTree();
      return true;
    }
    // più schede insieme (menu della scheda): una alla volta, ognuna con la sua domanda se non è
    // salvata; Annulla ferma le altre
    async function closeTabs(list) {
      for (const tb of list) {
        const i = tabs.indexOf(tb);
        if (i >= 0 && !(await closeTab(i))) return;
      }
    }
    function tabMenu(i, x, y) {
      const tb = tabs[i];
      if (!tb) return;
      const others = tabs.filter(x => x !== tb), left = tabs.slice(0, i), right = tabs.slice(i + 1), saved = tabs.filter(x => !dirty(x));
      ctx.ui.contextMenu(x, y, [
        { icon: 'x', label: t('tabs.close'), action: () => closeTabs([tb]) },
        { icon: 'copy-x', label: t('tabs.closeOthers'), disabled: !others.length, action: () => closeTabs(others) },
        { icon: 'arrow-left-to-line', label: t('tabs.closeLeft'), disabled: !left.length, action: () => closeTabs(left) },
        { icon: 'arrow-right-to-line', label: t('tabs.closeRight'), disabled: !right.length, action: () => closeTabs(right) },
        { icon: 'check-check', label: t('tabs.closeSaved'), disabled: !saved.length, action: () => closeTabs(saved) },
        { icon: 'circle-x', label: t('tabs.closeAll'), action: () => closeTabs([...tabs]) },
        'separator',
        { icon: 'copy', label: t('tabs.copyPath'), action: () => navigator.clipboard?.writeText(tb.path).then(() => toast(t('tabs.copied', { path: tb.path }), 'success'), () => {}) },
        { icon: 'folder-tree', label: t('tabs.reveal'), action: () => { activate(tabs.indexOf(tb)); } },
      ]);
    }
    function renderTabs() {
      queueWatch();
      if (locked) { $(ctx.root, 'tabs').innerHTML = ''; return; }
      $(ctx.root, 'tabs').innerHTML = tabs.map((tb, i) => `<div class="ed-tab ${i === current ? 'active' : ''}" data-tab="${i}" draggable="true" title="${esc(tb.path)}">
          <span class="ed-tab-name">${esc(baseName(tb.path))}</span>
          ${dirty(tb) ? `<span class="ed-dot" title="${esc(t('editor.modified'))}"></span>` : ''}
          <button class="ed-tab-close" data-close="${i}" title="${esc(t('editor.close'))}" aria-label="${esc(t('editor.close'))}">${icon('x')}</button>
        </div>`).join('');
      persistTabs();
      renderCrumbs();
    }
    $(ctx.root, 'tabs').addEventListener('click', e => {
      const c = e.target.closest('[data-close]');
      if (c) { closeTab(Number(c.dataset.close)); return; }
      const tb = e.target.closest('[data-tab]');
      if (tb) activate(Number(tb.dataset.tab));
    });
    $(ctx.root, 'tabs').addEventListener('contextmenu', e => {
      const tb = e.target.closest('[data-tab]');
      if (!tb) return;
      e.preventDefault();
      tabMenu(Number(tb.dataset.tab), e.clientX, e.clientY);
    });
    // trascinamento delle schede: si posano prima o dopo quella sotto il mouse (metà sinistra o destra)
    {
      const bar = $(ctx.root, 'tabs');
      let from = -1;
      const clearMarks = () => bar.querySelectorAll('.ed-tab-drop-before, .ed-tab-drop-after').forEach(el => el.classList.remove('ed-tab-drop-before', 'ed-tab-drop-after'));
      const target = e => {
        const el = e.target.closest('[data-tab]');
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { el, i: Number(el.dataset.tab), after: e.clientX > r.left + r.width / 2 };
      };
      bar.addEventListener('dragstart', e => {
        const el = e.target.closest?.('[data-tab]');
        if (!el) return;
        from = Number(el.dataset.tab);
        e.dataTransfer.effectAllowed = 'move';
        e.dataTransfer.setData('text/plain', tabs[from]?.path || '');
        el.classList.add('ed-tab-dragging');
      });
      bar.addEventListener('dragover', e => {
        if (from < 0) return;
        const tg = target(e);
        if (!tg) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        clearMarks();
        if (tg.i !== from) tg.el.classList.add(tg.after ? 'ed-tab-drop-after' : 'ed-tab-drop-before');
      });
      bar.addEventListener('dragleave', e => { if (!bar.contains(e.relatedTarget)) clearMarks(); });
      bar.addEventListener('drop', e => {
        if (from < 0) return;
        e.preventDefault();
        const tg = target(e);
        clearMarks();
        if (!tg || tg.i === from) return;
        const active = tabs[current];
        const [moved] = tabs.splice(from, 1);
        let to = tg.i + (tg.after ? 1 : 0);
        if (from < to) to--;
        tabs.splice(to, 0, moved);
        current = tabs.indexOf(active);
        from = -1;
        renderTabs();
      });
      bar.addEventListener('dragend', () => { from = -1; clearMarks(); bar.querySelector('.ed-tab-dragging')?.classList.remove('ed-tab-dragging'); });
    }
    // clic centrale chiude, come nei browser
    $(ctx.root, 'tabs').addEventListener('auxclick', e => {
      const tb = e.target.closest('[data-tab]');
      if (tb && e.button === 1) closeTab(Number(tb.dataset.tab));
    });


    // ---- editor: CodeMirror ----

    // Testo della scheda: dallo stato della vista se è quella mostrata, altrimenti da quello
    // tenuto nella scheda (o, prima che CodeMirror sia caricato, dal testo letto)
    const stateOf = tb => (editor?.tab === tb ? editor.view.state : tb.state) || null;
    const textOf = tb => { const st = stateOf(tb); return st ? st.doc.toString() : tb.content ?? ''; };
    // testo da scrivere sul disco: a capo come nel file (CodeMirror tiene sempre \n)
    const diskText = (tb, text = textOf(tb)) => (tb.crlf ? text.replace(/\n/g, '\r\n') : text);

    // punto dei file chiusi, per progetto (nel browser): riaprendoli si torna lì
    const POS_STORE = 'kelbo.editor.positions';
    const POS_MAX = 300;
    const readPositions = () => { try { const v = JSON.parse(localStorage.getItem(POS_STORE)); return v && typeof v === 'object' ? v : {}; } catch { return {}; } };
    const pairOk = v => Array.isArray(v) && v.length === 2 && v.every(n => Number.isFinite(n) && n >= 0);
    function rememberPosition(tab) {
      if (!projectId || tab.kind !== 'text' || !pairOk(tab.sel)) return;
      const all = readPositions();
      const mine = all[projectId] && typeof all[projectId] === 'object' ? all[projectId] : {};
      mine[tab.path] = { s: tab.sel, r: pairOk(tab.scroll) ? tab.scroll : [0, 0], at: Date.now() };
      const keys = Object.keys(mine);
      if (keys.length > POS_MAX) keys.sort((a, b) => (mine[a].at || 0) - (mine[b].at || 0)).slice(0, keys.length - POS_MAX).forEach(k => delete mine[k]);
      all[projectId] = mine;
      try { localStorage.setItem(POS_STORE, JSON.stringify(all)); } catch { /* niente memoria */ }
    }
    function lastPosition(file) {
      const p = readPositions()[projectId]?.[file];
      return p && pairOk(p.s) ? { s: p.s, r: pairOk(p.r) ? p.r : [0, 0] } : null;
    }

    function keepEditorState() {
      if (!editor) return;
      const { view, tab } = editor;
      tab.state = view.state;
      tab.scroll = [view.scrollDOM.scrollTop, view.scrollDOM.scrollLeft];
      const m = view.state.selection.main;
      tab.sel = [m.anchor, m.head];
    }

    // Parti che cambiano da scheda a scheda o con le impostazioni: linguaggio, rientro, sola
    // lettura, ESLint, frasi di CodeMirror nella lingua di Kelbo
    let cfg = null;               // { lang, indent, readOnly, lint, phrases }: Compartment
    let baseExtensions = null;
    const cmPhrases = () => ({
      'Fold line': t('cm.foldLine'), 'Unfold line': t('cm.unfoldLine'), 'Folded lines': t('cm.foldedLines'), 'Unfolded lines': t('cm.unfoldedLines'),
      'folded code': t('cm.foldedCode'), unfold: t('cm.unfold'), Completions: t('cm.completions'), Diagnostics: t('cm.diagnostics'),
      'No diagnostics': t('cm.noDiagnostics'), close: t('cm.close'), 'Control character': t('cm.controlCharacter'), 'Selection deleted': t('cm.selectionDeleted'),
    });
    const langExtension = lang => { try { return CM.languages[lang]?.() || []; } catch { return []; } };
    const tabConfig = tb => ({
      lang: tb.lang || '', indent: tb.indent || '  ', readOnly: !tb.writable, lint: !!(tb.linter || tb.languageServer), phrases: langStamp, minimap: minimapOn, sqlSchema: sqlStamp,
    });
    const cfgExtension = (key, tb) => {
      if (key === 'lang') return langExtension(tb.lang);
      if (key === 'indent') return CM.indentUnit.of(tb.indent || '  ');
      if (key === 'readOnly') return CM.EditorState.readOnly.of(!tb.writable);
      if (key === 'lint') return tb.linter || tb.languageServer ? CM.linter(view => runLint(tb, view), { delay: 900 }) : [];
      if (key === 'minimap') return minimapExtension();
      if (key === 'sqlSchema') return sqlSchemaExtension(tb);
      return CM.EditorState.phrases.of(cmPhrases());
    };

    // colori della sintassi: le variabili del tema di Kelbo
    function highlightStyle() {
      const T = CM.tags;
      return CM.HighlightStyle.define([
        { tag: [T.comment, T.lineComment, T.blockComment, T.docComment, T.meta, T.processingInstruction], color: 'var(--code-comment)', fontStyle: 'italic' },
        { tag: [T.keyword, T.controlKeyword, T.operatorKeyword, T.definitionKeyword, T.moduleKeyword, T.modifier, T.self, T.typeName, T.standard(T.variableName)], color: 'var(--code-keyword)' },
        { tag: [T.string, T.special(T.string), T.regexp, T.character, T.escape, T.inserted, T.url], color: 'var(--code-string)' },
        { tag: [T.number, T.integer, T.float, T.bool, T.atom, T.null, T.unit, T.color], color: 'var(--code-number)' },
        { tag: [T.function(T.variableName), T.function(T.propertyName), T.className, T.definition(T.typeName), T.heading, T.labelName, T.macroName, T.namespace], color: 'var(--code-function)' },
        { tag: [T.tagName, T.attributeName, T.propertyName, T.definition(T.propertyName), T.angleBracket], color: 'var(--code-key)' },
        { tag: [T.special(T.variableName), T.local(T.variableName), T.definition(T.variableName)], color: 'var(--code-variable)' },
        { tag: [T.deleted, T.invalid], color: 'var(--danger)' },
        { tag: T.heading, fontWeight: '600' }, { tag: T.strong, fontWeight: '600' }, { tag: T.emphasis, fontStyle: 'italic' },
        { tag: T.link, textDecoration: 'underline' }, { tag: T.strikethrough, textDecoration: 'line-through' },
      ]);
    }

    // aspetto di CodeMirror con le variabili CSS di Kelbo (chiaro e scuro insieme)
    function editorTheme() {
      const mix = (c, p) => `color-mix(in srgb, ${c} ${p}%, transparent)`;
      return CM.EditorView.theme({
        '&': { height: '100%', backgroundColor: 'var(--bg)', color: 'var(--text)', fontSize: '12.5px' },
        '.cm-scroller': { fontFamily: 'var(--font)', lineHeight: '1.55' },
        '.cm-content': { caretColor: 'var(--text)', padding: '10px 0' },
        '.cm-line': { padding: '0 14px 0 6px' },
        '&.cm-focused': { outline: 'none' },
        '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--text)' },
        '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection': { backgroundColor: `${mix('var(--ext-color)', 30)} !important` },
        '.cm-gutters': { backgroundColor: 'var(--bg)', color: 'var(--muted)', borderRight: '1px solid var(--border)' },
        '.cm-lineNumbers .cm-gutterElement': { padding: '0 8px 0 12px', minWidth: '32px', opacity: '.65' },
        '.cm-activeLineGutter': { backgroundColor: 'transparent' },
        '.cm-activeLineGutter.cm-gutterElement': { opacity: '1', color: 'var(--text)' },
        '.cm-activeLine': { backgroundColor: mix('var(--text)', 4) },
        '.cm-foldGutter .cm-gutterElement': { padding: '0 4px', cursor: 'pointer' },
        '.cm-foldPlaceholder': { backgroundColor: 'var(--surface2)', border: '1px solid var(--border)', color: 'var(--muted)', padding: '0 6px', borderRadius: '4px' },
        '.cm-matchingBracket, &.cm-focused .cm-matchingBracket': { backgroundColor: mix('var(--text)', 10), outline: `1px solid ${mix('var(--text)', 45)}`, color: 'inherit' },
        '.cm-nonmatchingBracket, &.cm-focused .cm-nonmatchingBracket': { backgroundColor: mix('var(--danger)', 25), color: 'inherit' },
        '.cm-selectionMatch': { backgroundColor: mix('var(--ext-color)', 14) },
        '.cm-searchMatch': { backgroundColor: mix('var(--warning)', 30), borderRadius: '2px' },
        '.cm-searchMatch.cm-searchMatch-selected': { backgroundColor: mix('var(--warning)', 60), outline: '1px solid var(--warning)' },
        '.cm-panels': { backgroundColor: 'var(--surface)', color: 'var(--text)' },
        '.cm-panels.cm-panels-top': { borderBottom: '1px solid var(--border)' },
        '.cm-panels.cm-panels-bottom': { borderTop: '1px solid var(--border)' },
        '.cm-tooltip': { backgroundColor: 'var(--surface)', color: 'var(--text)', border: '1px solid var(--border)', borderRadius: '6px', boxShadow: '0 6px 20px rgba(0,0,0,.25)', overflow: 'hidden' },
        '.cm-tooltip-autocomplete > ul': { fontFamily: 'var(--font)', fontSize: '12px', maxHeight: '16em' },
        '.cm-tooltip-autocomplete > ul > li': { padding: '2px 8px !important' },
        '.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: mix('var(--ext-color)', 28), color: 'var(--text)' },
        '.cm-completionMatchedText': { textDecoration: 'none', color: 'var(--ext-color)', fontWeight: '600' },
        '.cm-completionDetail': { color: 'var(--muted)' },
        '.cm-diagnostic': { padding: '4px 8px', fontSize: '12px' },
        '.cm-diagnostic-error': { borderLeft: '3px solid var(--danger)' },
        '.cm-diagnostic-warning': { borderLeft: '3px solid var(--warning)' },
        '.cm-diagnosticSource': { color: 'var(--muted)', fontSize: '11px' },
        '.cm-lintRange-error': { backgroundImage: 'none', textDecoration: 'underline wavy var(--danger)', textDecorationSkipInk: 'none', textUnderlineOffset: '3px' },
        '.cm-lintRange-warning': { backgroundImage: 'none', textDecoration: 'underline wavy var(--warning)', textDecorationSkipInk: 'none', textUnderlineOffset: '3px' },
        '.cm-panel.cm-panel-lint ul': { maxHeight: '160px', fontSize: '12px' },
        '.cm-panel.cm-panel-lint ul [aria-selected], .cm-panel.cm-panel-lint ul:focus [aria-selected]': { background: mix('var(--ext-color)', 22), color: 'var(--text)' },
        '.cm-panel.cm-panel-lint ul:focus [aria-selected] .cm-diagnosticSource': { color: 'var(--muted)' },
        '.cm-panel.cm-panel-lint button[name=close]': { color: 'var(--muted)' },
        '.cm-specialChar': { color: 'var(--danger)' },
      });
    }

    // ---- righe cambiate rispetto all'ultimo commit, nel margine ----

    let setChanges = null, changesField = null, ChangeMarker = null;
    function changesExtensions() {
      setChanges = CM.StateEffect.define();
      changesField = CM.StateField.define({
        create: () => ({ hunks: [], set: CM.RangeSet.empty }),
        update(v, tr) {
          for (const e of tr.effects) if (e.is(setChanges)) return e.value;
          return tr.docChanged ? { hunks: v.hunks, set: v.set.map(tr.changes) } : v;
        },
      });
      ChangeMarker = class extends CM.GutterMarker {
        constructor(type, k, title) { super(); this.type = type; this.k = k; this.title = title; }
        eq(o) { return o.type === this.type && o.k === this.k && o.title === this.title; }
        toDOM() { const s = document.createElement('span'); s.className = `ed-chg-${this.type}`; s.title = this.title; s.dataset.hunk = this.k; return s; }
      };
      return [changesField, CM.gutter({
        class: 'ed-chg',
        markers: v => v.state.field(changesField).set,
        domEventHandlers: {
          mousedown(view, block, e) {
            const k = e.target.closest?.('[data-hunk]')?.dataset.hunk;
            if (k === undefined) return false;
            e.preventDefault();
            openHunk(Number(k));
            return true;
          },
        },
      })];
    }
    const splitLines = text => text.split('\n').map(l => (l.endsWith('\r') ? l.slice(0, -1) : l));
    async function ensureHead(tab) {
      if (!gitInfo?.repo || tab.kind !== 'text' || tab.head !== undefined || tab.headLoading) return;
      tab.headLoading = true;
      let r;
      try { r = await api.head(tab.path); } catch { r = { tracked: false }; }
      tab.headLoading = false;
      tab.head = r.tracked ? splitLines(r.content) : null;
      if (editor?.tab === tab) computeChanges();
    }
    let changesTimer = null;
    function scheduleChanges() {
      clearTimeout(changesTimer);
      changesTimer = setTimeout(computeChanges, 250);
    }
    function computeChanges() {
      clearTimeout(changesTimer);
      if (!editor || !changesField) return;
      const { tab, view } = editor;
      const doc = view.state.doc;
      const lines = splitLines(doc.toString());
      let hunks = [];
      if (Array.isArray(tab.head)) hunks = lineDiff(tab.head, lines);
      else if (tab.head === null && ['untracked', 'added'].includes(gitOf(tab.path, false))) hunks = [{ type: 'add', start: 0, count: lines.length, oldStart: 0, oldCount: 0 }];
      const b = new CM.RangeSetBuilder();
      const marks = [];
      hunks.forEach((h, k) => {
        if (h.type === 'gone') {
          const end = h.start >= doc.lines;
          marks.push([Math.min(h.start + 1, doc.lines), new ChangeMarker(end ? 'gone ed-chg-end' : 'gone', k, t('changes.gone', { count: h.oldCount }))]);
          return;
        }
        const title = t(h.type === 'add' ? 'changes.add' : 'changes.mod', { count: h.count });
        for (let i = h.start; i < h.start + h.count && i < doc.lines; i++) marks.push([i + 1, new ChangeMarker(h.type, k, title)]);
      });
      // un segno per riga, in ordine (una riga tolta prima di una cambiata cede il posto)
      const byLine = new Map();
      for (const [line, m] of marks) if (!byLine.has(line) || m.type !== 'gone') byLine.set(line, m);
      for (const line of [...byLine.keys()].sort((x, y) => x - y)) { const from = doc.line(line).from; b.add(from, from, byLine.get(line)); }
      view.dispatch({ effects: setChanges.of({ hunks, set: b.finish() }) });
    }
    // un blocco: com'era nel commit e com'è ora, con il ripristino (annullabile)
    async function openHunk(k) {
      if (!editor) return;
      const { tab } = editor;
      const h = editor.view.state.field(changesField).hunks[k];
      if (!h) return;
      const docLines = splitLines(editor.view.state.doc.toString());
      const now = docLines.slice(h.start, h.start + h.count);
      const old = Array.isArray(tab.head) ? tab.head.slice(h.oldStart, h.oldStart + h.oldCount) : [];
      const line = Math.min(h.start + 1, docLines.length);
      const html = `<pre class="ed-hunk">${old.map(l => `<span class="ed-hunk-del">- ${esc(l)}</span>`).join('')}${now.map(l => `<span class="ed-hunk-add">+ ${esc(l)}</span>`).join('')}</pre>`;
      const canRevert = tab.writable && Array.isArray(tab.head);
      const choice = await askChoice(t('changes.title', { line: fmt.number(line) }), null,
        canRevert ? [{ id: 'revert', label: t('changes.revert'), cls: 'btn-primary', icon: 'undo-2' }] : [], { html, cancel: 'core.action.close' });
      if (choice !== 'revert' || !editor || editor.tab !== tab || editor.view.state.field(changesField).hunks[k] !== h) return;
      const { view } = editor;
      const doc = view.state.doc;
      let change;
      if (h.type === 'gone') {
        change = h.start >= doc.lines ? { from: doc.length, insert: `\n${old.join('\n')}` } : { from: doc.line(h.start + 1).from, insert: `${old.join('\n')}\n` };
      } else {
        const a = doc.line(h.start + 1), z = doc.line(Math.min(h.start + h.count, doc.lines));
        if (h.type === 'mod') change = { from: a.from, to: z.to, insert: old.join('\n') };
        else change = z.to < doc.length ? { from: a.from, to: z.to + 1 } : { from: Math.max(0, a.from - 1), to: z.to };
      }
      view.dispatch({ changes: change, selection: { anchor: change.from }, scrollIntoView: true, userEvent: 'input.revert' });
      view.focus();
      computeChanges();
    }

    // ---- ESLint del progetto ----

    // problemi del file: ESLint del progetto (rifatto solo se il testo è cambiato) e language server
    async function runLint(tab, view) {
      const state = view.state;
      let eslint = [];
      if (tab.linter) {
        if (tab.eslintCache?.doc === state.doc) eslint = tab.eslintCache.list;
        else {
          let r = null;
          try { r = await api.lint({ path: tab.path, content: diskText(tab, state.doc.toString()) }); }
          catch (e) { tab.lintError = e.vault ? null : e.message; }
          if (r) {
            tab.lintError = r.error || null;
            tab.lintVersion = r.eslint || null;
            eslint = r.diagnostics.map(d => {
              const [from, to] = diagnosticRange(state.doc, d);
              const fixes = [...(d.fix ? [{ title: t('fix.eslint', { rule: d.rule || 'ESLint' }), changes: [d.fix] }] : []), ...(d.suggestions || []).map(x => ({ title: x.desc, changes: [x.fix] }))];
              return { from, to, severity: d.severity, message: d.message, source: d.rule ? `ESLint · ${d.rule}` : 'ESLint', fixes, actions: fixActions(tab, fixes, state.doc) };
            });
            tab.eslintCache = { doc: state.doc, list: eslint };
          }
        }
      }
      queueStatus();
      return [...eslint, ...lspDiagnostics(tab, view.state)];
    }

    // ---- language server dei provider (vedi LSP.md) ----

    const KINDS = [null, 'text', 'method', 'function', 'class', 'property', 'variable', 'class', 'interface', 'namespace', 'property', 'constant', 'constant', 'enum', 'keyword', 'text', 'constant', 'text', 'variable', 'text', 'enum', 'constant', 'class', 'variable', 'keyword', 'type'];
    const pick = v => (typeof v === 'string' ? v : v && typeof v === 'object' ? (ctx.i18n?.pick ? ctx.i18n.pick(v) : v.en || Object.values(v)[0]) : '') || '';
    const reasonText = v => (!v ? '' : typeof v === 'string' ? v : ctx.ui.errorText ? ctx.ui.errorText(v) : v.error || '');
    const lspPath = id => `/projects/${encodeURIComponent(id)}/lsp`;
    const lspApi = (op, body, prompt = false) => guarded(() => ctx.api.post(`${lspPath(projectId)}/${op}`, body), prompt);
    // posizioni: LSP { line, character } (da 0, UTF-16 come CodeMirror) ↔ offset nel documento
    const toLsp = (doc, pos) => { const l = doc.lineAt(pos); return { line: l.number - 1, character: pos - l.from }; };
    const fromLsp = (doc, p) => { const l = doc.line(Math.min(Math.max(1, (p?.line ?? 0) + 1), doc.lines)); return Math.min(l.from + Math.max(0, p?.character ?? 0), l.to); };
    const readyServers = (tab, cap) => (tab?.lsp?.servers || []).filter(s => s.state === 'ready' && (!cap || s.capabilities?.[cap]));

    // stato e problemi dei server: uno stream per il progetto, aperto al primo file con un server
    let lspEvents = null, lspEventsProject = null;
    // problemi dei server per file: percorso → server → elenco (arrivano anche prima della risposta di open)
    const lspDiags = new Map();
    const diagsOf = p => { if (!lspDiags.has(p)) lspDiags.set(p, new Map()); return lspDiags.get(p); };
    function lspListen() {
      if (lspEvents && lspEventsProject === projectId) return;
      lspEvents?.();
      lspDiags.clear();
      lspEventsProject = projectId;
      const id = projectId;
      lspEvents = ctx.api.events(`${lspPath(id)}/events`, ev => { if (id === projectId) onLspEvent(ev); }, () => { if (lspEventsProject === id) { lspEvents = null; lspEventsProject = null; } }, { reconnect: true });
    }
    function lspStopListening() { lspEvents?.(); lspEvents = null; lspEventsProject = null; }
    function onLspEvent({ type, data }) {
      if (type === 'diagnostics') {
        const d = diagsOf(data.path);
        if (data.diagnostics.length) d.set(data.server, data.diagnostics); else d.delete(data.server);
        if (editor?.tab.path === data.path) refreshDiagnostics();
      } else if (type === 'message') {
        // messaggio del server per l'utente: con il nome del server
        toast(`${pick(data.title)}: ${data.message}`, data.type === 1 ? 'error' : 'info');
      } else if (type === 'progress') {
        for (const tab of tabs) {
          const s = tab.lsp?.servers.find(x => x.key === data.key);
          if (s) s.progress = data.progress || null;
        }
        queueStatus();
      } else if (type === 'state') {
        for (const tab of tabs) {
          const s = tab.lsp?.servers.find(x => x.key === data.key);
          if (!s) continue;
          Object.assign(s, { state: data.state, error: data.error, progress: data.progress || null });
          if (data.state !== 'ready') { tab.lsp.dead = true; diagsOf(tab.path).delete(data.key); }
        }
        if (editor && tabs[current] === editor.tab) { refreshDiagnostics(); queueStatus(); scheduleHints(0); scheduleOutline(0); }
      }
    }

    // file aperto nei server che lo riguardano (di nuovo se un server si è fermato o il file ha cambiato nome)
    async function lspOpen(tab) {
      if (!tab.languageServer || tab.kind !== 'text' || !stateOf(tab) || tab.lspOpening) return;
      if (tab.lsp && !tab.lsp.dead && tab.lsp.path === tab.path) return;
      if (tab.lsp && tab.lsp.path !== tab.path) { lspApi('close', { path: tab.lsp.path }).catch(() => {}); tab.lsp = null; }
      lspListen();
      tab.lspOpening = true;
      queueStatus();
      const doc = stateOf(tab).doc;
      let r;
      try { r = await lspApi('open', { path: tab.path, content: doc.toString(), locale: ctx.i18n?.lang || undefined }); }
      catch (e) { tab.lspOpening = false; tab.lsp = { path: tab.path, servers: [], sent: doc, error: e.vault ? null : e.message, dead: false }; queueStatus(); return; }
      tab.lspOpening = false;
      if (!tabs.includes(tab)) return;
      tab.lsp = { path: tab.path, servers: r.servers, sent: doc, dead: false };
      const known = diagsOf(tab.path);
      for (const d of r.diagnostics) if (!known.has(d.server)) known.set(d.server, d.diagnostics);
      // cambiato mentre si apriva: il testo nuovo
      if (stateOf(tab) && !stateOf(tab).doc.eq(doc)) lspSync(tab);
      if (editor?.tab === tab) { syncConfig(editor.view, tab); refreshDiagnostics(); scheduleHints(0); scheduleOutline(0); }
      queueStatus();
    }
    // testo dell'editor mandato ai server (prima di ogni richiesta e poco dopo ogni modifica)
    function lspSync(tab) {
      const st = stateOf(tab);
      if (!tab.lsp || tab.lsp.dead || !st || !readyServers(tab).length) return Promise.resolve();
      if (st.doc === tab.lsp.sent || st.doc.eq(tab.lsp.sent)) { tab.lsp.sent = st.doc; return tab.lsp.syncing || Promise.resolve(); }
      const doc = st.doc;
      tab.lsp.sent = doc;
      const prev = tab.lsp.syncing || Promise.resolve();
      tab.lsp.syncing = prev.then(() => lspApi('change', { path: tab.path, content: doc.toString() })).catch(() => {});
      return tab.lsp.syncing;
    }
    let lspSyncTimer = null;
    function scheduleLspSync(tab) {
      clearTimeout(lspSyncTimer);
      if (tab.lsp?.dead) { lspOpen(tab); return; }
      lspSyncTimer = setTimeout(() => lspSync(tab), 300);
    }
    function lspClose(tab) {
      if (!tab.lsp) return;
      lspApi('close', { path: tab.lsp.path }).catch(() => {});
      tab.lsp = null;
    }
    // una richiesta a un server, con il testo allineato prima; null se non risponde
    async function lspRequest(tab, server, method, params) {
      await lspSync(tab);
      try { return (await lspApi('request', { server: server.key, path: tab.path, method, params })).result; }
      catch (e) {
        if (e.status === 409) { tab.lsp.dead = true; lspOpen(tab); }
        else if (!e.vault && e.status !== 504) console.warn('[editor] lsp', method, e.message);
        return null;
      }
    }

    // problemi arrivati dai server fuori dal giro del linter: messi subito nella vista, con quelli
    // di ESLint dell'ultimo controllo (forceLinting rilancia il linter solo se ha un controllo in sospeso)
    function refreshDiagnostics() {
      if (!editor) return;
      const { view, tab } = editor;
      const eslint = tab.eslintCache?.doc === view.state.doc ? tab.eslintCache.list : [];
      view.dispatch(CM.setDiagnostics(view.state, [...eslint, ...lspDiagnostics(tab, view.state)]));
      queueStatus();
    }
    // problemi dei server nel formato di @codemirror/lint
    const SEVERITY = [null, 'error', 'warning', 'info', 'hint'];
    function lspDiagnostics(tab, state) {
      if (!tab.lsp) return [];
      const out = [];
      for (const [key, list] of lspDiags.get(tab.path) || []) {
        if (!tab.lsp.servers.some(s => s.key === key && s.state === 'ready')) continue;
        const title = pick(tab.lsp.servers.find(s => s.key === key)?.title) || 'LSP';
        for (const d of list) {
          const from = fromLsp(state.doc, d.range?.start), to = Math.max(from, fromLsp(state.doc, d.range?.end));
          const actions = readyServers(tab, 'codeAction').some(s => s.key === key) && tab.writable ? [{ name: t('fix.quick'), apply: view => { view.dispatch({ selection: { anchor: from } }); quickFix(view); } }] : [];
          out.push({ from, to: to === from ? Math.min(from + 1, state.doc.lineAt(from).to) : to, severity: SEVERITY[d.severity] || 'error', message: d.message, source: d.code != null ? `${title} · ${d.code}` : title, actions });
        }
      }
      return out;
    }

    // testo in markdown dei server (hover, documentazione): blocchi di codice, `codice`, **grassetto**
    function mdHtml(md) {
      const inline = s => esc(s).replace(/`([^`]+)`/g, '<code>$1</code>').replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>').replace(/(^|\W)[*_]([^*_\s][^*_]*)[*_](?=\W|$)/g, '$1<i>$2</i>').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1');
      return String(md).split(/```/).map((part, i) => {
        if (i % 2) return `<pre class="ed-md-code">${esc(part.replace(/^[\w+-]*\n/, '').replace(/\n$/, ''))}</pre>`;
        return part.split(/\n{2,}/).map(p => p.trim()).filter(Boolean).map(p => `<p>${inline(p).replace(/\n/g, '<br>')}</p>`).join('');
      }).join('');
    }
    const mdOf = v => (typeof v === 'string' ? v : v?.kind === 'plaintext' ? '```\n' + v.value + '\n```' : v?.value ?? (Array.isArray(v) ? v.map(mdOf).join('\n\n') : v?.language ? '```\n' + v.value + '\n```' : ''));
    const docDom = (detail, documentation) => {
      const dom = document.createElement('div');
      dom.className = 'ed-lsp-doc';
      dom.innerHTML = `${detail ? `<pre class="ed-md-code">${esc(detail)}</pre>` : ''}${documentation ? mdHtml(mdOf(documentation)) : ''}`;
      return dom;
    };

    // completamento: quello dei server, al posto delle parole del file
    async function lspCompletion(context) {
      const tab = editor?.tab;
      const list = readyServers(tab, 'completion');
      if (!list.length) return null;
      const word = context.matchBefore(/[\w$]*/);
      const before = context.state.sliceDoc(Math.max(0, word.from - 1), word.from);
      const trigger = list.some(s => s.capabilities.completion.triggerCharacters.includes(before)) ? before : null;
      if (!context.explicit && word.from === word.to && !trigger) return null;
      const position = toLsp(context.state.doc, context.pos);
      const results = await Promise.all(list.map(async s => [s, await lspRequest(tab, s, 'textDocument/completion', { position, context: trigger && word.from === word.to ? { triggerKind: 2, triggerCharacter: trigger } : { triggerKind: context.explicit ? 1 : 3 } })]));
      if (context.aborted || editor?.tab !== tab) return null;
      const options = [];
      for (const [s, res] of results) {
        const items = Array.isArray(res) ? res : res?.items || [];
        const sorted = items.map((it, i) => [it.sortText ?? it.label, i]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : a[1] - b[1]));
        const rank = new Map(sorted.map(([, i], r) => [i, r]));
        items.slice(0, 2000).forEach((it, i) => {
          let resolved = null;
          const resolve = () => (resolved ||= s.capabilities.completion.resolve && !it.documentation ? lspRequest(tab, s, 'completionItem/resolve', it).then(r => r || it) : Promise.resolve(it));
          options.push({
            label: it.label,
            detail: it.labelDetails?.detail || (it.detail && it.detail.length < 60 ? it.detail : undefined),
            type: KINDS[it.kind] || 'text',
            boost: Math.max(-99, 99 - Math.round((rank.get(i) / Math.max(1, items.length)) * 198)),
            info: () => resolve().then(r => ((r.detail && r.detail !== it.label) || r.documentation ? docDom(r.detail, r.documentation) : null)),
            apply: (view, completion, from, to) => {
              const text = it.textEdit?.newText ?? it.insertText ?? it.label;
              const start = it.textEdit?.range ? Math.min(from, fromLsp(view.state.doc, it.textEdit.range.start)) : it.textEdit?.insert ? Math.min(from, fromLsp(view.state.doc, it.textEdit.insert.start)) : from;
              view.dispatch({ ...CM.insertCompletionText(view.state, text, start, to), annotations: CM.pickedCompletion.of(completion) });
              // import aggiunti (sopra il punto in cui si scrive)
              resolve().then(r => {
                const extra = (r.additionalTextEdits || it.additionalTextEdits || []).map(e => ({ from: fromLsp(view.state.doc, e.range.start), to: fromLsp(view.state.doc, e.range.end), insert: e.newText })).filter(c => c.to <= start);
                if (extra.length && editor?.view === view) view.dispatch({ changes: extra, userEvent: 'input.complete' });
              });
            },
          });
        });
      }
      return { from: word.from, options, validFor: /^[\w$]*$/ };
    }

    // hover: tipo e documentazione del simbolo sotto il mouse
    async function lspHover(view, pos) {
      const tab = editor?.tab;
      const list = readyServers(tab, 'hover');
      if (!list.length || editor?.view !== view) return null;
      const position = toLsp(view.state.doc, pos);
      const res = (await Promise.all(list.map(s => lspRequest(tab, s, 'textDocument/hover', { position })))).filter(r => r?.contents && mdOf(r.contents));
      if (!res.length || editor?.view !== view) return null;
      const r0 = res[0].range;
      return {
        pos: r0 ? fromLsp(view.state.doc, r0.start) : pos, end: r0 ? fromLsp(view.state.doc, r0.end) : pos, above: true,
        create: () => { const dom = docDom(null, null); dom.innerHTML = res.map(r => mdHtml(mdOf(r.contents))).join('<hr>'); return { dom }; },
      };
    }

    // firma della funzione mentre si scrivono gli argomenti
    let setSignature = null, signatureField = null, sigTimer = null;
    function signatureExtensions() {
      setSignature = CM.StateEffect.define();
      signatureField = CM.StateField.define({
        create: () => null,
        update(v, tr) {
          for (const e of tr.effects) if (e.is(setSignature)) return e.value;
          return v && tr.docChanged ? { ...v, pos: tr.changes.mapPos(v.pos) } : v;
        },
        provide: f => CM.showTooltip.from(f, v => (v ? { pos: v.pos, above: true, strictSide: false, create: () => ({ dom: v.dom }) } : null)),
      });
      return signatureField;
    }
    function signatureDom(help) {
      const sig = help.signatures?.[help.activeSignature ?? 0] || help.signatures?.[0];
      if (!sig) return null;
      const label = sig.label;
      const ap = sig.activeParameter ?? help.activeParameter ?? 0;
      const param = sig.parameters?.[ap];
      let html = esc(label);
      if (param) {
        let a = -1, b = -1;
        if (Array.isArray(param.label)) [a, b] = param.label;
        else if (typeof param.label === 'string') { a = label.indexOf(param.label); b = a + param.label.length; }
        if (a >= 0) html = `${esc(label.slice(0, a))}<b class="ed-sig-active">${esc(label.slice(a, b))}</b>${esc(label.slice(b))}`;
      }
      const dom = document.createElement('div');
      dom.className = 'ed-lsp-doc ed-sig';
      const docText = param?.documentation || sig.documentation;
      dom.innerHTML = `<pre class="ed-md-code">${html}</pre>${docText ? mdHtml(mdOf(docText)) : ''}${help.signatures.length > 1 ? `<div class="ed-sig-count">${esc(t('lsp.signatures', { index: fmt.number((help.activeSignature ?? 0) + 1), count: fmt.number(help.signatures.length) }))}</div>` : ''}`;
      return dom;
    }
    async function showSignature(view, triggerCharacter, isRetrigger) {
      const tab = editor?.tab;
      const list = readyServers(tab, 'signatureHelp');
      if (!list.length) return false;
      if (isRetrigger && !view.state.field(signatureField)) return true; // chiusa nel frattempo
      const pos = view.state.selection.main.head;
      // più server sullo stesso file (es. TypeScript e Angular nei template inline): il primo che risponde
      let help = null;
      for (const s of list) {
        help = await lspRequest(tab, s, 'textDocument/signatureHelp', { position: toLsp(view.state.doc, pos), context: { triggerKind: triggerCharacter ? 2 : 1, isRetrigger: !!isRetrigger, ...(triggerCharacter ? { triggerCharacter } : {}) } });
        if (help?.signatures?.length) break;
      }
      if (editor?.view !== view || view.state.selection.main.head !== pos || (isRetrigger && !view.state.field(signatureField))) return true;
      const dom = help && signatureDom(help);
      view.dispatch({ effects: setSignature.of(dom ? { pos, dom } : null) });
      return true;
    }
    // dopo una modifica: carattere che apre (o riapre) la firma, o firma già aperta da aggiornare
    function signatureAfter(u) {
      const sigServers = readyServers(editor?.tab, 'signatureHelp');
      if (!sigServers.length || !u.docChanged || !u.transactions.some(tr => tr.isUserEvent('input') || tr.isUserEvent('delete'))) {
        if (u.selectionSet && !u.docChanged && u.state.field(signatureField)) {
          clearTimeout(sigTimer); sigTimer = setTimeout(() => editor && showSignature(editor.view, null, true), 150);
        }
        return;
      }
      const head = u.state.selection.main.head;
      const ch = u.state.sliceDoc(head - 1, head);
      const open = !!u.state.field(signatureField);
      const triggerCharacters = sigServers.flatMap(x => x.capabilities.signatureHelp.triggerCharacters || []);
      const retriggerCharacters = sigServers.flatMap(x => x.capabilities.signatureHelp.retriggerCharacters || []);
      if (ch === ')' && open) { u.view.dispatch({ effects: setSignature.of(null) }); return; }
      if (triggerCharacters.includes(ch) || (open && retriggerCharacters.includes(ch)) || open) {
        clearTimeout(sigTimer);
        const tc = triggerCharacters.includes(ch);
        sigTimer = setTimeout(() => editor && showSignature(editor.view, tc || retriggerCharacters.includes(ch) ? ch : null, open), tc ? 0 : 150);
      }
    }
    // nomi dei parametri (e tipi, se il server li dà) accanto al codice: inlay hints della parte
    // visibile, chiesti poco dopo ogni modifica o scorrimento; si accendono e spengono dal menu
    const HINTS_STORE = 'kelbo.editor.inlayHints';
    let hintsOn = (() => { try { return localStorage.getItem(HINTS_STORE) !== '0'; } catch { return true; } })();
    let setHints = null, hintsField = null, HintWidget = null, hintTimer = null, hintSeq = 0;
    function hintExtensions() {
      setHints = CM.StateEffect.define();
      HintWidget = class extends CM.WidgetType {
        constructor(h) { super(); this.h = h; }
        eq(o) { return o.h.label === this.h.label && o.h.left === this.h.left && o.h.right === this.h.right && o.h.kind === this.h.kind; }
        toDOM() {
          const el = document.createElement('span');
          el.className = `ed-hint ed-hint-${this.h.kind || 'other'}${this.h.left ? ' ed-hint-l' : ''}${this.h.right ? ' ed-hint-r' : ''}`;
          el.textContent = this.h.label;
          return el;
        }
        ignoreEvent() { return true; }
      };
      hintsField = CM.StateField.define({
        create: () => CM.Decoration.none,
        update(v, tr) {
          for (const e of tr.effects) if (e.is(setHints)) return e.value;
          return tr.docChanged ? v.map(tr.changes) : v;
        },
        provide: f => CM.EditorView.decorations.from(f),
      });
      return hintsField;
    }
    function scheduleHints(delay = 400) {
      clearTimeout(hintTimer);
      hintTimer = setTimeout(loadHints, delay);
    }
    async function loadHints() {
      if (!editor || !hintsField) return;
      const { view, tab } = editor;
      const clear = () => { if (view.state.field(hintsField, false)?.size) view.dispatch({ effects: setHints.of(CM.Decoration.none) }); };
      const list = hintsOn ? readyServers(tab, 'inlayHint') : [];
      if (!list.length) { clear(); return; }
      const seq = ++hintSeq;
      const doc = view.state.doc;
      // la parte visibile, con un po' di margine sopra e sotto
      const from = doc.lineAt(Math.max(0, view.viewport.from)).number, to = doc.lineAt(Math.min(doc.length, view.viewport.to)).number;
      const range = { start: { line: Math.max(0, from - 1 - 40), character: 0 }, end: { line: Math.min(doc.lines, to + 40), character: 0 } };
      const results = await Promise.all(list.map(srv => lspRequest(tab, srv, 'textDocument/inlayHint', { range })));
      if (seq !== hintSeq || editor?.view !== view) return;
      if (view.state.doc !== doc) { scheduleHints(300); return; } // testo cambiato nel frattempo: di nuovo
      const decos = [];
      for (const r of results) for (const h of r || []) {
        const pos = fromLsp(doc, h.position);
        if (pos == null) continue;
        decos.push(CM.Decoration.widget({ widget: new HintWidget(h), side: h.kind === 'parameter' ? -1 : 1 }).range(pos));
      }
      view.dispatch({ effects: setHints.of(CM.Decoration.set(decos, true)) });
    }
    function toggleHints() {
      hintsOn = !hintsOn;
      try { localStorage.setItem(HINTS_STORE, hintsOn ? '1' : '0'); } catch { /* solo per questa pagina */ }
      scheduleHints(0);
    }

    // Righe fisse in cima mentre si scorre (sticky scroll): le righe di apertura dei blocchi che
    // contengono la prima riga visibile (classe, funzione, if, cicli…), dall'albero sintattico e dalle
    // piegature di CodeMirror, quindi per ogni linguaggio con un parser. Clic: si va a quella riga.
    const STICKY_STORE = 'kelbo.editor.sticky';
    const STICKY_MAX = 5;
    let stickyOn = (() => { try { return localStorage.getItem(STICKY_STORE) !== '0'; } catch { return true; } })();
    let hlStyle = null, stickyPlugin = null;
    // righe di apertura dei blocchi aperti alla riga line (dalla più esterna)
    function scopesAt(state, line) {
      const tree = CM.syntaxTree(state);
      const indent = /^\s*/.exec(line.text)[0].length;
      const out = [];
      for (let n = tree.resolveInner(Math.min(line.from + indent, line.to), 1); n; n = n.parent) {
        const sl = state.doc.lineAt(n.from);
        if (sl.number >= line.number || out.includes(sl.number)) continue;
        const f = CM.foldable(state, sl.from, sl.to);
        if (f && f.to >= line.from) out.push(sl.number);
      }
      return out.reverse();
    }
    function stickyExtension() {
      stickyPlugin = CM.ViewPlugin.fromClass(class {
        constructor(view) {
          this.view = view;
          this.dom = document.createElement('div');
          this.dom.className = 'ed-sticky';
          this.dom.setAttribute('aria-hidden', 'true');
          view.dom.appendChild(this.dom);
          this.key = '';
          this.raf = 0;
          this.onScroll = () => this.schedule();
          view.scrollDOM.addEventListener('scroll', this.onScroll, { passive: true });
          this.dom.addEventListener('mousedown', e => {
            const row = e.target.closest('[data-line]');
            if (!row) return;
            e.preventDefault();
            const v = this.view, line = v.state.doc.line(Number(row.dataset.line));
            const above = Number(row.dataset.index) * v.defaultLineHeight;
            v.dispatch({ selection: { anchor: line.from + /^\s*/.exec(line.text)[0].length }, effects: CM.EditorView.scrollIntoView(line.from, { y: 'start', yMargin: above }) });
            v.focus();
          });
          this.schedule();
        }
        update(u) { if (u.docChanged || u.viewportChanged || u.geometryChanged || u.transactions.some(tr => tr.reconfigured)) this.schedule(); }
        schedule() { if (!this.raf) this.raf = requestAnimationFrame(() => { this.raf = 0; this.draw(); }); }
        draw() {
          const v = this.view;
          const clear = () => { if (this.key) { this.key = ''; this.dom.innerHTML = ''; this.dom.hidden = true; } };
          if (!stickyOn || !v.dom.isConnected) { clear(); return; }
          const lh = v.defaultLineHeight;
          const top = v.scrollDOM.scrollTop - v.documentPadding.top;
          if (top <= 0) { clear(); return; }
          // la riga sotto le righe fisse: due passaggi, il numero di righe fisse sposta quella in cima
          let lines = [];
          for (let pass = 0, n = 0; pass < 2; pass++) {
            const block = v.lineBlockAtHeight(Math.max(0, top + n * lh));
            lines = scopesAt(v.state, v.state.doc.lineAt(block.from)).slice(-STICKY_MAX);
            n = lines.length;
          }
          if (!lines.length) { clear(); return; }
          const gutters = v.dom.querySelector('.cm-gutters');
          const gw = gutters ? gutters.offsetWidth : 0;
          const lineEl = v.contentDOM.querySelector('.cm-line');
          const pad = lineEl ? parseFloat(getComputedStyle(lineEl).paddingLeft) || 0 : 0;
          const shift = v.contentDOM.getBoundingClientRect().left - v.dom.getBoundingClientRect().left + pad - gw;
          const key = `${lines.join(',')}|${gw}|${Math.round(shift)}|${v.scrollDOM.clientWidth}|${v.state.doc.length}`;
          if (key === this.key) return;
          this.key = key;
          const tree = CM.syntaxTree(v.state);
          const rows = lines.map((n, i) => {
            const line = v.state.doc.line(n);
            const text = line.text.slice(0, 400);
            let html = '', at = line.from;
            const put = (from, to, cls) => { if (to <= from || from < at) return; if (from > at) html += esc(v.state.sliceDoc(at, from)); html += cls ? `<span class="${cls}">${esc(v.state.sliceDoc(from, to))}</span>` : esc(v.state.sliceDoc(from, to)); at = to; };
            if (hlStyle) CM.highlightTree(tree, hlStyle, (from, to, cls) => put(Math.max(from, at), Math.min(to, line.from + text.length), cls), line.from, line.from + text.length);
            if (at < line.from + text.length) html += esc(v.state.sliceDoc(at, line.from + text.length));
            return `<div class="ed-sticky-row" data-line="${n}" data-index="${i}" title="${esc(t('sticky.goTo', { line: fmt.number(n) }))}" style="height:${lh}px;line-height:${lh}px">
              <span class="ed-sticky-gut" style="width:${gw}px">${fmt.number(n)}</span><span class="ed-sticky-code"><span style="margin-left:${shift}px">${html}</span></span></div>`;
          });
          const mini = v.dom.querySelector('.cm-minimap-gutter'); // la minimappa resta scoperta
          this.dom.style.width = `${v.scrollDOM.clientWidth - (mini?.offsetWidth || 0)}px`;
          this.dom.innerHTML = rows.join('');
          this.dom.hidden = false;
        }
        destroy() { cancelAnimationFrame(this.raf); this.view.scrollDOM.removeEventListener('scroll', this.onScroll); this.dom.remove(); }
      });
      return stickyPlugin;
    }
    // Completamento SQL dallo schema di un database dell'estensione database: tabelle, viste e
    // colonne, nei file .sql e nelle query dentro i template di JavaScript/TypeScript. Il database
    // si sceglie dalla barra di stato, per progetto (nel browser); senza scelta, quello della prima
    // connessione collegata al progetto
    const SQL_DB_STORE = 'kelbo.editor.sqlDb';
    const SQL_SCHEMA_TTL = 10 * 60 * 1000;
    const SQL_IN_SCRIPT = /\/\*\s*sql\s*\*\/\s*`|\bsql(\.\w+)?`/i;
    // PHP: come le riconosce il linguaggio (heredoc <<<SQL, /*sql*/, stringhe che cominciano come una query)
    const SQL_IN_PHP = [/<<<\s*["']?SQL\b|\/\*\s*sql\s*\*\/\s*["']|["']\s*SELECT\s/, /["']\s*(?:select\s[^"']*\bfrom\b|insert\s+(?:ignore\s+)?into\s|update\s+[`\w.]+\s+set\s|delete\s+from\s|replace\s+into\s)/i];
    let sqlStamp = 0;
    let sqlDb = null; // { project, conn, db, label, state: 'loading'|'ready'|'error', ns, tables, error }
    const sqlSchemas = new Map(); // conn/db → { at, ns, tables }
    const dbApi = () => ctx.apiFor('db-client');
    const hasDbExtension = () => ctx.hasExtension('db-client');
    const readSqlStore = () => { try { const v = JSON.parse(localStorage.getItem(SQL_DB_STORE)); return v && typeof v === 'object' ? v : {}; } catch { return {}; } };
    // il file usa SQL: .sql, o script con template sql`…` / /*sql*/`…` (controllato a ogni versione del testo)
    function tabUsesSql(tab, st) {
      if (tab.lang === 'sql') return true;
      if (!['javascript', 'typescript', 'php'].includes(tab.lang) || !st) return false;
      if (tab.sqlDocSeen !== st.doc) {
        tab.sqlDocSeen = st.doc;
        const text = st.doc.toString();
        tab.sqlInScript = tab.lang === 'php' ? SQL_IN_PHP.some(re => re.test(text)) : SQL_IN_SCRIPT.test(text);
      }
      return tab.sqlInScript;
    }
    function sqlSchemaExtension(tb) {
      if (!sqlDb?.ns || sqlDb.project !== projectId || !CM.schemaCompletionSource) return [];
      const sources = [CM.schemaCompletionSource({ dialect: CM.StandardSQL, schema: sqlDb.ns })];
      // nei .sql le parole chiave le completa già il linguaggio; nei template no
      if (tb.lang !== 'sql') sources.push(CM.keywordCompletionSource(CM.StandardSQL, true));
      return sources.map(autocomplete => CM.StandardSQL.language.data.of({ autocomplete }));
    }
    function applySqlSchema() {
      sqlStamp++;
      if (editor) syncConfig(editor.view, editor.tab);
      queueStatus();
    }
    // scelta del progetto: quella salvata, se no la prima connessione collegata al progetto
    async function ensureSqlDb() {
      if (!hasDbExtension() || !projectId || sqlDb?.project === projectId) return;
      const project = projectId;
      sqlDb = { project, conn: null, db: null, label: '', state: 'idle' };
      const saved = readSqlStore()[project];
      if (saved === null) return; // "nessun database" scelto apposta
      let conns = [];
      try { conns = (await dbApi().get('/connections')).connections || []; } catch { return; }
      if (sqlDb?.project !== project) return;
      const conn = (saved && conns.find(c => c.id === saved.conn)) || conns.find(c => c.projectId === project && !c.engineMissing);
      const db = saved && conn?.id === saved.conn ? saved.db : conn?.defaultDb || conn?.database;
      if (conn && db) loadSqlSchema(conn, db);
    }
    async function loadSqlSchema(conn, db, { force = false } = {}) {
      const project = projectId;
      const key = `${conn.id}/${db}`;
      sqlDb = { project, conn: conn.id, db, label: conn.label || conn.id, state: 'loading' };
      queueStatus();
      let cached = sqlSchemas.get(key);
      if (force || !cached || Date.now() - cached.at > SQL_SCHEMA_TTL) {
        try {
          const r = await dbApi().get(`/connections/${encodeURIComponent(conn.id)}/databases/${encodeURIComponent(db)}/schema`);
          const ns = {};
          for (const tb of r.tables || []) {
            if (typeof tb?.name !== 'string') continue;
            ns[tb.name] = {
              self: { label: tb.name, type: 'type', detail: t(tb.view ? 'sqlDb.view' : 'sqlDb.table'), info: tb.comment || undefined },
              children: (tb.columns || []).filter(c => typeof c?.name === 'string').map(c => ({ label: c.name, type: 'property', detail: c.type || '', info: c.comment || undefined, boost: tb.primaryKey?.includes(c.name) ? 1 : 0 })),
            };
          }
          cached = { at: Date.now(), ns, tables: Object.keys(ns).length };
          sqlSchemas.set(key, cached);
        } catch (e) {
          if (sqlDb?.project === project && sqlDb.conn === conn.id && sqlDb.db === db) { sqlDb = { ...sqlDb, state: 'error', error: e.message }; queueStatus(); }
          return;
        }
      }
      if (sqlDb?.project !== project || sqlDb.conn !== conn.id || sqlDb.db !== db) return; // nel frattempo scelto altro
      sqlDb = { ...sqlDb, state: 'ready', ns: cached.ns, tables: cached.tables };
      applySqlSchema();
    }
    function saveSqlChoice(value) {
      const all = readSqlStore();
      all[projectId] = value;
      try { localStorage.setItem(SQL_DB_STORE, JSON.stringify(all)); } catch { /* solo per questa pagina */ }
    }
    // menu della barra di stato: connessioni (prima quelle del progetto), poi i database di quella scelta
    async function sqlDbMenu(x, y) {
      let conns = [];
      try { conns = (await dbApi().get('/connections')).connections || []; } catch (e) { toast(e.message, 'error'); return; }
      conns = conns.filter(c => !c.engineMissing).sort((a, b) => (b.projectId === projectId) - (a.projectId === projectId) || String(a.label).localeCompare(String(b.label)));
      const items = [];
      if (sqlDb?.state === 'ready' || sqlDb?.state === 'error') {
        const conn = conns.find(c => c.id === sqlDb.conn);
        if (conn) items.push({ label: t('sqlDb.reload'), icon: 'refresh-cw', action: () => loadSqlSchema(conn, sqlDb.db, { force: true }) }, 'separator');
      }
      for (const c of conns.slice(0, 40)) {
        items.push({ label: c.projectId === projectId ? t('sqlDb.ofProject', { name: c.label || c.id }) : (c.label || c.id), icon: sqlDb?.conn === c.id ? 'check' : 'database', action: () => pickDatabase(c, x, y) });
      }
      if (!conns.length) items.push({ label: t('sqlDb.noConnections'), icon: 'info', disabled: true, action: () => {} });
      items.push('separator', { label: t('sqlDb.none'), icon: 'circle-slash', action: () => { saveSqlChoice(null); sqlDb = { project: projectId, state: 'idle' }; applySqlSchema(); } });
      ctx.ui.contextMenu(x, Math.max(8, y - 8 - Math.min(items.length, 40) * 30), items);
    }
    async function pickDatabase(conn, x, y) {
      let r;
      try { r = await dbApi().get(`/connections/${encodeURIComponent(conn.id)}/databases`); } catch (e) { toast(e.message, 'error'); return; }
      const list = (r.databases || []).filter(d => typeof d === 'string');
      const choose = db => { saveSqlChoice({ conn: conn.id, db }); loadSqlSchema(conn, db); };
      if (list.length === 1) { choose(list[0]); return; }
      if (!list.length) { toast(t('sqlDb.noDatabases'), 'error'); return; }
      const def = r.default;
      const sorted = [...list].sort((a, b) => (b === def) - (a === def));
      const items = sorted.slice(0, 60).map(db => ({ label: db === def ? t('sqlDb.default', { name: db }) : db, icon: sqlDb?.conn === conn.id && sqlDb.db === db ? 'check' : 'database', action: () => choose(db) }));
      ctx.ui.contextMenu(x, Math.max(8, y - 8 - Math.min(items.length, 40) * 30), items);
    }
    function sqlDbChip(tab, st) {
      if (!hasDbExtension() || !tabUsesSql(tab, st)) return '';
      ensureSqlDb();
      const d = sqlDb?.project === projectId ? sqlDb : null;
      const state = d?.state || 'idle';
      const text = state === 'idle' ? t('sqlDb.choose') : `${d.label} · ${d.db}`;
      const title = state === 'ready' ? t('sqlDb.ready', { count: d.tables }) : state === 'loading' ? t('sqlDb.loading') : state === 'error' ? t('sqlDb.error', { error: d.error }) : t('sqlDb.title');
      const ic = state === 'loading' ? 'loader-circle' : state === 'error' ? 'circle-alert' : 'database';
      return `<button class="btn btn-ghost btn-sm ed-sqldb ed-sqldb-${esc(state)}" data-ed="sqldb" title="${esc(title)}">${icon(ic)} ${esc(text)}</button>`;
    }

    // Minimappa a destra: il file in piccolo, con la parte visibile evidenziata; clic o trascinamento
    // per scorrere. A lato le righe cambiate rispetto a git (verde aggiunte, giallo modificate)
    const MINIMAP_STORE = 'kelbo.editor.minimap';
    let minimapOn = (() => { try { return localStorage.getItem(MINIMAP_STORE) !== '0'; } catch { return true; } })();
    const MINIMAP_COLORS = { add: '#3fb950', mod: '#d29922', gone: '#f85149' };
    function minimapExtension() {
      if (!minimapOn || !CM.showMinimap || !changesField) return [];
      return CM.showMinimap.compute([changesField], state => {
        const gutter = {};
        for (const h of state.field(changesField).hunks) {
          if (h.type === 'gone') { gutter[Math.min(h.start + 1, state.doc.lines)] = MINIMAP_COLORS.gone; continue; }
          for (let i = h.start; i < h.start + h.count && i < state.doc.lines; i++) gutter[i + 1] = MINIMAP_COLORS[h.type] || MINIMAP_COLORS.mod;
        }
        return {
          create: () => { const dom = document.createElement('div'); dom.className = 'ed-minimap'; return { dom }; },
          displayText: 'characters',
          showOverlay: 'always',
          gutters: [gutter],
        };
      });
    }
    function toggleMinimap() {
      minimapOn = !minimapOn;
      try { localStorage.setItem(MINIMAP_STORE, minimapOn ? '1' : '0'); } catch { /* solo per questa pagina */ }
      if (!editor) return;
      syncConfig(editor.view, editor.tab);
      const v = editor.view; // i blocchi fissi prendono la nuova larghezza
      requestAnimationFrame(() => { const p = stickyPlugin && v.plugin(stickyPlugin); if (p) { p.key = 'x'; p.draw(); } });
    }

    function toggleSticky() {
      stickyOn = !stickyOn;
      try { localStorage.setItem(STICKY_STORE, stickyOn ? '1' : '0'); } catch { /* solo per questa pagina */ }
      const p = editor && editor.view.plugin(stickyPlugin);
      if (p) { p.key = 'x'; p.draw(); }
    }

    // Output di uno script npm sotto l'editor (estensione npm): nel cassetto dell'output del core,
    // agganciato a un processo in corso o appena avviato; si stacca senza fermarlo
    let attached = null; // { id, script, project, close }
    const npmApi = () => ctx.apiFor('npm');
    async function outputMenu(x, y) {
      if (!ctx.hasExtension('npm') || !projectId) return;
      let procs = [], scripts = {};
      try {
        [procs, scripts] = await Promise.all([
          npmApi().get('/processes').then(r => (Array.isArray(r) ? r : r?.processes || [])),
          npmApi().get(`/projects/${encodeURIComponent(projectId)}/package`).then(r => r.scripts || {}).catch(() => ({})),
        ]);
      } catch (e) { toast(e.message, 'error'); return; }
      const mine = procs.filter(p => p.projectId === projectId).sort((a, b) => (b.running - a.running) || (b.startedAt || 0) - (a.startedAt || 0));
      const items = mine.map(p => ({
        label: t(p.running ? 'output.running' : 'output.ended', { script: p.script }),
        icon: p.running ? 'activity' : 'history',
        action: () => attach(p),
      }));
      if (attached) items.push({ label: t('output.detach'), icon: 'unplug', action: detach });
      const names = Object.keys(scripts);
      if (items.length) items.push('separator');
      if (names.length) items.push(...names.slice(0, 30).map(name => ({ label: t('output.run', { script: name }), icon: 'play', action: () => runScript(name) })));
      else items.push({ label: t('output.noScripts'), icon: 'info', disabled: true, action: () => {} });
      ctx.ui.contextMenu(x, Math.max(8, y - 8 - Math.min(items.length, 40) * 30), items);
    }
    async function runScript(name) {
      let r;
      try { r = await npmApi().post(`/projects/${encodeURIComponent(projectId)}/run`, { script: name }); }
      catch (e) { toast(e.message, 'error'); return; }
      attach({ id: r.id, script: name, projectId, running: true });
    }
    function detach() {
      attached?.close?.();
      attached = null;
      outPane.actions([]);
      queueStatus();
    }
    function attach(p) {
      detach();
      const out = outPane;
      const project = projects.find(x => x.id === p.projectId);
      out.open(`npm run ${p.script}${project ? ` · ${project.label}` : ''}`, { project: p.projectId });
      out.clear();
      const me = { id: p.id, script: p.script, project: p.projectId, running: !!p.running };
      attached = me;
      const setActions = () => {
        if (attached !== me) return;
        out.actions([
          ...(me.running ? [{ icon: 'square', title: t('output.stop'), action: async () => { try { await npmApi().del(`/processes/${encodeURIComponent(me.id)}`); } catch (e) { toast(e.message, 'error'); } } }] : []),
          { icon: 'rotate-cw', title: t('output.restart'), action: async () => {
            try {
              if (me.running) { await npmApi().post(`/processes/${encodeURIComponent(me.id)}/restart`, {}); attach({ ...p, running: true }); }
              else runScript(me.script);
            } catch (e) { toast(e.message, 'error'); }
          } },
          { icon: 'unplug', title: t('output.detach'), action: () => { detach(); out.close(); } },
        ]);
      };
      setActions();
      me.close = npmApi().events(`/processes/${encodeURIComponent(p.id)}/stream`, ({ type, data }) => {
        if (attached !== me) return;
        if (type === 'history' || type === 'stdout') out.append(String(data), 'out');
        else if (type === 'exit') {
          me.running = false;
          out.append(`\n${data?.removed ? t('output.removed') : t('output.exited', { code: data?.exitCode ?? '?' })}\n`, 'sys');
          setActions();
        }
      }, () => {}, { reconnect: true });
      queueStatus();
    }

    // ---------- Pannello in basso: output di uno script (npm) e risposta HTTP, affiancati ----------
    // Stessa API del cassetto dell'output del core (open, append, actions, clear, close), ma dentro
    // l'editor e con due riquadri. Altezza trascinando il bordo in alto, ricordata nel browser.
    const DOCK_STORE = 'kelbo.editor.dockHeight';
    const dockEl = $(ctx.root, 'dock');
    {
      const h = Number((() => { try { return localStorage.getItem(DOCK_STORE); } catch { return null; } })());
      if (h >= 100) dockEl.style.setProperty('--dock-h', `${h}px`);
    }
    function syncDock() { dockEl.hidden = [...dockEl.querySelectorAll('.ed-pane')].every(p => p.hidden); }
    function makePane(name, { onClose } = {}) {
      const el = dockEl.querySelector(`[data-pane="${name}"]`);
      const body = el.querySelector('[data-role="pane-body"]');
      const info = { from: 'editor' };
      let ansi = { out: ctx.ui.ansiState(), err: ctx.ui.ansiState() };
      const pane = {
        el, body, info,
        get open() { return !el.hidden; },
        open(title, opts = {}) {
          el.querySelector('[data-role="pane-title"]').textContent = title;
          if (opts.project) info.project = opts.project; else delete info.project;
          body.innerHTML = '';
          ansi = { out: ctx.ui.ansiState(), err: ctx.ui.ansiState() };
          pane.actions([]);
          el.hidden = false;
          syncDock();
        },
        title(text) { el.querySelector('[data-role="pane-title"]').textContent = text; },
        actions(list = []) {
          el.querySelector('[data-role="pane-actions"]').replaceChildren(...list.map(a => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = `btn btn-sm ${a.cls || 'btn-ghost'}`;
            b.innerHTML = `${a.icon ? ctx.ui.icon(a.icon) : ''}${a.icon && a.label ? ' ' : ''}${a.label ? esc(a.label) : ''}`;
            if (a.title) { b.title = a.title; b.setAttribute('aria-label', a.title); }
            b.disabled = !!a.disabled;
            b.addEventListener('click', () => { try { a.action?.(); } catch (e) { console.error(e); } });
            return b;
          }));
        },
        append(text, cls = 'out') {
          const span = document.createElement('span');
          if (cls === 'sys') { span.className = 'ansi-sys'; span.textContent = text; }
          else {
            span.innerHTML = ctx.ui.ansiToHtml(String(text), cls === 'err' ? ansi.err : ansi.out);
            if (cls === 'err') span.classList.add('ansi-stderr');
            ctx.ui.values?.link?.(span, info);
          }
          const stick = body.scrollTop + body.clientHeight >= body.scrollHeight - 30;
          body.appendChild(span);
          if (stick) body.scrollTop = body.scrollHeight;
        },
        html(markup) { body.innerHTML = markup; ctx.ui.values?.link?.(body, info); },
        clear() { body.innerHTML = ''; ansi = { out: ctx.ui.ansiState(), err: ctx.ui.ansiState() }; },
        close() { el.hidden = true; syncDock(); onClose?.(); },
      };
      el.querySelector('[data-pane-act="close"]').addEventListener('click', () => pane.close());
      el.querySelector('[data-pane-act="clear"]')?.addEventListener('click', () => pane.clear());
      return pane;
    }
    const outPane = makePane('out', { onClose: () => { if (attached) detach(); } });
    const httpPane = makePane('http');
    ctx.ui.json?.bind?.(httpPane.body);
    // bordo in alto: trascinandolo cambia l'altezza (tra 100 px e quasi tutto il pannello)
    $(ctx.root, 'dock-grip').addEventListener('pointerdown', e => {
      e.preventDefault();
      const startY = e.clientY, startH = dockEl.offsetHeight;
      const max = Math.max(140, ctx.root.querySelector('.ed').offsetHeight - 160);
      const move = ev => dockEl.style.setProperty('--dock-h', `${Math.min(max, Math.max(100, startH + startY - ev.clientY))}px`);
      const up = () => {
        window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up);
        try { localStorage.setItem(DOCK_STORE, String(dockEl.offsetHeight)); } catch { /* solo per questa pagina */ }
      };
      window.addEventListener('pointermove', move); window.addEventListener('pointerup', up);
    });

    // ---------- HTTP (estensione http-client): ▶ sulle rotte, file .http, ultima chiamata ----------
    // Le rotte del progetto: quelle Express le trova il modulo HTTP (per ogni sezione collegata al
    // progetto), quelle di CodeIgniter il backend dell'editor (routes.js). Le richieste partono con
    // /send del modulo HTTP, quindi con le variabili, l'ambiente attivo e i login della sezione.
    const HTTP_LAST_STORE = 'kelbo.editor.httpLast';
    const HTTP_LAST_MAX = 100000; // corpo più lungo: la chiamata non si ricorda
    const httpOn = () => ctx.hasExtension('http-client');
    const httpApi = () => ctx.apiFor('http-client');
    const enc = encodeURIComponent;
    let httpCache = { at: 0, list: null };
    async function httpSections(force = false) {
      if (!force && httpCache.list && Date.now() - httpCache.at < 15000) return httpCache.list;
      const list = await httpApi().get('/sections');
      httpCache = { at: Date.now(), list: Array.isArray(list) ? list : [] };
      return httpCache.list;
    }
    // sezione HTTP del progetto; se non c'è si propone di crearla (null se annullato)
    async function projectSection({ create = true } = {}) {
      let s = (await httpSections()).find(x => x.projectId === projectId) || null;
      if (s || !create) return s;
      const project = projects.find(p => p.id === projectId);
      const ok = await askChoice(t('http.noSectionTitle'), t('http.noSection', { project: project?.label || projectId }), [{ id: 'create', label: t('http.createSection'), cls: 'btn-primary', icon: 'plus' }]);
      if (ok !== 'create') return null;
      let baseUrl = '';
      try { baseUrl = (await httpApi().get(`/base-url?project=${enc(projectId)}`))?.baseUrl || ''; } catch { /* si compila dopo */ }
      s = await httpApi().post('/sections', { label: project?.label || projectId, projectId, baseUrl });
      httpCache.list = null;
      return s;
    }

    // ---- rotte ----
    let routeInfo = { project: null, at: 0, list: [], byFile: new Map() }, routeLoading = null;
    const routeKey = r => `${r.method} ${r.path} ${r.file}:${r.line}`;
    async function loadRoutes(force = false) {
      if (!httpOn() || !projectId) return [];
      const project = projectId;
      if (!force && routeInfo.project === project && Date.now() - routeInfo.at < 30000) return routeInfo.list;
      if (!force && routeLoading?.project === project) return routeLoading.promise;
      const promise = (async () => {
        const all = [];
        try { for (const r of (await ctx.api.get(`/projects/${enc(project)}/routes`)).routes || []) all.push(r); } catch { /* niente CodeIgniter */ }
        try {
          for (const s of (await httpSections(force)).filter(x => x.projectId === project)) {
            const d = await httpApi().get(`/sections/${enc(s.id)}/routes`);
            for (const r of d.routes || []) if (r.complete !== false) all.push({ ...r, source: 'express', section: s.id });
          }
        } catch { /* modulo HTTP senza rotte */ }
        const seen = new Set(), list = [], byFile = new Map();
        const put = (file, line, r) => {
          if (!file || !line) return;
          if (!byFile.has(file)) byFile.set(file, []);
          byFile.get(file).push({ line, route: r });
        };
        for (const r of all) {
          if (seen.has(routeKey(r))) continue;
          seen.add(routeKey(r));
          list.push(r);
          put(r.file, r.line, r);
          if (r.handler?.file && (r.handler.file !== r.file || r.handler.line !== r.line)) put(r.handler.file, r.handler.line, r);
        }
        if (projectId === project) routeInfo = { project, at: Date.now(), list, byFile };
        routeLoading = null;
        return list;
      })();
      routeLoading = { project, promise };
      return promise;
    }
    // percorso di una rotta → espressione regolare (parametri Express e segnaposto di CodeIgniter)
    const CI_PLACEHOLDERS = { num: '-?\\d+', segment: '[^/]+', any: '.*', alpha: '[A-Za-z]+', alphanum: '[A-Za-z0-9]+', hash: '[^/]+', uuid: '[0-9a-fA-F-]{36}' };
    function routeRegex(p) {
      let out = '';
      for (let i = 0; i < p.length;) {
        const rest = p.slice(i);
        let m;
        if ((m = /^\(:(\w+)\)/.exec(rest))) { out += `(?:${CI_PLACEHOLDERS[m[1]] || '[^/]+'})`; i += m[0].length; }
        else if ((m = /^:(\w+)(\([^)]*\))?\??/.exec(rest))) { out += '[^/]+'; i += m[0].length; }
        else if (rest[0] === '*') { out += '.*'; i++; }
        else if ((m = /^\([^)]*\)/.exec(rest))) { out += m[0]; i += m[0].length; } // regex delle rotte di CodeIgniter 3
        else { out += rest[0].replace(/[.*+?^${}()|[\]\\]/g, '\\$&'); i++; }
      }
      try { return new RegExp(`^${out.replace(/\/$/, '') || ''}/?$`, 'i'); } catch { return null; }
    }
    const routeParams = p => (p.match(/\(:\w+\)|:\w+|\*/g) || []).length;
    // rotta che gestisce un URL (anche con l'app in una sottocartella o dietro index.php)
    function matchRoute(list, method, url) {
      let pathname;
      try { pathname = new URL(url, 'http://x').pathname; } catch { return null; }
      const segs = pathname.replace(/\/index\.php(?=\/|$)/, '').split('/').filter(Boolean).map(s => { try { return decodeURIComponent(s); } catch { return s; } });
      const m = String(method || 'GET').toUpperCase();
      for (let skip = 0; skip <= segs.length; skip++) {
        const p = `/${segs.slice(skip).join('/')}`;
        const hits = list.filter(r => (r.method === m || r.method === 'ALL') && routeRegex(r.path)?.test(p));
        if (hits.length) return hits.sort((a, b) => (a.method === 'ALL') - (b.method === 'ALL') || routeParams(a.path) - routeParams(b.path))[0];
      }
      return null;
    }
    // aperta dal modulo HTTP (Apri nel codice): file e riga di chi gestisce la richiesta
    async function openRoute({ method, url, project }) {
      if (!projects.length) await loadProjects();
      if (project && project !== projectId && projects.some(p => p.id === project)) await selectProject(project);
      if (project && project !== projectId) return;
      const r = matchRoute(await loadRoutes(true), method, url);
      if (!r) { toast(t('http.noRoute', { route: `${String(method || 'GET').toUpperCase()} ${url}` }), 'info'); return; }
      const at = r.handler?.file && r.handler.line ? r.handler : r;
      openFile(at.file, { line: at.line, column: 1 });
    }

    // ---- marcatori ▶ nel margine (rotte e richieste dei file .http) ----
    let setRunMarks = null, runField = null, RunMarker = null;
    // ---- autore della riga (git blame) ----
    // accanto alla riga del cursore: autore, quando, messaggio del commit; un clic mostra il commit.
    // Calcolato sul testo dell'editor (le righe cambiate e non salvate risultano non nel commit)
    const BLAME_STORE = 'kelbo.editor.blame';
    const gitOn = () => !!gitInfo?.repo;
    let blameOn = localStorage.getItem(BLAME_STORE) !== '0';
    let setBlame = null, blameField = null, BlameWidget = null, blameTimer = null, blameLineTimer = null, blameSeq = 0;
    function blameExtensions() {
      setBlame = CM.StateEffect.define();
      BlameWidget = class extends CM.WidgetType {
        constructor(c) { super(); this.c = c; }
        eq(o) { return o.c === this.c; }
        toDOM() {
          const s = document.createElement('span');
          s.className = 'ed-blame';
          s.dataset.blame = this.c.sha;
          const c = this.c;
          s.textContent = c.uncommitted ? t('blame.uncommitted') : `${c.author || '?'}, ${fmt.relative(c.time)} · ${c.summary || ''}`;
          s.title = c.uncommitted ? t('blame.uncommittedTitle') : t('blame.title', { sha: c.sha.slice(0, 8), date: fmt.date(c.time) });
          return s;
        }
        ignoreEvent() { return false; }
      };
      blameField = CM.StateField.define({
        create: () => CM.Decoration.none,
        update(v, tr) {
          for (const e of tr.effects) if (e.is(setBlame)) return e.value;
          return tr.docChanged ? CM.Decoration.none : v;
        },
        provide: f => CM.EditorView.decorations.from(f),
      });
      return [blameField, CM.EditorView.domEventHandlers({
        mousedown(e) {
          const b = e.target.closest?.('[data-blame]');
          if (!b) return false;
          e.preventDefault();
          if (!/^0+$/.test(b.dataset.blame)) showCommit(b.dataset.blame);
          return true;
        },
      })];
    }
    // dati del blame della scheda per il testo attuale (chiesti di nuovo poco dopo le modifiche)
    async function loadBlame(tab, view) {
      const doc = view.state.doc;
      if (tab.blame?.doc === doc || tab.blame?.loading === doc) return;
      tab.blame = { ...(tab.blame || {}), loading: doc };
      const seq = ++blameSeq;
      let r = null;
      try { r = await api.blame({ path: tab.path, content: diskText(tab, doc.toString()) }); } catch { r = null; }
      if (seq !== blameSeq && tab.blame?.loading !== doc) return;
      tab.blame = { doc, data: r?.tracked ? r : null };
      if (editor?.tab === tab && editor.view.state.doc === doc) showBlameLine(editor.view);
    }
    function showBlameLine(view) {
      const tab = editor?.tab;
      if (!blameField || !tab || editor.view !== view) return;
      const data = blameOn && tab.blame?.doc === view.state.doc ? tab.blame.data : null;
      const sel = view.state.selection.main;
      const line = view.state.doc.lineAt(sel.head);
      const c = data && sel.empty ? data.commits[data.lines[line.number - 1]] : null;
      const cur = view.state.field(blameField).size ? view.state.field(blameField) : null;
      const next = c ? CM.Decoration.set([CM.Decoration.widget({ widget: new BlameWidget(c), side: 1 }).range(line.to)]) : CM.Decoration.none;
      if (!c && !cur) return;
      view.dispatch({ effects: setBlame.of(next) });
    }
    function blameAfter(u) {
      if (!blameOn || !editor || !gitOn()) return;
      const { tab, view } = editor;
      // dopo una modifica si aspetta che si smetta di scrivere; gli altri aggiornamenti (lint, suggerimenti…)
      // non rimandano una richiesta già in attesa
      if (u.docChanged || (!blameTimer && (!tab.blame || tab.blame.doc !== view.state.doc))) {
        clearTimeout(blameTimer);
        blameTimer = setTimeout(() => { blameTimer = null; if (editor?.view === view) loadBlame(tab, view); }, u.docChanged ? 1200 : 200);
      }
      if (u.selectionSet || u.docChanged) { clearTimeout(blameLineTimer); blameLineTimer = setTimeout(() => { if (editor?.view === view) showBlameLine(view); }, 120); }
    }
    function toggleBlame() {
      blameOn = !blameOn;
      localStorage.setItem(BLAME_STORE, blameOn ? '1' : '0');
      if (editor) { if (blameOn) { editor.tab.blame = null; loadBlame(editor.tab, editor.view); } else showBlameLine(editor.view); }
    }
    async function showCommit(sha) {
      let c;
      try { c = await api.commit(sha); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      const [subject, ...rest] = c.message.split('\n');
      ctx.ui.openModal(t('blame.commitTitle', { sha: c.sha.slice(0, 8) }), `<div class="ed-commit">
          <p class="ed-commit-subject">${esc(subject)}</p>
          ${rest.join('\n').trim() ? `<pre class="ed-commit-body">${esc(rest.join('\n').trim())}</pre>` : ''}
          <p class="ed-commit-meta">${icon('user')} ${esc(c.author)}${c.email ? ` &lt;${esc(c.email)}&gt;` : ''} · ${icon('clock')} ${esc(fmt.date(c.time))}</p>
          <p class="ed-commit-meta"><code>${esc(c.sha)}</code> <button type="button" class="btn btn-ghost btn-sm" data-copy-sha="${esc(c.sha)}">${icon('copy')} ${esc(t('blame.copySha'))}</button></p>
          ${c.stat ? `<pre class="ed-commit-stat">${esc(c.stat)}</pre>` : ''}
        </div>`, `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.close'))}</button>`);
      document.querySelector('.ed-commit')?.closest('.modal')?.classList.add('modal-wide');
      document.querySelector('[data-copy-sha]')?.addEventListener('click', e => navigator.clipboard?.writeText(e.currentTarget.dataset.copySha).then(() => toast(t('blame.copied'), 'success'), () => {}));
    }

    // ---- colori nei fogli di stile: un quadratino prima di ogni colore, un clic lo cambia ----
    // (dall'albero sintattico del CSS, anche dentro HTML e componenti: ColorLiteral e rgb()/hsl();
    // un selettore #fade non è un colore)
    const COLOR_TEXT = /^(#[0-9a-f]{3,8}\b|(?:rgba?|hsla?)\([^()]{1,80}\))/i;
    const clamp01 = x => Math.min(1, Math.max(0, x));
    function hslToRgb(h, s, l) {
      h = ((h % 360) + 360) % 360; s = clamp01(s); l = clamp01(l);
      const k = n => (n + h / 30) % 12, a = s * Math.min(l, 1 - l);
      const f = n => l - a * Math.max(-1, Math.min(k(n) - 3, 9 - k(n), 1));
      return { r: f(0) * 255, g: f(8) * 255, b: f(4) * 255 };
    }
    function rgbToHsl({ r, g, b }) {
      r /= 255; g /= 255; b /= 255;
      const max = Math.max(r, g, b), min = Math.min(r, g, b), l = (max + min) / 2, d = max - min;
      if (!d) return { h: 0, s: 0, l };
      const s = d / (1 - Math.abs(2 * l - 1));
      const h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
      return { h: (h * 60 + 360) % 360, s, l };
    }
    // testo di un colore CSS → { r, g, b, a, kind, … come era scritto } (null se non è un colore fisso)
    function parseCssColor(text) {
      const t0 = String(text).trim();
      let m = /^#([0-9a-f]{3,8})$/i.exec(t0);
      if (m) {
        const h = m[1];
        if (![3, 4, 6, 8].includes(h.length)) return null;
        const full = h.length <= 4 ? [...h].map(c => c + c).join('') : h;
        return { r: parseInt(full.slice(0, 2), 16), g: parseInt(full.slice(2, 4), 16), b: parseInt(full.slice(4, 6), 16), a: full.length === 8 ? parseInt(full.slice(6, 8), 16) / 255 : 1, kind: 'hex', short: h.length <= 4, hasAlpha: h.length === 4 || h.length === 8, upper: h === h.toUpperCase() && /[a-f]/i.test(h) };
      }
      m = /^(rgba?|hsla?)\(\s*([^()]*?)\s*\)$/i.exec(t0);
      if (!m) return null;
      const fn = m[1].toLowerCase(), comma = m[2].includes(',');
      const parts = m[2].split(comma ? /\s*,\s*/ : /\s*\/\s*|\s+/).filter(Boolean);
      if (parts.length !== 3 && parts.length !== 4) return null;
      const num = (v, pctScale) => {
        const x = /^([+-]?(?:\d+\.?\d*|\.\d+))(%|deg)?$/i.exec(v);
        if (!x) return NaN;
        return x[2] === '%' ? (parseFloat(x[1]) / 100) * pctScale : parseFloat(x[1]);
      };
      const alphaText = parts[3];
      const a = alphaText === undefined ? 1 : clamp01(num(alphaText, 1));
      if (Number.isNaN(a)) return null;
      const base = { a, kind: fn.startsWith('rgb') ? 'rgb' : 'hsl', fn, comma, hasAlpha: alphaText !== undefined, alphaPct: /%$/.test(alphaText || '') };
      if (base.kind === 'rgb') {
        const [r, g, b] = parts.slice(0, 3).map(v => num(v, 255));
        if ([r, g, b].some(Number.isNaN)) return null;
        return { ...base, r: Math.min(255, Math.max(0, r)), g: Math.min(255, Math.max(0, g)), b: Math.min(255, Math.max(0, b)) };
      }
      const h = num(parts[0], 360), sat = num(parts[1], 1), lig = num(parts[2], 1);
      if ([h, sat, lig].some(Number.isNaN) || !/%$/.test(parts[1]) || !/%$/.test(parts[2])) return null;
      return { ...base, ...hslToRgb(h, sat, lig) };
    }
    const hex2 = n => Math.round(Math.min(255, Math.max(0, n))).toString(16).padStart(2, '0');
    const hex6 = c => `#${hex2(c.r)}${hex2(c.g)}${hex2(c.b)}`;
    const r2 = n => String(Math.round(n * 100) / 100);
    // colore → testo nello stesso formato di like (esadecimale corto o lungo, rgb/hsl con virgole o spazi)
    function formatCssColor(c, like) {
      const alpha = c.a < 0.999 || like.hasAlpha;
      if (like.kind === 'hex') {
        let h = hex6(c).slice(1) + (alpha ? hex2(c.a * 255) : '');
        if (like.short && /^(.)\1(.)\2(.)\3(?:(.)\4)?$/.test(h)) h = h.replace(/(.)\1/g, '$1');
        return `#${like.upper ? h.toUpperCase() : h}`;
      }
      const at = like.alphaPct ? `${Math.round(c.a * 100)}%` : r2(c.a);
      let vals;
      if (like.kind === 'rgb') vals = [c.r, c.g, c.b].map(v => String(Math.round(v)));
      else { const { h, s: sat, l } = rgbToHsl(c); vals = [String(Math.round(h)), `${Math.round(sat * 100)}%`, `${Math.round(l * 100)}%`]; }
      if (like.comma) {
        const fn = alpha ? (like.kind === 'rgb' ? 'rgba' : 'hsla') : like.kind;
        return `${like.fn.length === 4 && alpha ? like.fn : fn}(${[...vals, ...(alpha ? [at] : [])].join(', ')})`;
      }
      return `${like.fn}(${vals.join(' ')}${alpha ? ` / ${at}` : ''})`;
    }
    let ColorWidget = null;
    function colorExtensions() {
      ColorWidget = class extends CM.WidgetType {
        constructor(css) { super(); this.css = css; }
        eq(o) { return o.css === this.css; }
        toDOM() {
          const w = document.createElement('span');
          w.className = 'ed-color-swatch';
          w.title = t('color.edit');
          const i = document.createElement('span');
          i.style.background = this.css; // proprietà del DOM, non HTML
          w.appendChild(i);
          return w;
        }
        ignoreEvent() { return false; }
      };
      const build = view => {
        const st = view.state, tree = CM.syntaxTree(st), out = [];
        for (const { from, to } of view.visibleRanges) {
          tree.iterate({ from, to, enter: n => {
            if (out.length > 600) return false;
            let ok = n.name === 'ColorLiteral';
            // rgb()/hsl() del CSS (Callee: nel JavaScript la funzione è un VariableName)
            if (!ok && n.name === 'CallExpression') { const c = n.node.firstChild; ok = c?.name === 'Callee' && /^(rgba?|hsla?)$/i.test(st.sliceDoc(c.from, c.to)); }
            // attributo style dell'HTML: il valore non arriva come CSS nell'albero, i colori dal testo
            if (n.name === 'AttributeValue') {
              const name = n.node.prevSibling?.prevSibling;
              if (name?.name !== 'AttributeName' || st.sliceDoc(name.from, name.to).toLowerCase() !== 'style') return false;
              const v = st.sliceDoc(n.from, n.to);
              for (const m of v.matchAll(/#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?)\([^()]{1,80}\)/gi)) {
                const c = parseCssColor(m[0]);
                if (c) out.push(CM.Decoration.widget({ widget: new ColorWidget(`rgba(${Math.round(c.r)},${Math.round(c.g)},${Math.round(c.b)},${r2(c.a)})`), side: -1 }).range(n.from + m.index));
              }
              return false;
            }
            if (!ok) return;
            const text = st.sliceDoc(n.from, n.to);
            const c = parseCssColor(text);
            if (c) out.push(CM.Decoration.widget({ widget: new ColorWidget(`rgba(${Math.round(c.r)},${Math.round(c.g)},${Math.round(c.b)},${r2(c.a)})`), side: -1 }).range(n.from));
            return false;
          } });
        }
        return CM.Decoration.set(out, true);
      };
      return [CM.ViewPlugin.fromClass(class {
        constructor(view) { this.decorations = build(view); }
        update(u) { if (u.docChanged || u.viewportChanged || CM.syntaxTree(u.startState) !== CM.syntaxTree(u.state)) this.decorations = build(u.view); }
      }, { decorations: v => v.decorations }), CM.EditorView.domEventHandlers({
        mousedown(e, view) {
          const sw = e.target.closest?.('.ed-color-swatch');
          if (!sw) return false;
          e.preventDefault();
          openColorPop(view, view.posAtDOM(sw), sw.getBoundingClientRect());
          return true;
        },
      })];
    }
    // popup del colore: selettore del browser, contagocce, testo, Color picker
    let colorPop = null; // { el, view, tab, from, to, like }
    function closeColorPop() {
      if (!colorPop) return;
      colorPop.el.remove();
      document.removeEventListener('mousedown', colorPop.outside, true);
      colorPop = null;
    }
    function colorAt(view, pos) {
      const m = COLOR_TEXT.exec(view.state.sliceDoc(pos, Math.min(view.state.doc.length, pos + 90)));
      const like = m && parseCssColor(m[1]);
      return like ? { from: pos, to: pos + m[1].length, text: m[1], like } : null;
    }
    function replaceColor(text, userEvent = 'input.color') {
      const p = colorPop;
      if (!p || editor?.view !== p.view) return;
      p.view.dispatch({ changes: { from: p.from, to: p.to, insert: text }, userEvent });
      p.to = p.from + text.length;
      p.text = text;
    }
    function openColorPop(view, pos, rect) {
      closeColorPop();
      const at = colorAt(view, pos);
      if (!at) return;
      const tab = editor.tab;
      const el = document.createElement('div');
      el.className = 'ed-color-pop';
      const picker = ctx.hasExtension('color-picker');
      el.innerHTML = `<input type="color" data-color-input value="${esc(hex6(at.like))}" title="${esc(t('color.choose'))}">
        <input class="form-input form-input-sm" data-color-text spellcheck="false" value="${esc(at.text)}" aria-label="${esc(t('color.value'))}">
        ${'EyeDropper' in window ? `<button type="button" class="btn btn-ghost btn-sm" data-color-drop title="${esc(t('color.eyedropper'))}" aria-label="${esc(t('color.eyedropper'))}">${icon('pipette')}</button>` : ''}
        ${picker ? `<button type="button" class="btn btn-ghost btn-sm" data-color-picker title="${esc(t('color.openPicker'))}" aria-label="${esc(t('color.openPicker'))}">${icon('palette')}</button>` : ''}`;
      document.body.appendChild(el);
      const w = el.offsetWidth, h = el.offsetHeight;
      el.style.left = `${Math.max(4, Math.min(window.innerWidth - w - 4, rect.left))}px`;
      el.style.top = `${rect.bottom + 4 + h > window.innerHeight ? Math.max(4, rect.top - h - 4) : rect.bottom + 4}px`;
      colorPop = { el, view, tab, from: at.from, to: at.to, text: at.text, like: at.like, outside: e => { if (!el.contains(e.target)) closeColorPop(); } };
      document.addEventListener('mousedown', colorPop.outside, true);
      const textEl = el.querySelector('[data-color-text]');
      const fromRgb = c => { const like = colorPop.like; const out = formatCssColor({ ...c, a: c.a ?? parseCssColor(colorPop.text)?.a ?? 1 }, like); replaceColor(out); textEl.value = out; };
      el.querySelector('[data-color-input]').addEventListener('input', e => { const c = parseCssColor(e.target.value); if (c) fromRgb({ r: c.r, g: c.g, b: c.b }); });
      textEl.addEventListener('keydown', e => {
        if (e.key === 'Escape') { closeColorPop(); view.focus(); }
        if (e.key !== 'Enter') return;
        e.preventDefault();
        const c = parseCssColor(textEl.value);
        if (!c) { textEl.classList.add('ed-bad'); return; }
        textEl.classList.remove('ed-bad');
        replaceColor(textEl.value.trim(), 'input.color');
        colorPop.like = c;
        el.querySelector('[data-color-input]').value = hex6(c);
      });
      el.querySelector('[data-color-drop]')?.addEventListener('click', async () => {
        try { const r = await new window.EyeDropper().open(); const c = parseCssColor(r.sRGBHex); if (c && colorPop) { fromRgb({ r: c.r, g: c.g, b: c.b }); el.querySelector('[data-color-input]').value = hex6(c); } } catch { /* annullato */ }
      });
      el.querySelector('[data-color-picker]')?.addEventListener('click', () => {
        const p = colorPop, c = parseCssColor(p.text);
        const token = String(Date.now());
        pendingColor = { token, tab: p.tab, from: p.from, text: p.text, like: p.like };
        closeColorPop();
        const line = p.view.state.doc.lineAt(p.from).number;
        ctx.open('color-picker', { color: c ? formatCssColor(c, { kind: 'hex', hasAlpha: c.a < 1 }) : p.text, use: { from: 'editor', token, label: `${baseName(p.tab.path)}:${line}` } });
      });
      textEl.focus(); textEl.select();
    }
    // colore scelto nel Color picker per un colore del file (evento color-picker:use)
    let pendingColor = null;
    ctx.bus.on('color-picker:use', ev => {
      const p = pendingColor;
      if (!p || !ev || ev.token !== p.token) return;
      pendingColor = null;
      const c = ev.color && parseCssColor(ev.color);
      if (!c) return;
      const i = tabs.indexOf(p.tab);
      if (i < 0) return;
      if (current !== i) activate(i);
      const view = editor?.tab === p.tab ? editor.view : null;
      if (!view || view.state.sliceDoc(p.from, p.from + p.text.length) !== p.text) { toast(t('color.moved'), 'error'); return; }
      const text = formatCssColor(c, p.like);
      view.dispatch({ changes: { from: p.from, to: p.from + p.text.length, insert: text }, selection: { anchor: p.from + text.length }, userEvent: 'input.color', scrollIntoView: true });
      view.focus();
    });

    // ---- add-on: pulsanti della barra di stato, voci del menu del codice, riquadri del pannello ----
    const statusActions = [], codeActions = [];
    const safe = fn => { try { return fn(); } catch (e) { console.error(e); return undefined; } };
    const safeRun = fn => { try { const r = fn(); r?.catch?.(e => { console.error(e); toast(e.message, 'error'); }); } catch (e) { console.error(e); toast(e.message, 'error'); } };
    const labelOf = (v, target) => String((typeof v === 'function' ? safe(() => v(target)) : v) ?? '');
    function addAction(list, a) {
      if (!a || typeof a.id !== 'string' || typeof a.run !== 'function') throw new Error('editor: an action needs { id, run }');
      const i = list.findIndex(x => x.id === a.id);
      if (i >= 0) list.splice(i, 1, a); else list.push(a);
    }
    const addonItems = (list, target) => list.map((a, i) => ({ a, i, target })).filter(({ a }) => !a.when || safe(() => a.when(target)));
    function addonTarget() {
      const tab = tabs[current];
      if (!tab || !projectId) return projectId ? { project: projectId, path: null } : null;
      const out = { project: projectId, path: tab.path, dirty: dirty(tab), lang: tab.lang || null };
      if (editor?.tab === tab) {
        const st = editor.view.state, sel = st.selection.main, line = st.doc.lineAt(sel.head);
        out.line = line.number; out.column = sel.head - line.from + 1;
        if (!sel.empty) {
          const a = st.doc.lineAt(sel.from), z = st.doc.lineAt(sel.to);
          // selezione che finisce all'inizio di una riga: quella riga non c'entra
          const endLine = sel.to === z.from && z.number > a.number ? z.number - 1 : z.number;
          out.selection = { start: a.number, end: endLine, text: st.sliceDoc(sel.from, sel.to).slice(0, 100000) };
        }
      }
      return out;
    }
    // riquadro nel pannello in basso: { id, title, icon } → { body, title(text), actions(list), show(), close(), open, onClose(fn), onResize(fn) }
    const addonPanes = new Map();
    function addonPane({ id, title = '', icon: ic = null } = {}) {
      if (typeof id !== 'string' || !/^[a-z0-9-]{1,40}$/.test(id)) throw new Error('editor: dockPane needs an id');
      if (addonPanes.has(id)) return addonPanes.get(id);
      const el = document.createElement('section');
      el.className = 'ed-pane ed-pane-addon';
      el.dataset.pane = `addon-${id}`;
      el.hidden = true;
      el.innerHTML = `<div class="ed-pane-head">${ic ? `<span class="ed-pane-icon">${icon(ic)}</span>` : ''}<span class="ed-pane-title" data-role="pane-title"></span>
          <span class="ed-pane-actions" data-role="pane-actions"></span>
          <button type="button" class="btn btn-ghost btn-sm" data-pane-act="close" title="${esc(t('dock.close'))}" aria-label="${esc(t('dock.close'))}">${icon('x')}</button></div>
        <div class="ed-pane-body ed-pane-raw" data-role="pane-body"></div>`;
      dockEl.appendChild(el);
      const closers = [], resizers = [];
      const body = el.querySelector('[data-role="pane-body"]');
      const ro = new ResizeObserver(() => { if (!el.hidden) for (const fn of resizers) safe(fn); });
      ro.observe(body);
      const pane = {
        body,
        get open() { return !el.hidden; },
        title(text) { el.querySelector('[data-role="pane-title"]').textContent = String(text ?? ''); },
        actions(list = []) {
          el.querySelector('[data-role="pane-actions"]').replaceChildren(...list.map(a => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = `btn btn-sm ${a.cls || 'btn-ghost'}`;
            b.innerHTML = `${a.icon ? icon(a.icon) : ''}${a.icon && a.label ? ' ' : ''}${a.label ? esc(a.label) : ''}`;
            if (a.title) { b.title = a.title; b.setAttribute('aria-label', a.title); }
            b.disabled = !!a.disabled;
            b.addEventListener('click', ev => { const r = b.getBoundingClientRect(); safeRun(() => a.action?.({ x: r.left, y: r.bottom + 2, event: ev })); });
            return b;
          }));
        },
        show() { if (el.hidden) { el.hidden = false; syncDock(); } },
        close() { if (el.hidden) return; el.hidden = true; syncDock(); for (const fn of closers) safe(fn); editor?.view.focus(); },
        onClose(fn) { if (typeof fn === 'function') closers.push(fn); },
        onResize(fn) { if (typeof fn === 'function') resizers.push(fn); },
      };
      pane.title(title);
      el.querySelector('[data-pane-act="close"]').addEventListener('click', () => pane.close());
      addonPanes.set(id, pane);
      return pane;
    }

    // ---- anteprima accanto al codice: Markdown qui, gli altri tipi dagli add-on (punto "preview") ----
    // previewer: { id, label, icon?, matches({ path, lang, text }), mount(el, { path, text, project, open }) →
    // { update(text), destroy() } }. Uno per scheda; il testo arriva mentre si scrive (poco dopo)
    const previewers = [];
    let preview = null; // { tab, kind, el, inst, timer }
    const previewerOf = tab => {
      if (!tab || tab.kind !== 'text') return null;
      const text = editor?.tab === tab ? editor.view.state.doc.toString() : tab.content || '';
      const info = { path: tab.path, lang: tab.lang, text };
      return previewers.find(p => { try { return !!p.matches(info); } catch { return false; } }) || null;
    };
    // percorso del progetto da un link relativo al file ("../img/a.png#x" da "docs/guida.md")
    function linkPath(from, href) {
      const clean = decodeURIComponent(String(href).split(/[?#]/)[0]);
      if (!clean) return null;
      const parts = clean.startsWith('/') ? [] : parentOf(from).split('/').filter(Boolean);
      for (const x of clean.split('/')) {
        if (!x || x === '.') continue;
        if (x === '..') { if (!parts.length) return null; parts.pop(); } else parts.push(x);
      }
      return parts.join('/') || null;
    }
    const slug = text => String(text).toLowerCase().trim().replace(/<[^>]*>/g, '').replace(/[^\p{L}\p{N}\s-]/gu, '').replace(/\s+/g, '-');
    // Markdown con marked: HTML del testo mostrato come testo, link e immagini controllati
    // (immagini del progetto dalla rotta image, quelle esterne solo come link: la CSP le blocca)
    function markdownPreviewer() {
      return {
        id: 'markdown', label: () => t('preview.markdown'), icon: 'book-open',
        matches: ({ lang }) => lang === 'markdown',
        mount(el, info) {
          el.classList.add('ed-md');
          let md = null;
          const make = () => {
            const m = new CM.Marked({ gfm: true, breaks: false });
            m.use({ renderer: {
              html: ({ text }) => esc(text),
              heading({ tokens, depth }) { const inner = this.parser.parseInline(tokens); return `<h${depth} id="${esc(slug(inner))}">${inner}</h${depth}>\n`; },
              link({ href, title, tokens }) {
                const inner = this.parser.parseInline(tokens);
                const h = String(href || '');
                if (/^(javascript|vbscript|data):/i.test(h.trim())) return inner;
                const ext = /^[a-z][a-z0-9+.-]*:/i.test(h);
                return `<a href="${esc(h)}" ${title ? `title="${esc(title)}"` : ''} ${ext ? 'target="_blank" rel="noopener noreferrer"' : 'data-md-link="1"'}>${inner}</a>`;
              },
              image({ href, title, text }) {
                const h = String(href || '');
                if (/^data:image\/(png|jpe?g|gif|webp);/i.test(h)) return `<img src="${esc(h)}" alt="${esc(text)}" ${title ? `title="${esc(title)}"` : ''}>`;
                if (/^[a-z][a-z0-9+.-]*:/i.test(h) || h.startsWith('//')) return `<a href="${esc(h)}" target="_blank" rel="noopener noreferrer" class="ed-md-ext-img">${icon('image')} ${esc(text || h)}</a>`;
                const p = linkPath(info.path, h);
                if (!p) return esc(text);
                return `<img src="${esc(`/api/ext/editor/projects/${encodeURIComponent(info.project)}/image?path=${encodeURIComponent(p)}`)}" alt="${esc(text)}" ${title ? `title="${esc(title)}"` : ''} loading="lazy">`;
              },
            } });
            return m;
          };
          const render = text => {
            md ||= make();
            // un blocco per pezzo di primo livello, con la sua riga: lo scorrimento segue l'editor
            const tokens = md.lexer(text);
            let line = 1;
            const out = [];
            for (const tok of tokens) {
              const one = [tok]; one.links = tokens.links;
              if (tok.type !== 'space') out.push(`<div class="ed-md-block" data-line="${line}">${md.parser(one)}</div>`);
              line += (tok.raw.match(/\n/g) || []).length;
            }
            el.innerHTML = out.join('') || `<div class="ed-tree-msg">${esc(t('preview.emptyMd'))}</div>`;
          };
          render(info.text);
          return { update: render, destroy() { el.innerHTML = ''; el.classList.remove('ed-md'); } };
        },
      };
    }
    function openPreview(tab, show = true) {
      tab.preview = show;
      closePreviewPane();
      if (show && editor?.tab === tab) mountPreview(tab);
      renderStatus();
      if (editor) editor.view.requestMeasure();
    }
    function closePreviewPane() {
      if (!preview) return;
      clearTimeout(preview.timer);
      try { preview.inst?.destroy?.(); } catch (e) { console.error(e); }
      preview.el.closest('.ed-preview')?.remove();
      preview = null;
    }
    function mountPreview(tab) {
      const p = previewerOf(tab);
      const split = $(ctx.root, 'body').querySelector('.ed-split');
      if (!p || !split) { tab.preview = false; return; }
      const pane = document.createElement('section');
      pane.className = 'ed-preview';
      pane.innerHTML = `<div class="ed-preview-head">${icon(p.icon || 'eye')}<span>${esc(typeof p.label === 'function' ? p.label() : p.label)}</span>
        <button type="button" class="btn btn-ghost btn-sm" data-preview-close title="${esc(t('preview.close'))}" aria-label="${esc(t('preview.close'))}">${icon('x')}</button></div>
        <div class="ed-preview-body"></div>`;
      split.appendChild(pane);
      const el = pane.querySelector('.ed-preview-body');
      preview = { tab, kind: p.id, el, inst: null, timer: null };
      try {
        preview.inst = p.mount(el, { path: tab.path, text: editor.view.state.doc.toString(), project: projectId, open: (file, pos) => openFile(file, pos) });
      } catch (e) {
        console.error(e);
        el.innerHTML = `<div class="ed-preview-error">${esc(t('preview.failed', { error: e.message }))}</div>`;
      }
      syncPreviewScroll();
    }
    function previewAfter(u) {
      if (!preview || preview.tab !== editor?.tab) return;
      if (u.docChanged) {
        clearTimeout(preview.timer);
        const pv = preview;
        pv.timer = setTimeout(() => {
          if (preview !== pv || !editor) return;
          try { pv.inst?.update?.(editor.view.state.doc.toString()); } catch (e) { console.error(e); }
          syncPreviewScroll();
        }, 250);
      }
    }
    // Markdown: il blocco della prima riga in vista dell'editor va in cima all'anteprima
    function syncPreviewScroll() {
      if (!preview || preview.kind !== 'markdown' || !editor) return;
      const view = editor.view;
      const top = view.lineBlockAtHeight(view.scrollDOM.scrollTop);
      const line = view.state.doc.lineAt(top.from).number;
      const body = preview.el;
      if (view.scrollDOM.scrollTop <= 2) { body.scrollTop = 0; return; }
      let best = null;
      for (const b of body.querySelectorAll('[data-line]')) { if (Number(b.dataset.line) <= line) best = b; else break; }
      if (best) body.scrollTop = best.offsetTop - body.offsetTop;
    }
    previewers.push({ ...markdownPreviewer(), builtin: true });
    // clic nell'anteprima Markdown: link nel progetto e ancore; doppio clic → la riga nel codice
    $(ctx.root, 'body').addEventListener('click', e => {
      if (e.target.closest('[data-preview-close]')) { const tab = tabs[current]; if (tab) openPreview(tab, false); return; }
      const a = e.target.closest('.ed-md a[data-md-link]');
      if (!a || !preview) return;
      e.preventDefault();
      const href = a.getAttribute('href') || '';
      if (href.startsWith('#')) { preview.el.querySelector(`[id="${CSS.escape(decodeURIComponent(href.slice(1)))}"]`)?.scrollIntoView({ block: 'start' }); return; }
      const p = linkPath(preview.tab.path, href);
      if (p) openFile(p);
    });
    $(ctx.root, 'body').addEventListener('dblclick', e => {
      const b = e.target.closest('.ed-md [data-line]');
      if (b && editor) goTo(Number(b.dataset.line), 1);
    });

    function runExtensions() {
      setRunMarks = CM.StateEffect.define();
      runField = CM.StateField.define({
        create: () => CM.RangeSet.empty,
        update(v, tr) {
          for (const e of tr.effects) if (e.is(setRunMarks)) return e.value;
          return tr.docChanged ? v.map(tr.changes) : v;
        },
      });
      RunMarker = class extends CM.GutterMarker {
        constructor(data, title) { super(); this.data = data; this.title = title; }
        eq(o) { return o.title === this.title; }
        toDOM() { const s = document.createElement('span'); s.className = 'ed-route-run'; s.title = this.title; s.dataset.run = '1'; s.innerHTML = icon('play'); return s; }
      };
      return [runField, CM.gutter({
        class: 'ed-runs',
        markers: v => v.state.field(runField),
        domEventHandlers: {
          mousedown(view, block, e) {
            if (!e.target.closest?.('[data-run]')) return false;
            e.preventDefault();
            let marker = null;
            view.state.field(runField).between(block.from, block.from, (from, to, value) => { marker = value; });
            const { clientX: x, clientY: y } = e;
            // dopo il mousedown, che altrimenti chiuderebbe subito il menu
            if (marker) setTimeout(() => runMarker(marker.data, x, y, view.state.doc.lineAt(block.from).number), 0);
            return true;
          },
        },
      })];
    }
    let runTimer = null;
    function scheduleRunMarks(delay = 300) { clearTimeout(runTimer); runTimer = setTimeout(applyRunMarks, delay); }
    function applyRunMarks() {
      clearTimeout(runTimer);
      if (!editor || !runField) return;
      const { view, tab } = editor;
      const doc = view.state.doc;
      const marks = [];
      if (tab.lang === 'http') {
        if (httpOn()) for (const r of parseHttpFile(doc.toString())) marks.push([r.line, { kind: 'http' }, `${r.method} ${r.url}`]);
      } else {
        if (tab.wasDirty) return; // le righe delle rotte sono quelle del file salvato: restano quelle spostate
        const byLine = new Map();
        for (const { line, route } of routeInfo.project === projectId ? routeInfo.byFile.get(tab.path) || [] : []) {
          if (line > doc.lines) continue;
          if (!byLine.has(line)) byLine.set(line, []);
          byLine.get(line).push(route);
        }
        for (const [line, routes] of byLine) marks.push([line, { kind: 'route', routes }, routes.map(r => `${r.method === 'ALL' ? 'GET' : r.method} ${r.path}`).join('\n')]);
      }
      marks.sort((a, b) => a[0] - b[0]);
      const b = new CM.RangeSetBuilder();
      for (const [line, data, title] of marks) { const from = doc.line(line).from; b.add(from, from, new RunMarker(data, `${title}\n${t('http.runHint')}`)); }
      view.dispatch({ effects: setRunMarks.of(b.finish()) });
    }
    async function refreshRoutes(force = false) {
      if (!httpOn() || !projectId) return;
      await loadRoutes(force);
      applyRunMarks();
    }
    function runMarker(data, x, y, line) {
      if (data.kind === 'http') { sendHttpAt(line); return; }
      const items = [];
      for (const r of data.routes) items.push({ icon: 'play', label: t('http.sendRoute', { route: `${r.method === 'ALL' ? 'GET' : r.method} ${r.path}` }), action: () => sendRoute(r) });
      items.push('separator');
      for (const r of data.routes.slice(0, 3)) items.push({ icon: 'send', label: t('http.openInHttp', { route: `${r.method === 'ALL' ? 'GET' : r.method} ${r.path}` }), action: () => openRouteInHttp(r) });
      const r0 = data.routes[0];
      const here = editor?.tab.path;
      if (r0.handler?.file && r0.handler.line && (r0.handler.file !== here || r0.handler.line !== line)) items.push({ icon: 'file-code', label: t('http.goHandler', { name: r0.handler.name || r0.handler.file }), action: () => openFile(r0.handler.file, { line: r0.handler.line, column: 1 }) });
      if (r0.file !== here || r0.line !== line) items.push({ icon: 'route', label: t('http.goRoute'), action: () => openFile(r0.file, { line: r0.line, column: 1 }) });
      ctx.ui.contextMenu(x, y, items);
    }
    // percorso della rotta come URL del modulo HTTP: {{baseUrl}} e i segnaposto come :nome
    const routeUrl = p => `{{baseUrl}}${p.replace(/\(:(\w+)\)/g, ':$1').replace(/\*$/, '')}`;
    async function sendRoute(r) {
      let s;
      try { s = await projectSection(); } catch (e) { toast(e.message, 'error'); return; }
      if (!s) return;
      const method = r.method === 'ALL' ? 'GET' : r.method;
      let url = routeUrl(r.path);
      const vars = new Set([...(s.variables || []).map(v => v.name), ...((s.environments || []).find(e => e.id === s.activeEnvironment)?.variables || []).map(v => v.name)]);
      // parametri del percorso senza una variabile della sezione: si chiedono
      if ([...url.matchAll(/:(\w+)/g)].some(m => !vars.has(m[1])) || /\([^)]*\)/.test(url)) {
        url = await askName(t('http.urlTitle', { route: `${method} ${r.path}` }), url, t('http.send'), { selectAll: true });
        if (!url) return;
      }
      await sendHttp({ section: s.id, request: { label: `${method} ${r.path}`, method, url, query: [], headers: [], bodyType: 'none', body: '' } });
    }
    async function openRouteInHttp(r) {
      let s;
      try { s = await projectSection(); } catch (e) { toast(e.message, 'error'); return; }
      if (!s) return;
      const method = r.method === 'ALL' ? 'GET' : r.method;
      const re = routeRegex(r.path);
      // una richiesta della sezione che va già su questa rotta, altrimenti una nuova
      let req = (s.requests || []).find(q => q.method === method && re?.test(String(q.url || '').replace(/^\{\{baseUrl\}\}/, '').replace(/^[a-z]+:\/\/[^/]+/i, '').replace(/[?#].*$/, '').replace(/\{\{\w+\}\}/g, 'x')));
      try {
        if (!req) { req = await httpApi().post(`/sections/${enc(s.id)}/requests`, { label: `${method} ${r.path}`, method, url: routeUrl(r.path) }); httpCache.list = null; }
        ctx.open('http-client', { section: s.id, request: req.id });
      } catch (e) { toast(e.message, 'error'); }
    }

    // ---- file .http / .rest (formato di REST Client) ----
    // @nome = valore (variabili del file), ### tra le richieste, # e // commenti, # @user Etichetta
    // (tipologia di utenza della sezione), riga METODO URL [HTTP/1.1], intestazioni, riga vuota, corpo
    const HTTP_METHODS = /^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+(\S.*?)(?:\s+HTTP\/[\d.]+)?\s*$/i;
    function parseHttpFile(text) {
      const lines = text.split('\n').map(l => l.replace(/\r$/, ''));
      const vars = {}, out = [];
      let cur = null, state = 'start', user = null, name = null;
      const close = () => {
        if (!cur) return;
        while (cur.bodyLines.length && !cur.bodyLines[cur.bodyLines.length - 1].trim()) cur.bodyLines.pop();
        cur.body = cur.bodyLines.join('\n');
        delete cur.bodyLines;
        out.push(cur);
        cur = null;
      };
      lines.forEach((raw, i) => {
        const line = raw.trim();
        if (/^###/.test(line)) { close(); state = 'start'; user = null; name = null; return; }
        if (state === 'start') {
          if (!line) return;
          let m;
          if ((m = /^@([\w.-]+)\s*=\s*(.*)$/.exec(line))) { vars[m[1]] = m[2].trim(); return; }
          if ((m = /^(?:#|\/\/)\s*@(user|name)\s+(.+)$/.exec(line))) { if (m[1] === 'user') user = m[2].trim(); else name = m[2].trim(); return; }
          if (/^(#|\/\/)/.test(line)) return;
          m = HTTP_METHODS.exec(line);
          const url = m ? m[2] : /^(https?:\/\/|\{\{)/i.test(line) ? line.replace(/\s+HTTP\/[\d.]+$/, '') : null;
          if (!url) return;
          cur = { line: i + 1, method: m ? m[1].toUpperCase() : 'GET', url, headers: [], bodyLines: [], user, name, vars: { ...vars } };
          state = 'headers';
          return;
        }
        if (state === 'headers') {
          if (!line) { state = 'body'; return; }
          if (/^[?&]/.test(line)) { cur.url += line; return; }
          if (/^(#|\/\/)/.test(line)) return;
          const m = /^([^:\s]+)\s*:\s*(.*)$/.exec(line);
          if (m) cur.headers.push({ name: m[1], value: m[2] });
          return;
        }
        cur.bodyLines.push(raw);
      });
      close();
      return out;
    }
    // variabili del file sostituite (anche quelle che ne usano altre); le altre {{…}} restano per la sezione
    function fillFileVars(text, vars) {
      let out = String(text);
      for (let k = 0; k < 5; k++) {
        const next = out.replace(/\{\{\s*([\w.-]+)\s*\}\}/g, (all, n) => (Object.hasOwn(vars, n) ? vars[n] : all));
        if (next === out) break;
        out = next;
      }
      return out;
    }
    async function sendHttpAt(line) {
      if (!editor || editor.tab.lang !== 'http') return false;
      const list = parseHttpFile(editor.view.state.doc.toString());
      const r = [...list].reverse().find(x => x.line <= line) || list[0];
      if (!r) { toast(t('http.noRequest'), 'info'); return true; }
      if (!httpOn()) { toast(t('http.needsHttp'), 'info'); return true; }
      let s;
      try { s = await projectSection(); } catch (e) { toast(e.message, 'error'); return true; }
      if (!s) return true;
      const headers = r.headers.map(h => ({ name: fillFileVars(h.name, r.vars), value: fillFileVars(h.value, r.vars) }));
      const body = fillFileVars(r.body, r.vars);
      const type = headers.find(h => h.name.toLowerCase() === 'content-type')?.value || '';
      const bodyType = !body.trim() ? 'none' : /json/i.test(type) || (!type && /^\s*[[{]/.test(body)) ? 'json' : 'text';
      let userType = null;
      if (r.user) {
        const u = (s.userTypes || []).find(x => x.id === r.user || x.label.toLowerCase() === r.user.toLowerCase());
        if (!u) { toast(t('http.userUnknown', { user: r.user, section: s.label }), 'error'); return true; }
        userType = u.id;
      }
      await sendHttp({ section: s.id, request: { label: r.name || `${r.method} ${r.url}`, method: r.method, url: fillFileVars(r.url, r.vars), query: [], headers, bodyType, body, ...(userType ? { userType } : {}) } });
      return true;
    }

    // ---- invio e risposta nel pannello in basso ----
    let lastHttp = (() => { try { return JSON.parse(localStorage.getItem(HTTP_LAST_STORE) || 'null'); } catch { return null; } })();
    let httpSending = false;
    function rememberHttp(call) {
      if (!call?.section || !call.request) return;
      if (String(call.request.body || '').length > HTTP_LAST_MAX) { lastHttp = null; } else lastHttp = call;
      try { if (lastHttp) localStorage.setItem(HTTP_LAST_STORE, JSON.stringify(lastHttp)); else localStorage.removeItem(HTTP_LAST_STORE); } catch { /* solo per questa pagina */ }
      queueStatus();
    }
    // chiamate fatte dal modulo HTTP (add-on addon.js, punto request-sent)
    ctx.bus.on('editor:http-last', call => { lastHttp = call; queueStatus(); });
    const callTitle = call => {
      const { method = 'GET', label, url } = call.request;
      const text = label || url || '';
      return `${text.toUpperCase().startsWith(`${method} `) ? text : `${method} ${text}`}${call.sectionLabel ? ` · ${call.sectionLabel}` : ''}`;
    };
    async function sendHttp(call) {
      if (httpSending) return;
      let sectionLabel = call.sectionLabel;
      if (!sectionLabel) { try { sectionLabel = (await httpSections()).find(s => s.id === call.section)?.label; } catch { /* solo il titolo */ } }
      call = { ...call, sectionLabel, from: call.from || 'editor', at: Date.now() };
      rememberHttp(call);
      httpPane.open(callTitle(call), { project: projectId });
      httpPane.html(`<div class="ed-http-wait">${esc(t('http.sending'))}</div>`);
      httpActions(call, null);
      httpSending = true;
      queueStatus();
      let r;
      try {
        const send = () => httpApi().post('/send', { section: call.section, request: call.request });
        // utenze con segreti: il modulo HTTP vuole la password principale
        try { r = await send(); } catch (e) { if (!ctx.vault.isVaultError(e) || !await ctx.vault.ensure()) throw e; r = await send(); }
      } catch (e) { r = { error: e.message }; }
      httpSending = false;
      queueStatus();
      if (!httpPane.open) return;
      renderHttpResponse(r);
      httpActions(call, r);
    }
    function httpActions(call, r) {
      httpPane.actions([
        { icon: 'rotate-cw', title: t('http.resend'), disabled: !r, action: () => sendHttp(call) },
        { icon: 'pencil', title: t('http.editSend'), disabled: !r, action: () => editHttpCall(call) },
        ...(r && !r.error ? [{ icon: 'file-code', title: t('http.openCode'), action: () => openRoute({ method: call.request.method, url: r.url }) }] : []),
        ...(call.request.id ? [{ icon: 'send', title: t('http.openRequest'), action: () => ctx.open('http-client', { section: call.section, request: call.request.id }) }] : []),
      ]);
    }
    // Modifica della chiamata prima di rinviarla: metodo, URL, utenza, query, intestazioni e corpo in
    // una finestra; righe "nome: valore" e "nome=valore". La chiamata modificata diventa l'ultima.
    // Corpi "file" e "multipart" restano come sono (si cambiano nel modulo HTTP)
    const HTTP_EDIT_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'];
    async function editHttpCall(call) {
      if (!call?.request) return;
      let section = null;
      try { section = (await httpSections(true)).find(s => s.id === call.section) || null; } catch { /* senza utenze */ }
      if (!section) { toast(t('http.sectionGone'), 'error'); return; }
      const r = call.request;
      const on = list => (list || []).filter(p => p.enabled !== false);
      const off = list => (list || []).filter(p => p.enabled === false);
      const lines = (list, sep) => on(list).map(p => `${p.name}${sep}${p.value}`).join('\n');
      const parse = (text, sep) => text.split('\n').map(l => l.trim()).filter(Boolean).map(l => {
        const i = l.indexOf(sep);
        return i < 0 ? { name: l, value: '' } : { name: l.slice(0, i).trim(), value: l.slice(i + 1).trim() };
      }).filter(p => p.name);
      const editableBody = ['none', 'json', 'text'].includes(r.bodyType || 'none');
      const opt = (v, label, sel) => `<option value="${esc(v)}" ${v === sel ? 'selected' : ''}>${esc(label)}</option>`;
      const edited = await new Promise(done => {
        let result = null;
        const onSubmit = e => {
          if (e.target.id !== 'ed-http-edit') return;
          e.preventDefault();
          const f = e.target.elements;
          const url = f.url.value.trim();
          if (!url) { f.url.focus(); return; }
          result = {
            ...r,
            method: f.method.value, url,
            query: [...parse(f.query.value, '='), ...off(r.query)],
            headers: [...parse(f.headers.value, ':'), ...off(r.headers)],
            ...(editableBody ? { bodyType: f.bodyType.value, body: f.bodyType.value === 'none' ? '' : f.body.value } : {}),
          };
          if (f.userType.value) result.userType = f.userType.value; else delete result.userType;
          ctx.ui.closeModal();
        };
        const onModal = e => {
          if (e.detail?.open || e.detail?.ext !== 'editor') return;
          document.removeEventListener('submit', onSubmit, true);
          document.removeEventListener('ui:modal', onModal);
          done(result);
        };
        document.addEventListener('submit', onSubmit, true);
        document.addEventListener('ui:modal', onModal);
        ctx.ui.openModal(t('http.editTitle', { call: callTitle(call) }),
          `<form id="ed-http-edit" class="ed-http-edit">
            <div class="ed-http-edit-line">
              <select class="form-input" name="method" aria-label="${esc(t('http.method'))}">${HTTP_EDIT_METHODS.map(m => opt(m, m, r.method)).join('')}</select>
              <input class="form-input" name="url" value="${esc(r.url || '')}" spellcheck="false" autocomplete="off" aria-label="URL">
            </div>
            <div class="form-row"><label>${esc(t('http.userType'))}</label>
              <select class="form-input" name="userType">${opt('', t('http.noUser'), r.userType || '')}${(section.userTypes || []).map(u => opt(u.id, u.label, r.userType || '')).join('')}</select></div>
            <div class="form-row"><label>${esc(t('http.query'))}</label>
              <textarea class="form-input ed-http-edit-text" name="query" rows="2" spellcheck="false" placeholder="page=1">${esc(lines(r.query, '='))}</textarea></div>
            <div class="form-row"><label>${esc(t('http.headersLabel'))}</label>
              <textarea class="form-input ed-http-edit-text" name="headers" rows="3" spellcheck="false" placeholder="Accept: application/json">${esc(lines(r.headers, ': '))}</textarea></div>
            ${editableBody ? `<div class="form-row"><label>${esc(t('http.body'))}</label>
              <select class="form-input" name="bodyType">${opt('none', t('http.bodyNone'), r.bodyType || 'none')}${opt('json', 'JSON', r.bodyType)}${opt('text', t('http.bodyText'), r.bodyType)}</select>
              <textarea class="form-input ed-http-edit-text" name="body" rows="8" spellcheck="false">${esc(r.body || '')}</textarea></div>`
            : `<p class="ed-dialog-text">${esc(t('http.bodyFixed'))}</p>`}
          </form>`,
          `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.cancel'))}</button>
           <button class="btn btn-primary" type="submit" form="ed-http-edit">${icon('send')} ${esc(t('http.send'))}</button>`);
        setTimeout(() => {
          const form = document.getElementById('ed-http-edit');
          form?.closest('.modal')?.classList.add('modal-wide');
          const body = form?.elements.body, type = form?.elements.bodyType;
          if (type && body) { const sync = () => { body.disabled = type.value === 'none'; }; type.addEventListener('change', sync); sync(); }
          form?.elements.url.focus();
        }, 0);
      });
      if (edited) await sendHttp({ ...call, request: edited });
    }
    const sizeText = n => (n >= 1048576 ? `${fmt.number(n / 1048576, { maximumFractionDigits: 1 })} MB` : n >= 1024 ? `${fmt.number(n / 1024, { maximumFractionDigits: 1 })} KB` : `${fmt.number(n)} B`);
    function renderHttpResponse(r) {
      if (r.error) { httpPane.html(`<div class="ed-http-error">${esc(r.error)}</div>`); return; }
      const headers = Array.isArray(r.headers) ? r.headers : [];
      const st = Number(r.status) || 0;
      const cls = st >= 200 && st < 300 ? 'ed-http-ok' : st >= 300 && st < 400 ? 'ed-http-redirect' : 'ed-http-fail';
      let body;
      if (r.binary) body = `<div class="ed-http-wait">${esc(t('http.binary', { size: sizeText(r.size || 0) }))}</div>`;
      else {
        const text = r.body || '';
        let node = null;
        if (r.json && text.length <= 500000) { try { node = ctx.ui.json.parse(text.trim()); } catch { node = null; } }
        body = node ? `<div class="jv-scope">${ctx.ui.json.tools()}<div class="ed-http-body">${ctx.ui.json.tree(node)}</div></div>`
          : `<pre class="ed-http-body">${r.json ? ctx.ui.json.highlight(text) : esc(text)}</pre>`;
      }
      httpPane.html(`<div class="ed-http-meta"><span class="ed-http-status ${cls}">${esc(`${st} ${r.statusText || ''}`.trim())}</span>
        <span>${esc(`${fmt.number(Math.round(r.ms || 0))} ms`)}</span><span>${esc(sizeText(r.size || 0))}</span>${r.truncated ? `<span>${esc(t('http.truncated'))}</span>` : ''}
        <span class="ed-http-url" data-no-values>${esc(r.url || '')}</span></div>
        <details class="ed-http-headers"><summary>${esc(t('http.headers', { n: headers.length }))}</summary><table>${headers.map(([k, v]) => `<tr><td>${esc(k)}</td><td>${esc(v)}</td></tr>`).join('')}</table></details>
        ${body}`);
    }

    // Struttura del file in fondo alla barra laterale: classi, funzioni, metodi, proprietà… dal
    // language server (documentSymbol) o, senza, dall'albero sintattico; clic: ci si va
    const OUTLINE_STORE = 'kelbo.editor.outline';
    const SYMBOL_KINDS = { 2: ['module', 'package'], 3: ['namespace', 'braces'], 4: ['package', 'package'], 5: ['class', 'box'], 6: ['method', 'square-function'], 7: ['property', 'tag'], 8: ['field', 'tag'], 9: ['constructor', 'hammer'], 10: ['enum', 'list-ordered'], 11: ['interface', 'component'], 12: ['function', 'square-function'], 13: ['variable', 'variable'], 14: ['constant', 'pi'], 22: ['enumMember', 'list'], 23: ['struct', 'box'], 26: ['type', 'type'], 15: ['string', 'quote'], 18: ['array', 'brackets'], 19: ['object', 'braces'] };
    let outlineOpen = (() => { try { return localStorage.getItem(OUTLINE_STORE) !== '0'; } catch { return true; } })();
    // simboli dall'albero sintattico (nomi dei nodi dei parser di CodeMirror per JS/TS, PHP, Python, CSS, Markdown)
    const TREE_SYMBOLS = {
      ClassDeclaration: 5, ClassDefinition: 5, InterfaceDeclaration: 11, EnumDeclaration: 10, TypeAliasDeclaration: 26, TraitDeclaration: 11,
      FunctionDeclaration: 12, FunctionDefinition: 12, MethodDeclaration: 6, PropertyDeclaration: 7, PropertyDefinition: 7,
      RuleSet: 5, ATXHeading1: 2, ATXHeading2: 3, ATXHeading3: 4, ATXHeading4: 4, ATXHeading5: 4, ATXHeading6: 4, SetextHeading1: 2, SetextHeading2: 3,
    };
    const NAME_NODES = new Set(['VariableDefinition', 'PropertyDefinition', 'TypeDefinition', 'Name', 'VariableName', 'DefName', 'PropertyName', 'ClassName']);
    function treeSymbols(state) {
      const tree = CM.syntaxTree(state), doc = state.doc;
      const roots = [], stack = [];
      const pos = p => { const l = doc.lineAt(p); return { line: l.number - 1, character: p - l.from }; };
      let count = 0;
      tree.iterate({
        enter: n => {
          if (count > 3000) return false;
          let kind = TREE_SYMBOLS[n.name];
          // const/let in cima al file (o esportate)
          if (!kind && n.name === 'VariableDeclaration' && ['Script', 'ExportDeclaration'].includes(n.node.parent?.name)) kind = /^\s*(export\s+)?const\b/.test(state.sliceDoc(n.from, n.from + 20)) ? 14 : 13;
          if (!kind) return;
          let name = '', at = n.from;
          if (n.name === 'RuleSet') name = state.sliceDoc(n.from, Math.min(n.to, doc.lineAt(n.from).to)).replace(/\{.*$/, '').trim();
          else if (/Heading/.test(n.name)) name = state.sliceDoc(n.from, n.to).split('\n')[0].replace(/^#+\s*/, '').trim();
          else {
            // il nome è un figlio del nodo o, come per le proprietà PHP (PropertyDeclarator), un nipote
            const named = c => { for (let k = c.firstChild; k; k = k.nextSibling) if (NAME_NODES.has(k.name)) return k; return null; };
            let c = named(n.node);
            for (let k = n.node.firstChild; !c && k; k = k.nextSibling) c = named(k);
            if (c) { name = state.sliceDoc(c.from, c.to); at = c.from; }
          }
          if (!name) return;
          count++;
          while (stack.length && stack[stack.length - 1].end <= n.from) stack.pop();
          const sym = { name: name.slice(0, 200), detail: '', kind, range: { start: pos(n.from), end: pos(n.to) }, at: pos(at), children: [], end: n.to };
          (stack.length ? stack[stack.length - 1].children : roots).push(sym);
          stack.push(sym);
        },
      });
      return roots;
    }
    let outlineMarkQueued = false;
    function queueOutlineMark() {
      if (outlineMarkQueued) return;
      outlineMarkQueued = true;
      requestAnimationFrame(() => { outlineMarkQueued = false; markOutline(); });
    }
    function scheduleOutline(delay = 600) {
      clearTimeout(outlineTimer);
      outlineTimer = setTimeout(loadOutline, delay);
    }
    async function loadOutline() {
      if ((!outlineOpen && !crumbsOn) || locked) { renderOutline(); renderCrumbs(); return; }
      const tab = editor?.tab;
      if (!tab) { outline = { ...outline, tab: null, doc: null, list: [] }; renderOutline(); return; }
      const seq = ++outlineSeq;
      const doc = editor.view.state.doc;
      let list = null;
      for (const srv of readyServers(tab, 'documentSymbol')) {
        list = await lspRequest(tab, srv, 'textDocument/documentSymbol', {});
        if (Array.isArray(list) && list.length) break;
      }
      if (seq !== outlineSeq || editor?.tab !== tab) return;
      if (!Array.isArray(list)) list = treeSymbols(editor.view.state);
      const sortRec = arr => { arr.sort((a, b) => a.at.line - b.at.line || a.at.character - b.at.character); arr.forEach(x => sortRec(x.children || [])); return arr; };
      outline = { ...outline, tab, doc, list: sortRec(list) };
      renderOutline();
      renderCrumbs();
    }

    // ---- breadcrumb: cartelle › file › simboli che contengono il cursore ----
    // catena dei simboli che contengono il cursore (dal più esterno)
    function symbolChain(line, character) {
      const inside = s => {
        const a = s.range.start, z = s.range.end;
        return (line > a.line || (line === a.line && character >= a.character)) && (line < z.line || (line === z.line && character <= z.character));
      };
      const chain = [];
      let level = outline.list;
      for (;;) {
        const hit = (level || []).find(inside);
        if (!hit) break;
        chain.push({ sym: hit, siblings: level });
        level = hit.children;
      }
      return chain;
    }
    function renderCrumbs() {
      const el = $(ctx.root, 'crumbs');
      if (!el) return;
      const tab = tabs[current];
      const show = crumbsOn && !locked && !!tab;
      el.hidden = !show;
      if (!show) { crumbsHtml = ''; el.innerHTML = ''; return; }
      const parts = tab.path.split('/');
      const sep = `<span class="ed-crumb-sep">${icon('chevron-right')}</span>`;
      const html = [];
      parts.slice(0, -1).forEach((name, i) => html.push(`<button type="button" class="ed-crumb" data-crumb-dir="${esc(parts.slice(0, i + 1).join('/'))}">${esc(name)}</button>`));
      html.push(`<button type="button" class="ed-crumb ed-crumb-file" data-crumb-file="1">${icon('file')}<span>${esc(parts[parts.length - 1])}</span></button>`);
      if (editor?.tab === tab && outline.tab === tab) {
        const st = editor.view.state, head = st.selection.main.head, l = st.doc.lineAt(head);
        symbolChain(l.number - 1, head - l.from).forEach((c, i) => {
          const [kn, ic] = SYMBOL_KINDS[c.sym.kind] || ['symbol', 'dot'];
          html.push(`<button type="button" class="ed-crumb ed-sym-${kn}" data-crumb-sym="${i}">${icon(ic)}<span>${esc(c.sym.name)}</span></button>`);
        });
      }
      const out = html.join(sep);
      if (out === crumbsHtml) return;
      crumbsHtml = out;
      el.innerHTML = out;
      el.scrollLeft = el.scrollWidth;
    }
    let crumbsQueued = false;
    function queueCrumbs() {
      if (crumbsQueued || !crumbsOn) return;
      crumbsQueued = true;
      requestAnimationFrame(() => { crumbsQueued = false; renderCrumbs(); });
    }
    const symItems = list => list.slice(0, 200).map(s => {
      const [, ic] = SYMBOL_KINDS[s.kind] || ['symbol', 'dot'];
      return { icon: ic, label: s.name, action: () => goTo(s.at.line + 1, s.at.character + 1) };
    });
    $(ctx.root, 'crumbs').addEventListener('click', async e => {
      const b = e.target.closest('.ed-crumb');
      const tab = tabs[current];
      if (!b || !tab) return;
      const r = b.getBoundingClientRect(), x = r.left, y = r.bottom + 2;
      if (b.dataset.crumbDir !== undefined) {
        // la cartella: i suoi file da aprire e le sottocartelle da mostrare nell'albero
        const dir = b.dataset.crumbDir;
        let listing = dirs.get(dir);
        if (!listing?.entries) { try { listing = await api.tree(dir, false); dirs.set(dir, listing); } catch { return; } }
        const entries = listing.entries.slice(0, 300);
        ctx.ui.contextMenu(x, y, entries.length ? entries.map(en => {
          const p = dir ? `${dir}/${en.name}` : en.name;
          return en.type === 'dir'
            ? { icon: 'folder', label: en.name, action: () => revealInTree(`${p}/`) }
            : { icon: 'file', label: en.name, disabled: p === tab.path, action: () => openFile(p) };
        }) : [{ label: t('crumbs.empty'), disabled: true }]);
      } else if (b.dataset.crumbFile) {
        const items = outline.tab === tab ? symItems(outline.list) : [];
        ctx.ui.contextMenu(x, y, [
          ...(items.length ? [...items, 'separator'] : []),
          { icon: 'folder-tree', label: t('tabs.reveal'), action: () => revealInTree(tab.path) },
          { icon: 'copy', label: t('tabs.copyPath'), action: () => navigator.clipboard?.writeText(tab.path).then(() => toast(t('tabs.copied', { path: tab.path }), 'success'), () => {}) },
        ]);
      } else if (b.dataset.crumbSym !== undefined && editor?.tab === tab) {
        const st = editor.view.state, head = st.selection.main.head, l = st.doc.lineAt(head);
        const c = symbolChain(l.number - 1, head - l.from)[Number(b.dataset.crumbSym)];
        if (c) ctx.ui.contextMenu(x, y, symItems(c.siblings));
      }
    });
    function toggleCrumbs() {
      crumbsOn = !crumbsOn;
      localStorage.setItem(CRUMBS_STORE, crumbsOn ? '1' : '0');
      renderCrumbs();
      if (crumbsOn) scheduleOutline(0);
    }
    function renderOutline() {
      const box = $(ctx.sidebar, 'outline');
      if (!box) return;
      box.classList.toggle('ed-outline-closed', !outlineOpen);
      box.hidden = locked || searchState.open;
      box.querySelector('.ed-outline-head').setAttribute('aria-expanded', String(outlineOpen));
      const listEl = $(ctx.sidebar, 'outline-list');
      const f = outline.filter.trim().toLowerCase();
      let total = 0;
      const rows = [];
      const walk = (arr, depth) => {
        for (const s of arr) {
          const kids = s.children || [];
          const self = !f || s.name.toLowerCase().includes(f);
          total++;
          if (self) {
            const [kn, ic] = SYMBOL_KINDS[s.kind] || ['symbol', 'dot'];
            rows.push(`<button type="button" class="ed-sym ed-sym-${kn}" data-sym="${s.at.line}:${s.at.character}" data-range="${s.range.start.line}:${s.range.end.line}" style="--depth:${f ? 0 : depth}" title="${esc(s.detail ? `${s.name} ${s.detail}` : s.name)}">${icon(ic)}<span class="ed-sym-name">${esc(s.name)}</span>${s.detail ? `<span class="ed-sym-detail">${esc(s.detail)}</span>` : ''}</button>`);
          }
          walk(kids, depth + 1);
        }
      };
      walk(outline.list, 0);
      $(ctx.sidebar, 'outline-count').textContent = outline.tab ? fmt.number(total) : '';
      publish();
      listEl.innerHTML = !outline.tab ? `<div class="ed-tree-msg">${esc(t('outline.noFile'))}</div>`
        : rows.length ? rows.join('') : `<div class="ed-tree-msg">${esc(t(f ? 'outline.noMatch' : 'outline.empty'))}</div>`;
      markOutline();
    }
    // simbolo più interno che contiene il cursore
    function markOutline() {
      publish();
      const listEl = $(ctx.sidebar, 'outline-list');
      if (!listEl || !editor || outline.tab !== editor.tab) return;
      const line = editor.view.state.doc.lineAt(editor.view.state.selection.main.head).number - 1;
      let best = null, size = Infinity;
      for (const b of listEl.querySelectorAll('[data-range]')) {
        const [a, z] = b.dataset.range.split(':').map(Number);
        if (line >= a && line <= z && z - a <= size) { best = b; size = z - a; }
      }
      for (const b of listEl.querySelectorAll('.ed-sym.active')) if (b !== best) b.classList.remove('active');
      if (best && !best.classList.contains('active')) { best.classList.add('active'); best.scrollIntoView({ block: 'nearest' }); }
    }

    // menu contestuale del codice: comandi del language server, appunti, commento, formattazione
    function codeMenu(e, view) {
      const tab = editor?.tab;
      if (!tab || editor.view !== view) return false;
      e.preventDefault();
      // clic fuori dalla selezione: il cursore va dove si è cliccato (come negli altri editor)
      const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
      if (pos != null && !view.state.selection.ranges.some(r => pos >= r.from && pos <= r.to && !r.empty)) view.dispatch({ selection: { anchor: pos } });
      view.focus();
      // server ancora in avvio per questo file: le voci ci sono e il comando aspetta che sia pronto
      const starting = tab.languageServer && (tab.lspOpening || !tab.lsp || tab.lsp.dead || tab.lsp.servers.some(x => x.state === 'starting'));
      const can = cap => readyServers(tab, cap).length > 0 || starting;
      const whenReady = (cap, fn) => async () => {
        for (let i = 0; i < 150 && !readyServers(tab, cap).length && editor?.tab === tab; i++) {
          if (i === 0 && tab.lsp?.dead) lspOpen(tab);
          await new Promise(ok => setTimeout(ok, 100));
        }
        if (editor?.tab === tab && readyServers(tab, cap).length) fn();
      };
      const st = view.state;
      const hasSel = st.selection.ranges.some(r => !r.empty);
      const selected = () => st.selection.ranges.filter(r => !r.empty).map(r => st.sliceDoc(r.from, r.to)).join(st.lineBreak);
      const readOnly = !tab.writable;
      const items = [];
      if (can('definition') || can('references') || can('rename')) {
        items.push(
          { label: t('menu.definition'), icon: 'square-arrow-out-up-right', disabled: !can('definition'), action: whenReady('definition', () => goDefinition()) },
          ...(can('typeDefinition') ? [{ label: t('menu.typeDefinition'), icon: 'shapes', action: whenReady('typeDefinition', () => goDefinition(null, 'typeDefinition')) }] : []),
          { label: t('menu.references'), icon: 'list-tree', disabled: !can('references'), action: whenReady('references', () => findReferences()) },
          { label: t('menu.rename'), icon: 'pencil', disabled: !can('rename') || readOnly, action: whenReady('rename', () => renameSymbol()) },
          'separator',
        );
      }
      if (can('codeAction') || tab.linter) items.push({ label: t('menu.quickFix'), icon: 'lightbulb', disabled: readOnly, action: () => quickFix(view) }, 'separator');
      const extra = addonItems(codeActions, addonTarget());
      if (extra.length) items.push(...extra.map(({ a, target }) => ({ label: labelOf(a.label, target), icon: a.icon, action: () => safeRun(() => a.run(target)) })), 'separator');
      items.push(
        { label: t('menu.cut'), icon: 'scissors', disabled: !hasSel || readOnly, action: async () => { try { await navigator.clipboard.writeText(selected()); view.dispatch(view.state.replaceSelection(''), { userEvent: 'delete.cut' }); } catch { toast(t('menu.clipboardDenied'), 'error'); } view.focus(); } },
        { label: t('menu.copy'), icon: 'copy', disabled: !hasSel, action: async () => { try { await navigator.clipboard.writeText(selected()); } catch { toast(t('menu.clipboardDenied'), 'error'); } view.focus(); } },
        { label: t('menu.paste'), icon: 'clipboard-paste', disabled: readOnly, action: async () => { try { const text = await navigator.clipboard.readText(); if (text && editor?.view === view) view.dispatch(view.state.replaceSelection(text), { userEvent: 'input.paste', scrollIntoView: true }); } catch { toast(t('menu.clipboardDenied'), 'error'); } view.focus(); } },
        'separator',
        { label: t('menu.comment'), icon: 'message-square-code', disabled: readOnly, action: () => { CM.toggleComment(view); view.focus(); } },
        ...(tab.formatter ? [{ label: t('menu.format'), icon: 'wand-sparkles', disabled: readOnly, action: () => formatTab(tab) }] : []),
        'separator',
        { label: t(stickyOn ? 'menu.hideSticky' : 'menu.showSticky'), icon: stickyOn ? 'pin-off' : 'pin', action: toggleSticky },
        ...(CM.showMinimap ? [{ label: t(minimapOn ? 'menu.hideMinimap' : 'menu.showMinimap'), icon: 'map', action: toggleMinimap }] : []),
        ...(readyServers(tab, 'inlayHint').length ? [ { label: t(hintsOn ? 'menu.hideHints' : 'menu.showHints'), icon: hintsOn ? 'eye-off' : 'eye', action: toggleHints }] : []),
        { label: t(crumbsOn ? 'menu.hideCrumbs' : 'menu.showCrumbs'), icon: 'chevrons-right', action: toggleCrumbs },
        ...(gitOn() ? [{ label: t(blameOn ? 'menu.hideBlame' : 'menu.showBlame'), icon: blameOn ? 'user-x' : 'user-round-search', action: toggleBlame }] : []),
      );
      ctx.ui.contextMenu(e.clientX, e.clientY, items);
      return true;
    }

    const closeSignature = view => { clearTimeout(sigTimer); if (!view.state.field(signatureField, false)) return false; view.dispatch({ effects: setSignature.of(null) }); return true; };

    // vai alla definizione, riferimenti, rinomina
    function openLocation(loc) {
      if (!loc) return;
      if (loc.outside) { toast(t('lsp.outside', { file: loc.outside }), 'info'); return; }
      const start = loc.range?.start || { line: 0, character: 0 };
      openFile(loc.path, { line: start.line + 1, column: start.character + 1 });
    }
    async function goDefinition(pos, kind = 'definition') {
      if (!editor) return false;
      const tab = editor.tab;
      const list = readyServers(tab, kind);
      if (!list.length) return false;
      const position = toLsp(editor.view.state.doc, pos ?? editor.view.state.selection.main.head);
      const found = (await Promise.all(list.map(s => lspRequest(tab, s, `textDocument/${kind}`, { position })))).flat().filter(Boolean);
      const seen = new Set();
      const unique = found.filter(l => { const k = `${l.path || l.outside}:${l.range?.start.line}:${l.range?.start.character}`; if (seen.has(k)) return false; seen.add(k); return true; });
      if (!unique.length) toast(t('lsp.noDefinition'), 'info');
      else if (unique.length === 1) openLocation(unique[0]);
      else pickLocation(t('lsp.definitions'), unique);
      return true;
    }
    async function findReferences() {
      if (!editor) return false;
      const tab = editor.tab;
      const list = readyServers(tab, 'references');
      if (!list.length) return false;
      const position = toLsp(editor.view.state.doc, editor.view.state.selection.main.head);
      // di tutti i server (Angular aggiunge gli usi nei template), senza doppioni
      const seen = new Set();
      const res = (await Promise.all(list.map(s => lspRequest(tab, s, 'textDocument/references', { position, context: { includeDeclaration: true } })))).flat().filter(Boolean)
        .filter(l => { const k = `${l.path || l.outside}:${l.range?.start.line}:${l.range?.start.character}`; if (seen.has(k)) return false; seen.add(k); return true; });
      if (!res?.length) { toast(t('lsp.noReferences'), 'info'); return true; }
      pickLocation(t('lsp.references', { count: res.length }), res);
      return true;
    }
    // elenco di posizioni per file in una finestra; un clic apre il file alla riga
    function pickLocation(title, list) {
      // righe dei file aperti con modifiche non salvate: dal testo dell'editor, non dal disco
      for (const l of list) {
        const open = l.path && l.range ? tabs.find(tb => tb.path === l.path && tb.kind === 'text') : null;
        const st = open ? stateOf(open) : null;
        if (st && l.range.start.line < st.doc.lines) l.text = st.doc.line(l.range.start.line + 1).text.slice(0, 300);
      }
      const byFile = new Map();
      list.forEach((l, i) => { const f = l.path || l.outside; if (!byFile.has(f)) byFile.set(f, []); byFile.get(f).push(i); });
      const onClickL = e => {
        const b = e.target.closest?.('[data-loc]');
        if (!b) return;
        ctx.ui.closeModal();
        openLocation(list[Number(b.dataset.loc)]);
      };
      const onModal = e => { if (e.detail?.open || e.detail?.ext !== 'editor') return; document.removeEventListener('click', onClickL, true); document.removeEventListener('ui:modal', onModal); };
      document.addEventListener('click', onClickL, true);
      document.addEventListener('ui:modal', onModal);
      ctx.ui.openModal(title, `<div class="ed-locs">${[...byFile].map(([file, idx]) => `<div class="ed-res-file" title="${esc(file)}">${icon('file')}<span class="ed-res-name">${esc(baseName(file))}</span><span class="ed-res-dir">${esc(parentOf(file))}</span><span class="ed-res-count">${fmt.number(idx.length)}</span></div>
        ${idx.map(i => { const l = list[i]; return `<button type="button" class="ed-hit" data-loc="${i}"><span class="ed-hit-line">${fmt.number((l.range?.start.line ?? 0) + 1)}</span><span class="ed-hit-text">${esc((l.text ?? '').trim() || (l.outside ? t('lsp.outsideShort') : ''))}</span></button>`; }).join('')}`).join('')}</div>`,
      `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.close'))}</button>`);
    }
    async function renameSymbol() {
      if (!editor) return false;
      const tab = editor.tab;
      let servers = readyServers(tab, 'rename');
      if (!servers.length || !tab.writable) return false;
      const { view } = editor;
      const head = view.state.selection.main.head;
      const position = toLsp(view.state.doc, head);
      let name = '';
      // più server sullo stesso file: restano quelli che accettano di rinominare qui
      const accepted = [];
      for (const s of servers) {
        if (!s.capabilities.prepareRename) { accepted.push(s); continue; }
        const p = await lspRequest(tab, s, 'textDocument/prepareRename', { position });
        if (!p) continue;
        accepted.push(s);
        const range = p.range || (p.start ? p : null);
        if (!name) name = p.placeholder ?? (range ? view.state.sliceDoc(fromLsp(view.state.doc, range.start), fromLsp(view.state.doc, range.end)) : '');
      }
      if (!accepted.length) { toast(t('lsp.cannotRename'), 'info'); return true; }
      servers = accepted;
      if (!name) { const w = view.state.wordAt(head); name = w ? view.state.sliceDoc(w.from, w.to) : ''; }
      const newName = await askName(t('lsp.renameTitle', { name }), name, t('lsp.rename'), { selectAll: true });
      if (!newName || newName === name || editor?.tab !== tab) return true;
      // le modifiche del server che ne propone di più (Angular comprende anche i template)
      const count = r => (r?.changes || []).reduce((n, c) => n + (c.edits?.length || 0), 0);
      const res = (await Promise.all(servers.map(s => lspRequest(tab, s, 'textDocument/rename', { position, newName }).catch(() => null))))
        .reduce((best, r) => (count(r) > count(best) ? r : best), null) || { changes: [] };
      if (!res || res.unsupported || !res.changes?.length) { toast(t(res?.unsupported ? 'lsp.renameUnsupported' : 'lsp.cannotRename'), 'info'); return true; }
      const out = res.changes.find(c => c.outside);
      if (out) { toast(t('lsp.renameOutside', { file: out.outside }), 'error'); return true; }
      const edits = await applyEdit(res, 'input.rename');
      toast(t('lsp.renamed', { count: edits, files: fmt.number(res.changes.length) }), 'success');
      return true;
    }
    // modifiche di un language server ({ changes: [{ path, edits }] }) nelle schede, aperte se serve:
    // restano da salvare; quante modifiche
    async function applyEdit(res, userEvent = 'input') {
      let edits = 0;
      for (const c of res?.changes || []) {
        if (!c.path) continue;
        let tb = tabs.find(x => x.path === c.path);
        if (!tb) {
          tb = { path: c.path, kind: 'loading', lang: languageOf(c.path), scroll: [0, 0], sel: [0, 0] };
          tabs.push(tb);
          await loadInto(tb);
        }
        const st = stateOf(tb);
        if (!st || !tb.writable) continue;
        const changes = c.edits.map(e => ({ from: fromLsp(st.doc, e.range.start), to: fromLsp(st.doc, e.range.end), insert: e.newText }));
        edits += changes.length;
        if (editor?.tab === tb) editor.view.dispatch({ changes, userEvent });
        else { tb.state = st.update({ changes, userEvent }).state; tb.wasDirty = !tb.state.doc.eq(tb.savedDoc); if (tb.lsp) lspSync(tb); else if (tb.languageServer) lspOpen(tb); }
      }
      renderTabs(); renderTree();
      return edits;
    }

    // ---- correzioni rapide e azioni sul codice (Ctrl+.) ----
    // correzioni di ESLint di un problema: azioni nel suo tooltip (solo sul testo controllato)
    function fixActions(tab, fixes, doc) {
      if (!tab.writable) return [];
      return fixes.slice(0, 4).map(f => ({ name: f.title, apply: view => { if (view.state.doc === doc) applyLocal(view, f.changes); } }));
    }
    function applyLocal(view, list) {
      const doc = view.state.doc;
      view.dispatch({ changes: list.map(e => ({ from: fromLsp(doc, e.range.start), to: fromLsp(doc, e.range.end), insert: e.newText })), userEvent: 'input.fix' });
      view.focus();
    }
    const KIND_ORDER = k => (k.startsWith('quickfix') ? 0 : k.startsWith('refactor') ? 1 : k.startsWith('source') ? 2 : 3);
    const KIND_ICON = k => (k.startsWith('quickfix') ? 'lightbulb' : k.startsWith('refactor') ? 'wrench' : k.startsWith('source') ? 'list-checks' : 'zap');
    async function quickFix(view = editor?.view) {
      const tab = editor?.tab;
      if (!tab || editor.view !== view) return false;
      if (!tab.writable) { toast(t('editor.readOnlyTitle'), 'info'); return true; }
      const st = view.state, sel = st.selection.main;
      const range = { start: toLsp(st.doc, sel.from), end: toLsp(st.doc, sel.to) };
      // ESLint: correzioni dei problemi sotto il cursore, e tutte insieme
      const lineFrom = st.doc.lineAt(sel.from).from, lineTo = st.doc.lineAt(sel.to).to;
      const eslint = (tab.eslintCache?.doc === st.doc ? tab.eslintCache.list : []).filter(d => d.fixes?.length && d.from <= lineTo && d.to >= lineFrom);
      const items = [];
      for (const d of eslint) for (const f of d.fixes) items.push({ title: f.title, kind: 'quickfix', preferred: f === d.fixes[0] && !!f.title, run: () => applyLocal(view, f.changes) });
      // language server: in parallelo, ognuno con le sue azioni
      const servers = readyServers(tab, 'codeAction');
      const results = await Promise.all(servers.map(s => lspRequest(tab, s, 'textDocument/codeAction', { range, triggerKind: 1 }).then(r => [s, r || []], () => [s, []])));
      if (editor?.view !== view) return true;
      for (const [s, list] of results) {
        for (const a of list) {
          if (a.disabled) continue;
          items.push({ title: a.title, kind: a.kind || '', preferred: a.preferred, server: pick(s.title), run: () => runCodeAction(tab, s, a) });
        }
      }
      if (tab.linter && (tab.eslintCache?.list || []).some(d => d.fixes?.length)) items.push({ title: t('fix.eslintAll'), kind: 'source.fixAll', run: () => eslintFixAll(tab) });
      if (!items.length) { toast(t('fix.none'), 'info'); return true; }
      items.sort((a, b) => (b.preferred - a.preferred) || KIND_ORDER(a.kind) - KIND_ORDER(b.kind));
      const c = view.coordsAtPos(sel.head) || { left: 200, bottom: 200 };
      const menu = [];
      let last = null;
      for (const it of items) {
        const group = KIND_ORDER(it.kind);
        if (last !== null && group !== last) menu.push('separator');
        last = group;
        menu.push({ icon: it.preferred ? 'star' : KIND_ICON(it.kind), label: it.server && servers.length > 1 ? `${it.title} · ${it.server}` : it.title, action: () => Promise.resolve(it.run()).catch(e => toast(e.message, 'error')) });
      }
      ctx.ui.contextMenu(c.left, c.bottom + 4, menu.slice(0, 40));
      return true;
    }
    async function runCodeAction(tab, s, a) {
      let action = a;
      if (!a.edit && a.raw && s.capabilities.codeActionResolve) action = (await lspRequest(tab, s, 'codeAction/resolve', a.raw)) || a;
      if (action.edit?.unsupported) { toast(t('fix.unsupported'), 'info'); return; }
      if (action.edit?.changes?.length) await applyEdit(action.edit, 'input.fix');
      if (action.command) {
        const r = await lspRequest(tab, s, 'workspace/executeCommand', action.command);
        for (const e of r?.edits || []) await applyEdit(e, 'input.fix');
        if (r?.unsupported) toast(t('fix.unsupported'), 'info');
      }
      if (editor?.tab === tab) editor.view.focus();
    }
    async function eslintFixAll(tab) {
      const st = stateOf(tab);
      const r = await api.lint({ path: tab.path, content: diskText(tab, st.doc.toString()), fixAll: true });
      if (r?.output == null) { toast(t('fix.none'), 'info'); return; }
      const text = r.output.replace(/\r\n/g, '\n');
      if (editor?.tab === tab && editor.view.state.doc === st.doc) editor.view.dispatch({ changes: { from: 0, to: st.doc.length, insert: text }, userEvent: 'input.fix' });
    }
    async function restartServers(tab) {
      const list = tab.lsp?.servers || [];
      const rows = list.map(s => `<p><b>${esc(pick(s.title) || s.key)}</b> · ${esc(t(`lsp.state.${s.state}`))}${s.error ? `<br><span class="ed-lsp-err">${esc(reasonText(s.error))}</span>` : ''}</p>`).join('');
      const keys = list.filter(s => s.state !== 'unavailable').map(s => s.key);
      const failed = !list.length && tab.lsp?.error;
      const choice = await askChoice(t('lsp.title'), null, keys.length ? [{ id: 'restart', label: t('lsp.restart'), cls: 'btn-primary', icon: 'rotate-ccw' }] : failed ? [{ id: 'retry', label: t('lsp.retry'), cls: 'btn-primary', icon: 'rotate-ccw' }] : [], { html: rows || `<p class="ed-dialog-text">${esc(failed ? t('lsp.openFailed', { error: tab.lsp.error }) : '')}</p>`, cancel: 'core.action.close' });
      if (choice === 'retry') { tab.lsp = null; lspOpen(tab); return; }
      if (choice !== 'restart') return;
      for (const key of keys) await lspApi('restart', { server: key }, true).catch(e => toast(e.message, 'error'));
      for (const tb of tabs) if (tb.lsp?.servers.some(s => keys.includes(s.key))) tb.lsp.dead = true;
      if (editor) lspOpen(editor.tab);
    }

    // ---- creazione ----

    let CM = null, cmFailed = false;
    // la versione nell'indirizzo: dopo un aggiornamento il browser non usa il bundle vecchio in cache
    import(`/api/ext/editor/vendor/codemirror.js?v=${encodeURIComponent(ctx.meta?.version || '')}`).then(m => {
      // CM solo quando tutto è pronto: se la preparazione fallisce l'editor dice che CodeMirror non
      // è partito, invece di provare a creare ogni file senza le estensioni di base
      const prev = CM;
      try {
        CM = m;
        cfg = { lang: new CM.Compartment(), indent: new CM.Compartment(), readOnly: new CM.Compartment(), lint: new CM.Compartment(), phrases: new CM.Compartment(), minimap: new CM.Compartment(), sqlSchema: new CM.Compartment() };
        baseExtensions = buildBase();
      } catch (e) { CM = prev; cfg = null; baseExtensions = null; throw e; }
      for (const tb of tabs) if (tb.kind === 'text') ensureState(tb);
      renderEditor(); renderTabs();
    }).catch(e => { console.error('[editor] CodeMirror', e); cmFailed = true; renderEditor(); });

    function buildBase() {
      const keys = [
        { key: 'Mod-d', run: CM.selectNextOccurrence, preventDefault: true },
        { key: 'Mod-Shift-\\', run: CM.cursorMatchingBracket },
        { key: 'Mod-Shift-|', run: CM.cursorMatchingBracket },
        { key: 'Mod-Shift-m', run: CM.openLintPanel },
        { key: 'F12', run: () => { goDefinition(); return !!readyServers(editor?.tab, 'definition').length; } },
        { key: 'Shift-F12', run: () => { findReferences(); return !!readyServers(editor?.tab, 'references').length; } },
        { key: 'F2', run: () => { renameSymbol(); return !!readyServers(editor?.tab, 'rename').length; } },
        { key: 'Mod-Shift-Space', run: view => { showSignature(view); return !!readyServers(editor?.tab, 'signatureHelp').length; } },
        { key: 'F8', run: CM.nextDiagnostic },
        { key: 'Mod-Shift-v', run: () => { const tab = editor?.tab; if (!previewerOf(tab)) return false; openPreview(tab, !tab.preview); return true; }, preventDefault: true },
        { key: 'Mod-.', run: view => { if (!readyServers(editor?.tab, 'codeAction').length && !editor?.tab.linter) return false; quickFix(view); return true; }, preventDefault: true },
        // file del componente (Angular): il successivo tra .ts, template, stile e test
        { key: 'Alt-o', run: () => nextPart(), preventDefault: true },
        // file .http: invia la richiesta sotto il cursore (come REST Client)
        { key: 'Mod-Alt-r', run: view => { if (editor?.tab.lang !== 'http') return false; sendHttpAt(view.state.doc.lineAt(view.state.selection.main.head).number); return true; } },
        CM.indentWithTab,
      ];
      return [
        // prima del keymap del completamento (anche lui a precedenza massima), che con un completamento
        // in attesa si prenderebbe Esc
        CM.Prec.highest(CM.keymap.of([{ key: 'Escape', run: view => closeSignature(view) }])),
        CM.lineNumbers(), CM.highlightActiveLineGutter(), CM.foldGutter(), changesExtensions(), runExtensions(), CM.lintGutter(),
        CM.highlightSpecialChars(), CM.history(), CM.drawSelection(), CM.dropCursor(),
        CM.EditorState.allowMultipleSelections.of(true), CM.indentOnInput(), CM.bracketMatching(), CM.closeBrackets(),
        CM.autocompletion({ activateOnTyping: true, maxRenderedOptions: 80 }),
        // completamenti del language server, se c'è; altrimenti le parole del file (sempre con
        // quelle del linguaggio)
        CM.EditorState.languageData.of(() => [{ autocomplete: c => (readyServers(editor?.tab, 'completion').length ? null : CM.completeAnyWord(c)) }, { autocomplete: lspCompletion }]),
        CM.hoverTooltip(lspHover, { hoverTime: 350 }),
        signatureExtensions(),
        hintExtensions(),
        // Alt+clic aggiunge un cursore, Maiusc+Alt+trascina seleziona un rettangolo, Ctrl/⌘+clic
        // va alla definizione (come VS Code)
        CM.EditorView.clickAddsSelectionRange.of(e => e.altKey && !e.shiftKey),
        CM.rectangularSelection({ eventFilter: e => e.altKey && e.shiftKey }),
        CM.EditorView.domEventHandlers({
          contextmenu: (e, view) => codeMenu(e, view),
          mousedown(e, view) {
            if (!(isMac ? e.metaKey : e.ctrlKey) || e.altKey || e.shiftKey || e.button !== 0 || !readyServers(editor?.tab, 'definition').length) return false;
            const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
            if (pos == null) return false;
            e.preventDefault();
            view.dispatch({ selection: { anchor: pos } });
            goDefinition(pos);
            return true;
          },
        }),
        CM.highlightActiveLine(), CM.highlightSelectionMatches(),
        CM.syntaxHighlighting(hlStyle = highlightStyle()),
        stickyExtension(),
        CM.search({ top: true, createPanel: view => createFindPanel(view) }),
        CM.keymap.of([...CM.closeBracketsKeymap, ...keys, ...CM.defaultKeymap, ...CM.historyKeymap, ...CM.foldKeymap, ...CM.completionKeymap, ...CM.lintKeymap]),
        editorTheme(),
        blameExtensions(),
        colorExtensions(),
        CM.EditorView.updateListener.of(onUpdate),
      ];
    }

    function ensureState(tab) {
      if (tab.state || !CM || tab.kind !== 'text') return;
      const text = tab.content ?? '';
      const len = text.replace(/\r\n/g, '\n').length;
      const clamp = n => Math.min(Math.max(0, n | 0), len);
      const c = tabConfig(tab);
      tab.state = CM.EditorState.create({
        doc: text,
        selection: CM.EditorSelection.single(clamp(tab.sel?.[0]), clamp(tab.sel?.[1])),
        extensions: [baseExtensions, ...Object.keys(cfg).map(k => cfg[k].of(cfgExtension(k, tab)))],
      });
      tab.cfg = c;
      tab.savedDoc = tab.state.doc;
      delete tab.content;
    }
    // impostazioni della scheda cambiate (rinominata, ricaricata, lingua di Kelbo): riconfigurate
    function syncConfig(view, tab) {
      const c = tabConfig(tab);
      const effects = Object.keys(cfg).filter(k => tab.cfg?.[k] !== c[k]).map(k => cfg[k].reconfigure(cfgExtension(k, tab)));
      tab.cfg = c;
      if (effects.length) view.dispatch({ effects });
    }

    function renderEditor() {
      const body = $(ctx.root, 'body');
      closePreviewPane();
      closeColorPop();
      if (editor) { keepEditorState(); editor.view.destroy(); editor = null; }
      const tab = tabs[current];
      scheduleOutline(120); // senza editor (nessun file, binario, errore): struttura vuota
      if (locked) { body.innerHTML = lockedHtml(); renderStatus(); return; }
      const msg = text => { body.innerHTML = `<div class="ed-msg">${esc(text)}</div>`; renderStatus(); };
      if (!tab) return msg(t('editor.empty'));
      const name = baseName(tab.path);
      if (tab.kind === 'loading') return msg(t('editor.loading', { file: name }));
      if (tab.kind === 'error') return msg(tab.error);
      if (tab.kind === 'binary') return msg(t('editor.binary', { file: name }));
      if (tab.kind === 'tooLarge') return msg(t('editor.tooLarge', { file: name, size: fmt.bytes(tab.size), limit: fmt.bytes(tab.limit) }));
      if (cmFailed) return msg(t('editor.cmFailed'));
      if (!CM) return msg(t('editor.loading', { file: name }));
      ensureState(tab);
      closePreviewPane();
      body.innerHTML = '<div class="ed-split"><div class="ed-code"></div></div>';
      const keepFocus = findDom?.contains(document.activeElement);
      const view = new CM.EditorView({ state: tab.state, parent: body.querySelector('.ed-code') });
      view.scrollDOM.addEventListener('scroll', () => { if (preview) requestAnimationFrame(syncPreviewScroll); }, { passive: true });
      editor = { view, tab };
      view.contentDOM.setAttribute('aria-label', tab.path);
      syncConfig(view, tab);
      // barra di ricerca: aperta o chiusa per tutte le schede, con la stessa ricerca
      if (find.open !== CM.searchPanelOpen(view.state)) (find.open ? CM.openSearchPanel : CM.closeSearchPanel)(view);
      if (find.open) applyQuery();
      const [top, left] = tab.scroll || [0, 0];
      view.scrollDOM.scrollTop = top; view.scrollDOM.scrollLeft = left;
      // al frame dopo (vista misurata): di nuovo la posizione di prima, o la riga di destinazione se
      // si è arrivati con un salto (vai alla definizione, percorsi delle uscite, Apri nel codice…), che
      // applyPending fa subito ma che la vista appena mostrata può non aver ancora potuto scorrere
      const jumping = !!tab.pendingPos;
      requestAnimationFrame(() => {
        if (editor?.view !== view) return;
        if (jumping) view.dispatch({ effects: CM.EditorView.scrollIntoView(view.state.selection.main.head, { y: 'center' }) });
        else { view.scrollDOM.scrollTop = top; view.scrollDOM.scrollLeft = left; }
      });
      if (keepFocus) findDom?.querySelector('[data-find-input="q"]')?.focus();
      else view.focus();
      applyPending();
      renderStatus();
      ensureHead(tab);
      computeChanges();
      applyRunMarks();
      if (tab.lang !== 'http') refreshRoutes(); blameAfter({ docChanged: false, selectionSet: true });
      if (tab.languageServer) { lspOpen(tab); scheduleHints(150); }
      if (tab.preview) mountPreview(tab);
      scheduleOutline(120);
    }

    // ogni modifica o spostamento nella vista
    let statusQueued = false;
    function queueStatus() {
      if (statusQueued) return;
      statusQueued = true;
      requestAnimationFrame(() => { statusQueued = false; renderStatus(); });
    }
    function onUpdate(u) {
      if (!editor || u.view !== editor.view) return;
      const { tab } = editor;
      if (u.docChanged) {
        const was = tab.wasDirty ?? false;
        const now = !u.state.doc.eq(tab.savedDoc);
        tab.wasDirty = now;
        if (now !== was) { renderTabs(); renderTree(); }
        scheduleChanges();
        if (tab.lang === 'http') scheduleRunMarks();
        if (tab.lsp) scheduleLspSync(tab);
      }
      if (hintsField && (u.docChanged || u.viewportChanged)) scheduleHints(u.docChanged ? 600 : 250);
      if (outlineOpen || crumbsOn) { if (u.docChanged) scheduleOutline(900); else if (u.selectionSet) { if (outlineOpen) queueOutlineMark(); queueCrumbs(); } }
      if (signatureField) signatureAfter(u);
      blameAfter(u);
      previewAfter(u);
      if (colorPop && u.docChanged && !u.transactions.some(tr => tr.isUserEvent('input.color'))) closeColorPop();
      if (u.docChanged || u.selectionSet) { queueStatus(); if (find.open) queueFindCount(); }
      else if (u.transactions.some(tr => tr.effects.length)) { queueStatus(); if (find.open) queueFindCount(); }
    }

    // posizione chiesta da openFile, appena il testo è a vista
    function applyPending() {
      const tab = editor?.tab;
      if (!tab?.pendingPos) return;
      const { line, column = 1, length = 0 } = tab.pendingPos;
      delete tab.pendingPos;
      goTo(line, column, length);
    }
    // riga e colonna (da 1) → selezione al centro della vista
    function goTo(line, column = 1, length = 0) {
      if (!editor) return;
      const { view } = editor;
      const doc = view.state.doc;
      const l = doc.line(Math.min(Math.max(1, line | 0), doc.lines));
      const at = Math.min(l.from + Math.max(0, (column | 0) - 1), l.to);
      view.dispatch({ selection: { anchor: at, head: Math.min(at + length, doc.length) }, effects: CM.EditorView.scrollIntoView(at, { y: 'center' }) });
      view.focus();
      // vista appena mostrata (da un'altra sezione) o non ancora misurata: lo scorrimento si ripete
      requestAnimationFrame(() => {
        if (editor?.view === view && view.state.selection.main.anchor === at) view.dispatch({ effects: CM.EditorView.scrollIntoView(at, { y: 'center' }) });
      });
    }

    // Scorciatoie, solo con la sezione visibile e nessuna finestra aperta sopra (quelle del testo
    // sono di CodeMirror: righe, commenti, rientri, parentesi, cursori multipli, ripiegamento)
    const modalOpen = () => !!document.getElementById('modalOverlay')?.classList.contains('open');
    const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
    const onKey = e => {
      if (!ctx.isActive() || locked || modalOpen()) return;
      const mod = e.ctrlKey || e.metaKey;
      const tab = tabs[current];
      const text = tab?.kind === 'text' && !!editor;
      const k = e.code;
      if (e.key === 'F3' && find.open) { e.preventDefault(); findStep(e.shiftKey ? -1 : 1); return; }
      if (e.shiftKey && e.altKey && !mod && k === 'KeyF') { if (text) { e.preventDefault(); formatTab(tab); } return; }
      if (!mod) return;
      if (k === 'KeyS' && !e.altKey && !e.shiftKey) { if (tab?.kind === 'text') { e.preventDefault(); save(tab); } return; }
      if (k === 'KeyP' && !e.altKey && !e.shiftKey) { e.preventDefault(); quickOpen(); return; }
      if (k === 'KeyF' && e.shiftKey && !e.altKey) { e.preventDefault(); openSearch(); return; }
      if (k === 'KeyF' && e.altKey && !e.shiftKey) { if (text) { e.preventDefault(); openFind(true); } return; }
      if (k === 'KeyF' && !e.altKey && !e.shiftKey) { if (text) { e.preventDefault(); openFind(false); } return; }
      if (k === 'KeyH' && e.ctrlKey && !e.metaKey && !e.altKey && !isMac) { if (text) { e.preventDefault(); openFind(true); } return; }
      if (k === 'KeyG' && e.ctrlKey && !e.altKey && !e.shiftKey) { if (text) { e.preventDefault(); goToLine(); } }
    };
    document.addEventListener('keydown', onKey);
    // pagina chiusa con modifiche non salvate: il browser chiede conferma
    const onUnload = e => { persistTabs(); if (tabs.some(dirty)) { e.preventDefault(); e.returnValue = ''; } };
    window.addEventListener('beforeunload', onUnload);

    // true se il file è salvato
    async function save(tab, force = false) {
      if (tab.saving || !tab.writable) return false;
      tab.saving = true;
      const st = stateOf(tab);
      const doc = st ? st.doc : null;
      const content = diskText(tab);
      try {
        const r = await api.write({ path: tab.path, content, mtime: tab.mtime, ...(force ? { force: true } : {}) });
        if (doc) tab.savedDoc = doc;
        delete tab.diskChanged;
        tab.wasDirty = !!stateOf(tab) && !stateOf(tab).doc.eq(tab.savedDoc);
        tab.mtime = r.mtime; tab.size = r.size;
        toast(t('editor.saved', { file: baseName(tab.path) }), 'success');
        loadGit();
        if (editor?.tab === tab && tab.lang !== 'http') refreshRoutes(true); // rotte spostate o nuove
      } catch (e) {
        tab.saving = false;
        if (e.status === 409) {
          const choice = await askChoice(t('dialog.changedTitle'), t('editor.confirmOverwrite', { file: tab.path }), [
            { id: 'reload', label: t('dialog.takeDisk'), cls: 'btn-ghost', icon: 'rotate-ccw' },
            { id: 'overwrite', label: t('dialog.overwrite'), cls: 'btn-danger', icon: 'save' },
          ]);
          if (choice === 'overwrite') return save(tab, true);
          if (choice === 'reload') await reloadFromDisk(tab, true);
          return false;
        }
        toast(e.message, 'error');
        return false;
      }
      tab.saving = false;
      renderTabs(); renderTree(); renderStatus();
      return true;
    }
    // ---- file cambiati su disco mentre sono aperti (un agente nel terminale, un altro editor, git) ----
    // segnalati dal server (watch, più sotto) e controllati di nuovo al ritorno nella sezione o nella
    // finestra: una scheda senza modifiche prende il testo nuovo come una modifica (cursore e
    // scorrimento restano, Ctrl+Z la annulla); una con modifiche non salvate lo dice nella barra di
    // stato, con Ricarica
    let diskBusy = false, diskAgain = false;
    async function checkDisk() {
      if (locked || !projectId || !ctx.isActive() || document.visibilityState !== 'visible') return;
      if (diskBusy) { diskAgain = true; return; } // un evento arrivato durante il controllo: un altro giro dopo
      const open = tabs.filter(tb => tb.kind === 'text' && typeof tb.mtime === 'number');
      if (!open.length) return;
      diskBusy = true;
      const pid = projectId;
      try {
        const r = await api.stat(open.map(tb => tb.path));
        if (pid !== projectId) return;
        for (const f of r.files || []) {
          const tab = open.find(tb => tb.path === f.path);
          if (!tab || !tabs.includes(tab) || f.missing || Math.abs(f.mtime - tab.mtime) <= 1) continue;
          if (dirty(tab)) { if (tab.diskChanged !== f.mtime) { tab.diskChanged = f.mtime; if (tabs[current] === tab) renderStatus(); renderTabs(); } }
          else await takeFromDisk(tab);
        }
      } catch { /* di nuovo al prossimo evento o al ritorno nella pagina */ }
      finally { diskBusy = false; if (diskAgain) { diskAgain = false; checkDisk(); } }
    }
    // modifiche riga per riga da prev a next: righe uguali in cima e in fondo, nel mezzo la più lunga
    // sottosequenza comune (se il mezzo non è enorme, altrimenti un pezzo solo)
    function lineChanges(prev, next) {
      const A = prev.split('\n'), B = next.split('\n');
      const offs = [0];
      for (const l of A) offs.push(offs[offs.length - 1] + l.length + 1);
      let top = 0;
      while (top < A.length && top < B.length && A[top] === B[top]) top++;
      let bot = 0;
      while (bot < A.length - top && bot < B.length - top && A[A.length - 1 - bot] === B[B.length - 1 - bot]) bot++;
      const a = A.slice(top, A.length - bot), b = B.slice(top, B.length - bot);
      // pezzo di righe [i0,i1) di A sostituito da [j0,j1) di B (posizioni nel testo di prev)
      const changes = [];
      const piece = (i0, i1, j0, j1) => {
        if (i0 === i1 && j0 === j1) return;
        const ins = B.slice(top + j0, top + j1).join('\n');
        if (i0 === i1) { // solo righe nuove, prima della riga i0
          const at = offs[top + i0];
          if (top + i0 < A.length) changes.push({ from: at, insert: `${ins}\n` });
          else changes.push({ from: prev.length, insert: `\n${ins}` });
          return;
        }
        const from = offs[top + i0], end = offs[top + i1] - 1; // fine dell'ultima riga, senza a capo
        if (j0 === j1) { // righe tolte, con il loro a capo
          if (top + i1 < A.length) changes.push({ from, to: end + 1 });
          else changes.push({ from: Math.max(0, from - 1), to: end });
          return;
        }
        changes.push({ from, to: end, insert: ins });
      };
      if (a.length * b.length > 4e6) { piece(0, a.length, 0, b.length); return changes; }
      // LCS sulle righe del mezzo
      const n = a.length, m = b.length, L = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
      for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) L[i][j] = a[i] === b[j] ? L[i + 1][j + 1] + 1 : Math.max(L[i + 1][j], L[i][j + 1]);
      let i = 0, j = 0, si = 0, sj = 0;
      while (i < n && j < m) {
        if (a[i] === b[j]) { piece(si, i, sj, j); i++; j++; si = i; sj = j; }
        else if (L[i + 1][j] >= L[i][j + 1]) i++;
        else j++;
      }
      piece(si, n, sj, m);
      return changes;
    }
    async function takeFromDisk(tab) {
      let r;
      try { r = await api.read(tab.path, false); } catch { return; }
      if (!tabs.includes(tab) || tab.kind !== 'text' || dirty(tab)) return;
      if (r.binary || r.tooLarge) { loadInto(tab); return; }
      const st = stateOf(tab);
      const next = r.content.replace(/\r\n/g, '\n'), prev = st.doc.toString();
      Object.assign(tab, { mtime: r.mtime, size: r.size, crlf: r.content.includes('\r\n') });
      delete tab.diskChanged;
      if (next !== prev) {
        // solo le righe cambiate: cursore, selezioni e segni sulle altre righe non si muovono
        const tr = st.update({ changes: lineChanges(prev, next), userEvent: 'input.disk' });
        tab.savedDoc = tr.state.doc;
        if (editor?.tab === tab) editor.view.dispatch(tr);
        else { tab.state = tr.state; if (tab.lsp) lspSync(tab); }
        tab.wasDirty = false;
        delete tab.head; // diff dall'HEAD ricalcolato
        if (editor?.tab === tab) { ensureHead(tab); computeChanges(); }
      }
      renderTabs();
      if (tabs[current] === tab) renderStatus();
    }
    // Sorveglianza dei file (GET /projects/:id/watch, SSE): le cartelle aperte nell'albero e quelle dei
    // file nelle schede. Al posto del polling: file cambiati → schede riprese, stato git e cartelle
    // dell'albero riletti. Con la sezione nascosta si prende nota e si controlla al ritorno.
    let watchClose = null, watchKey = '', watchTimer = null, watchStale = false, gitSoon = null;
    const watchDirs = () => [...new Set(['', ...expanded, ...tabs.filter(tb => tb.path && tb.kind !== 'error').map(tb => (tb.path.includes('/') ? tb.path.slice(0, tb.path.lastIndexOf('/')) : ''))])].slice(0, 300);
    function queueWatch() { clearTimeout(watchTimer); watchTimer = setTimeout(syncWatch, 200); }
    function stopWatch() { watchClose?.(); watchClose = null; watchKey = ''; }
    function syncWatch() {
      if (locked || !projectId) { stopWatch(); return; }
      const list = watchDirs(), key = `${projectId}\n${JSON.stringify(list)}`;
      if (key === watchKey) return;
      stopWatch();
      watchKey = key;
      const id = projectId;
      watchClose = ctx.api.events(`/projects/${encodeURIComponent(id)}/watch?dirs=${encodeURIComponent(JSON.stringify(list))}`,
        ev => { if (id === projectId) onWatch(ev); },
        () => { if (watchKey === key) { watchClose = null; watchKey = ''; } }, // rifiutato (cassaforte chiusa…): di nuovo al prossimo cambio
        { reconnect: true });
    }
    const loadGitSoon = () => { clearTimeout(gitSoon); gitSoon = setTimeout(loadGit, 150); };
    function onWatch({ type, data }) {
      if (type === 'ready') { if (ctx.isActive()) { checkDisk(); loadGitSoon(); } else watchStale = true; return; } // anche dopo una riconnessione
      if (!ctx.isActive() || document.visibilityState !== 'visible') { watchStale = true; return; }
      if (type === 'git') { loadGitSoon(); return; }
      if (type !== 'changed') return;
      const paths = new Set(data?.paths || []);
      if (tabs.some(tb => paths.has(tb.path))) checkDisk();
      loadGitSoon(); // un file cambiato cambia anche lo stato git
      const listed = (data?.dirs || []).filter(d => dirs.has(d) && dirs.get(d) !== 'loading');
      if (listed.length) { fileList = null; refreshDirs(listed); }
    }
    async function refreshDirs(list) {
      const pid = projectId;
      await Promise.all(list.map(async d => {
        try { const r = await api.tree(d, false); if (pid === projectId) dirs.set(d, r); }
        catch (e) { if (!e.vault && pid === projectId && d) { dirs.delete(d); expanded.delete(d); } }
      }));
      if (pid === projectId) renderTree();
    }
    // ritorno nella finestra o nella scheda del browser: quello che può essere sfuggito
    const onFocusDisk = () => { if (!ctx.isActive() || document.visibilityState !== 'visible') return; checkDisk(); if (watchStale) { watchStale = false; loadGitSoon(); } };
    window.addEventListener('focus', onFocusDisk);
    document.addEventListener('visibilitychange', onFocusDisk);

    async function reloadFromDisk(tab, confirmed = false) {
      if (dirty(tab) && !confirmed) {
        const choice = await askChoice(t('editor.reloadFromDisk'), t('editor.confirmReload', { file: tab.path }), [
          { id: 'reload', label: t('dialog.reload'), cls: 'btn-danger', icon: 'rotate-ccw' },
        ]);
        if (choice !== 'reload') return;
      }
      keepEditorState();
      tab.kind = 'loading';
      if (tabs[current] === tab) renderEditor();
      await loadInto(tab);
      renderTree();
    }

    // ---- diff: quello della sezione Git, se installata, sul file salvato ----

    const DIFF_STATES = new Set(['modified', 'added', 'untracked', 'deleted', 'renamed', 'conflict']);
    const canDiff = file => ctx.hasExtension('git') && DIFF_STATES.has(gitOf(file, false));
    function openDiff(file) {
      const tab = tabs.find(x => x.path === file);
      if (tab && dirty(tab)) toast(t('diff.unsaved'), 'info');
      ctx.open('git', { project: projectId, file });
    }

    // ---- cerca e sostituisci nel file: la ricerca di CodeMirror con la barra di Kelbo ----

    const find = { open: false, replace: false, q: '', r: '', regex: false, matchCase: false, word: false };
    let findDom = null;           // la barra, dentro la vista (pannello in alto)
    const query = () => new CM.SearchQuery({ search: find.q, replace: find.r, regexp: find.regex, caseSensitive: find.matchCase, wholeWord: find.word });
    function applyQuery() {
      if (!editor) return;
      editor.view.dispatch({ effects: CM.setSearchQuery.of(query()) });
    }
    function createFindPanel() {
      const dom = document.createElement('div');
      dom.className = 'ed-find';
      findDom = dom;
      renderFind();
      dom.addEventListener('input', e => {
        const k = e.target.dataset.findInput;
        if (!k) return;
        find[k] = e.target.value;
        applyQuery();
        // mentre si scrive: il primo risultato dal punto in cui si era
        if (k === 'q' && editor && find.q) goToMatch(editor.view, 1, editor.view.state.selection.main.from);
      });
      dom.addEventListener('click', e => {
        const o = e.target.closest('[data-fopt]')?.dataset.fopt;
        if (o) { find[o] = !find[o]; applyQuery(); renderFind(); dom.querySelector('[data-find-input="q"]')?.focus(); return; }
        const a = e.target.closest('[data-find]')?.dataset.find;
        if (a === 'toggle-replace') { find.replace = !find.replace; renderFind(); dom.querySelector(`[data-find-input="${find.replace ? 'r' : 'q'}"]`)?.focus(); }
        else if (a === 'next') findStep(1);
        else if (a === 'prev') findStep(-1);
        else if (a === 'close') closeFind();
        else if (a === 'replace') replaceOne();
        else if (a === 'replace-all') replaceAll();
      });
      dom.addEventListener('keydown', e => {
        const k = e.target.dataset?.findInput;
        if (e.key === 'Escape') { e.preventDefault(); closeFind(); return; }
        if (e.key !== 'Enter' || !k) return;
        e.preventDefault();
        if (k === 'r') { if ((e.ctrlKey || e.metaKey) && e.altKey) replaceAll(); else replaceOne(); }
        else findStep(e.shiftKey ? -1 : 1);
      });
      return { dom, top: true, destroy: () => { if (findDom === dom) findDom = null; } };
    }
    function renderFind() {
      const el = findDom;
      if (!el) return;
      const opt = (k, ic) => `<button type="button" class="ed-opt" data-fopt="${k}" aria-pressed="${find[k]}" title="${esc(t(`find.${k}`))}" aria-label="${esc(t(`find.${k}`))}">${icon(ic)}</button>`;
      const btn = (a, ic, key) => `<button type="button" class="ed-opt" data-find="${a}" title="${esc(t(key))}" aria-label="${esc(t(key))}">${icon(ic)}</button>`;
      el.innerHTML = `<div class="ed-find-row">
          <button type="button" class="ed-opt" data-find="toggle-replace" aria-expanded="${find.replace}" title="${esc(t('find.toggleReplace'))}" aria-label="${esc(t('find.toggleReplace'))}">${icon(find.replace ? 'chevron-down' : 'chevron-right')}</button>
          <input class="form-input" data-find-input="q" main-field="true" value="${esc(find.q)}" placeholder="${esc(t('find.placeholder'))}" aria-label="${esc(t('find.placeholder'))}" spellcheck="false" autocomplete="off">
          ${opt('matchCase', 'case-sensitive')}${opt('word', 'whole-word')}${opt('regex', 'regex')}
          <span class="ed-find-count" data-role="find-count"></span>
          ${btn('prev', 'arrow-up', 'find.prev')}${btn('next', 'arrow-down', 'find.next')}${btn('close', 'x', 'find.close')}
        </div>
        ${find.replace ? `<div class="ed-find-row">
          <span class="ed-find-pad"></span>
          <input class="form-input" data-find-input="r" value="${esc(find.r)}" placeholder="${esc(t('find.replacePlaceholder'))}" aria-label="${esc(t('find.replacePlaceholder'))}" spellcheck="false" autocomplete="off">
          ${btn('replace', 'replace', 'find.replaceOne')}${btn('replace-all', 'replace-all', 'find.replaceAll')}
        </div>` : ''}`;
      renderFindCount();
    }
    // quanti risultati e quale è selezionato
    function countMatches() {
      const st = editor.view.state;
      const q = CM.getSearchQuery(st);
      if (!q.search) return { count: 0, index: -1 };
      if (!q.valid) return { error: true };
      const sel = st.selection.main;
      let count = 0, index = -1;
      const cur = q.getCursor(st);
      for (let r = cur.next(); !r.done; r = cur.next()) {
        if (r.value.from === sel.from && r.value.to === sel.to) index = count;
        if (++count >= FIND_MAX) break;
      }
      return { count, index };
    }
    let findCountQueued = false;
    function queueFindCount() {
      if (findCountQueued) return;
      findCountQueued = true;
      requestAnimationFrame(() => { findCountQueued = false; renderFindCount(); });
    }
    function renderFindCount() {
      const el = findDom?.querySelector('[data-role="find-count"]');
      if (!el || !editor) return;
      const r = countMatches();
      el.classList.toggle('ed-find-none', !!find.q && (r.error || !r.count));
      el.textContent = r.error ? t('find.badRegex') : !find.q ? '' : r.count
        ? (r.index >= 0 ? t('find.count', { index: fmt.number(r.index + 1), count: fmt.number(r.count) }) : t('find.total', { count: r.count })) + (r.count >= FIND_MAX ? '+' : '')
        : t('find.none');
    }
    function openFind(withReplace) {
      if (!editor) return;
      const { view } = editor;
      const m = view.state.selection.main;
      const sel = view.state.sliceDoc(m.from, m.to);
      if (sel && !sel.includes('\n')) find.q = sel;
      find.open = true;
      if (withReplace) find.replace = true;
      if (!CM.searchPanelOpen(view.state)) CM.openSearchPanel(view);
      applyQuery();
      renderFind();
      const input = findDom?.querySelector(`[data-find-input="${withReplace && find.q ? 'r' : 'q'}"]`);
      input?.focus(); input?.select();
    }
    function closeFind() {
      find.open = false;
      if (editor) { CM.closeSearchPanel(editor.view); editor.view.focus(); }
    }
    // risultato successivo (o precedente) da una posizione, ricominciando dall'altro capo del file.
    // Non con findNext/findPrevious di CodeMirror: con il campo di ricerca attivo ne selezionano tutto
    // il testo, e la lettera scritta dopo lo sostituirebbe
    function goToMatch(view, dir, from) {
      const q = CM.getSearchQuery(view.state);
      if (!q.search || !q.valid) return false;
      const st = view.state;
      let found = null;
      if (dir > 0) {
        const first = c => { const r = c.next(); return r.done ? null : r.value; };
        found = first(q.getCursor(st, from)) || first(q.getCursor(st, 0, from));
      } else {
        let last = null, any = null, n = 0;
        const cur = q.getCursor(st);
        for (let r = cur.next(); !r.done && n < FIND_MAX * 10; r = cur.next(), n++) { if (r.value.to <= from) last = r.value; any = r.value; }
        found = last || any;
      }
      if (!found) return false;
      view.dispatch({ selection: { anchor: found.from, head: found.to }, scrollIntoView: true, userEvent: 'select.search' });
      return true;
    }
    function findStep(dir) {
      if (!editor || !find.q) return;
      const { view } = editor;
      const sel = view.state.selection.main;
      goToMatch(view, dir, dir > 0 ? sel.to : sel.from);
    }
    function replaceOne() {
      if (!editor || !editor.tab.writable || !find.q) return;
      CM.replaceNext(editor.view);
    }
    function replaceAll() {
      if (!editor || !editor.tab.writable || !find.q) return;
      const { count } = countMatches();
      if (!count) return;
      CM.replaceAll(editor.view); // un solo passo di annulla
      toast(t('find.replaced', { count }), 'success');
    }

    // ---- vai alla riga ----

    async function goToLine() {
      if (!editor) return;
      const lines = editor.view.state.doc.lines;
      const v = await askName(t('goto.title'), '', t('goto.go'), { placeholder: t('goto.placeholder', { count: fmt.number(lines) }), selectAll: true });
      const m = /^\s*(\d+)\s*(?:[:,]\s*(\d+))?\s*$/.exec(v || '');
      if (m && editor) goTo(Number(m[1]), Number(m[2]) || 1);
    }

    // ---- formattazione con il Prettier del progetto ----

    async function formatTab(tab) {
      if (!tab.formatter || !tab.writable || tab.formatting) return;
      tab.formatting = true;
      const before = textOf(tab);
      let r;
      try { r = await api.format({ path: tab.path, content: diskText(tab, before) }); }
      catch (e) { tab.formatting = false; if (!e.vault) toast(e.message, 'error'); return; }
      tab.formatting = false;
      const after = r.content.replace(/\r\n/g, '\n');
      if (after === before) { toast(t('format.unchanged'), 'info'); return; }
      const st = stateOf(tab);
      if (!st || st.doc.toString() !== before) return; // cambiato nel frattempo: niente
      const change = minimalChange(before, after);
      if (editor?.tab === tab) { editor.view.dispatch({ changes: change, userEvent: 'input.format' }); editor.view.focus(); }
      else { tab.state = st.update({ changes: change }).state; renderTabs(); renderTree(); }
      toast(t('format.done', { version: r.prettier || '' }), 'success');
    }

    // ---- apertura rapida (Ctrl/⌘+P) ----

    async function quickOpen() {
      if (locked || !projectId) return;
      let list;
      try { list = await projectFiles(); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      const files = list.files;
      let shown = [], sel = 0;
      const input = () => document.querySelector('.ed-qo input');
      const render = q => {
        const el = document.querySelector('.ed-qo-list');
        if (!el) return;
        if (!q.trim()) {
          // senza testo: le schede aperte e poi i primi file
          const open = tabs.map(tb => tb.path);
          shown = [...open, ...files.filter(f => !open.includes(f))].slice(0, 50).map(f => ({ f, hits: [] }));
        } else {
          shown = files.map(f => ({ f, r: fuzzyScore(q, f) })).filter(x => x.r).sort((a, b) => b.r.score - a.r.score).slice(0, 50).map(x => ({ f: x.f, hits: x.r.hits }));
        }
        sel = Math.min(sel, Math.max(0, shown.length - 1));
        const mark = (text, hits) => { const set = new Set(hits); return [...text].map((ch, i) => (set.has(i) ? `<b>${esc(ch)}</b>` : esc(ch))).join(''); };
        el.innerHTML = shown.length ? shown.map((x, i) => {
          const cut = x.f.lastIndexOf('/') + 1;
          const hitsName = x.hits.filter(h => h >= cut).map(h => h - cut), hitsDir = x.hits.filter(h => h < cut);
          return `<button type="button" class="ed-qo-item ${i === sel ? 'active' : ''}" data-qo="${i}" role="option" aria-selected="${i === sel}">${icon('file')}<span class="ed-qo-name">${mark(x.f.slice(cut), hitsName)}</span><span class="ed-qo-dir">${mark(x.f.slice(0, cut), hitsDir)}</span></button>`;
        }).join('') : `<div class="ed-qo-empty">${esc(t('quickOpen.none'))}</div>`;
        el.querySelector('.active')?.scrollIntoView({ block: 'nearest' });
      };
      const choose = i => { const x = shown[i]; if (!x) return; ctx.ui.closeModal(); openFile(x.f); };
      const onKeyQ = e => {
        if (!e.target.closest?.('.ed-qo')) return;
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          e.preventDefault();
          if (!shown.length) return;
          sel = (sel + (e.key === 'ArrowDown' ? 1 : -1) + shown.length) % shown.length;
          render(input().value);
        } else if (e.key === 'Enter') { e.preventDefault(); choose(sel); }
      };
      const onInput = e => { if (e.target === input()) { sel = 0; render(e.target.value); } };
      const onClickQ = e => { const b = e.target.closest?.('[data-qo]'); if (b) choose(Number(b.dataset.qo)); };
      const onModal = e => {
        if (e.detail?.open || e.detail?.ext !== 'editor') return;
        document.removeEventListener('keydown', onKeyQ, true);
        document.removeEventListener('input', onInput, true);
        document.removeEventListener('click', onClickQ, true);
        document.removeEventListener('ui:modal', onModal);
      };
      document.addEventListener('keydown', onKeyQ, true);
      document.addEventListener('input', onInput, true);
      document.addEventListener('click', onClickQ, true);
      document.addEventListener('ui:modal', onModal);
      ctx.ui.openModal(t('quickOpen.title'), `<div class="ed-qo">
          <input class="form-input" type="search" placeholder="${esc(t('quickOpen.placeholder', { count: fmt.number(files.length) }))}" aria-label="${esc(t('quickOpen.title'))}" spellcheck="false" autocomplete="off">
          <div class="ed-qo-list" role="listbox"></div>
          ${list.truncated ? `<p class="ed-qo-note">${esc(t('quickOpen.truncated', { count: fmt.number(files.length) }))}</p>` : ''}
        </div>`, `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.cancel'))}</button>`);
      render('');
      setTimeout(() => input()?.focus(), 0);
    }

    // ---- cerca nel progetto (sidebar) ----

    const searchState = { open: false, regex: false, matchCase: false, word: false, results: null, running: false, query: null, skip: new Set() };
    // stessa espressione del backend (replace.js) e testo sostitutivo con $1, $<nome>, $&, $$
    const buildQuery = ({ q, regex, matchCase, word }) => {
      let source = regex ? q : q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      if (word) source = `\\b(?:${source})\\b`;
      return { source, flags: `g${matchCase ? '' : 'i'}` };
    };
    const expandReplace = (template, m) => template.replace(/\$(\$|&|`|'|<([^>]*)>|\d{1,2})/g, (all, k, name) => {
      if (k === '$') return '$';
      if (k === '&') return m[0];
      if (k === '`') return m.input.slice(0, m.index);
      if (k === "'") return m.input.slice(m.index + m[0].length);
      if (name !== undefined) return m.groups && name in m.groups ? m.groups[name] ?? '' : all;
      if (k.length === 2 && Number(k) < m.length && Number(k) > 0) return m[Number(k)] ?? '';
      const n = Number(k[0]);
      return n > 0 && n < m.length ? (m[n] ?? '') + k.slice(1) : all;
    });
    const replaceValue = () => searchForm.r.value;
    const replacing = () => replaceValue() !== '' || searchForm.r === document.activeElement;
    // anteprima del testo sostitutivo di un risultato (sul pezzo di riga che si ha)
    function previewOf(h) {
      const qy = searchState.query;
      if (!qy) return null;
      try {
        const re = new RegExp(qy.source, qy.flags.replace('g', '') + 'y');
        re.lastIndex = h.offset;
        const m = re.exec(h.text);
        return m ? expandReplace(replaceValue(), m) : null;
      } catch { return null; }
    }
    const searchForm = $(ctx.sidebar, 'search');
    function toggleSearch(force) {
      searchState.open = force ?? !searchState.open;
      searchForm.hidden = !searchState.open;
      $(ctx.sidebar, 'tree').hidden = searchState.open;
      $(ctx.sidebar, 'results').hidden = !searchState.open;
      const b = ctx.sidebar.querySelector('[data-action="search"]');
      b.setAttribute('aria-pressed', String(searchState.open));
      b.classList.toggle('active', searchState.open);
      if (searchState.open) { renderResults(); searchForm.q.focus(); searchForm.q.select(); }
      publish();
      renderOutline();
    }
    function openSearch() {
      if (locked || !projectId) return;
      const m = editor?.view.state.selection.main;
      const sel = m ? editor.view.state.sliceDoc(m.from, m.to) : '';
      if (sel && !sel.includes('\n') && sel.length <= 200) { searchForm.q.value = sel; window.kelbo?.reply?.({ set: { q: sel } }); }
      toggleSearch(true);
    }
    searchForm.addEventListener('click', e => {
      const b = e.target.closest('[data-opt]');
      if (!b) return;
      const k = b.dataset.opt;
      searchState[k] = !searchState[k];
      b.setAttribute('aria-pressed', String(searchState[k]));
    });
    searchForm.addEventListener('submit', async e => {
      e.preventDefault();
      const q = searchForm.q.value;
      if (!q || searchState.running || !projectId) return;
      searchState.running = true;
      searchState.results = { loading: true };
      renderResults();
      const opts = { q, regex: searchState.regex, matchCase: searchState.matchCase, word: searchState.word };
      searchState.skip = new Set();
      try {
        const res = await api.search(opts);
        searchState.query = { ...opts, ...buildQuery(opts) };
        searchState.results = withOpenTabs(res, searchState.query);
      }
      catch (err) { searchState.results = err.vault ? null : { error: err.message }; }
      searchState.running = false;
      renderResults();
    });
    function renderResults() {
      publish();
      const el = $(ctx.sidebar, 'results');
      const r = searchState.results;
      if (!r) { el.innerHTML = `<div class="ed-tree-msg">${esc(t('search.hint'))}</div>`; return; }
      if (r.loading) { el.innerHTML = `<div class="ed-tree-msg">${esc(t('search.running'))}</div>`; return; }
      if (r.error) { el.innerHTML = `<div class="ed-tree-msg ed-tree-err">${esc(r.error)}</div>`; return; }
      const byFile = new Map();
      r.results.forEach((h, i) => { if (!byFile.has(h.path)) byFile.set(h.path, []); byFile.get(h.path).push(i); });
      const notes = [r.truncated && t('search.truncated', { count: fmt.number(r.results.length) }), r.timedOut && t('search.timedOut')].filter(Boolean);
      const rep = replacing() && searchState.query && searchState.query.q === searchForm.q.value;
      const hit = i => {
        const h = r.results[i];
        const skipped = searchState.skip.has(i);
        const after = rep ? previewOf(h) : null;
        const match = esc(h.text.slice(h.offset, h.offset + h.length));
        return `<div class="ed-hit-row ${skipped ? 'ed-hit-skipped' : ''}"><button type="button" class="ed-hit" data-hit="${i}" title="${esc(`${h.path}:${h.line}:${h.column}`)}"><span class="ed-hit-line">${fmt.number(h.line)}</span><span class="ed-hit-text">${h.offset > 6 ? '…' : ''}${esc(h.text.slice(Math.max(0, h.offset - 6), h.offset).trimStart())}${after !== null && !skipped ? `<del>${match}</del><ins>${esc(after)}</ins>` : `<mark>${match}</mark>`}${esc(h.text.slice(h.offset + h.length))}</span></button>${rep ? `<button type="button" class="ed-hit-skip" data-skip="${i}" title="${esc(t(skipped ? 'replace.include' : 'replace.skip'))}" aria-label="${esc(t(skipped ? 'replace.include' : 'replace.skip'))}">${icon(skipped ? 'undo-2' : 'x')}</button>` : ''}</div>`;
      };
      const active = r.results.length - [...searchState.skip].filter(i => i < r.results.length).length;
      el.innerHTML = `<div class="ed-results-sum">${esc(r.results.length ? t('search.summary', { count: r.results.length, files: fmt.number(byFile.size) }) : t('search.none'))}</div>
        ${notes.map(n => `<div class="ed-tree-msg">${esc(n)}</div>`).join('')}
        ${[...byFile].map(([file, idx]) => `<div class="ed-res-file" title="${esc(file)}">${icon('file')}<span class="ed-res-name">${esc(baseName(file))}</span><span class="ed-res-dir">${esc(parentOf(file))}</span><span class="ed-res-count">${fmt.number(idx.length)}</span>${rep ? `<button type="button" class="ed-res-replace" data-replace-file="${esc(file)}" title="${esc(t('replace.file'))}" aria-label="${esc(t('replace.file'))}">${icon('replace')}</button>` : ''}</div>${idx.map(hit).join('')}`).join('')}`;
      const all = searchForm.querySelector('[data-action="replace-all"]');
      all.disabled = !(rep && active > 0 && !r.truncated);
      all.title = r.truncated ? t('replace.truncated') : t('replace.all');
    }
    // schede con modifiche non salvate: i loro risultati dal testo dell'editor, non dal disco (la
    // sostituzione lavora su quel testo)
    function withOpenTabs(res, qy) {
      const open = tabs.filter(tb => tb.kind === 'text' && dirty(tb));
      if (!open.length || !res?.results) return res;
      const paths = new Set(open.map(tb => tb.path));
      const results = res.results.filter(h => !paths.has(h.path));
      let re;
      try { re = new RegExp(qy.source, qy.flags); } catch { return res; }
      for (const tb of open) {
        const doc = stateOf(tb)?.doc;
        if (!doc) continue;
        for (let n = 1; n <= doc.lines && results.length < 5000; n++) {
          const text = doc.line(n).text;
          re.lastIndex = 0;
          let m;
          while ((m = re.exec(text))) {
            if (m[0] === '') { re.lastIndex++; continue; }
            const start = Math.max(0, m.index - 60);
            results.push({ path: tb.path, line: n, column: m.index + 1, length: m[0].length, text: text.slice(start, start + 240), offset: m.index - start });
          }
        }
      }
      results.sort((a, b) => a.path.localeCompare(b.path, undefined, { numeric: true, sensitivity: 'base' }) || a.line - b.line || a.column - b.column);
      return { ...res, results };
    }
    // sostituzione: nei file aperti nelle schede (restano da salvare, come la rinomina), sul disco gli altri
    async function replaceIn(files) {
      const r = searchState.results, qy = searchState.query;
      if (!r?.results || !qy || searchState.running) return;
      const template = replaceValue();
      const picked = r.results.map((h, i) => ({ h, i })).filter(({ h, i }) => files.includes(h.path) && !searchState.skip.has(i));
      if (!picked.length) return;
      const nFiles = new Set(picked.map(x => x.h.path)).size;
      const ok = await askChoice(t('replace.confirmTitle'), t('replace.confirm', { count: picked.length, files: fmt.number(nFiles), text: template }), [{ id: 'go', label: t('replace.go'), cls: 'btn-primary', icon: 'replace-all' }]);
      if (ok !== 'go') return;
      const skipOf = file => r.results.map((h, i) => ({ h, i })).filter(({ h, i }) => h.path === file && searchState.skip.has(i)).map(({ h }) => [h.line, h.column]);
      const disk = [];
      let done = 0;
      for (const file of new Set(picked.map(x => x.h.path))) {
        const tb = tabs.find(x => x.path === file && x.kind === 'text');
        if (!tb) { disk.push({ path: file, skip: skipOf(file) }); continue; }
        if (!tb.writable) continue;
        // nella scheda: le stesse corrispondenze, riga per riga, tranne quelle escluse
        const st = stateOf(tb);
        const skip = new Set(skipOf(file).map(([l, c]) => `${l}:${c}`));
        const re = new RegExp(qy.source, qy.flags);
        const changes = [];
        for (let n = 1; n <= st.doc.lines; n++) {
          const line = st.doc.line(n);
          re.lastIndex = 0;
          let m;
          while ((m = re.exec(line.text))) {
            if (m[0] === '') { re.lastIndex++; continue; }
            if (skip.has(`${n}:${m.index + 1}`)) continue;
            changes.push({ from: line.from + m.index, to: line.from + m.index + m[0].length, insert: expandReplace(template, m) });
          }
        }
        if (!changes.length) continue;
        done += changes.length;
        if (editor?.tab === tb) editor.view.dispatch({ changes, userEvent: 'input.replace' });
        else { tb.state = st.update({ changes, userEvent: 'input.replace' }).state; tb.wasDirty = !tb.state.doc.eq(tb.savedDoc); if (tb.lsp) lspSync(tb); }
      }
      let errors = [];
      if (disk.length) {
        try {
          const res = await api.replace({ q: qy.q, regex: qy.regex, matchCase: qy.matchCase, word: qy.word, replace: template, files: disk });
          done += res.replaced; errors = res.errors;
        } catch (e) { if (!e.vault) toast(e.message, 'error'); }
      }
      renderTabs(); renderTree(); loadGit();
      toast(t('replace.done', { count: done }), errors.length ? 'warning' : 'success');
      if (errors.length) toast(t('replace.errors', { files: errors.map(x => x.path).join(', ') }), 'error');
      searchForm.requestSubmit();
    }
    searchForm.r.addEventListener('input', () => renderResults());
    searchForm.r.addEventListener('focus', () => renderResults());
    searchForm.r.addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); if (searchState.query?.q !== searchForm.q.value) searchForm.requestSubmit(); else replaceIn([...new Set(searchState.results?.results?.map(h => h.path) || [])]); } });
    searchForm.querySelector('[data-action="replace-all"]').addEventListener('click', () => replaceIn([...new Set(searchState.results?.results?.map(h => h.path) || [])]));
    $(ctx.sidebar, 'results').addEventListener('click', e => {
      const sk = e.target.closest('[data-skip]');
      if (sk) { const i = Number(sk.dataset.skip); if (searchState.skip.has(i)) searchState.skip.delete(i); else searchState.skip.add(i); renderResults(); return; }
      const rf = e.target.closest('[data-replace-file]');
      if (rf) { replaceIn([rf.dataset.replaceFile]); return; }
      const b = e.target.closest('[data-hit]');
      const h = b && searchState.results?.results?.[Number(b.dataset.hit)];
      if (!h) return;
      ctx.sidebar.querySelectorAll('.ed-hit.active').forEach(x => x.classList.remove('active'));
      b.classList.add('active');
      openFile(h.path, { line: h.line, column: h.column, length: h.length });
    });


    // ---- scorciatoie ----

    function showKeys() {
      const m = isMac ? '⌘' : 'Ctrl';
      const rows = [
        [`${m}+S`, t('keys.save')], [`${m}+P`, t('keys.quickOpen')], [`${m}+F`, t('keys.find')],
        [isMac ? '⌥⌘F' : 'Ctrl+H', t('keys.replace')], ['F3 / Shift+F3', t('keys.next')], [`${m}+Shift+F`, t('keys.search')],
        ['Ctrl+G', t('keys.goto')], [`${m}+/`, t('keys.comment')], ['Shift+Alt+F', t('keys.format')],
        ['Tab / Shift+Tab', t('keys.indent')], [isMac ? '⌥↑ / ⌥↓' : 'Alt+↑ / Alt+↓', t('keys.moveLines')],
        [isMac ? '⇧⌥↑ / ⇧⌥↓' : 'Shift+Alt+↑ / ↓', t('keys.duplicateLines')], [`${m}+Shift+K`, t('keys.deleteLines')],
        [`${m}+D`, t('keys.selectNext')], [isMac ? '⌥+click' : 'Alt+click', t('keys.addCursor')],
        [isMac ? '⇧⌥+drag' : 'Shift+Alt+drag', t('keys.rectSelect')], ['Ctrl+Space', t('keys.complete')],
        [`F12 / ${m}+click`, t('keys.definition')], ['Shift+F12', t('keys.references')], ['F2', t('keys.rename')], [`${m}+Shift+Space`, t('keys.signature')],
        [isMac ? '⌥⌘[ / ⌥⌘]' : 'Ctrl+Shift+[ / ]', t('keys.fold')], [`${m}+Shift+\\`, t('keys.bracket')],
        [`${m}+Shift+M / F8`, t('keys.problems')], [`${m}+.`, t('keys.quickFix')], [`${m}+Shift+V`, t('keys.preview')], [isMac ? '⌥O' : 'Alt+O', t('keys.componentPart')], [`${m}+Z / ${m}+Shift+Z`, t('keys.undo')],
      ];
      ctx.ui.openModal(t('keys.title'), `<table class="ed-keys">${rows.map(([k, v]) => `<tr><td><kbd>${esc(k)}</kbd></td><td>${esc(v)}</td></tr>`).join('')}</table>`,
        `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(ctx.ui.t('core.action.close'))}</button>`);
    }

    // ---- file del componente (Angular): stesso nome nella stessa cartella ----
    // user-card.component.ts / .html / .scss / .spec.ts, o user-card.ts / .html / .css (Angular 20);
    // template e stili inline: la riga di template: / styles: nel .ts
    const PART_RE = /^(.+?)(\.spec\.ts|\.ts|\.html|\.css|\.scss|\.sass|\.less)$/i;
    const STYLE_EXT = ['.css', '.scss', '.sass', '.less'];
    const partsLoading = new Set();
    function componentParts(file) {
      const dir = parentOf(file), m = PART_RE.exec(baseName(file));
      if (!m || /\.d$/.test(m[1])) return null;
      const listing = dirs.get(dir);
      if (!listing?.entries) {
        // cartella non ancora letta (scheda riaperta, albero chiuso): si legge e si ridisegna
        if (listing !== 'loading' && !partsLoading.has(dir)) {
          partsLoading.add(dir);
          api.tree(dir, false).then(r => { if (!dirs.get(dir)?.entries) dirs.set(dir, r); renderStatus(); }, () => {}).finally(() => partsLoading.delete(dir));
        }
        return null;
      }
      const names = new Set(listing.entries.filter(e => e.type === 'file').map(e => e.name));
      const stem = m[1], at = n => (names.has(n) ? (dir ? `${dir}/${n}` : n) : null);
      const parts = { ts: at(`${stem}.ts`), html: at(`${stem}.html`), style: STYLE_EXT.map(x => at(stem + x)).find(Boolean) || null, spec: at(`${stem}.spec.ts`) };
      if (!parts.ts) return null;
      // template e stili inline, dal testo del .ts se è aperto
      const tsTab = tabs.find(tb => tb.path === parts.ts && tb.kind === 'text');
      const st = tsTab && stateOf(tsTab);
      if (st) {
        const text = st.doc.toString();
        if (!/@Component\s*\(/.test(text)) return null;
        const lineOf = re => { const i = text.search(re); return i < 0 ? null : st.doc.lineAt(i).number; };
        if (!parts.html) { const l = lineOf(/^\s*template\s*:/m); if (l) parts.html = { inline: parts.ts, line: l }; }
        if (!parts.style) { const l = lineOf(/^\s*styles?\s*:/m); if (l) parts.style = { inline: parts.ts, line: l }; }
      } else if (!/\.component$/.test(stem) && !parts.html && !parts.style) return null;
      if (!parts.html && !parts.style) return null;
      return parts;
    }
    const partList = parts => ['ts', 'html', 'style', 'spec'].filter(k => parts[k]).map(k => ({ kind: k, target: parts[k] }));
    function partLabel(kind, target) {
      if (kind === 'spec') return t('component.spec');
      if (kind === 'style' && typeof target === 'string') return target.slice(target.lastIndexOf('.') + 1).toUpperCase();
      return kind === 'ts' ? 'TS' : kind === 'html' ? 'HTML' : 'CSS';
    }
    function componentChips(tab) {
      const parts = componentParts(tab.path);
      if (!parts) return '';
      const here = tab.path;
      return `<span class="ed-parts" role="group" aria-label="${esc(t('component.group'))}">${partList(parts).map(({ kind, target }) => {
        const inline = typeof target !== 'string';
        const active = !inline && target === here;
        const title = inline ? t(kind === 'html' ? 'component.inlineTemplate' : 'component.inlineStyles', { line: fmt.number(target.line) }) : t('component.open', { file: baseName(target) });
        return `<button class="btn btn-ghost btn-sm ed-part ${active ? 'active' : ''}" data-ed="part" data-part="${esc(kind)}" title="${esc(`${title} (Alt+O)`)}" ${active ? 'aria-current="true"' : ''}>${esc(partLabel(kind, target))}${inline ? `<span class="ed-part-inline">${icon('corner-down-right')}</span>` : ''}</button>`;
      }).join('')}</span>`;
    }
    function openPart(kind) {
      const tab = tabs[current];
      const parts = tab && componentParts(tab.path);
      const target = parts?.[kind];
      if (!target) return false;
      if (typeof target === 'string') {
        if (target !== tab.path) openFile(target);
        else if (editor?.tab === tab) {
          // già nel .ts, nel template inline: alla classe del componente
          const i = editor.view.state.doc.toString().search(/^export\s+(default\s+)?class\s/m);
          if (i >= 0) openFile(target, { line: editor.view.state.doc.lineAt(i).number, column: 1 });
        }
      }
      else openFile(target.inline, { line: target.line, column: 1 });
      return true;
    }
    // Alt+O: il file successivo del componente (ts → html → stile → spec → ts)
    function nextPart() {
      const tab = tabs[current];
      const parts = tab && componentParts(tab.path);
      if (!parts) return false;
      const list = partList(parts);
      const head = editor?.tab === tab ? editor.view.state.doc.lineAt(editor.view.state.selection.main.head).number : 0;
      // dove si è: la parte inline in cui sta il cursore (l'ultima che comincia prima), se no il file
      const inlineHere = list.filter(p => typeof p.target !== 'string' && p.target.inline === tab.path && head >= p.target.line).sort((a, b) => b.target.line - a.target.line)[0];
      const i = inlineHere ? list.indexOf(inlineHere) : list.findIndex(p => p.target === tab.path);
      const next = list[(i + 1) % list.length];
      return openPart(next.kind);
    }

    // Barra di stato a gruppi, ognuno aggiornato solo se cambia: la posizione del cursore cambia a
    // ogni tasto, i pulsanti quasi mai (riscriverli tutti li faceva sfarfallare)
    const STATUS_PARTS = ['left', 'chips', 'pos', 'actions', 'save'];
    function setStatus(parts) {
      const el = $(ctx.root, 'status');
      if (!el.querySelector('[data-st="pos"]')) {
        el.innerHTML = '<span class="ed-st" data-st="left"></span><span class="ed-status-sep"></span><span class="ed-st" data-st="chips"></span><span class="ed-st" data-st="pos"></span><span class="ed-st" data-st="actions"></span><span class="ed-st" data-st="save"></span>';
      }
      for (const k of STATUS_PARTS) ctx.ui.patch(el.querySelector(`[data-st="${k}"]`), parts[k] || '');
    }
    function renderStatus() {
      const tab = tabs[current];
      if (locked) { setStatus({}); return; }
      if (!tab || tab.kind !== 'text') { setStatus({ left: tab ? `<span class="ed-status-path">${esc(tab.path)}</span>` : '' }); return; }
      const st = stateOf(tab);
      let pos = '', lines = '', problems = '';
      if (st) {
        const sel = st.selection;
        const head = sel.main.head;
        const line = st.doc.lineAt(head);
        pos = t('editor.position', { line: fmt.number(line.number), column: fmt.number(head - line.from + 1) });
        if (sel.ranges.length > 1) pos += ` · ${t('editor.cursors', { count: sel.ranges.length })}`;
        lines = t('editor.lines', { count: fmt.number(st.doc.lines) });
        if ((tab.linter || readyServers(tab).length) && editor?.tab === tab) {
          const n = CM.diagnosticCount(st);
          const title = tab.lintError ? t('lint.failed', { error: tab.lintError }) : [tab.linter ? t('lint.title', { version: tab.lintVersion || '' }) : '', ...readyServers(tab).map(s => t('lsp.problemsOf', { server: pick(s.title) }))].filter(Boolean).join('\n');
          problems = `<button class="btn btn-ghost btn-sm ed-lint ${tab.lintError ? 'ed-lint-err' : n ? 'ed-lint-some' : ''}" data-ed="lint" title="${esc(title)}">${icon(tab.lintError ? 'triangle-alert' : n ? 'circle-alert' : 'circle-check')} ${esc(tab.lintError ? t('lint.error') : t('lint.count', { count: n }))}</button>`;
        }
      }
      const lang = LANG_NAMES[tab.lang];
      // language server del file: in avvio, pronto, non disponibile o fermo
      const lspChips = !tab.languageServer ? '' : tab.lspOpening && !tab.lsp?.servers.length
        ? `<button class="btn btn-ghost btn-sm ed-lsp" data-ed="lsp" title="${esc(t('lsp.starting'))}">${icon('loader-circle')} ${esc(t('lsp.starting'))}</button>`
        // il file non è arrivato ai language server (es. Kelbo che rifiuta il corpo troppo grande)
        : tab.lsp?.error && !tab.lsp.servers.length
        ? `<button class="btn btn-ghost btn-sm ed-lsp ed-lsp-error" data-ed="lsp" title="${esc(t('lsp.openFailed', { error: tab.lsp.error }))}">${icon('circle-alert')} ${esc(t('lsp.failedShort'))}</button>`
        : (tab.lsp?.servers || []).map(s => {
          // lavoro in corso (indicizzazione…): rotellina e percentuale; errori e definizioni arrivano dopo
          const busy = s.state === 'ready' && s.progress ? s.progress : null;
          const ic = busy ? 'loader-circle' : s.state === 'ready' ? 'braces' : s.state === 'unavailable' ? 'circle-slash' : s.state === 'starting' ? 'loader-circle' : 'circle-alert';
          const indexing = busy && /index/i.test(busy.title || '');
          const loading = busy && /project loading/i.test(busy.title || '');
          const work = busy ? [indexing ? t('lsp.indexing') : loading ? t('lsp.loadingProject') : busy.title, busy.message].filter(Boolean).join(' · ') || t('lsp.working') : '';
          const pct = busy && busy.percentage != null ? ` ${fmt.number(busy.percentage)}%` : '';
          const title = `${pick(s.title)} · ${busy ? `${work}${pct}\n${t('lsp.busyHint')}` : t(`lsp.state.${s.state}`)}${s.error ? ` — ${reasonText(s.error)}` : ''}`;
          return `<button class="btn btn-ghost btn-sm ed-lsp ed-lsp-${esc(s.state)} ${busy ? 'ed-lsp-busy' : ''}" data-ed="lsp" title="${esc(title)}">${icon(ic)} ${esc(pick(s.title))}${busy ? `<span class="ed-lsp-work">${esc(indexing ? t('lsp.indexingShort') : t('lsp.working'))}${esc(pct)}</span>` : ''}</button>`;
        }).join('');
      const gs = gitOf(tab.path, false);
      setStatus({
        left: `<span class="ed-status-path">${esc(tab.path)}</span>
        ${gs ? `<span class="ed-git-badge ed-git-${gs}">${esc(t(`git.${gs}`))}</span>` : ''}
        ${tab.diskChanged && dirty(tab) ? `<button class="btn btn-ghost btn-sm ed-disk-changed" data-ed="reload" title="${esc(t('editor.diskChangedTitle'))}">${icon('file-warning')} ${esc(t('editor.diskChanged'))}</button>` : ''}
        ${tab.writable ? '' : `<span class="ed-badge" title="${esc(t('editor.readOnlyTitle'))}">${icon('lock')} ${esc(t('editor.readOnly'))}</span>`}`,
        chips: `${componentChips(tab)}${problems}${lspChips}${st ? sqlDbChip(tab, st) : ''}`,
        pos: `<span>${esc(pos)}</span>
        <span>${esc(lines)}</span>
        <span>${esc(lang || t('editor.plain'))}</span>`,
        actions: `${addonItems(statusActions, addonTarget()).map(({ a, i, target }) => `<button class="btn btn-ghost btn-sm ${safe(() => a.active?.(target)) ? 'ed-out-on' : ''}" data-ed="addon" data-addon="${i}" title="${esc(labelOf(a.title ?? a.label, target))}" aria-label="${esc(labelOf(a.title ?? a.label, target))}">${icon(a.icon || 'circle')}${a.label ? ` ${esc(labelOf(a.label, target))}` : ''}</button>`).join('')}
        ${previewerOf(tab) ? `<button class="btn btn-ghost btn-sm ${tab.preview ? 'ed-out-on' : ''}" data-ed="preview" title="${esc(t('preview.toggle'))} (${esc(isMac ? '⌘⇧V' : 'Ctrl+Shift+V')})" aria-label="${esc(t('preview.toggle'))}">${icon('eye')} ${esc(t('preview.button'))}</button>` : ''}
        ${canDiff(tab.path) ? `<button class="btn btn-ghost btn-sm" data-ed="diff" title="${esc(t('diff.title'))}">${icon('git-compare')} ${esc(t('diff.button'))}</button>` : ''}
        ${tab.formatter && tab.writable ? `<button class="btn btn-ghost btn-sm" data-ed="format" title="${esc(t('format.title'))}">${icon('wand-sparkles')} ${esc(t('format.button'))}</button>` : ''}
        ${httpOn() && lastHttp?.request ? `<button class="btn btn-ghost btn-sm ${httpSending ? 'ed-out-on' : ''}" data-ed="http-last" title="${esc(t('http.rerun', { call: callTitle(lastHttp) }))}" aria-label="${esc(t('http.rerun', { call: callTitle(lastHttp) }))}">${icon('send')}</button><button class="btn btn-ghost btn-sm" data-ed="http-edit" title="${esc(t('http.editSend'))}" aria-label="${esc(t('http.editSend'))}">${icon('pencil')}</button>` : ''}
        ${ctx.hasExtension('npm') ? `<button class="btn btn-ghost btn-sm ${attached ? 'ed-out-on' : ''}" data-ed="output" title="${esc(t('output.button'))}" aria-label="${esc(t('output.button'))}">${icon('square-terminal')}</button>` : ''}
        <button class="btn btn-ghost btn-sm" data-ed="keys" title="${esc(t('keys.title'))}" aria-label="${esc(t('keys.title'))}">${icon('keyboard')}</button>
        <button class="btn btn-ghost btn-sm" data-ed="reload" title="${esc(t('editor.reloadFromDisk'))}" aria-label="${esc(t('editor.reloadFromDisk'))}">${icon('rotate-ccw')}</button>
`,
        save: `<button class="btn btn-primary btn-sm" data-ed="save" title="${esc(t('editor.saveTitle'))}" ${tab.writable && dirty(tab) ? '' : 'disabled'}>${icon('save')} ${esc(t('editor.save'))}</button>`,
      });
    }
    $(ctx.root, 'status').addEventListener('click', e => {
      const a = e.target.closest('[data-ed]')?.dataset.ed;
      const tab = tabs[current];
      if (!tab) return;
      if (a === 'save') save(tab);
      else if (a === 'reload') reloadFromDisk(tab);
      else if (a === 'diff') openDiff(tab.path);
      else if (a === 'preview') openPreview(tab, !tab.preview);
      else if (a === 'addon') {
        const b = e.target.closest('[data-ed]'), act = statusActions[Number(b.dataset.addon)], r = b.getBoundingClientRect();
        if (act) safeRun(() => act.run(addonTarget(), { x: r.left, y: r.top, bottom: r.bottom }));
      }
      else if (a === 'format') formatTab(tab);
      else if (a === 'keys') showKeys();
      else if (a === 'sqldb') { const r = e.target.closest('[data-ed]').getBoundingClientRect(); sqlDbMenu(r.left, r.top); }
      else if (a === 'http-last') { if (lastHttp?.request) sendHttp(lastHttp); }
      else if (a === 'http-edit') { if (lastHttp?.request) editHttpCall(lastHttp); }
      else if (a === 'output') { const r = e.target.closest('[data-ed]').getBoundingClientRect(); outputMenu(r.left, r.top); }
      else if (a === 'lsp') restartServers(tab);
      else if (a === 'part') openPart(e.target.closest('[data-part]').dataset.part);
      else if (a === 'lint' && editor) {
        if (tab.lintError) toast(t('lint.failed', { error: tab.lintError }), 'error');
        else CM.openLintPanel(editor.view);
      }
    });

    renderTabs();
    renderEditor();
    loadProjects();
    ctx.bus.on('core:projects-changed', () => loadProjects());

    // add-on dell'editor (punto "preview": l'anteprima OpenAPI dello Swagger, …)
    ctx.addons?.activate({
      version: ctx.meta?.version,
      // previewer: { id, label (testo o () → testo), icon?, matches({ path, lang, text }), mount(el, { path, text, project, open }) → { update(text), destroy() } }
      // punto actions: pulsanti nella barra di stato e voci nel menu del codice
      // action: { id, icon, label?, title?, when?(target), active?(target), run(target, anchor) } (label e title: testo o target → testo)
      addStatusAction(a) { addAction(statusActions, a); queueStatus(); },
      addCodeAction(a) { addAction(codeActions, a); },
      // file, posizione e selezione della scheda attiva (o null)
      target: () => addonTarget(),
      // barra di stato da ridisegnare (lo stato di un pulsante è cambiato)
      refresh: () => queueStatus(),
      // punto dock: un riquadro nel pannello sotto il codice, accanto all'output e alla risposta HTTP
      dockPane: opts => addonPane(opts),
      addPreview(p) {
        if (!p || typeof p.id !== 'string' || typeof p.matches !== 'function' || typeof p.mount !== 'function') throw new Error('editor: addPreview needs { id, matches, mount }');
        const i = previewers.findIndex(x => x.id === p.id);
        if (i >= 0) previewers.splice(i, 1, p); else previewers.splice(previewers.length - 1, 0, p); // prima del Markdown
        if (tabs[current]) { renderStatus(); if (tabs[current].preview && !preview) mountPreview(tabs[current]); }
      },
    })?.catch?.(e => console.error(e));

    // stato git e file aperti ripresi quando si torna nella sezione (mentre è a vista li segue watch)
    this.show = () => { if (locked) { unlock(); return; } watchStale = false; loadGit(); checkDisk(); if (editor) { editor.view.requestMeasure(); editor.view.focus(); } };
    ctx.root.addEventListener('click', e => { if (e.target.closest('[data-unlock]')) unlock(); });
    ctx.sidebar.addEventListener('click', e => { if (e.target.closest('[data-unlock]')) unlock(); });
    this.hide = () => { keepEditorState(); persistTabs(); };
    this.refresh = () => reloadTree();
    // aperta da un'altra estensione: { project, path?, line?, column? } o { file } (percorso assoluto)
    this.focus = async params => {
      if (!params) return;
      // il filtro dell'outline, dal campo della sidebar nativa (parametro del blocco)
      if ('ofilter' in params) {
        const f = typeof params.ofilter === 'string' ? params.ofilter : '';
        if (f !== outline.filter) { outline.filter = f; renderOutline(); }
      }
      // parametri del blocco nativo: { goto: { project, path, line, column } | { file } | { route } }
      if ('goto' in params) {
        const g = params.goto;
        if (!g || typeof g !== 'object') return;
        window.kelbo?.reply?.({ set: { open: null } }); // lo stesso file chiesto di nuovo si riapre
        params = g;
      }
      if (params.route && typeof params.route === 'object') { openRoute(params.route); return; }
      if (typeof params.file === 'string' && params.file) {
        let r;
        try { r = await api.locate({ path: params.file }); } catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
        params = { ...params, project: r.project, path: r.path };
      }
      if (!projects.length) await loadProjects();
      if (params.project && params.project !== projectId && projects.some(p => p.id === params.project)) await selectProject(params.project);
      if (params.project && params.project !== projectId) return; // cambio annullato
      const pos = params.line ? { line: Number(params.line), column: Number(params.column) || 1 } : null;
      if (params.path && typeof params.path === 'string') openFile(params.path, pos);
    };
    // percorsi cliccabili nelle uscite (NPM, script…: src/app.ts:12:5) → file aperto alla riga
    let dropPathAction = null;
    try {
      dropPathAction = ctx.ui.values?.add({ id: 'open-path', kind: 'path', icon: 'file-code', label: t('values.openPath'), action: (text, info) => openFromOutput(text, info) }) || null;
    } catch { /* Kelbo < 2.57: niente percorsi cliccabili */ }
    async function openFromOutput(text, info = {}) {
      const m = /^(.*?)(?::(\d+)(?::(\d+))?|\((\d+),\s?(\d+)\))?$/.exec(text.trim());
      const file = m[1], line = Number(m[2] || m[4]) || 0, column = Number(m[3] || m[5]) || 1;
      let r;
      try { r = await api.locate({ path: file, ...(info.project ? { project: info.project } : {}) }); }
      catch (e) { if (!e.vault) toast(e.message, 'error'); return; }
      ctx.open('editor', { project: r.project, path: r.path, ...(line ? { line, column } : {}) });
    }
    // le azioni della sidebar nativa: { do, path, … }; i menu si aprono in alto a sinistra del blocco
    this.message = async m => {
      if (!m || typeof m !== 'object') return;
      const str = v => (typeof v === 'string' ? v : '');
      const at = (x = 12, y = 12) => ({ clientX: x, clientY: y });
      switch (m.do) {
        case 'unlock': unlock(); break;
        case 'project': if (str(m.id)) await selectProject(m.id); renderProjects(); break;
        case 'quickOpen': quickOpen(); break;
        case 'search': if (searchState.open) toggleSearch(false); else openSearch(); break;
        case 'newFile': newEntry('file', targetDir); break;
        case 'newDir': newEntry('dir', targetDir); break;
        case 'reload': reloadTree(); break;
        case 'dir': {
          const p = str(m.path);
          targetDir = p;
          if (expanded.has(p)) { expanded.delete(p); renderTree(); }
          else { expanded.add(p); if (!dirs.has(p) || dirs.get(p).error) loadDir(p); else renderTree(); }
          break;
        }
        case 'file': targetDir = parentOf(str(m.path)); openFile(str(m.path)); break;
        case 'menu': {
          // il menu del tasto destro dell'albero: nuovi, rinomina, elimina
          if (locked || !projectId) break;
          const p = str(m.path), isDir = m.dir === true;
          const into = p ? (isDir ? p : parentOf(p)) : '';
          const items = [
            { label: t('sidebar.newFile'), icon: 'file-plus', action: () => newEntry('file', into) },
            { label: t('sidebar.newDir'), icon: 'folder-plus', action: () => newEntry('dir', into) },
          ];
          if (p) items.push('separator',
            { label: t('sidebar.rename'), icon: 'pencil', action: () => renameEntry(p) },
            { label: t('sidebar.delete'), icon: 'trash-2', danger: true, action: () => deleteEntry(p, isDir) });
          ctx.ui.contextMenu(at().clientX, at().clientY, items);
          break;
        }
        case 'find': {
          // la ricerca della sidebar: testi e opzioni dai suoi campi
          searchForm.q.value = str(m.q);
          searchForm.r.value = str(m.r);
          for (const k of ['matchCase', 'word', 'regex']) {
            searchState[k] = m[k] === true;
            searchForm.querySelector(`[data-opt="${k}"]`)?.setAttribute('aria-pressed', String(searchState[k]));
          }
          if (searchForm.q.value) searchForm.requestSubmit(); else renderResults();
          break;
        }
        case 'replaceText': searchForm.r.value = str(m.r); renderResults(); break;
        case 'hit': {
          const h = searchState.results?.results?.[Number(m.i)];
          if (h) openFile(h.path, { line: h.line, column: h.column, length: h.length });
          break;
        }
        case 'skip': { const i = Number(m.i); if (searchState.skip.has(i)) searchState.skip.delete(i); else searchState.skip.add(i); renderResults(); break; }
        case 'replaceFile': replaceIn([str(m.file)]); break;
        case 'replaceAll': replaceIn([...new Set(searchState.results?.results?.map(h => h.path) || [])]); break;
        case 'outline':
          outlineOpen = !outlineOpen;
          try { localStorage.setItem(OUTLINE_STORE, outlineOpen ? '1' : '0'); } catch { /* solo per questa pagina */ }
          renderOutline(); if (outlineOpen) scheduleOutline(0);
          break;
        case 'outlineFilter': outline.filter = str(m.q); renderOutline(); break;
        case 'sym': {
          if (!editor) break;
          const [line, ch] = str(m.at).split(':').map(Number);
          const v = editor.view;
          const pos = fromLsp(v.state.doc, { line, character: ch });
          v.dispatch({ selection: { anchor: pos }, effects: CM.EditorView.scrollIntoView(pos, { y: 'center' }) });
          v.focus();
          break;
        }
        default: break;
      }
    };
    this.languageChanged = () => { langStamp++; keepEditorState(); renderTree(); renderTabs(); renderEditor(); renderFind(); renderResults(); };
    this.unmount = () => {
      attached?.close?.(); attached = null;
      dropPathAction?.();
      stopWatch(); clearTimeout(watchTimer); clearTimeout(gitSoon);
      window.removeEventListener('focus', onFocusDisk);
      document.removeEventListener('visibilitychange', onFocusDisk);
      clearTimeout(changesTimer); clearTimeout(lspSyncTimer); clearTimeout(sigTimer); clearTimeout(hintTimer); clearTimeout(outlineTimer);
      lspStopListening();
      editor?.view.destroy();
      document.removeEventListener('keydown', onKey);
      window.removeEventListener('beforeunload', onUnload);
    };
  },
};
