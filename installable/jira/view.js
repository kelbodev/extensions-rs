// Jira: nella sidebar i progetti di Kelbo, nel pannello quello scelto. Senza siti si aggiunge un
// sito (indirizzo, email, token API cifrato con la master password); un progetto non configurato
// mostra le impostazioni; poi le issue (assegnate a me / non assegnate) e a destra quella aperta,
// con inizio lavoro (branch), transizioni, commenti e tempo lavorato. Sopra, i branch uniti nel
// principale (o tolti dal remoto) la cui issue non è ancora chiusa.

const EXT = 'Ext.jira';
const ACTIVE_KEY = 'kelbo.jira.project';
const TOKEN_URL = 'https://id.atlassian.com/manage-profile/security/api-tokens';

export default {
  async mount(ctx) {
    const { esc, js, toast, fmt } = ctx.ui;
    const { t } = ctx;
    const main = () => ctx.root.querySelector('[data-role="main"]');

    let projects = [], folders = [], sites = [];
    let active = (() => { try { return localStorage.getItem(ACTIVE_KEY) || null; } catch { return null; } })();
    let info = null;          // GET /projects/:id → { settings, git, defaultPattern }
    let scope = 'mine';
    let issues = null, issuesError = null;
    let finished = [];
    let open = null;          // issue aperta (GET .../issues/:key)
    let locked = false;
    let busy = false;

    const p = (...parts) => `/projects/${parts.map(encodeURIComponent).join('/')}`;
    const site = () => sites.find(s => s.id === info?.settings?.site);
    const browseUrl = key => (site() ? `${site().url}/browse/${encodeURIComponent(key)}` : null);
    const label = id => projects.find(x => x.id === id)?.label || id;
    const fail = e => { if (!e?.handled) toast(e.message, 'error'); };

    // Esegue fn; con il vault bloccato (o da creare) lo chiede e riprova
    async function withVault(fn) {
      try { return await fn(); } catch (e) {
        if (!ctx.vault.isVaultError(e)) throw e;
        if (await ctx.vault.ensure()) return fn();
        locked = true;
        throw Object.assign(new Error(t('locked.still')), { handled: true });
      }
    }

    // ---- caricamento ----

    async function load() {
      try { ({ projects, folders } = await ctx.projects.load()); } catch { projects = []; folders = []; }
      try { sites = (await ctx.api.get('/sites')).sites; } catch (e) { sites = []; fail(e); }
      if (!projects.some(x => x.id === active)) active = projects[0]?.id || null;
      renderSidebar();
      await loadProject();
    }

    async function loadProject() {
      info = null; issues = null; issuesError = null; finished = []; open = null; locked = false;
      if (!active) { render(); return; }
      try { info = await ctx.api.get(p(active)); } catch (e) { fail(e); }
      render();
      if (info?.settings) await Promise.all([loadIssues(), loadFinished()]);
    }

    async function loadIssues() {
      issues = null; issuesError = null; render();
      try {
        issues = (await withVault(() => ctx.api.get(`${p(active, 'issues')}?scope=${scope}`))).issues;
        locked = false;
      } catch (e) { issuesError = e.handled ? null : e.message; }
      render();
    }

    async function loadFinished() {
      try { finished = (await withVault(() => ctx.api.get(p(active, 'finished')))).branches; } catch { finished = []; }
      render();
    }

    async function openIssue(key) {
      open = { key, loading: true };
      render();
      try { open = await withVault(() => ctx.api.get(p(active, 'issues', key))); } catch (e) { fail(e); open = null; }
      render();
    }

    // ---- sidebar ----

    function renderSidebar() {
      const el = ctx.sidebar.querySelector('[data-role="projects"]');
      const item = x => `<button class="sb-item ${x.id === active ? 'active' : ''}" onclick="${EXT}.select(${js(x.id)})">
          <span class="sb-icon">${ctx.ui.icon('folder')}</span><span>${esc(x.label)}</span></button>`;
      ctx.ui.patch(el, projects.length ? ctx.projects.tree(folders, projects, item)
        : `<p class="jr-muted" style="padding:12px">${esc(t('sidebar.noProjects'))}</p>`);
    }

    // ---- pannello ----

    function render() {
      const el = main();
      if (!active) { el.innerHTML = `<div class="jr-center jr-muted">${esc(t('sidebar.noProjects'))}</div>`; return; }
      if (!sites.length) { el.innerHTML = head(false) + `<div class="jr-center"><p>${esc(t('sites.none'))}</p>${siteForm(null)}</div>`; return; }
      if (!info) { el.innerHTML = head(false) + `<p class="jr-empty">${esc(t('state.loading'))}</p>`; return; }
      if (!info.settings) { el.innerHTML = head(false) + `<div class="jr-center"><p>${esc(t('settings.intro'))}</p>${settingsForm()}</div>`; return; }
      el.innerHTML = head(true) + finishedHtml() + `<div class="jr-body"><div class="jr-list">${listHtml()}</div><div class="jr-detail">${detailHtml()}</div></div>`;
    }

    function head(configured) {
      const g = info?.git;
      const branch = g?.branch ? `<span class="jr-chip" title="${esc(t('git.current'))}">${ctx.ui.icon('git-branch')} <code>${esc(g.branch)}</code>${g.key ? ` · <a href="#" onclick="${EXT}.open(${js(g.key)});return false">${esc(g.key)}</a>` : ''}</span>` : '';
      return `<div class="jr-head"><h2 class="jr-title">${esc(label(active))}</h2>
        ${configured ? `<span class="jr-muted">${esc(site()?.url.replace('https://', '') || info.settings.site)} · ${esc(info.settings.key || t('settings.customJql'))}</span>` : ''}
        ${branch}
        <div class="jr-actions">${configured ? `<button class="btn btn-ghost btn-sm" onclick="${EXT}.settings()">${ctx.ui.icon('settings')} ${esc(t('settings.title'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.reload()">${ctx.ui.icon('refresh-cw')}</button>` : ''}</div></div>`;
    }

    function finishedHtml() {
      if (!finished.length) return '';
      const done = info.settings.doneTransition;
      return `<div class="jr-banner"><strong>${esc(t('finished.title'))}</strong>${finished.map(f => `<div class="jr-banner-row">
          <span class="jr-key">${esc(f.key)}</span><span>${esc(f.summary || '')}</span><span class="jr-status">${esc(f.status || '')}</span>
          <span class="jr-muted">${esc(t(f.reason === 'gone' ? 'finished.gone' : 'finished.merged', { branch: f.branch, main: info.settings.mainBranch }))}</span>
          <span class="jr-actions">${done ? `<button class="btn btn-primary btn-sm" onclick="${EXT}.finish(${js(f.key)})">${esc(t('finished.apply', { name: done }))}</button>` : `<span class="jr-muted">${esc(t('finished.noDone'))}</span>`}
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.ignore(${js(f.key)})">${esc(t('finished.ignore'))}</button></span></div>`).join('')}</div>`;
    }

    function listHtml() {
      const tab = (id, text) => `<button class="jr-tab ${scope === id ? 'active' : ''}" onclick="${EXT}.scope(${js(id)})">${esc(text)}</button>`;
      let body;
      if (locked) body = `<div class="jr-empty">${esc(t('locked.text'))}<br><br><button class="btn btn-primary btn-sm" onclick="${EXT}.unlock()">${ctx.ui.icon('lock-open')} ${esc(t('locked.unlock'))}</button></div>`;
      else if (issuesError) body = `<p class="jr-empty">${esc(issuesError)}</p>`;
      else if (!issues) body = `<p class="jr-empty">${esc(t('state.loading'))}</p>`;
      else if (!issues.length) body = `<p class="jr-empty">${esc(t(scope === 'mine' ? 'issues.noneMine' : 'issues.noneFree'))}</p>`;
      else body = `<ul class="jr-rows">${issues.map(i => `<li class="jr-row ${open?.key === i.key ? 'active' : ''}" onclick="${EXT}.open(${js(i.key)})">
          <span class="jr-key">${esc(i.key)}</span><span class="jr-summary" title="${esc(i.summary || '')}">${esc(i.summary || '')}</span>
          <span class="jr-status ${esc(i.category || '')}">${esc(i.status || '')}</span>
          <span class="jr-sub">${esc([i.type, i.priority, i.updated ? fmt.relative(i.updated) : null].filter(Boolean).join(' · '))}
          ${scope === 'unassigned' ? ` · <a href="#" onclick="event.stopPropagation();${EXT}.assign(${js(i.key)});return false">${esc(t('issue.assignMe'))}</a>` : ''}</span></li>`).join('')}</ul>`;
      return `<div class="jr-tabs">${tab('mine', t('issues.mine'))}${tab('unassigned', t('issues.unassigned'))}</div>${body}`;
    }

    function detailHtml() {
      if (!open) return `<p class="jr-empty">${esc(t('issue.pick'))}</p>`;
      if (open.loading) return `<p class="jr-empty">${esc(t('state.loading'))}</p>`;
      const i = open, g = i.git || {};
      const url = browseUrl(i.key);
      const onBranch = g.key === i.key;
      const start = g.repo ? `<div class="jr-section"><h3>${esc(t('start.title'))}</h3>
          ${onBranch ? `<p class="jr-muted">${esc(t('start.onBranch', { branch: g.branch }))}</p>` : `<div class="jr-inline">
            <input class="form-input" id="jr_branch" value="${esc(i.branchName)}" spellcheck="false" aria-label="${esc(t('start.branch'))}">
            <button class="btn btn-primary btn-sm" ${busy ? 'disabled' : ''} onclick="${EXT}.start(${js(i.key)})">${ctx.ui.icon('play')} ${esc(t('start.button'))}</button></div>
            <div class="jr-hint">${esc(t('start.hint', { transition: info.settings.startTransition || t('start.noTransition') }))}</div>`}</div>`
        : `<p class="jr-muted jr-section">${esc(t('git.notRepo'))}</p>`;
      const transitions = i.transitions?.length ? `<div class="jr-inline"><select class="form-input" id="jr_transition" aria-label="${esc(t('issue.transition'))}">
          ${i.transitions.map(x => `<option value="${esc(x.id)}">${esc(x.name === x.to || !x.to ? x.name : `${x.name} → ${x.to}`)}</option>`).join('')}</select>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.transition(${js(i.key)})">${esc(t('issue.apply'))}</button></div>` : '';
      const linkText = onBranch && (g.pullRequestUrl || g.branchUrl);
      return `<div class="jr-inline"><span class="jr-key">${esc(i.key)}</span><span class="jr-status ${esc(i.category || '')}">${esc(i.status || '')}</span>
          ${url ? `<a class="btn btn-ghost btn-sm" href="${esc(url)}" target="_blank" rel="noopener noreferrer">${ctx.ui.icon('external-link')} ${esc(t('issue.openJira'))}</a>` : ''}</div>
        <h2 class="jr-h2">${esc(i.summary || '')}</h2>
        <div class="jr-meta"><span>${esc(i.type || '')}</span>${i.priority ? `<span>${esc(i.priority)}</span>` : ''}
          <span>${esc(t('issue.assignee'))}: ${esc(i.assignee || t('issue.nobody'))}</span>${i.reporter ? `<span>${esc(t('issue.reporter'))}: ${esc(i.reporter)}</span>` : ''}
          ${(i.labels || []).map(l => `<span class="jr-chip">${esc(l)}</span>`).join('')}</div>
        <div class="jr-inline">${i.assigneeId && scope === 'mine' ? '' : `<button class="btn btn-ghost btn-sm" onclick="${EXT}.assign(${js(i.key)})">${ctx.ui.icon('user-check')} ${esc(t('issue.assignMe'))}</button>`}${transitions}</div>
        ${start}
        <div class="jr-section"><h3>${esc(t('issue.description'))}</h3>${i.description ? `<pre class="jr-text">${esc(i.description)}</pre>` : `<p class="jr-muted">${esc(t('issue.noDescription'))}</p>`}</div>
        <div class="jr-section"><h3>${esc(t('worklog.title'))}</h3><div class="jr-inline">
          <input class="form-input" id="jr_minutes" type="number" min="1" max="10080" step="1" placeholder="${esc(t('worklog.minutes'))}" aria-label="${esc(t('worklog.minutes'))}" style="max-width:120px">
          <input class="form-input" id="jr_worknote" placeholder="${esc(t('worklog.note'))}" aria-label="${esc(t('worklog.note'))}">
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.worklog(${js(i.key)})">${ctx.ui.icon('clock')} ${esc(t('worklog.add'))}</button></div></div>
        <div class="jr-section"><h3>${esc(t('comments.title', { count: i.comments.length }))}</h3>
          <textarea class="form-input" id="jr_comment" rows="3" placeholder="${esc(t('comments.placeholder'))}" aria-label="${esc(t('comments.placeholder'))}"></textarea>
          <div class="jr-inline" style="margin-top:6px"><button class="btn btn-primary btn-sm" onclick="${EXT}.comment(${js(i.key)})">${esc(t('comments.add'))}</button>
          ${linkText ? `<button class="btn btn-ghost btn-sm" onclick="${EXT}.insertLink()">${ctx.ui.icon('link')} ${esc(t(g.pullRequestUrl ? 'comments.insertPr' : 'comments.insertBranch'))}</button>` : ''}</div>
          ${i.comments.map(c => `<div class="jr-comment jr-section"><div class="jr-comment-head">${esc(c.author || '')} · ${esc(c.created ? fmt.relative(c.created) : '')}</div><pre class="jr-text">${esc(c.text)}</pre></div>`).join('')}</div>`;
    }

    // ---- moduli ----

    function siteForm(s) {
      return `<div class="jr-form" data-role="site-form">
        <div><label for="jr_site_url">${esc(t('sites.url'))}</label><input class="form-input" id="jr_site_url" value="${esc(s?.url || '')}" placeholder="https://acme.atlassian.net" spellcheck="false"></div>
        <div><label for="jr_site_email">${esc(t('sites.email'))}</label><input class="form-input" id="jr_site_email" value="${esc(s?.email || '')}" autocomplete="off" spellcheck="false"></div>
        <div><label for="jr_site_token">${esc(t(s ? 'sites.tokenKeep' : 'sites.token'))}</label><input class="form-input" id="jr_site_token" type="password" autocomplete="new-password" spellcheck="false">
          <div class="jr-hint">${esc(t('sites.tokenHint'))} <a href="${TOKEN_URL}" target="_blank" rel="noopener noreferrer">${esc(t('sites.tokenLink'))}</a></div></div>
        <div class="jr-inline"><button class="btn btn-primary btn-sm" onclick="${EXT}.saveSite(${s ? js(s.id) : 'null'})">${esc(t('sites.save'))}</button></div></div>`;
    }

    function settingsForm() {
      const s = info.settings || {};
      const opt = x => `<option value="${esc(x.id)}" ${x.id === s.site ? 'selected' : ''}>${esc(x.url.replace('https://', ''))}</option>`;
      const field = (id, key, value, hint, extra = '') => `<div><label for="${id}">${esc(t(key))}</label><input class="form-input" id="${id}" value="${esc(value ?? '')}" spellcheck="false" ${extra}>${hint ? `<div class="jr-hint">${esc(t(hint))}</div>` : ''}</div>`;
      return `<div class="jr-form" data-role="settings-form">
        <div><label for="jr_set_site">${esc(t('settings.site'))}</label><select class="form-input" id="jr_set_site">${sites.map(opt).join('')}</select></div>
        ${field('jr_set_key', 'settings.key', s.key, 'settings.keyHint', 'placeholder="ABC" style="text-transform:uppercase"')}
        <div><label for="jr_set_jql">${esc(t('settings.jql'))}</label><textarea class="form-input" id="jr_set_jql" rows="2" spellcheck="false">${esc(s.jql || '')}</textarea><div class="jr-hint">${esc(t('settings.jqlHint'))}</div></div>
        ${field('jr_set_pattern', 'settings.pattern', s.branchPattern || info.defaultPattern, 'settings.patternHint')}
        ${field('jr_set_main', 'settings.main', s.mainBranch || 'main', null)}
        ${field('jr_set_start', 'settings.start', s.startTransition, 'settings.transitionHint', `placeholder="${esc(t('settings.startExample'))}"`)}
        ${field('jr_set_done', 'settings.done', s.doneTransition, 'settings.transitionHint', `placeholder="${esc(t('settings.doneExample'))}"`)}
        <div class="jr-inline"><button class="btn btn-primary btn-sm" onclick="${EXT}.saveSettings()">${esc(t('settings.save'))}</button>
          ${info.settings ? `<button class="btn btn-ghost btn-sm" onclick="${EXT}.removeSettings()">${esc(t('settings.remove'))}</button>` : ''}</div></div>`;
    }

    function sitesModal() {
      const list = sites.map(s => `<div class="jr-site"><span class="jr-site-name">${esc(s.url.replace('https://', ''))}<br><span class="jr-muted">${esc(s.email)}</span></span>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.testSite(${js(s.id)})">${esc(t('sites.test'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.editSite(${js(s.id)})">${esc(t('sites.edit'))}</button>
          <button class="btn btn-ghost btn-sm" onclick="${EXT}.deleteSite(${js(s.id)})">${ctx.ui.icon('trash-2')}</button></div>`).join('');
      ctx.ui.openModal(t('sites.manage'), `<div class="jr-sites">${list || `<p class="jr-muted">${esc(t('sites.none'))}</p>`}</div><h3 class="jr-h2" data-role="site-form-title">${esc(t('sites.add'))}</h3><div data-role="site-form-slot">${siteForm(null)}</div>`,
        `<button class="btn btn-ghost" onclick="${EXT}.closeModal()">${esc(t('core.action.close'))}</button>`);
    }

    const val = id => document.getElementById(id)?.value ?? '';

    // ---- azioni ----

    const actions = {
      select(id) {
        active = id;
        try { localStorage.setItem(ACTIVE_KEY, id); } catch { /* storage pieno o vietato */ }
        renderSidebar();
        loadProject();
      },
      reload: () => loadProject(),
      scope(s) { scope = s; open = null; loadIssues(); },
      open: key => openIssue(key),
      async unlock() { if (await ctx.vault.ensure()) { locked = false; await Promise.all([loadIssues(), loadFinished()]); } },
      settings() { ctx.ui.openModal(t('settings.title'), settingsForm(), `<button class="btn btn-ghost" onclick="${EXT}.closeModal()">${esc(t('core.action.close'))}</button>`); },
      closeModal: () => ctx.ui.closeModal(),
      sites: () => sitesModal(),
      editSite(id) {
        const s = sites.find(x => x.id === id);
        const slot = document.querySelector('[data-role="site-form-slot"]');
        if (!s || !slot) return;
        document.querySelector('[data-role="site-form-title"]').textContent = t('sites.edit');
        slot.innerHTML = siteForm(s);
      },
      async saveSite(id) {
        const body = { url: val('jr_site_url'), email: val('jr_site_email'), token: val('jr_site_token') };
        try {
          await withVault(() => (id ? ctx.api.put(`/sites/${encodeURIComponent(id)}`, body) : ctx.api.post('/sites', body)));
          toast(t('sites.saved'), 'success');
          sites = (await ctx.api.get('/sites')).sites;
          if (document.querySelector('.jr-sites')) sitesModal(); else render();
          if (info?.settings) loadIssues();
        } catch (e) { fail(e); }
      },
      async testSite(id) {
        try { const me = await withVault(() => ctx.api.post(`/sites/${encodeURIComponent(id)}/test`, {})); toast(t('sites.testOk', { name: me.displayName || me.email || '' }), 'success'); } catch (e) { fail(e); }
      },
      async deleteSite(id) {
        if (!confirm(t('sites.confirmDelete', { site: sites.find(s => s.id === id)?.url || id }))) return;
        try { await ctx.api.del(`/sites/${encodeURIComponent(id)}`); sites = (await ctx.api.get('/sites')).sites; sitesModal(); render(); } catch (e) { fail(e); }
      },
      async saveSettings() {
        const body = { site: val('jr_set_site'), key: val('jr_set_key'), jql: val('jr_set_jql'), branchPattern: val('jr_set_pattern'), mainBranch: val('jr_set_main'), startTransition: val('jr_set_start'), doneTransition: val('jr_set_done') };
        try {
          await ctx.api.put(p(active), body);
          ctx.ui.closeModal();
          toast(t('settings.saved'), 'success');
          await loadProject();
        } catch (e) { fail(e); }
      },
      async removeSettings() {
        if (!confirm(t('settings.confirmRemove', { project: label(active) }))) return;
        try { await ctx.api.del(p(active)); ctx.ui.closeModal(); await loadProject(); } catch (e) { fail(e); }
      },
      async assign(key) {
        try { await withVault(() => ctx.api.post(p(active, 'issues', key, 'assign'), {})); toast(t('issue.assigned', { key }), 'success'); await loadIssues(); if (open?.key === key) await openIssue(key); } catch (e) { fail(e); }
      },
      async transition(key) {
        const id = val('jr_transition');
        try { await withVault(() => ctx.api.post(p(active, 'issues', key, 'transition'), { id })); await openIssue(key); loadIssues(); } catch (e) { fail(e); }
      },
      async start(key) {
        const branch = val('jr_branch').trim();
        busy = true; render();
        try {
          const r = await withVault(() => ctx.api.post(p(active, 'issues', key, 'start'), { branch }));
          toast(t(r.created ? 'start.created' : 'start.switched', { branch: r.branch }), 'success');
          if (r.transitionMissing) toast(t('start.transitionMissing', { name: info.settings.startTransition }), 'info');
        } catch (e) { fail(e); }
        busy = false;
        try { info = await ctx.api.get(p(active)); } catch { /* resta quello di prima */ }
        await openIssue(key);
        loadIssues();
      },
      async finish(key) {
        try { const r = await withVault(() => ctx.api.post(p(active, 'issues', key, 'finish'), {})); toast(t('finished.applied', { key, name: r.transition }), 'success'); await loadFinished(); loadIssues(); } catch (e) { fail(e); }
      },
      async ignore(key) {
        try { await ctx.api.post(p(active, 'issues', key, 'ignore'), {}); await loadFinished(); } catch (e) { fail(e); }
      },
      insertLink() {
        const g = open?.git || {};
        const el = document.getElementById('jr_comment');
        if (!el) return;
        const lines = [g.branchUrl ? t('comments.branchLine', { url: g.branchUrl }) : null, g.pullRequestUrl ? t('comments.prLine', { url: g.pullRequestUrl }) : null].filter(Boolean);
        el.value = (el.value ? `${el.value}\n` : '') + lines.join('\n');
        el.focus();
      },
      async comment(key) {
        const text = val('jr_comment');
        try { const r = await withVault(() => ctx.api.post(p(active, 'issues', key, 'comment'), { text })); open.comments = r.comments; render(); toast(t('comments.added'), 'success'); } catch (e) { fail(e); }
      },
      async worklog(key) {
        const minutes = Number(val('jr_minutes'));
        try { await withVault(() => ctx.api.post(p(active, 'issues', key, 'worklog'), { minutes, comment: val('jr_worknote') })); toast(t('worklog.added', { time: fmt.duration(minutes * 60) }), 'success'); render(); } catch (e) { fail(e); }
      },
    };
    ctx.expose(actions);

    ctx.sidebar.addEventListener('click', e => {
      const a = e.target.closest('[data-action]')?.dataset.action;
      if (a === 'reload') load();
      else if (a === 'sites') sitesModal();
    });
    ctx.bus.on('core:projects-changed', () => { ctx.projects.load().then(r => { ({ projects, folders } = r); renderSidebar(); }).catch(() => {}); });

    await load();

    this.refresh = load;
    this.show = () => { if (info?.settings) Promise.all([loadIssues(), loadFinished()]); };
    this.focus = params => { if (params?.project && params.project !== active) actions.select(params.project); };
    this.languageChanged = () => { renderSidebar(); render(); };
  },
};
