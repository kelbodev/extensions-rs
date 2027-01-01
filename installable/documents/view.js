// Documenti: nella sidebar lo spazio "Generale" e i progetti; nel pannello a sinistra le cartelle
// virtuali con i collegamenti ai file (trascinabili) o i risultati della ricerca, a destra
// l'anteprima del documento scelto (Markdown, testo, PDF con pdf.js, docx con docx-preview, fogli,
// slide, immagini), la descrizione e la modifica di md e txt. I file si scelgono nel navigatore
// di Kelbo (il file system del backend, anche dentro WSL), mai nel dialog del sistema.

const EXT = 'Ext.documents';
const GENERAL = '@general';
const ACTIVE_KEY = 'kelbo.documents.space';
const BROWSE_KEY = 'kelbo.documents.browse';
const BASE = '/api/ext/documents';
const KIND_ICON = { md: 'file-text', txt: 'file-text', pdf: 'file-type', docx: 'file-text', sheet: 'file-spreadsheet', slides: 'presentation', image: 'image' };
const SHEET_ROWS = 2000;

export default {
  async mount(ctx) {
    const { esc, js, toast, fmt } = ctx.ui;
    const { t } = ctx;
    const $ = (root, role) => root.querySelector(`[data-role="${role}"]`);
    const icon = n => ctx.ui.icon(n);

    let projects = [], pfolders = [], counts = new Map();
    let active = (() => { try { return localStorage.getItem(ACTIVE_KEY) || GENERAL; } catch { return GENERAL; } })();
    let data = null;              // { folders, docs }
    const openFolders = new Set();
    let selected = null;          // { kind: 'doc' | 'folder', id }
    let query = '', searchAll = false, results = null, searchTimer = null;
    let preview = null;           // dettaglio del documento mostrato
    let editing = null;           // { text } mentre si modifica un md o txt
    let pdfJob = 0;               // ultimo PDF caricato (quelli vecchi si fermano)
    let br = null;                // stato del navigatore
    const brTop = new Map();      // radici e scorciatoie, per spazio

    const sp = (...parts) => `/spaces/${[active, ...parts].map(x => encodeURIComponent(String(x))).join('/')}`;
    const rawUrl = (id, dl) => `${BASE}${sp('docs', id, 'raw')}${dl ? '?download=1' : ''}`;
    const spaceLabel = id => (id === GENERAL ? t('sidebar.general') : projects.find(p => p.id === id)?.label || id);
    const fail = e => { if (!e?.handled) toast(e.message, 'error'); };
    const byName = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
    const docOf = id => data?.docs.find(d => d.id === id);
    const folderOf = id => data?.folders.find(f => f.id === id);
    const partLabel = l => {
      if (!l) return '';
      const [k, v] = [l.slice(0, l.indexOf(':')), l.slice(l.indexOf(':') + 1)];
      if (l === 'description') return t('search.inDescription');
      return k === 'page' ? t('parts.page', { n: v }) : k === 'sheet' ? t('parts.sheet', { name: v }) : k === 'slide' ? t('parts.slide', { n: v }) : l;
    };
    // estratto con i segni \u0001…\u0002 del backend: testo escapato, poi <mark>
    const snippet = s => esc(s).replace(/\u0001/g, '<mark>').replace(/\u0002/g, '</mark>');
    const size = n => (n == null ? '' : n < 1024 ? t('size.b', { n: fmt.number(n) }) : n < 1048576 ? t('size.kb', { n: fmt.number(n / 1024, { maximumFractionDigits: 1 }) }) : t('size.mb', { n: fmt.number(n / 1048576, { maximumFractionDigits: 1 }) }));

    // ---- caricamento ----

    async function load() {
      try { ({ projects, folders: pfolders } = await ctx.projects.load()); } catch { projects = []; pfolders = []; }
      try { counts = new Map((await ctx.api.get('/spaces')).spaces.map(s => [s.space, s.docs])); } catch (e) { fail(e); }
      if (active !== GENERAL && !projects.some(p => p.id === active) && !counts.has(active)) active = GENERAL;
      renderSidebar();
      await loadSpace();
    }

    async function loadSpace(keepPreview = false) {
      try { data = await ctx.api.get(sp()); } catch (e) { data = { folders: [], docs: [] }; fail(e); }
      counts.set(active, data.docs.length);
      if (!keepPreview) { preview = null; editing = null; selected = null; }
      renderSidebar();
      render();
    }

    function applied(r) {
      if (r?.folders) { data = { folders: r.folders, docs: r.docs }; counts.set(active, data.docs.length); renderSidebar(); }
      return r;
    }
    async function call(fn) {
      try { return applied(await fn(ctx.api)); } catch (e) { fail(e); return null; }
    }

    // ---- sidebar: spazi ----

    function renderSidebar() {
      const el = $(ctx.sidebar, 'spaces');
      const item = (id, label) => `<button class="sb-item ${id === active ? 'active' : ''}" onclick="${EXT}.select(${js(id)})">
          <span class="sb-icon">${icon(id === GENERAL ? 'library' : 'folder')}</span><span>${esc(label)}</span>
          ${counts.get(id) ? `<span class="sb-badge">${esc(fmt.number(counts.get(id)))}</span>` : ''}</button>`;
      ctx.ui.patch(el, item(GENERAL, t('sidebar.general'))
        + ctx.projects.tree(pfolders, projects, p => item(p.id, p.label)));
    }

    // ---- pannello ----

    function render() {
      const el = $(ctx.root, 'main');
      if (!data) { el.innerHTML = `<p class="dc-empty">${esc(t('state.loading'))}</p>`; return; }
      if (!el.querySelector('[data-role="left"]')) {
        el.innerHTML = `<div class="dc-head"><h2 class="dc-title" data-role="title"></h2>
            <div class="dc-search"><span class="dc-search-icon">${icon('search')}</span>
              <input class="form-input" type="search" data-role="q" placeholder="${esc(t('search.placeholder'))}" aria-label="${esc(t('search.placeholder'))}">
              <label class="dc-all"><input type="checkbox" data-role="all"> ${esc(t('search.all'))}</label></div>
            <div class="dc-actions">
              <button class="btn btn-primary btn-sm" onclick="${EXT}.browse()">${icon('file-plus')} ${esc(t('docs.add'))}</button>
              <button class="btn btn-ghost btn-sm" onclick="${EXT}.newFolder()">${icon('folder-plus')} ${esc(t('folders.add'))}</button>
              <button class="btn btn-ghost btn-sm" onclick="${EXT}.reload()" title="${esc(t('core.action.refresh'))}">${icon('refresh-cw')}</button></div></div>
          <div class="dc-body"><div class="dc-left" data-role="left"></div><div class="dc-preview" data-role="preview"></div></div>`;
      }
      $(el, 'title').textContent = spaceLabel(active);
      $(el, 'q').value = query;
      $(el, 'all').checked = searchAll;
      renderLeft();
      renderPreview();
    }

    function renderLeft() {
      const el = $(ctx.root, 'left');
      if (!el) return;
      if (query.trim()) { el.innerHTML = resultsHtml(); return; }
      if (!data.docs.length && !data.folders.length) {
        el.innerHTML = `<div class="dc-empty">${esc(t('docs.none'))}<br><br><button class="btn btn-primary btn-sm" onclick="${EXT}.browse()">${icon('file-plus')} ${esc(t('docs.add'))}</button></div>`;
        return;
      }
      el.innerHTML = `<div class="dc-tree" data-drop="root">${treeHtml(null, 0)}</div>`;
    }

    function treeHtml(parent, depth) {
      const pad = `style="padding-inline-start:${8 + depth * 16}px"`;
      const folders = data.folders.filter(f => f.parent === parent).sort(byName);
      const docs = data.docs.filter(d => d.folder === parent).sort(byName);
      return folders.map(f => {
        const open = openFolders.has(f.id);
        const n = data.docs.filter(d => d.folder === f.id).length;
        return `<div class="dc-row dc-folder ${selected?.kind === 'folder' && selected.id === f.id ? 'active' : ''}" draggable="true" data-drag="folder:${f.id}" data-drop="${f.id}" data-folder="${f.id}" ${pad}>
            <span class="dc-caret">${icon(open ? 'chevron-down' : 'chevron-right')}</span>${icon(open ? 'folder-open' : 'folder')}
            <span class="dc-name">${esc(f.name)}</span>${n ? `<span class="dc-count">${esc(fmt.number(n))}</span>` : ''}</div>
          ${open ? treeHtml(f.id, depth + 1) : ''}`;
      }).join('') + docs.map(d => `<div class="dc-row dc-doc ${selected?.kind === 'doc' && selected.id === d.id ? 'active' : ''} ${d.status}" draggable="true" data-drag="doc:${d.id}" data-doc="${d.id}" ${pad} title="${esc(d.path)}">
          <span class="dc-caret"></span>${icon(KIND_ICON[d.kind] || 'file')}<span class="dc-name">${esc(d.name)}</span>${statusDot(d)}</div>`).join('');
    }

    const statusDot = d => (d.status === 'ok' ? '' : `<span class="dc-dot ${esc(d.status)}" title="${esc(statusText(d))}"></span>`);
    function statusText(d) {
      if (d.status === 'pending') return t('status.pending');
      if (d.status === 'missing') return t(d.error === 'project_missing' ? 'status.projectMissing' : 'status.missing');
      if (d.status === 'error') return t(`status.error.${['too_large', 'unreadable', 'encrypted', 'timeout', 'failed'].includes(d.error) ? d.error : 'failed'}`);
      return '';
    }

    function resultsHtml() {
      if (!results) return `<p class="dc-empty">${esc(t('search.searching'))}</p>`;
      if (!results.results.length) return `<p class="dc-empty">${esc(t('search.none'))}</p>`;
      return `<div class="dc-results-head">${esc(t('search.count', { count: results.total }))}</div>` + results.results.map(r => {
        const where = [r.space !== active || searchAll ? spaceLabel(r.space) : null, r.folder ? folderPath(r) : null].filter(Boolean).join(' › ');
        return `<div class="dc-result" onclick="${EXT}.openResult(${js(r.space)}, ${r.id}, ${js(r.hits[0]?.label || '')})">
          <div class="dc-result-name">${icon(KIND_ICON[r.kind] || 'file')} ${esc(r.name)}</div>
          ${where ? `<div class="dc-result-where">${esc(where)}</div>` : ''}
          ${r.hits.map(h => `<div class="dc-hit">${h.label ? `<span class="dc-hit-label">${esc(partLabel(h.label))}</span>` : ''}${snippet(h.snippet)}</div>`).join('')}</div>`;
      }).join('');
    }
    const folderPath = r => {
      if (r.space !== active) return '';
      const names = [];
      for (let f = folderOf(r.folder); f; f = folderOf(f.parent)) names.unshift(f.name);
      return names.join(' › ');
    };

    async function runSearch() {
      const q = query.trim();
      if (!q) { results = null; renderLeft(); return; }
      results = null;
      renderLeft();
      const params = new URLSearchParams({ q });
      if (!searchAll) params.set('space', active);
      try {
        const r = await ctx.api.get(`/search?${params}`);
        if (query.trim() === q) { results = r; renderLeft(); }
      } catch (e) { fail(e); }
    }

    // ---- anteprima ----

    async function openDoc(id, part) {
      selected = { kind: 'doc', id };
      editing = null;
      preview = { id, loading: true };
      renderLeft();
      renderPreview();
      try { preview = await ctx.api.get(sp('docs', id)); preview.part = part; } catch (e) { fail(e); preview = null; }
      renderPreview();
    }

    function renderPreview() {
      const el = $(ctx.root, 'preview');
      if (!el) return;
      pdfJob++;
      if (!preview) {
        const f = selected?.kind === 'folder' && folderOf(selected.id);
        el.innerHTML = f ? folderPanel(f) : `<p class="dc-empty">${esc(t('preview.pick'))}</p>`;
        return;
      }
      if (preview.loading) { el.innerHTML = `<p class="dc-empty">${esc(t('state.loading'))}</p>`; return; }
      const d = preview;
      const editable = (d.kind === 'md' || d.kind === 'txt') && d.content?.editable;
      el.innerHTML = `<div class="dc-pv-head">
          <div class="dc-pv-title">${icon(KIND_ICON[d.kind] || 'file')} <span>${esc(d.name)}</span>${d.status !== 'ok' ? `<span class="dc-badge ${esc(d.status)}">${esc(statusText(d))}</span>` : ''}</div>
          <div class="dc-pv-path" title="${esc(d.fullPath || d.path)}"><bdi>${esc(d.fullPath || d.path)}</bdi></div>
          <div class="dc-pv-meta">${esc([size(d.size), d.mtime ? fmt.date(d.mtime, { dateStyle: 'medium', timeStyle: 'short' }) : null, d.chars != null && d.kind !== 'image' ? t('preview.chars', { n: fmt.number(d.chars) }) : null].filter(Boolean).join(' · '))}</div>
          <div class="dc-pv-actions">
            ${editable && !editing ? `<button class="btn btn-primary btn-sm" onclick="${EXT}.edit()">${icon('pencil')} ${esc(t('edit.button'))}</button>` : ''}
            ${d.status !== 'missing' ? `<button class="btn btn-ghost btn-sm" onclick="${EXT}.openSystem()">${icon('external-link')} ${esc(t('preview.openSystem'))}</button>
              <a class="btn btn-ghost btn-sm dc-link-btn" href="${esc(rawUrl(d.id, true))}">${icon('download')} ${esc(t('preview.download'))}</a>` : `<button class="btn btn-primary btn-sm" onclick="${EXT}.relink(${d.id})">${icon('link')} ${esc(t('relink.button'))}</button>`}
            <button class="btn btn-ghost btn-sm" onclick="${EXT}.docMenu(event, ${d.id})" title="${esc(t('docs.actions'))}">${icon('ellipsis')}</button></div>
          <textarea class="form-input dc-desc" data-role="desc" rows="2" maxlength="4000" placeholder="${esc(t('desc.placeholder'))}" aria-label="${esc(t('desc.label'))}">${esc(d.description || '')}</textarea></div>
        <div class="dc-pv-body" data-role="pv-body"></div>`;
      const body = $(el, 'pv-body');
      if (editing) { body.innerHTML = `<div class="dc-edit"><textarea class="form-input dc-editor" data-role="editor" spellcheck="false" aria-label="${esc(t('edit.label'))}">${esc(editing.text)}</textarea>
          <div class="dc-edit-bar"><span class="dc-muted">${esc(t('edit.info', { encoding: d.content.encoding, eol: d.content.eol.toUpperCase() }))}</span>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.cancelEdit()">${esc(t('core.action.cancel'))}</button>
          <button class="btn btn-primary btn-sm" onclick="${EXT}.save()">${esc(t('edit.save'))}</button></div></div>`;
        $(body, 'editor').focus();
        return;
      }
      if (d.status === 'missing') { body.innerHTML = `<p class="dc-empty">${esc(t('relink.text'))}</p>`; return; }
      if (d.status === 'error' && d.kind !== 'image') { body.innerHTML = `<p class="dc-empty">${esc(statusText(d))}</p>`; return; }
      const show = { md: showMarkdown, txt: showText, pdf: showPdf, docx: showDocx, sheet: showSheet, slides: showSlides, image: showImage }[d.kind];
      show?.(body, d);
    }

    function folderPanel(f) {
      const n = data.docs.filter(d => d.folder === f.id).length;
      return `<div class="dc-pv-head"><div class="dc-pv-title">${icon('folder')} <span>${esc(f.name)}</span></div>
        <div class="dc-pv-meta">${esc(t('folders.count', { count: n }))}</div>
        <div class="dc-pv-actions"><button class="btn btn-primary btn-sm" onclick="${EXT}.browse()">${icon('file-plus')} ${esc(t('docs.addHere'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.newFolder(${f.id})">${icon('folder-plus')} ${esc(t('folders.addSub'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.renameFolder(${f.id})">${esc(t('folders.rename'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.deleteFolder(${f.id})">${icon('trash-2')} ${esc(t('folders.delete'))}</button></div></div>`;
    }

    // Markdown con marked: l'HTML scritto nel testo resta testo, link e immagini controllati
    let marked = null;
    async function markdown() {
      if (marked) return marked;
      const { Marked } = await import(`${BASE}/vendor/marked.esm.js`);
      marked = new Marked({ gfm: true, breaks: false });
      marked.use({ renderer: {
        html: ({ text }) => esc(text),
        link({ href, title, tokens }) {
          const inner = this.parser.parseInline(tokens);
          const h = String(href || '').trim();
          if (!/^(https?:|mailto:)/i.test(h)) return inner;
          return `<a href="${esc(h)}" ${title ? `title="${esc(title)}"` : ''} target="_blank" rel="noopener noreferrer">${inner}</a>`;
        },
        image({ href, title, text }) {
          const h = String(href || '').trim();
          if (/^data:image\/(png|jpe?g|gif|webp);/i.test(h)) return `<img src="${esc(h)}" alt="${esc(text)}">`;
          if (/^[a-z][a-z0-9+.-]*:/i.test(h) || h.startsWith('//')) return `<a href="${esc(h)}" target="_blank" rel="noopener noreferrer">${esc(text || h)}</a>`;
          const src = `${BASE}${sp('docs', preview.id, 'asset')}?path=${encodeURIComponent(decodeURI(h.split('#')[0]))}`;
          return `<img src="${esc(src)}" alt="${esc(text)}" ${title ? `title="${esc(title)}"` : ''} loading="lazy">`;
        },
      } });
      return marked;
    }
    async function showMarkdown(body, d) {
      if (!d.content?.editable) { body.innerHTML = `<p class="dc-empty">${esc(t('preview.tooLarge'))}</p>`; return; }
      const m = await markdown();
      if (preview?.id !== d.id || editing) return;
      body.innerHTML = `<div class="dc-md">${m.parse(d.content.text)}</div>`;
    }
    function showText(body, d) {
      body.innerHTML = d.content?.editable ? `<pre class="dc-text">${esc(d.content.text)}</pre>` : `<p class="dc-empty">${esc(t('preview.tooLarge'))}</p>`;
    }
    function showImage(body, d) {
      body.innerHTML = `<div class="dc-image"><img src="${esc(rawUrl(d.id))}?v=${esc(String(d.mtime || ''))}" alt="${esc(d.name)}"></div>`;
    }
    function showSlides(body, d) {
      const parts = d.extracted || [];
      body.innerHTML = parts.length ? parts.map(p => `<div class="dc-slide" data-part="${esc(p.label)}"><div class="dc-slide-n">${esc(partLabel(p.label))}</div><pre class="dc-text">${esc(p.text.trim())}</pre></div>`).join('')
        : `<p class="dc-empty">${esc(t('preview.noText'))}</p>`;
      scrollTo(body, body.querySelector(`[data-part="${CSS.escape(d.part || '')}"]`));
    }
    // solo il pannello dell'anteprima scorre (scrollIntoView muoverebbe anche la shell)
    const scrollTo = (body, el) => { if (el) body.scrollTop += el.getBoundingClientRect().top - body.getBoundingClientRect().top - 8; };
    function showSheet(body, d) {
      const sheets = d.extracted || [];
      if (!sheets.length) { body.innerHTML = `<p class="dc-empty">${esc(t('preview.noText'))}</p>`; return; }
      let current = Math.max(0, sheets.findIndex(s => s.label === d.part));
      const draw = () => {
        const rows = sheets[current].text.split('\n');
        while (rows.length && !rows.at(-1)) rows.pop();
        const cut = rows.length > SHEET_ROWS;
        body.innerHTML = `<div class="dc-tabs">${sheets.map((s, i) => `<button class="dc-tab ${i === current ? 'active' : ''}" data-sheet="${i}">${esc(s.label.slice(6))}</button>`).join('')}</div>
          <div class="dc-sheet"><table>${rows.slice(0, SHEET_ROWS).map((r, i) => `<tr><th>${i + 1}</th>${r.split('\t').map(c => `<td>${esc(c)}</td>`).join('')}</tr>`).join('')}</table></div>
          ${cut ? `<p class="dc-muted">${esc(t('preview.rowsCut', { shown: fmt.number(SHEET_ROWS), total: fmt.number(rows.length) }))}</p>` : ''}`;
        body.querySelectorAll('[data-sheet]').forEach(b => b.addEventListener('click', () => { current = Number(b.dataset.sheet); draw(); }));
      };
      draw();
    }

    // PDF con pdf.js: pagine disegnate quando entrano in vista
    let pdfjs = null;
    async function showPdf(body, d) {
      const job = pdfJob;
      body.innerHTML = `<p class="dc-empty">${esc(t('state.loading'))}</p>`;
      try {
        pdfjs ||= await import(`${BASE}/vendor/pdf.min.mjs`);
        pdfjs.GlobalWorkerOptions.workerSrc = `${BASE}/vendor/pdf.worker.min.mjs`;
        const doc = await pdfjs.getDocument({ url: `${rawUrl(d.id)}?v=${d.mtime || ''}`, standardFontDataUrl: `${BASE}/vendor/fonts/`, isEvalSupported: false, withCredentials: true }).promise;
        if (job !== pdfJob) { doc.destroy(); return; }
        body.innerHTML = `<div class="dc-pdf">${Array.from({ length: doc.numPages }, (_, i) => `<div class="dc-page" data-page="${i + 1}"><span class="dc-page-n">${esc(t('parts.page', { n: i + 1 }))}</span></div>`).join('')}</div>`;
        const width = body.clientWidth - 32;
        const io = new IntersectionObserver(entries => {
          for (const e of entries) {
            if (!e.isIntersecting || e.target.dataset.done) continue;
            e.target.dataset.done = '1';
            doc.getPage(Number(e.target.dataset.page)).then(page => {
              if (job !== pdfJob) return;
              const base = page.getViewport({ scale: 1 });
              const scale = Math.min(2.5, Math.max(0.5, width / base.width));
              const vp = page.getViewport({ scale: scale * (window.devicePixelRatio || 1) });
              const canvas = document.createElement('canvas');
              canvas.width = vp.width; canvas.height = vp.height;
              canvas.style.width = `${vp.width / (window.devicePixelRatio || 1)}px`;
              e.target.style.minHeight = '';
              e.target.appendChild(canvas);
              page.render({ canvasContext: canvas.getContext('2d'), viewport: vp, canvas });
            });
          }
        }, { root: body, rootMargin: '600px 0px' });
        const first = await doc.getPage(1);
        const v = first.getViewport({ scale: 1 });
        body.querySelectorAll('.dc-page').forEach(p => { p.style.minHeight = `${Math.round((width / v.width) * v.height)}px`; io.observe(p); });
        const page = /^page:(\d+)$/.exec(d.part || '')?.[1];
        if (page) scrollTo(body, body.querySelector(`[data-page="${page}"]`));
      } catch (e) {
        if (job === pdfJob) body.innerHTML = `<p class="dc-empty">${esc(t('preview.pdfFailed'))}</p>`;
      }
    }

    // docx con docx-preview (e JSZip), caricati la prima volta
    const scripts = new Map();
    const script = src => {
      if (!scripts.has(src)) {
        scripts.set(src, new Promise((resolve, reject) => {
          const s = Object.assign(document.createElement('script'), { src, onload: resolve, onerror: reject });
          document.head.appendChild(s);
        }));
      }
      return scripts.get(src);
    };
    async function showDocx(body, d) {
      const job = pdfJob;
      body.innerHTML = `<p class="dc-empty">${esc(t('state.loading'))}</p>`;
      try {
        await script(`${BASE}/vendor/jszip.min.js`);
        await script(`${BASE}/vendor/docx-preview.min.js`);
        const blob = await (await fetch(`${rawUrl(d.id)}?v=${d.mtime || ''}`, { credentials: 'same-origin' })).blob();
        if (job !== pdfJob) return;
        body.innerHTML = '<div class="dc-docx"></div>';
        await window.docx.renderAsync(blob, body.firstChild, null, { inWrapper: true, useBase64URL: true, ignoreLastRenderedPageBreak: true, experimental: false });
      } catch {
        if (job === pdfJob) body.innerHTML = `<p class="dc-empty">${esc(t('preview.docxFailed'))}</p>`;
      }
    }

    // ---- dialog di Kelbo al posto di prompt() e confirm() del browser: { title, message?, value?
    // (con un campo di testo), ok, danger? }; torna il testo (o true) oppure null se annullato ----
    function ask({ title, message = '', value = null, ok, danger = false }) {
      return new Promise(resolve => {
        let done = false;
        const onModal = e => { if (!e.detail?.open) finish(null); };
        const finish = v => { if (done) return; done = true; document.removeEventListener('ui:modal', onModal); resolve(v); };
        const input = value !== null;
        ctx.ui.openModal(title,
          `${message ? `<p class="dc-ask-msg">${esc(message)}</p>` : ''}${input ? `<input class="form-input" data-ask="value" value="${esc(value)}" spellcheck="false" aria-label="${esc(title)}">` : ''}`,
          `<button class="btn btn-ghost" data-ask="cancel">${esc(t('core.action.cancel'))}</button><button class="btn ${danger ? 'btn-danger' : 'btn-primary'}" data-ask="ok">${esc(ok)}</button>`);
        const root = document.getElementById('modal');
        const okBtn = root?.querySelector('[data-ask="ok"]');
        if (!okBtn) { finish(null); return; } // un dialog del core è davanti
        const field = root.querySelector('[data-ask="value"]');
        const confirmIt = () => {
          const v = input ? field.value.trim() : true;
          if (input && !v) { field.focus(); return; }
          finish(v); ctx.ui.closeModal();
        };
        root.querySelector('[data-ask="cancel"]').addEventListener('click', () => ctx.ui.closeModal());
        okBtn.addEventListener('click', confirmIt);
        root.addEventListener('keydown', e => {
          if (done) return;
          if (e.key === 'Escape') { e.preventDefault(); ctx.ui.closeModal(); }
          else if (e.key === 'Enter' && e.target === field) { e.preventDefault(); confirmIt(); }
        });
        if (field) { field.focus(); field.select(); } else okBtn.focus();
        setTimeout(() => document.addEventListener('ui:modal', onModal));
      });
    }
    const discard = () => ask({ title: t('edit.discardTitle'), message: t('edit.confirmDiscard'), ok: t('edit.discard'), danger: true });

    // ---- navigatore dei file (dialog) ----

    async function browse(path, opts = {}) {
      br = { mode: opts.mode || br?.mode || 'add', doc: opts.doc ?? br?.doc, hidden: br?.hidden || false, selected: new Set(), candidates: opts.candidates ?? br?.candidates ?? [] };
      let r;
      try {
        const project = active === GENERAL ? '' : active;
        if (!brTop.has(active)) {
          const top = await ctx.api.get(`/browse?${new URLSearchParams({ project })}`);
          brTop.set(active, { roots: top.roots, shortcuts: top.shortcuts });
        }
        const q = new URLSearchParams({ project, hidden: br.hidden ? '1' : '' });
        if (path) q.set('path', path);
        r = await ctx.api.get(`/browse?${q}`);
      } catch (e) {
        if (path) { if (!opts.start) fail(e); return browse('', { ...opts, start: false }); }
        fail(e); return;
      }
      br.at = r;
      // la prima volta si parte dalla cartella del progetto (o dalla home)
      const top = brTop.get(active);
      if (!r.path && opts.start && top.shortcuts?.length) return browse(top.shortcuts[0].path, opts);
      if (r.path) { try { localStorage.setItem(`${BROWSE_KEY}.${active}`, r.path); } catch { /* solo in questa sessione */ } }
      renderBrowser();
    }
    function renderBrowser() {
      const r = br.at, relink = br.mode === 'relink', tops = brTop.get(active) || {};
      const top = `<div class="dc-br-top">${(tops.shortcuts || []).map(s => `<button class="btn btn-ghost btn-sm" onclick="${EXT}.go(${js(s.path)})">${icon(s.kind === 'home' ? 'house' : 'folder-git-2')} ${esc(s.kind === 'home' ? t('browser.home') : s.name)}</button>`).join('')}
          ${(tops.roots || []).map(x => `<button class="btn btn-ghost btn-sm" onclick="${EXT}.go(${js(x.path)})">${icon('hard-drive')} ${esc(x.name)}</button>`).join('')}</div>`;
      const nav = r.path ? `<div class="dc-br-nav">
          <button class="btn btn-ghost btn-sm" ${r.parent ? '' : 'disabled'} onclick="${EXT}.go(${js(r.parent || '')})" title="${esc(t('browser.up'))}">${icon('arrow-up')}</button>
          <input class="form-input" data-br="path" value="${esc(r.path)}" spellcheck="false" aria-label="${esc(t('browser.path'))}">
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.go('')" title="${esc(t('browser.roots'))}">${icon('hard-drive')}</button>
          <label class="dc-all"><input type="checkbox" ${br.hidden ? 'checked' : ''} onchange="${EXT}.hidden(this.checked)"> ${esc(t('browser.hidden'))}</label></div>` : '';
      const cands = relink && br.candidates.length ? `<div class="dc-br-cands"><div class="dc-muted">${esc(t('relink.candidates'))}</div>${br.candidates.map(c => `<button class="dc-br-row" onclick="${EXT}.pick(${js(c.path)})">${icon('file')} <span class="dc-name">${esc(c.rel || c.path)}</span>${c.sameContent ? `<span class="dc-badge ok">${esc(t('relink.same'))}</span>` : ''}</button>`).join('')}</div>` : '';
      const list = r.path ? `<div class="dc-br-list">${r.entries.length ? r.entries.map(e => e.dir
        ? `<div class="dc-br-row dir"><button class="dc-br-open" onclick="${EXT}.go(${js(e.path)})">${icon('folder')} <span class="dc-name">${esc(e.name)}</span></button>
            ${relink ? '' : `<button class="btn btn-ghost btn-sm dc-br-dir" onclick="${EXT}.addDir(${js(e.path)}, ${js(e.name)})">${esc(t('browser.addDir'))}</button>`}</div>`
        : relink ? `<button class="dc-br-row" onclick="${EXT}.pick(${js(e.path)})">${icon(KIND_ICON[e.kind] || 'file')} <span class="dc-name">${esc(e.name)}</span><span class="dc-muted">${esc(size(e.size))}</span></button>`
          : `<label class="dc-br-row"><input type="checkbox" data-br-file="${esc(e.path)}" ${br.selected.has(e.path) ? 'checked' : ''} onchange="${EXT}.toggle(this)"> ${icon(KIND_ICON[e.kind] || 'file')} <span class="dc-name">${esc(e.name)}</span><span class="dc-muted">${esc(size(e.size))}</span></label>`).join('')
        : `<p class="dc-empty">${esc(t('browser.empty'))}</p>`}${r.truncated ? `<p class="dc-muted">${esc(t('browser.truncated'))}</p>` : ''}</div>` : `<p class="dc-empty">${esc(t('browser.pickRoot'))}</p>`;
      const target = folderOf(targetFolder());
      const footer = relink ? `<button class="btn btn-ghost" onclick="${EXT}.closeModal()">${esc(t('core.action.cancel'))}</button>`
        : `<span class="dc-muted dc-br-target">${esc(t('browser.target', { folder: target ? target.name : t('folders.root') }))}</span>
          ${r.path ? `<button class="btn btn-ghost" onclick="${EXT}.addDir(${js(r.path)}, ${js(r.path.split(/[\\/]/).filter(Boolean).pop() || r.path)})">${esc(t('browser.addThisDir'))}</button>` : ''}
          <button class="btn btn-ghost" onclick="${EXT}.closeModal()">${esc(t('core.action.cancel'))}</button>
          <button class="btn btn-primary" data-br="add" ${br.selected.size ? '' : 'disabled'} onclick="${EXT}.addSelected()">${esc(t('browser.add', { count: br.selected.size }))}</button>`;
      const title = relink ? t('relink.title', { name: docOf(br.doc)?.name || '' }) : t('browser.title');
      ctx.ui.openModal(title, `<div class="dc-browser">${top}${cands}${nav}${list}</div>`, footer);
      document.getElementById('modal')?.classList.add('modal-wide');
      document.querySelector('[data-br="path"]')?.addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); browse(e.target.value.trim()); } });
    }
    // dove vanno i documenti aggiunti: la cartella scelta o quella del documento scelto
    const targetFolder = () => (selected?.kind === 'folder' ? selected.id : selected?.kind === 'doc' ? docOf(selected.id)?.folder ?? null : null);

    // ---- azioni ----

    const actions = {
      select(id) {
        if (id === active) return;
        active = id;
        try { localStorage.setItem(ACTIVE_KEY, id); } catch { /* solo in questa sessione */ }
        openFolders.clear();
        query = ''; results = null;
        loadSpace();
      },
      reload: () => loadSpace(true).then(() => preview?.id && openDoc(preview.id)),
      closeModal: () => { br = null; ctx.ui.closeModal(); },
      browse() { let last = ''; try { last = localStorage.getItem(`${BROWSE_KEY}.${active}`) || ''; } catch { /* niente */ } browse(last, { mode: 'add', candidates: [], start: true }); },
      go: p => browse(p),
      hidden(on) { br.hidden = on; browse(br.at.path || ''); },
      toggle(el) {
        if (el.checked) br.selected.add(el.dataset.brFile); else br.selected.delete(el.dataset.brFile);
        const b = document.querySelector('[data-br="add"]');
        if (b) { b.disabled = !br.selected.size; b.textContent = t('browser.add', { count: br.selected.size }); }
      },
      async addSelected() {
        const paths = [...br.selected];
        const r = await call(api => api.post(sp('docs'), { folder: targetFolder(), paths }));
        if (!r) return;
        actions.closeModal();
        toast(t('docs.added', { count: r.added, skipped: r.skipped }), 'success');
        if (targetFolder()) openFolders.add(targetFolder());
        renderLeft();
      },
      async addDir(path, name) {
        let c;
        try { c = await ctx.api.get(`/browse/count?${new URLSearchParams({ path, hidden: br?.hidden ? '1' : '' })}`); } catch (e) { fail(e); return; }
        if (c.over) { toast(t('browser.tooMany', { max: fmt.number(c.max) }), 'error'); return; }
        if (!c.count) { toast(t('browser.dirEmpty'), 'info'); return; }
        // il dialog prende il posto del navigatore, che torna se si annulla
        if (!await ask({ title: t('browser.addDir'), message: t('browser.confirmDir', { count: c.count, name }), ok: t('browser.addDir') })) { if (br) renderBrowser(); return; }
        const r = await call(api => api.post(sp('docs'), { folder: targetFolder(), dir: path, hidden: !!br?.hidden }));
        if (!r) return;
        actions.closeModal();
        toast(t('docs.added', { count: r.added, skipped: r.skipped }), 'success');
        renderLeft();
      },
      async relink(id) {
        let c = { candidates: [] };
        try { c = await ctx.api.get(sp('docs', id, 'candidates')); } catch { /* niente proposte */ }
        const d = docOf(id);
        const start = d?.base === 'abs' ? d.path.replace(/[\\/][^\\/]*$/, '') : '';
        browse(start, { mode: 'relink', doc: id, candidates: c.candidates });
      },
      async pick(path) {
        const id = br.doc;
        const r = await call(api => api.post(sp('docs', id, 'relink'), { path }));
        if (!r) return;
        actions.closeModal();
        openDoc(id);
      },
      async newFolder(parent) {
        const name = await ask({ title: t(parent == null ? 'folders.newTitle' : 'folders.addSub'), message: t('folders.namePrompt'), value: '', ok: t('folders.create') });
        if (!name) return;
        const p = parent ?? (selected?.kind === 'folder' ? selected.id : null);
        const r = await call(api => api.post(sp('folders'), { name, parent: p }));
        if (r && p) openFolders.add(p);
        if (r) renderLeft();
      },
      async renameFolder(id) {
        const f = folderOf(id);
        const name = await ask({ title: t('folders.renameTitle'), message: t('folders.namePrompt'), value: f?.name || '', ok: t('folders.renameOk') });
        if (!name || name === f?.name) return;
        if (await call(api => api.put(sp('folders', id), { name }))) { renderLeft(); renderPreview(); }
      },
      async deleteFolder(id) {
        const f = folderOf(id);
        if (!await ask({ title: t('folders.deleteTitle'), message: t('folders.confirmDelete', { name: f?.name || '' }), ok: t('folders.deleteOk'), danger: true })) return;
        if (await call(api => api.del(sp('folders', id)))) { selected = null; preview = null; renderLeft(); renderPreview(); }
      },
      folderMenu(e, id) {
        e.preventDefault();
        ctx.ui.contextMenu(e.clientX, e.clientY, [
          { label: t('docs.addHere'), icon: 'file-plus', action: () => { selected = { kind: 'folder', id }; actions.browse(); } },
          { label: t('folders.addSub'), icon: 'folder-plus', action: () => actions.newFolder(id) },
          { label: t('folders.rename'), icon: 'pencil', action: () => actions.renameFolder(id) },
          'separator',
          { label: t('folders.delete'), icon: 'trash-2', danger: true, action: () => actions.deleteFolder(id) },
        ]);
      },
      docMenu(e, id) {
        e.preventDefault();
        const d = docOf(id);
        if (!d) return;
        ctx.ui.contextMenu(e.clientX, e.clientY, [
          { label: t('preview.openSystem'), icon: 'external-link', disabled: d.status === 'missing', action: () => { preview?.id === id ? actions.openSystem() : openDoc(id).then(actions.openSystem); } },
          { label: t('relink.button'), icon: 'link', action: () => actions.relink(id) },
          { label: t('docs.reindex'), icon: 'refresh-cw', action: () => call(api => api.post(sp('docs', id, 'reindex'), {})).then(() => renderLeft()) },
          { label: t('docs.moveRoot'), icon: 'corner-left-up', disabled: d.folder === null, action: () => call(api => api.put(sp('docs', id), { folder: null })).then(() => renderLeft()) },
          'separator',
          { label: t('docs.remove'), icon: 'trash-2', danger: true, action: () => actions.removeDoc(id) },
        ]);
      },
      async removeDoc(id) {
        const d = docOf(id);
        if (!await ask({ title: t('docs.remove'), message: t('docs.confirmRemove', { name: d?.name || '' }), ok: t('docs.remove'), danger: true })) return;
        if (await call(api => api.del(sp('docs', id)))) {
          if (preview?.id === id) { preview = null; selected = null; }
          renderLeft(); renderPreview();
        }
      },
      async openSystem() {
        try {
          const r = await ctx.api.post(sp('docs', preview.id, 'open'), {});
          if (r.windowsPath) toast(t('preview.openedWsl', { path: r.windowsPath }), 'info');
        } catch (e) {
          if (e.code === 'documents.open_failed_wsl') {
            ctx.ui.openModal(t('preview.openSystem'), `<p>${esc(t('preview.openFailedWsl'))}</p><input class="form-input" readonly value="${esc(e.params?.path || '')}" onfocus="this.select()">`,
              `<button class="btn btn-primary" onclick="${EXT}.closeModal()">${esc(t('core.action.close'))}</button>`);
          } else fail(e);
        }
      },
      openResult(space, id, part) {
        if (space !== active) {
          active = space;
          try { localStorage.setItem(ACTIVE_KEY, space); } catch { /* niente */ }
          loadSpace(true).then(() => openDoc(id, part));
          return;
        }
        openDoc(id, part);
      },
      edit() { editing = { text: preview.content.text }; renderPreview(); },
      async cancelEdit() {
        const ta = $(ctx.root, 'editor');
        if (ta && ta.value !== editing.text && !await discard()) return;
        editing = null; renderPreview();
      },
      async save() {
        const ta = $(ctx.root, 'editor');
        if (!ta) return;
        try {
          const r = await ctx.api.put(sp('docs', preview.id, 'text'), { text: ta.value, version: preview.content.version });
          preview.content = r; Object.assign(preview, r.doc); preview.content = { ...r, doc: undefined };
          editing = null;
          toast(t('edit.saved'), 'success');
          renderPreview();
        } catch (e) {
          if (e.status === 409) { toast(t('edit.changed'), 'error'); return; }
          fail(e);
        }
      },
    };
    ctx.expose(actions);

    // ---- eventi ----

    ctx.sidebar.addEventListener('click', e => { if (e.target.closest('[data-action="reload"]')) load(); });

    ctx.root.addEventListener('click', e => {
      const f = e.target.closest('[data-folder]');
      if (f) {
        const id = Number(f.dataset.folder);
        if (e.target.closest('.dc-caret') || selected?.kind === 'folder' && selected.id === id) { if (openFolders.has(id)) openFolders.delete(id); else openFolders.add(id); }
        else openFolders.add(id);
        selected = { kind: 'folder', id }; preview = null; editing = null;
        renderLeft(); renderPreview();
        return;
      }
      const d = e.target.closest('[data-doc]');
      if (d) {
        const open = () => openDoc(Number(d.dataset.doc));
        if (editing && $(ctx.root, 'editor')?.value !== editing.text) discard().then(yes => yes && open());
        else open();
      }
    });
    ctx.root.addEventListener('contextmenu', e => {
      const f = e.target.closest('[data-folder]'), d = e.target.closest('[data-doc]');
      if (f) actions.folderMenu(e, Number(f.dataset.folder));
      else if (d) actions.docMenu(e, Number(d.dataset.doc));
    });
    ctx.root.addEventListener('input', e => {
      if (e.target.matches('[data-role="q"]')) {
        query = e.target.value;
        clearTimeout(searchTimer);
        searchTimer = setTimeout(runSearch, 250);
      }
    });
    ctx.root.addEventListener('change', e => {
      if (e.target.matches('[data-role="all"]')) { searchAll = e.target.checked; runSearch(); }
    });
    // descrizione salvata quando si esce dal campo
    ctx.root.addEventListener('focusout', async e => {
      if (!e.target.matches('[data-role="desc"]') || !preview || e.target.value.trim() === (preview.description || '')) return;
      const id = preview.id, description = e.target.value;
      const r = await call(api => api.put(sp('docs', id), { description }));
      if (r && preview?.id === id) { preview.description = docOf(id)?.description ?? description.trim(); toast(t('desc.saved'), 'success'); }
    });
    ctx.root.addEventListener('keydown', e => {
      if ((e.ctrlKey || e.metaKey) && e.key === 's' && e.target.matches('[data-role="editor"]')) { e.preventDefault(); actions.save(); }
      if (e.key === 'Escape' && e.target.matches('[data-role="q"]')) { query = ''; e.target.value = ''; results = null; renderLeft(); }
    });

    // trascinamento: documenti e cartelle su una cartella (o fuori, alla radice)
    let drag = null;
    ctx.root.addEventListener('dragstart', e => {
      const el = e.target.closest?.('[data-drag]');
      if (!el) return;
      const [kind, id] = el.dataset.drag.split(':');
      drag = { kind, id: Number(id) };
      e.dataTransfer.effectAllowed = 'move';
      e.dataTransfer.setData('text/plain', el.dataset.drag);
    });
    ctx.root.addEventListener('dragover', e => {
      const target = drag && e.target.closest?.('[data-drop]');
      if (!target) return;
      e.preventDefault();
      ctx.root.querySelectorAll('.dc-over').forEach(x => x.classList.remove('dc-over'));
      target.classList.add('dc-over');
    });
    ctx.root.addEventListener('dragend', () => { drag = null; ctx.root.querySelectorAll('.dc-over').forEach(x => x.classList.remove('dc-over')); });
    ctx.root.addEventListener('drop', async e => {
      const target = drag && e.target.closest?.('[data-drop]');
      if (!target) return;
      e.preventDefault();
      const folder = target.dataset.drop === 'root' ? null : Number(target.dataset.drop);
      const { kind, id } = drag;
      drag = null;
      ctx.root.querySelectorAll('.dc-over').forEach(x => x.classList.remove('dc-over'));
      if (kind === 'folder' && id === folder) return;
      const r = kind === 'doc'
        ? await call(api => api.put(sp('docs', id), { folder }))
        : await call(api => api.put(sp('folders', id), { parent: folder }));
      if (r) { if (folder) openFolders.add(folder); renderLeft(); }
    });

    // il backend ha indicizzato (o visto cambiare) un documento
    let changedTimer = null;
    ctx.events?.on('changed', ev => {
      if (ev?.space !== active) { if (ev?.space) counts.set(ev.space, counts.get(ev.space) || 0); return; }
      clearTimeout(changedTimer);
      changedTimer = setTimeout(async () => {
        await loadSpace(true);
        if (preview?.id === ev.doc && !editing) openDoc(ev.doc, preview.part);
        if (query.trim()) runSearch();
      }, 400);
    });
    ctx.bus.on('core:projects-changed', () => { brTop.clear(); load(); });

    await load();

    this.refresh = load;
    this.focus = params => { if (params?.project) actions.select(params.project); };
    this.languageChanged = () => { renderSidebar(); $(ctx.root, 'main').innerHTML = ''; render(); };
  },
};
