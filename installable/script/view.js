// Script: progetti con cartelle di script nella sidebar, script raggruppati per cartella con
// l'interprete, avvio (anche con argomenti), output nel pannello in basso, arresto e riavvio,
// pill nell'header per quelli in esecuzione. Montato all'avvio (preload) per pill e badge.

const POLL_MS = 5000;

// "a 'b c' \"d\"" → ['a', 'b c', 'd'] (virgolette semplici e doppie, \ per il carattere dopo)
export function splitArgs(text) {
  const out = [];
  let cur = '', quote = null, any = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '\\' && i + 1 < text.length && quote !== "'") { cur += text[++i]; any = true; continue; }
    if (quote) { if (c === quote) quote = null; else cur += c; continue; }
    if (c === '"' || c === "'") { quote = c; any = true; continue; }
    if (/\s/.test(c)) { if (any) { out.push(cur); cur = ''; any = false; } continue; }
    cur += c; any = true;
  }
  if (any) out.push(cur);
  return out;
}

export default {
  async mount(ctx) {
    const { esc, js, toast, openModal, closeModal, output, formatUptime, fmt } = ctx.ui;
    const { t } = ctx;
    const $ = (root, role) => root.querySelector(`[data-role="${role}"]`);

    let projects = [];
    let folders = [];
    let hidden = 0;      // progetti senza cartelle di script, solo nel pannello 📁
    let processes = [];
    let activeProject = null;
    let data = null;     // { folders, scripts } del progetto scelto
    let filter = '';
    let closeStream = null;
    let following = null; // processo mostrato nel pannello di output (riaperto al ritorno)

    const project = () => projects.find(p => p.id === activeProject) || null;
    const runningIn = id => processes.filter(pr => pr.projectId === id && pr.running).length;
    const label = (script, args = []) => [script, ...args.map(a => (/\s/.test(a) || !a ? JSON.stringify(a) : a))].join(' ');

    // ---- dati ----
    async function loadProjects() {
      try { ({ projects, folders, hidden } = await ctx.projects.load()); } catch { projects = []; folders = []; hidden = 0; }
      if (activeProject && !project()) { activeProject = null; data = null; }
    }

    async function loadProcesses() {
      try { processes = await ctx.api.get('/processes'); } catch { return; }
      renderPills();
      const n = processes.filter(p => p.running).length;
      ctx.setBadge(n ? { icon: 'play', text: fmt.number(n) } : null);
    }

    async function loadScripts() {
      const p = project();
      if (!p) { data = null; return; }
      try { data = await ctx.api.get(`/projects/${encodeURIComponent(p.id)}/scripts`); }
      catch (e) { data = { folders: [], scripts: [] }; toast(e.message, 'error'); }
    }

    // ---- header ----
    function renderPills() {
      ctx.setPills(processes.filter(p => p.running).map(p => `
        <span class="pill pill-script" onclick="Ext.script.open(${js(p.projectId)},${js(p.id)})" title="${esc(p.projectLabel)} — ${esc(label(p.script, p.args))}">
          <span class="pill-dot"></span>${esc(p.projectLabel)}<span class="pill-sub"> ${esc(p.script.split('/').pop())}</span>
          <span class="pill-close" onclick="event.stopPropagation();Ext.script.stop(${js(p.id)})" title="${esc(t('stop'))}"><i data-icon="x"></i></span>
        </span>`).join(''));
    }

    // ---- sidebar ----
    function renderProjects() {
      const el = $(ctx.sidebar, 'projects');
      if (!projects.length) {
        ctx.ui.patch(el, `<p class="scr-muted scr-pad">${esc(t('sidebar.none'))}</p>${ctx.projects.hiddenNote(hidden)}`);
        return;
      }
      ctx.ui.patch(el, ctx.projects.tree(folders, projects, p => {
        const n = runningIn(p.id);
        return `<div class="sb-item ${activeProject === p.id ? 'active' : ''}" role="button" tabindex="0"
             onclick="Ext.script.select(${js(p.id)})" onkeydown="if(event.key==='Enter')Ext.script.select(${js(p.id)})">
          <span class="sb-icon">${ctx.ui.icon(n ? 'circle-play' : 'scroll-text')}</span><span class="scr-proj-label">${esc(p.label)}</span>
          ${n ? `<span class="scr-run-count">${ctx.ui.icon('play')}${esc(fmt.number(n))}</span>` : ''}
        </div>`;
      }) + ctx.projects.hiddenNote(hidden));
    }

    // ---- pannello ----
    function renderHeader() {
      const p = project();
      $(ctx.root, 'empty').hidden = !!p;
      $(ctx.root, 'project').hidden = !p;
      if (!p) return false;
      $(ctx.root, 'title').textContent = p.label;
      $(ctx.root, 'path').textContent = p.path;
      const n = runningIn(p.id);
      $(ctx.root, 'running').textContent = n ? t('running', { count: n }) : '';
      return true;
    }

    // Argomenti come si scrivono ('a b' tra virgolette): per il campo del dialog e la riga
    const argsText = args => args.map(a => (!a || /[\s"'\\]/.test(a) ? `'${a.replace(/'/g, "'\\''")}'` : a)).join(' ');

    // Copia di uno script: stesso file, nome e argomenti propri
    function variantRow(v, s) {
      const p = project();
      const procs = processes.filter(pr => pr.projectId === p.id && pr.variant === v.id);
      const live = procs.find(pr => pr.running);
      const last = live || procs[procs.length - 1];
      const disabled = s.available ? '' : `disabled title="${esc(t('missing', { command: s.missing }))}"`;
      const pre = data.prescripts?.scripts?.[s.id] || data.prescripts?.all;
      return `<div class="scr-row scr-variant ${live ? 'running' : ''} ${s.available ? '' : 'scr-unavailable'}">
        ${live ? `<span class="proc-dot" title="${esc(t('runningPid', { pid: String(live.pid) }))}"></span>`
          : last ? `<span class="proc-dot ${last.exitCode === 0 ? 'ok' : 'dead'}" title="${esc(t('exited', { code: String(last.exitCode) }))}"></span>` : '<span class="proc-dot none"></span>'}
        <span class="scr-name" title="${esc(t('variant.of', { script: s.id }))}">${ctx.ui.icon('copy', { cls: 'scr-variant-icon' })} ${esc(v.label)}</span>
        <span class="scr-runner scr-kind-${esc(s.kind)}">${esc(s.runner)}</span>
        ${pre ? `<span class="scr-pre scr-pre-project" title="${esc(t('prescript.badgeTitle'))}">${ctx.ui.icon('terminal')} ${esc(t('prescript.badge'))}</span>` : ''}
        <span class="scr-args" title="${esc(label(s.id, v.args))}">${esc(v.args.length ? argsText(v.args) : t('variant.noArgs'))}</span>
        ${live ? `<span class="proc-uptime">${esc(formatUptime(live.startedAt))}</span>` : ''}
        <div class="scr-actions">
          ${last ? `<button class="btn btn-ghost btn-sm" onclick="Ext.script.logs(${js(last.id)})" title="${esc(t('output'))}"><i data-icon="scroll-text"></i></button>` : ''}
          ${live ? `
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.restart(${js(live.id)})" title="${esc(t('restart'))}"><i data-icon="rotate-ccw"></i></button>
            <button class="btn btn-disconnect btn-sm" onclick="Ext.script.stop(${js(live.id)})" title="${esc(t('stop'))}"><i data-icon="square"></i></button>
          ` : `
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.editVariant(${js(v.id)})" title="${esc(t('variant.edit'))}"><i data-icon="pencil"></i></button>
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.duplicate(${js(s.id)},${js(v.id)})" title="${esc(t('variant.duplicate'))}"><i data-icon="copy"></i></button>
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.deleteVariant(${js(v.id)})" title="${esc(t('variant.delete'))}"><i data-icon="trash-2"></i></button>
            <button class="btn btn-script btn-sm" onclick="Ext.script.runVariant(${js(v.id)})" ${disabled}><i data-icon="play"></i> ${esc(t('run'))}</button>
            ${last ? `<button class="btn btn-ghost btn-sm" onclick="Ext.script.dismiss(${js(last.id)})" title="${esc(t('dismiss'))}"><i data-icon="x"></i></button>` : ''}
          `}
        </div>
      </div>`;
    }

    function row(s) {
      const p = project();
      const procs = processes.filter(pr => pr.projectId === p.id && pr.script === s.id && !pr.variant);
      const live = procs.find(pr => pr.running);
      const last = live || procs[procs.length - 1];
      const disabled = s.available ? '' : `disabled title="${esc(t('missing', { command: s.missing }))}"`;
      const own = data.prescripts?.scripts?.[s.id];
      const pre = own || data.prescripts?.all;
      const locked = data.prescriptsLocked;
      return `<div class="scr-row ${live ? 'running' : ''} ${s.available ? '' : 'scr-unavailable'}">
        ${live ? `<span class="proc-dot" title="${esc(t('runningPid', { pid: String(live.pid) }))}"></span>`
          : last ? `<span class="proc-dot ${last.exitCode === 0 ? 'ok' : 'dead'}" title="${esc(t('exited', { code: String(last.exitCode) }))}"></span>` : '<span class="proc-dot none"></span>'}
        <span class="scr-name" title="${esc(s.id)}">${esc(s.name)}</span>
        <span class="scr-runner scr-kind-${esc(s.kind)}">${esc(s.runner)}</span>
        ${pre ? `<span class="scr-pre ${own ? '' : 'scr-pre-project'}" title="${esc(t('prescript.badgeTitle'))}">${ctx.ui.icon('terminal')} ${esc(t(own ? 'prescript.badge' : 'prescript.badgeProject'))}</span>` : ''}
        ${locked ? `<span class="scr-pre scr-pre-project" title="${esc(t('prescript.lockedTitle'))}"><i data-icon="lock"></i> ${esc(t('prescript.badge'))}</span>` : ''}
        ${live ? `<span class="scr-args">${esc(live.args.length ? label('', live.args).trim() : '')}</span>
          <span class="proc-uptime">${esc(formatUptime(live.startedAt))}</span>` : `<span class="scr-args">${s.available ? '' : esc(t('missing', { command: s.missing }))}</span>`}
        <div class="scr-actions">
          ${last ? `<button class="btn btn-ghost btn-sm" onclick="Ext.script.logs(${js(last.id)})" title="${esc(t('output'))}"><i data-icon="scroll-text"></i></button>` : ''}
          ${live ? `
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.restart(${js(live.id)})" title="${esc(t('restart'))}"><i data-icon="rotate-ccw"></i></button>
            <button class="btn btn-disconnect btn-sm" onclick="Ext.script.stop(${js(live.id)})" title="${esc(t('stop'))}"><i data-icon="square"></i></button>
          ` : `
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.editPrescript(${js(s.id)})" title="${esc(t('prescript.edit'))}">${ctx.ui.icon('terminal')}</button>
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.duplicate(${js(s.id)})" title="${esc(t('variant.duplicate'))}"><i data-icon="copy"></i></button>
            <button class="btn btn-ghost btn-sm" onclick="Ext.script.askArgs(${js(s.id)})" ${disabled || `title="${esc(t('runWithArgs'))}"`}>${ctx.ui.icon('square-chevron-right')}</button>
            <button class="btn btn-script btn-sm" onclick="Ext.script.run(${js(s.id)})" ${disabled}><i data-icon="play"></i> ${esc(t('run'))}</button>
            ${last ? `<button class="btn btn-ghost btn-sm" onclick="Ext.script.dismiss(${js(last.id)})" title="${esc(t('dismiss'))}"><i data-icon="x"></i></button>` : ''}
          `}
        </div>
      </div>`;
    }

    function renderContent() {
      if (!renderHeader()) return;
      const el = $(ctx.root, 'content');
      if (!data) { ctx.ui.patch(el, `<p class="scr-muted">${esc(t('loading'))}</p>`); return; }
      const q = filter.trim().toLowerCase();
      const variants = data.variants || [];
      const copiesOf = s => variants.filter(v => v.script === s.id && (!q || s.id.toLowerCase().includes(q) || v.label.toLowerCase().includes(q)));
      const shown = data.scripts.filter(s => !q || s.id.toLowerCase().includes(q) || copiesOf(s).length);
      if (!data.scripts.length) { ctx.ui.patch(el, `<p class="scr-muted">${esc(t(data.folders.length ? 'noneInFolders' : 'noFolders', { folders: data.folders.join(', ') }))}</p>`); return; }
      if (!shown.length) { ctx.ui.patch(el, `<p class="scr-muted">${esc(t('noMatch'))}</p>`); return; }
      const groups = [...new Set(shown.map(s => s.folder))];
      ctx.ui.patch(el, groups.map(g => `
        <div class="scr-group">
          <div class="scr-group-title"><i data-icon="folder"></i> ${esc(g)}/ <span class="scr-count">${esc(fmt.number(shown.filter(s => s.folder === g).length))}</span></div>
          ${shown.filter(s => s.folder === g).map(s => row(s) + copiesOf(s).map(v => variantRow(v, s)).join('')).join('')}
        </div>`).join(''));
    }

    // ---- output nel pannello in basso ----
    // Pulsanti dello script mostrato nell'intestazione dell'output (Kelbo ≥ 2.49): riavvia e ferma
    // mentre gira, avvia (stessi argomenti o stessa copia) quando è finito o fermato
    let shown = null; // { procId, projectId, script, args, variant, running }
    function outputActions() {
      if (!output.actions) return;
      if (!shown) { output.actions([]); return; }
      const sh = shown;
      output.actions(sh.running ? [
        { icon: 'rotate-ccw', label: t('restart'), action: () => actions.restart(sh.procId) },
        { icon: 'square', label: t('stop'), cls: 'btn-disconnect', action: () => actions.stop(sh.procId) },
      ] : [{ icon: 'play', label: t('run'), cls: 'btn-script', action: () => startAgain(sh) }]);
    }
    async function startAgain(sh) {
      const body = sh.variant ? { variant: sh.variant } : { script: sh.script, args: sh.args };
      try {
        const r = await withVault(() => ctx.api.post(`/projects/${encodeURIComponent(sh.projectId)}/run`, body));
        if (!r) return;
        await refreshAll();
        stream(r.id);
      } catch (e) { toast(e.message, 'error'); }
    }
    // dopo l'aggiornamento della lista: lo script mostrato è ancora in esecuzione?
    function syncShown() {
      if (!shown) return;
      const running = !!processes.find(x => x.id === shown.procId)?.running;
      if (running !== shown.running) { shown.running = running; outputActions(); }
    }

    function stream(procId) {
      const pd = processes.find(x => x.id === procId);
      closeStream?.();
      following = { procId };
      const copy = pd?.variant && data?.variants?.find(v => v.id === pd.variant);
      output.open(pd ? `${pd.projectLabel} · ${copy ? `${copy.label} — ` : ''}${label(pd.script, pd.args)}` : t('output'));
      shown = pd ? { procId, projectId: pd.projectId, script: pd.script, args: pd.args || [], variant: pd.variant || null, running: !!pd.running } : null;
      outputActions();
      closeStream = ctx.api.events(`/processes/${encodeURIComponent(procId)}/stream`, ({ type, data: d }) => {
        if (type === 'exit') {
          if (shown?.procId === procId) { shown.running = false; outputActions(); }
          const text = d?.removed ? t('stream.removed') : d?.ended ? t('stream.ended', { code: String(d.exitCode) }) : `[exit ${d?.exitCode}]`;
          output.append(`\n${text}`, 'sys');
          closeStream?.(); closeStream = null;
          following = null;
          refreshAll();
        } else output.append(d, type === 'stderr' ? 'err' : 'out');
      }, () => output.append('\n' + t('stream.lost'), 'err'), { reconnect: true });
    }

    async function refreshAll() {
      await loadProcesses();
      syncShown();
      renderProjects();
      if (ctx.isActive()) renderContent();
    }

    async function choose(id) {
      activeProject = id;
      data = null;
      renderProjects(); renderContent();
      await loadScripts();
      if (activeProject === id) renderContent();
    }

    // Esegue fn; con il vault bloccato (prescript cifrati) chiede la master password e riprova
    async function withVault(fn) {
      try { return await fn(); }
      catch (e) {
        if (!ctx.vault.isVaultError(e)) throw e;
        if (await ctx.vault.ensure()) { const r = await fn(); await loadScripts(); renderContent(); return r; }
        return undefined;
      }
    }

    // Dialog di una copia: nome e argomenti (vuoti: lo script com'è, con un nome suo)
    let variantEdit = null; // { id?, script }
    function variantDialog({ id = null, script, label: name, args }) {
      variantEdit = { id, script };
      openModal(t(id ? 'variant.editTitle' : 'variant.newTitle', { script }), `
        <div class="form-row"><label>${esc(t('variant.label'))}</label>
          <input class="form-input" id="scr_var_label" maxlength="80" value="${esc(name)}"></div>
        <div class="form-row"><label>${esc(t('variant.args'))}</label>
          <input class="form-input scr-args-input" id="scr_var_args" value="${esc(argsText(args))}" placeholder="--env production"
                 onkeydown="if(event.key==='Enter')Ext.script.saveVariant()"></div>
        <p class="scr-muted">${esc(t('variant.hint'))}</p>`,
        `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(t('core.action.cancel'))}</button>
         <button class="btn btn-script" onclick="Ext.script.saveVariant()">${esc(t('core.action.save'))}</button>`);
      const el = document.getElementById('scr_var_label');
      el?.focus(); el?.select();
    }

    // ---- azioni (handler inline) ----
    const actions = {
      async open(projectId, procId) {
        ctx.open(ctx.code);
        if (projectId && projectId !== activeProject) await choose(projectId);
        if (procId) stream(procId);
      },
      select: id => choose(id),

      async run(script, args = []) {
        const p = project();
        if (!p) return;
        try {
          const r = await withVault(() => ctx.api.post(`/projects/${encodeURIComponent(p.id)}/run`, { script, args }));
          if (!r) return;
          await refreshAll();
          stream(r.id);
        } catch (e) { toast(e.message, 'error'); }
      },
      askArgs(script) {
        const key = `kelbo.script.args.${activeProject}.${script}`;
        let last = '';
        try { last = localStorage.getItem(key) || ''; } catch { /* solo per questa sessione */ }
        openModal(t('argsTitle', { script }), `
          <div class="form-row"><label>${esc(t('argsLabel'))}</label>
            <input class="form-input scr-args-input" id="scr_args" value="${esc(last)}" placeholder="--verbose 'two words'"
                   onkeydown="if(event.key==='Enter')Ext.script.runWithArgs(${js(script)})"></div>
          <p class="scr-muted">${esc(t('argsHint'))}</p>`,
          `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(t('core.action.cancel'))}</button>
           <button class="btn btn-script" onclick="Ext.script.runWithArgs(${js(script)})"><i data-icon="play"></i> ${esc(t('run'))}</button>`);
        document.getElementById('scr_args')?.focus();
      },
      runWithArgs(script) {
        const text = document.getElementById('scr_args')?.value || '';
        try { localStorage.setItem(`kelbo.script.args.${activeProject}.${script}`, text); } catch { /* niente */ }
        closeModal();
        return actions.run(script, splitArgs(text));
      },
      async stop(procId) {
        try {
          await ctx.api.del(`/processes/${encodeURIComponent(procId)}`);
          toast(t('toast.stopped'), 'success');
          await refreshAll();
        } catch (e) { toast(e.message, 'error'); }
      },
      async restart(procId) {
        try {
          if (!(await withVault(() => ctx.api.post(`/processes/${encodeURIComponent(procId)}/restart`)))) return;
          await refreshAll();
          stream(procId);
        } catch (e) { toast(e.message, 'error'); }
      },
      async dismiss(procId) {
        try {
          await ctx.api.del(`/processes/${encodeURIComponent(procId)}/dismiss`);
          await refreshAll();
        } catch (e) { toast(e.message, 'error'); }
      },
      logs: procId => stream(procId),

      // Copie: lo stesso script con un nome e argomenti propri (anche nessuno), salvate nella config
      async runVariant(id) {
        const p = project();
        if (!p) return;
        try {
          const r = await withVault(() => ctx.api.post(`/projects/${encodeURIComponent(p.id)}/run`, { variant: id }));
          if (!r) return;
          await refreshAll();
          stream(r.id);
        } catch (e) { toast(e.message, 'error'); }
      },
      // copia di uno script, o di una copia (from: i suoi argomenti come punto di partenza)
      duplicate(script, from = null) {
        const src = from ? data?.variants?.find(v => v.id === from) : null;
        const name = script.split('/').pop();
        variantDialog({ script, label: src ? t('variant.copyName', { name: src.label }) : t('variant.copyName', { name }), args: src ? src.args : [] });
      },
      editVariant(id) {
        const v = data?.variants?.find(x => x.id === id);
        if (v) variantDialog({ id: v.id, script: v.script, label: v.label, args: v.args });
      },
      async saveVariant() {
        const p = project();
        if (!p || !variantEdit) return;
        const label = document.getElementById('scr_var_label')?.value.trim() || '';
        const args = splitArgs(document.getElementById('scr_var_args')?.value || '');
        if (!label) { document.getElementById('scr_var_label')?.focus(); return; }
        const base = `/projects/${encodeURIComponent(p.id)}/variants`;
        try {
          if (variantEdit.id) await ctx.api.put(`${base}/${encodeURIComponent(variantEdit.id)}`, { label, args });
          else await ctx.api.post(base, { script: variantEdit.script, label, args });
          variantEdit = null;
          closeModal();
          toast(t('variant.saved'), 'success');
          await loadScripts(); renderContent();
        } catch (e) { toast(e.message, 'error'); }
      },
      async deleteVariant(id) {
        const p = project();
        const v = data?.variants?.find(x => x.id === id);
        if (!p || !v || !confirm(t('variant.confirmDelete', { name: v.label }))) return;
        try {
          await ctx.api.del(`/projects/${encodeURIComponent(p.id)}/variants/${encodeURIComponent(id)}`);
          toast(t('variant.deleted'), 'success');
          await loadScripts(); renderContent();
        } catch (e) { toast(e.message, 'error'); }
      },

      // Prescript: comando di shell prima dello script (script: id) o di tutti quelli del progetto
      async editPrescript(script = null) {
        if (!data) return;
        if (data.prescriptsLocked) { // cifrati: prima la master password
          if (!(await ctx.vault.ensure())) return;
          await loadScripts(); renderContent();
          if (!data || data.prescriptsLocked) return;
        }
        const current = script ? data.prescripts?.scripts?.[script] || '' : data.prescripts?.all || '';
        const fallback = script && !current && data.prescripts?.all;
        openModal(t(script ? 'prescript.titleScript' : 'prescript.titleProject', { script: script || '' }), `
          <div class="form-row"><label>${esc(t('prescript.label'))}</label>
            <textarea class="form-input scr-pre-input" id="scr_pre" rows="4" spellcheck="false" placeholder="source ~/.nvm/nvm.sh &amp;&amp; nvm use">${esc(current)}</textarea></div>
          <p class="scr-muted">${esc(t('prescript.hint'))}</p>
          ${fallback ? `<p class="scr-muted">${esc(t('prescript.inherited'))}<br><code>${esc(data.prescripts.all)}</code></p>` : ''}`,
          `${current ? `<button class="btn btn-ghost" onclick="Ext.script.savePrescript(${js(script)}, true)">${esc(t('prescript.remove'))}</button>` : ''}
           <button class="btn btn-ghost" onclick="UI.closeModal()">${esc(t('core.action.cancel'))}</button>
           <button class="btn btn-script" onclick="Ext.script.savePrescript(${js(script)})">${esc(t('core.action.save'))}</button>`);
        document.getElementById('scr_pre')?.focus();
      },
      async savePrescript(script, remove = false) {
        const p = project();
        if (!p) return;
        const command = remove ? '' : document.getElementById('scr_pre')?.value || '';
        try {
          const saved = await withVault(() => ctx.api.put(`/projects/${encodeURIComponent(p.id)}/prescripts`, { ...(script ? { script } : {}), command }));
          if (!saved) return;
          data.prescripts = saved;
          closeModal();
          toast(t(command.trim() ? 'prescript.saved' : 'prescript.removed'), 'success');
          renderContent();
        } catch (e) { toast(e.message, 'error'); }
      },
    };

    ctx.sidebar.addEventListener('click', e => {
      if (e.target.closest('[data-action="manage-projects"]')) ctx.projects.openPanel();
      if (e.target.closest('[data-action="reload"]')) this.refresh();
    });
    ctx.root.addEventListener('click', e => { if (e.target.closest('[data-action="project-prescript"]')) actions.editPrescript(null); });
    $(ctx.root, 'filter').addEventListener('input', e => { filter = e.target.value; renderContent(); });

    ctx.bus.on('core:projects-changed', async () => { await loadProjects(); renderProjects(); renderContent(); });
    ctx.expose(actions);
    await loadProjects();
    await loadProcesses();
    // al posto del polling, l'avviso del backend (Kelbo 2.59); con un Kelbo precedente ogni 5 s
    if (ctx.events) ctx.events.on('processes', () => refreshAll());
    else setInterval(refreshAll, POLL_MS);

    this.show = async () => {
      if (following && !closeStream) stream(following.procId);
      await loadProjects(); renderProjects();
      if (activeProject) await loadScripts();
      renderContent();
    };
    this.hide = () => { closeStream?.(); closeStream = null; };
    this.refresh = async () => { await loadProjects(); await loadScripts(); await refreshAll(); };
    // aperta da altre sezioni: { project } sceglie il progetto, { process } ne mostra l'output
    this.focus = async params => {
      if (params?.project && projects.some(p => p.id === params.project)) await choose(params.project);
      if (params?.process) { await loadProcesses(); if (processes.some(x => x.id === params.process)) stream(params.process); }
    };
    this.languageChanged = () => { renderProjects(); if (ctx.isActive()) renderContent(); };
  },
};
