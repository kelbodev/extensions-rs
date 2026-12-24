// NPM: progetti nella sidebar, script con processi tracciati (log, porte, riavvio),
// dipendenze con versione installata e aggiornamenti, pill nell'header.
// Montato all'avvio (preload) per pill e badge dei processi in esecuzione.


export default {
  async mount(ctx) {
    const { esc, js, toast, openModal, closeModal, output, formatUptime, fmt } = ctx.ui;
    const { t } = ctx;
    const $ = (root, role) => root.querySelector(`[data-role="${role}"]`);

    let projects = [];
    let folders = [];
    let hidden = 0; // progetti senza Node.js, solo nel pannello 📁
    let processes = [];
    let activeProject = null;
    let tab = 'scripts';
    let closeStream = null;
    let projectTunnels = { id: null, tunnels: [] }; // tunnel collegati al progetto aperto
    let shownScripts = { projectId: null, scripts: {} }; // script del progetto mostrato (per gli add-on)

    const project = () => projects.find(p => p.id === activeProject) || null;
    const running = id => processes.filter(pr => pr.projectId === id && pr.running).length;
    const scriptLabel = script => script === 'install' ? 'npm install' : script.startsWith('update ') ? `npm ${script}` : `npm run ${script}`;

    // ---- dati ----
    async function loadProjects() {
      try { ({ projects, folders, hidden } = await ctx.projects.load()); } catch { projects = []; folders = []; hidden = 0; }
    }

    async function loadProcesses() {
      try { processes = await ctx.api.get('/processes'); } catch { return; }
      renderPills();
      const n = processes.filter(p => p.running).length;
      ctx.setBadge(n ? { icon: 'play', text: `${projects.length} · ${n}` } : projects.length);
    }

    // ---- header ----
    function renderPills() {
      ctx.setPills(processes.filter(p => p.running).map(p => {
        const ports = (p.ports || []).map(x => `:${x}`).join(' ');
        return `<span class="pill pill-npm" onclick="Ext.npm.open(${js(p.projectId)})"
                      title="${esc(p.projectLabel)} — ${esc(scriptLabel(p.script))}${ports ? ` (${esc(ports)})` : ''}">
          <span class="pill-dot"></span>
          ${esc(p.projectLabel)}<span class="pill-sub"> ${esc(p.script)}</span>
          ${ports ? `<span class="pill-sub">${esc(ports)}</span>` : ''}
          <span class="pill-close" onclick="event.stopPropagation();Ext.npm.stop(${js(p.id)})"><i data-icon="x"></i></span>
        </span>`;
      }).join(''));
    }

    // ---- sidebar ----
    function renderProjects() {
      const el = $(ctx.sidebar, 'projects');
      if (!projects.length) {
        ctx.ui.patch(el, `<p class="npm-muted npm-pad">${esc(t('sidebar.none'))}<br><br><button class="btn btn-npm btn-sm" onclick="Projects.openPanel()">${ctx.ui.icon('folder-git-2')} ${esc(t('sidebar.add'))}</button></p>${ctx.projects.hiddenNote(hidden)}`);
        return;
      }
      ctx.ui.patch(el, ctx.projects.tree(folders, projects, p => {
        const n = running(p.id);
        return `<div class="sb-proj ${activeProject === p.id ? 'active' : ''}" onclick="Ext.npm.select(${js(p.id)})">
          <span class="sb-proj-icon ${n ? 'running' : ''}">${ctx.ui.icon(n ? 'circle-play' : 'package')}</span>
          <div class="sb-proj-info">
            <div class="sb-proj-label">${esc(p.label)}${n ? ` <span class="npm-run-count">${ctx.ui.icon('play')}${fmt.number(n)}</span>` : ''}</div>
            <div class="sb-proj-path">${esc(p.path)}</div>
          </div>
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
      const n = running(p.id);
      $(ctx.root, 'running').innerHTML = n ? `${ctx.ui.icon('play')} ${esc(t('running', { count: n }))}` : '';
      for (const b of ctx.root.querySelectorAll('.npm-tab')) b.classList.toggle('active', b.dataset.tab === tab);
      renderTunnelsButton(p);
      // workspace Angular con l'estensione angular-cli: un clic apre i suoi generatori
      $(ctx.root, 'angular').hidden = !(ctx.hasExtension('angular-cli') && (p.traitsActive || []).includes('angular'));
      return true;
    }

    // ---- tunnel SSH collegati al progetto: partono prima di ogni suo script ----
    async function renderTunnelsButton(p) {
      const btn = $(ctx.root, 'tunnels');
      btn.hidden = !ctx.hasExtension('tunnels');
      if (btn.hidden) return;
      if (projectTunnels.id !== p.id) {
        projectTunnels = { id: p.id, tunnels: [] };
        try { projectTunnels.tunnels = (await ctx.api.get(`/projects/${encodeURIComponent(p.id)}/tunnels`)).tunnels; } catch { /* nessuno */ }
        if (project() !== p) return;
      }
      const n = projectTunnels.tunnels.length;
      btn.classList.toggle('linked', n > 0);
      btn.innerHTML = `${ctx.ui.icon('cable')} ${esc(n ? t('tunnels.linked', { count: n }) : t('tunnels.button'))}`;
    }

    async function tunnelsDialog() {
      const p = project();
      if (!p) return;
      let state;
      try { state = await ctx.apiFor('tunnels').get('/state'); } catch (e) { toast(e.message, 'error'); return; }
      const chosen = new Set(projectTunnels.id === p.id ? projectTunnels.tunnels : []);
      const grouped = new Set(state.groups.flatMap(g => g.servers.map(s => s.key)));
      // testo cercato: nome, chiave, porta, destinazione, alias ssh e gruppo
      const haystack = (s, group) => [s.label, s.key, s.port, s.remote, s.alias, group].filter(Boolean).join(' ').toLowerCase();
      const row = (s, group = '') => `<label class="npm-tn-row" data-search="${esc(haystack(s, group))}"><input type="checkbox" name="npm_tn" value="${esc(s.key)}" ${chosen.has(s.key) ? 'checked' : ''} onchange="Ext.npm.countTunnels()">
        <span>${esc(s.label || s.key)}</span><span class="npm-tn-meta">:${esc(s.port)} → ${esc(s.remote || '')} · ${esc(s.alias || '')}</span></label>`;
      const others = state.servers.filter(s => !grouped.has(s.key));
      const body = state.servers.length
        ? `<input type="search" class="npm-tn-search" placeholder="${esc(t('tunnels.search'))}" oninput="Ext.npm.filterTunnels(this.value)">
           <div class="npm-tn-list">
             ${state.groups.filter(g => g.servers.length).map(g => `<div class="npm-tn-section"><div class="npm-tn-group">${esc(g.label)}</div>${g.servers.map(s => row(s, g.label)).join('')}</div>`).join('')}
             ${others.length ? `<div class="npm-tn-section"><div class="npm-tn-group">${esc(t('tunnels.ungrouped'))}</div>${others.map(s => row(s)).join('')}</div>` : ''}
             <p class="npm-muted npm-tn-nomatch" hidden>${esc(t('tunnels.noMatch'))}</p>
           </div>
           <div class="npm-muted npm-tn-count"></div>`
        : `<p class="npm-muted">${esc(t('tunnels.none'))}</p>`;
      openModal(t('tunnels.title', { project: p.label }), `<p class="npm-muted">${esc(t('tunnels.intro'))}</p>${body}`,
        `<button class="btn btn-ghost" onclick="UI.closeModal()">${esc(t('core.action.cancel'))}</button>
         ${state.servers.length ? `<button class="btn btn-npm" onclick="Ext.npm.saveTunnels()">${esc(t('core.action.save'))}</button>` : ''}`);
      countTunnels();
      setTimeout(() => document.querySelector('.npm-tn-search')?.focus(), 50);
    }

    // ricerca: righe e gruppi senza corrispondenze nascosti (le scelte nascoste restano)
    function filterTunnels(text) {
      const words = String(text || '').toLowerCase().split(/\s+/).filter(Boolean);
      let shown = 0;
      for (const section of document.querySelectorAll('.npm-tn-section')) {
        let any = false;
        for (const r of section.querySelectorAll('.npm-tn-row')) {
          const ok = words.every(w => r.dataset.search.includes(w));
          r.hidden = !ok;
          if (ok) { any = true; shown++; }
        }
        section.hidden = !any;
      }
      const none = document.querySelector('.npm-tn-nomatch');
      if (none) none.hidden = shown > 0;
    }
    // quanti scelti (lo stesso tunnel in più gruppi conta una volta)
    function countTunnels() {
      const el = document.querySelector('.npm-tn-count');
      if (el) el.textContent = t('tunnels.selected', { count: new Set([...document.querySelectorAll('input[name="npm_tn"]:checked')].map(i => i.value)).size });
    }

    async function saveTunnels() {
      const p = project();
      if (!p) return;
      // stesso tunnel in più gruppi: una volta sola
      const keys = [...new Set([...document.querySelectorAll('input[name="npm_tn"]:checked')].map(i => i.value))];
      try {
        projectTunnels = { id: p.id, tunnels: (await ctx.api.put(`/projects/${encodeURIComponent(p.id)}/tunnels`, { tunnels: keys })).tunnels };
        closeModal();
        toast(t('tunnels.saved'), 'success');
        renderTunnelsButton(p);
      } catch (e) { toast(e.message, 'error'); }
    }

    async function renderTab() {
      if (!renderHeader()) return;
      if (tab === 'scripts') await renderScripts();
      else await renderPackages();
    }

    async function packageOf(p) {
      try { return await ctx.api.get(`/projects/${encodeURIComponent(p.id)}/package`); }
      catch { return { scripts: {}, dependencies: {}, devDependencies: {} }; }
    }

    async function renderScripts() {
      const p = project();
      const content = $(ctx.root, 'tab-content');
      const pkg = await packageOf(p);
      if (project() !== p || tab !== 'scripts') return; // selezione cambiata nel frattempo
      const procs = processes.filter(pr => pr.projectId === p.id);
      const pm2 = ctx.hasExtension('pm2');

      const row = (name, cmd) => {
        const proc = procs.find(pr => pr.script === name);
        const isRunning = proc?.running;
        return `<div class="script-row ${isRunning ? 'running' : ''}">
          ${isRunning ? `<span class="proc-dot" title="${esc(t('script.running', { pid: String(proc.pid) }))}"></span>`
            : proc ? `<span class="proc-dot dead" title="${esc(t('script.exited', { code: String(proc.exitCode) }))}"></span>` : ''}
          <span class="script-name">${esc(name)}</span>
          <span class="script-cmd">${esc(cmd || 'npm ' + name)}</span>
          ${isRunning ? `<span class="proc-uptime" data-uptime="${esc(proc.startedAt)}">${formatUptime(proc.startedAt)}</span>` : ''}
          ${(isRunning ? proc.ports || [] : []).map(port => `<span class="proc-port" title="${esc(t('script.portInUse'))}">:${esc(port)}</span>`).join('')}
          <div class="script-actions">
            ${proc ? `
              <button class="btn btn-ghost btn-sm" onclick="Ext.npm.logs(${js(proc.id)},${js(scriptLabel(name))})" title="${esc(t('script.logs'))}"><i data-icon="scroll-text"></i></button>
              ${isRunning ? `
                <button class="btn btn-ghost btn-sm" onclick="Ext.npm.restart(${js(proc.id)})" title="${esc(t('script.restart'))}"><i data-icon="rotate-ccw"></i></button>
                <button class="btn btn-disconnect btn-sm" onclick="Ext.npm.stop(${js(proc.id)})" title="${esc(t('script.stop'))}"><i data-icon="square"></i></button>
              ` : `
                <button class="btn btn-npm btn-sm" onclick="Ext.npm.run(${js(p.id)},${js(name)})">${ctx.ui.icon('play')} ${esc(t('script.rerun'))}</button>
                <button class="btn btn-ghost btn-sm" onclick="Ext.npm.dismiss(${js(proc.id)})" title="${esc(t('script.dismiss'))}"><i data-icon="x"></i></button>
              `}
            ` : `<button class="btn btn-npm btn-sm" onclick="Ext.npm.run(${js(p.id)},${js(name)})">${ctx.ui.icon('play')} ${esc(t('script.run'))}</button>`}
            ${pm2 && name !== 'install' ? `<button class="btn btn-ghost btn-sm" onclick="Ext.npm.pm2(${js(p.id)},${js(name)})" title="${esc(t('script.pm2'))}">PM2</button>` : ''}
            ${addonButtons(p, name)}
          </div>
        </div>`;
      };

      const scripts = Object.entries(pkg.scripts || {});
      shownScripts = { projectId: p.id, scripts: { install: 'npm install', ...pkg.scripts } };
      ctx.ui.patch(content, `<div class="scripts-grid">
        ${row('install', 'npm install')}
        ${scripts.map(([name, cmd]) => row(name, cmd)).join('')}
        ${scripts.length ? '' : `<p class="npm-muted">${esc(t('script.none'))}</p>`}
      </div>`);
    }

    async function renderPackages() {
      const p = project();
      const content = $(ctx.root, 'tab-content');
      content.innerHTML = `<div class="npm-muted">${esc(t('packages.loading'))}</div>`;
      const pkg = await packageOf(p);
      if (project() !== p || tab !== 'packages') return;
      const deps = Object.entries(pkg.dependencies || {});
      const devDeps = Object.entries(pkg.devDependencies || {});

      const table = (list, title) => !list.length ? '' : `
        <div class="pkg-section">
          <div class="pkg-section-title">${title} <span class="pkg-count">${fmt.number(list.length)}</span></div>
          <table class="data-table">
            <thead><tr><th>${esc(t('packages.package'))}</th><th>${esc(t('packages.configVersion'))}</th><th>${esc(t('packages.installed'))}</th><th></th></tr></thead>
            <tbody>${list.map(([name, ver]) => `<tr>
              <td class="pkg-name">${esc(name)}</td>
              <td class="pkg-dim">${esc(ver)}</td>
              <td class="pkg-installed" data-pkg="${esc(name)}"><span class="pkg-dim">—</span></td>
              <td><button class="btn btn-ghost btn-sm" onclick="Ext.npm.update(${js(p.id)},${js(name)})" title="${esc(t('packages.update'))}">${ctx.ui.icon('arrow-up')} update</button></td>
            </tr>`).join('')}</tbody>
          </table>
        </div>`;

      ctx.ui.patch(content, `
        <div class="pkg-toolbar">
          <button class="btn btn-npm btn-sm" onclick="Ext.npm.run(${js(p.id)},'install')">${ctx.ui.icon('download')} npm install</button>
          <button class="btn btn-ghost btn-sm" onclick="Ext.npm.outdated(${js(p.id)})">${ctx.ui.icon('search-check')} ${esc(t('packages.checkUpdates'))}</button>
          <span class="pkg-dim" data-role="outdated-status"></span>
        </div>
        ${table(deps, 'dependencies')}
        ${table(devDeps, 'devDependencies')}
        ${deps.length || devDeps.length ? '' : `<p class="npm-muted">${esc(t('packages.none'))}</p>`}`);

      const names = [...deps, ...devDeps].map(([n]) => n);
      if (!names.length) return;
      try {
        const versions = await ctx.api.post(`/projects/${encodeURIComponent(p.id)}/installed-versions`, { packages: names });
        for (const [name, ver] of Object.entries(versions)) {
          const cell = installedCell(name);
          if (cell) cell.innerHTML = ver ? `<span class="pkg-ok">${esc(ver)}</span>` : `<span class="pkg-dim">${esc(t('packages.notInstalled'))}</span>`;
        }
      } catch {}
    }

    const installedCell = name => [...ctx.root.querySelectorAll('[data-pkg]')].find(el => el.dataset.pkg === name);

    // ---- log in streaming nel cassetto di output ----
    // following: processo mostrato nel cassetto; resta anche a sezione nascosta, così al
    // ritorno lo stream riparte (con lo storico) invece di restare fermo
    let following = null;
    // Script mostrato nel cassetto: i suoi pulsanti (ferma e riavvia mentre gira, avvia quando è
    // finito) stanno nell'intestazione dell'output
    let shown = null; // { procId, projectId, script, running }
    function outputActions() {
      if (!shown) return output.actions?.([]);
      const { procId, projectId, script, running } = shown;
      output.actions?.(running ? [
        { icon: 'rotate-ccw', label: t('script.restart'), action: () => actions.restart(procId) },
        { icon: 'square', label: t('script.stop'), cls: 'btn-disconnect', action: () => actions.stop(procId) },
      ] : projectId && script && !script.startsWith('update ') // npm update <pacchetto>: non è uno script da riavviare
        ? [{ icon: 'play', label: t('output.start'), cls: 'btn-npm', action: () => actions.run(projectId, script) }] : []);
    }
    // stato dello script mostrato dopo un aggiornamento della lista dei processi
    function syncShown() {
      if (!shown) return;
      const pd = processes.find(x => x.id === shown.procId);
      const running = !!pd?.running;
      if (running !== shown.running) { shown.running = running; outputActions(); }
    }
    function stream(procId, title) {
      closeStream?.();
      following = { procId, title };
      const pd = processes.find(x => x.id === procId);
      // il progetto dell'output: i percorsi relativi (src/app.ts:12:5) si aprono nel suo
      output.open(title, { project: pd?.projectId });
      shown = { procId, projectId: pd?.projectId, script: pd?.script, running: pd ? !!pd.running : true };
      outputActions();
      closeStream = ctx.api.events(`/processes/${encodeURIComponent(procId)}/stream`, ({ type, data }) => {
        if (type === 'exit') {
          const text = data?.removed ? t('stream.removed') : data?.ended ? t('stream.ended', { code: String(data.exitCode) }) : `[exit ${data?.exitCode}]`;
          output.append(`\n${text}`, 'sys');
          closeStream?.(); closeStream = null;
          following = null; // processo finito: l'output resta com'è
          if (shown?.procId === procId) { shown.running = false; outputActions(); }
        }
        else output.append(data, type === 'stderr' ? 'err' : 'out');
      }, () => output.append('\n' + t('stream.lost'), 'err'), { reconnect: true });
    }

    async function refreshAll() {
      await loadProcesses();
      syncShown();
      renderProjects();
      if (ctx.isActive() && tab === 'scripts' && project()) await renderTab();
      else if (ctx.isActive()) renderHeader();
    }

    // ---- azioni (handler inline) ----
    const actions = {
      open(projectId) {
        if (projectId) { activeProject = projectId; tab = 'scripts'; }
        ctx.open(ctx.code);
        renderProjects(); renderTab();
      },
      select(id) { activeProject = id; renderProjects(); renderTab(); },
      tunnels: tunnelsDialog,
      angular: () => ctx.open('angular-cli', { project: activeProject }),
      saveTunnels,
      filterTunnels,
      countTunnels,

      // pulsante di un add-on sulla riga di uno script
      addonAction(index, projectId, script) {
        const a = scriptActions[index];
        const p = projects.find(x => x.id === projectId);
        if (!a || !p) return;
        safeAddon(() => Promise.resolve(a.run(scriptTarget(p, script))).catch(e => { console.error('[npm add-on]', e); toast(t('addons.failed', { error: e.message }), 'error'); }));
      },

      async run(projectId, script) {
        try {
          const r = await ctx.api.post(`/projects/${encodeURIComponent(projectId)}/run`, { script });
          toast(t('toast.started', { script: scriptLabel(script) }), 'success');
          await refreshAll();
          stream(r.id, scriptLabel(script));
        } catch (e) { toast(e.message, 'error'); }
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
          await ctx.api.post(`/processes/${encodeURIComponent(procId)}/restart`);
          toast(t('toast.restarted'), 'success');
          await refreshAll();
          const pd = processes.find(x => x.id === procId);
          if (pd) stream(procId, scriptLabel(pd.script));
        } catch (e) { toast(e.message, 'error'); }
      },
      async dismiss(procId) {
        try {
          await ctx.api.del(`/processes/${encodeURIComponent(procId)}/dismiss`);
          await refreshAll();
        } catch (e) { toast(e.message, 'error'); }
      },
      logs: (procId, title) => stream(procId, title),

      async update(projectId, name) {
        try {
          toast(t('toast.updating', { name }));
          const r = await ctx.api.post(`/projects/${encodeURIComponent(projectId)}/update`, { package: name });
          await loadProcesses();
          stream(r.id, `npm update ${name}`);
        } catch (e) { toast(e.message, 'error'); }
      },
      async outdated(projectId) {
        const status = $(ctx.root, 'outdated-status');
        if (status) status.textContent = t('packages.checking');
        try {
          const data = Object.entries(await ctx.api.get(`/projects/${encodeURIComponent(projectId)}/outdated`));
          if (status) status.textContent = data.length ? t('packages.available', { count: data.length }) : t('packages.upToDate');
          for (const [name, info] of data) {
            const cell = installedCell(name);
            if (cell) cell.innerHTML = `<span class="pkg-warn">${esc(info.current)}</span> → <span class="pkg-ok">${esc(info.latest)}</span>`;
          }
        } catch (e) { if (status) status.textContent = t('packages.error', { error: e.message }); }
      },

      // Avvio dello script sotto PM2 tramite l'estensione pm2
      async pm2(projectId, script) {
        try {
          await ctx.apiFor('pm2').post('/action', { action: 'start', projectId, script });
          toast(t('toast.pm2Started', { script }), 'success');
        } catch (e) { toast(t('toast.pm2Error', { error: e.message }), 'error'); }
      },

    };

    ctx.sidebar.addEventListener('click', e => {
      if (e.target.closest('[data-action="manage-projects"]')) ctx.projects.openPanel();
    });
    ctx.root.addEventListener('click', e => {
      const next = e.target.closest('.npm-tab')?.dataset.tab;
      if (next && next !== tab) { tab = next; renderTab(); }
    });

    // ---- add-on (docs: ADDONS.md): pulsanti sulla riga di uno script (punto script-actions) ----
    const scriptActions = [];
    const safeAddon = (fn, fallback) => { try { return fn(); } catch (e) { console.error('[npm add-on]', e); toast(t('addons.failed', { error: e.message }), 'error'); return fallback; } };
    // quello che un add-on sa di uno script: progetto, nome, comando da lanciare, definizione in package.json
    function scriptTarget(p, script) {
      return {
        projectId: p.id, project: p.label, path: p.path, script,
        command: scriptLabel(script),
        definition: shownScripts.projectId === p.id ? shownScripts.scripts[script] ?? null : null,
        running: processes.some(pr => pr.projectId === p.id && pr.script === script && pr.running),
        // come "Esegui" prima dello script: avvia i tunnel collegati al progetto → { log, failed }
        prepare: () => ctx.api.post(`/projects/${encodeURIComponent(p.id)}/prepare`, {}),
      };
    }
    function addonButtons(p, script) {
      const target = scriptTarget(p, script);
      return scriptActions.map((a, i) => {
        if (a.when && !safeAddon(() => a.when(target), false)) return '';
        const label = typeof a.label === 'function' ? safeAddon(() => a.label(target), '') : a.label;
        const title = typeof a.title === 'function' ? safeAddon(() => a.title(target), '') : a.title;
        return `<button class="btn btn-ghost btn-sm npm-addon-btn" onclick="Ext.npm.addonAction(${i},${js(p.id)},${js(script)})" title="${esc(title || label || '')}">${ctx.ui.icon(a.icon || 'puzzle')}${label ? ` ${esc(label)}` : ''}</button>`;
      }).join('');
    }
    const hostApi = {
      version: ctx.meta.version,
      // action: { icon?, label (testo o target → testo), title?, run(target), when?(target) }
      addScriptAction(action) {
        if (typeof action?.run !== 'function') throw new Error('npm: addScriptAction needs run(target)');
        scriptActions.push(action);
        if (ctx.isActive?.()) renderTab();
      },
    };

    ctx.bus.on('core:projects-changed', async () => { await loadProjects(); renderProjects(); });
    ctx.expose(actions);
    await ctx.addons?.activate(hostApi);
    await loadProjects();
    await loadProcesses();
    ctx.events.on('processes', () => refreshAll()); // al posto del polling: avviso del backend

    this.show = async () => {
      if (following && !closeStream) stream(following.procId, following.title);
      await loadProjects(); renderProjects(); renderTab();
    };
    this.hide = () => { closeStream?.(); closeStream = null; }; // following resta: si riprende in show
    this.refresh = async () => { await loadProjects(); await refreshAll(); };
    // aperta da un widget o dalla dashboard: { project } sceglie il progetto, { process } ne mostra l'output
    this.focus = async params => {
      if (params?.project && projects.some(p => p.id === params.project)) { activeProject = params.project; tab = 'scripts'; renderProjects(); renderTab(); }
      if (params?.process) {
        await loadProcesses();
        const pd = processes.find(x => x.id === params.process);
        if (pd) stream(pd.id, scriptLabel(pd.script));
      }
    };
    this.languageChanged = () => { renderProjects(); if (ctx.isActive()) renderTab(); };
  },
};
