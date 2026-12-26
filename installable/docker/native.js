// Interfaccia nativa (ui.json): le viste mettono insieme container, file compose dei progetti
// e progetti compose della macchina nella forma dei componenti; i comandi compose restano job,
// con l'output letto dalla finestra mentre è aperta. Il YAML si modifica come testo e si salva
// con il controllo del file cambiato sul disco.
const fs = require('fs');
const path = require('path');

const STATE_TONE = { running: 'success', paused: 'warning', restarting: 'warning', exited: 'neutral', created: 'neutral', dead: 'danger', removing: 'warning' };
const HEALTH_TONE = { healthy: 'success', starting: 'warning', unhealthy: 'danger' };
const LEVEL_TONE = { error: 'danger', warning: 'warning', info: 'accent' };
const LOG_TAIL = 400;
const LOG_MAX = 400 * 1024;

module.exports = function nativeHandlers(ctx, x) {
  // Testi del catalogo nella lingua della finestra ({nome}, forme plurali { one, other })
  const catalogs = {};
  const catalog = lang => (catalogs[lang] ||= (() => {
    try { return JSON.parse(fs.readFileSync(path.join(__dirname, 'i18n', `${lang}.json`), 'utf8')); } catch { return null; }
  })());
  const trOf = lang => (key, params = {}) => {
    let v = (catalog(/^[a-z]{2}$/.test(lang) ? lang : 'it') || {})[key] ?? catalog('it')[key] ?? key;
    if (v && typeof v === 'object') v = v[new Intl.PluralRules(lang).select(Number(params.count) || 0)] ?? v.other ?? '';
    return String(v).replace(/\{(\w+)\}/g, (m, k) => (params[k] != null ? String(params[k]) : m));
  };
  const { d, dk, cp, templates } = x;
  const portsText = c => c.ports.map(p => `${p.hostIp && !['0.0.0.0', '::'].includes(p.hostIp) ? `${p.hostIp}:` : ''}${p.hostPort}→${p.container}`).join(', ');
  const stateKey = c => (STATE_TONE[c.state] || c.state === 'exited' ? `state.${c.state}` : 'state.unknown');
  const containerRow = (c, T) => ({
    id: c.id, name: c.name, image: c.image, ports: portsText(c), running: c.state === 'running', paused: c.state === 'paused',
    stopped: !['running', 'paused', 'restarting'].includes(c.state),
    state: T(stateKey(c), { code: c.exitCode ?? '' }), tone: STATE_TONE[c.state] || 'neutral',
    health: c.health ? T(`health.${c.health}`) : null, healthTone: HEALTH_TONE[c.health] || 'neutral',
    group: c.compose ? `${c.compose.project}` : '', service: c.compose?.service || '', forward: c.forward,
  });
  const errorOf = e => (e.code ? { code: e.code, params: e.params || {} } : { code: 'docker.docker_failed', params: { output: String(e.message || '') } });

  async function containersOrError() {
    try { return { list: await d.containers() }; } catch (e) { return { error: x.toApi(e) }; }
  }

  // Sidebar e vista: container, file dei progetti, progetti compose senza file tra quelli di Kelbo
  async function view(req, res) {
    const q = req.query || {};
    const T = trOf(q.lang);
    const { list, error } = await containersOrError();
    const files = x.files();
    let projects = [];
    if (!error) { try { projects = await d.composeProjects(); } catch { /* compose v2 assente */ } }
    const fileSet = new Set(files.map(f => f.path));
    const others = projects.filter(p => !p.configFiles.some(c => fileSet.has(c)));
    const running = (list || []).filter(c => c.state === 'running' && !c.forward).length;
    const out = {
      daemon: !error, error: error ? errorOf(error) : null,
      count: T('compose.running', { up: running, total: (list || []).filter(c => !c.forward).length }),
      files: files.map(f => ({ key: `${f.projectId}|${f.file}`, project: f.projectId, file: f.file, label: f.projectLabel, active: q.view === 'file' && q.project === f.projectId && q.file === f.file,
        up: (list || []).filter(c => c.state === 'running' && c.compose?.configFiles.includes(f.path)).length })),
      others: others.map(p => ({ name: p.name, status: p.status, active: q.view === 'project' && q.name === p.name })),
      noFiles: !files.length, hasOthers: others.length > 0, containersActive: !q.view || q.view === 'containers',
      projects: ctx.projects.list().map(p => ({ value: p.id, label: p.label })),
    };
    const filter = String(q.filter || '').toLowerCase();
    const shown = (list || []).filter(c => (q.stopped === 'true' || ['running', 'paused', 'restarting'].includes(c.state)) && (q.forwards === 'true' || !c.forward))
      .filter(c => !filter || [c.name, c.image, c.compose?.project, c.compose?.service].some(v => String(v || '').toLowerCase().includes(filter)));
    out.containers = shown.sort((a, b) => (a.compose?.project || '~').localeCompare(b.compose?.project || '~') || a.name.localeCompare(b.name)).map(c => containerRow(c, T));
    out.noContainers = !error && !out.containers.length;
    if (q.view === 'project' && q.name) {
      const own = (list || []).filter(c => c.compose?.project === q.name);
      out.project = { name: q.name, rows: own.map(c => containerRow(c, T)), files: projects.find(p => p.name === q.name)?.configFiles.length > 0 };
    }
    res.json(out);
  }

  // Un file compose: servizi con lo stato dei loro container, problemi con le correzioni, variabili
  async function file(req, res) {
    const q = req.query || {};
    const T = trOf(q.lang);
    const f = x.fileOf(q.project, q.file);
    const text = x.readFile(f);
    if (text == null) throw ctx.error(404, 'file_not_found', { file: f.rel });
    const a = await x.analyzeText(f, text);
    const services = a.model.services.map(s => {
      const run = a.running[s.name] || [];
      const c = run[0];
      return {
        name: s.name, image: s.image || (s.build ? `build: ${typeof s.build === 'string' ? s.build : s.build.context || '.'}` : ''),
        ports: s.ports.map(p => `${p.hostIp ? `${p.hostIp}:` : ''}${p.published ?? ''}${p.published != null ? '→' : ''}${p.target}`).join(', '),
        deps: (s.dependsOn || []).length ? T('graph.dependsOn', { list: s.dependsOn.map(dep => (typeof dep === 'string' ? dep : dep.service)).join(', ') }) : '',
        state: c ? T(stateKey(c), { code: c.exitCode ?? '' }) : T('state.notCreated'), tone: c ? STATE_TONE[c.state] || 'neutral' : 'neutral',
        health: c?.health ? T(`health.${c.health}`) : null, healthTone: HEALTH_TONE[c?.health] || 'neutral', container: c?.name || '', created: !!c, running: c?.state === 'running',
      };
    });
    const issues = a.issues.map((i, n) => ({
      n, tone: LEVEL_TONE[i.level] || 'neutral', level: i.level, text: T(`issue.${i.code}`, i.params || {}),
      fix: i.fix ? T(`fix.${i.fix}`) : null, hasFix: !!i.fix, issue: { fix: i.fix || '', service: i.service, target: i.target, name: i.name, port: i.port },
    }));
    res.json({
      project: f.project.id, projectLabel: f.project.label, file: f.rel, name: T('compose.projectName', { name: a.projectName }),
      companion: a.companion ? T('compose.with', { file: a.companion }) : null, hasCompanion: !!a.companion,
      yamlError: a.yamlErrors[0] ? T('compose.yamlInvalid', { line: a.yamlErrors[0].line, message: a.yamlErrors[0].message }) : '',
      services, noServices: !services.length, issues, noIssues: !issues.length, issuesCount: T('compose.issuesCount', { count: issues.length }),
      missing: a.variables.missing.map(name => ({ name })), hasMissing: a.variables.missing.length > 0,
      up: T('compose.running', { up: services.filter(s => s.running).length, total: services.length }), daemon: a.daemon,
      templates: templates.TEMPLATES.map(t => ({ value: t.id, label: T(`template.${t.id}`) })),
    });
  }

  async function logs(req, res) {
    const id = x.sync(() => dk.checkContainer(req.query.id));
    let text;
    try { text = await d.run(['logs', `--tail=${LOG_TAIL}`, id], { both: true, timeout: 20000 }); } catch (e) { text = String(e.output || e.message || ''); }
    if (text.length > LOG_MAX) text = text.slice(-LOG_MAX);
    res.json({ text, empty: !text.trim() });
  }

  async function inspect(req, res) {
    const T = trOf(req.query.lang);
    const c = await x.fromDocker(() => d.inspect(req.query.id));
    const s = dk.containerSummary(c);
    const env = Object.entries(dk.envMap(c.Config?.Env)).map(([key, value]) => ({ key, value: cp.SECRET_NAME_RE.test(key) ? '••••••' : value }));
    res.json({
      name: s.name, image: s.image, command: s.command, ports: portsText(s) || '—', state: T(stateKey(s), { code: s.exitCode ?? '' }), tone: STATE_TONE[s.state] || 'neutral',
      restarts: T('inspect.restarts', { count: s.restartCount }), networks: s.networks.map(n => ({ name: n.name, ip: n.ip || '' })),
      mounts: s.mounts.map(m => ({ text: `${m.source} → ${m.destination}${m.rw ? '' : ' (ro)'}` })), env, compose: s.compose ? `${s.compose.project} / ${s.compose.service}` : '—',
    });
  }

  function job(req, res) {
    const T = trOf(req.query.lang);
    const j = x.jobs.get(String(req.query.id || ''));
    if (!j) return res.json({ none: true });
    const text = j.output.map(([, t]) => t).join('');
    res.json({ title: j.title, command: j.command, text, running: !j.done, done: j.done && j.code === 0, failed: j.done && j.code !== 0,
      status: j.done ? (j.code === 0 ? T('job.done') : T('job.failed', { code: j.code })) : T('job.running') });
  }

  const reply = (res, ui) => res.json({ ok: true, ui });
  const toast = (text, kind = 'success') => ({ text, kind });

  async function op(req, res) {
    const b = req.body || {};
    switch (req.params.op) {
      case 'container': {
        const action = String(b.action || '');
        const map = { start: ['start'], stop: ['stop'], restart: ['restart'], pause: ['pause'], unpause: ['unpause'], remove: ['rm'] };
        if (!map[action]) throw ctx.error(400, 'action_invalid', { action });
        const id = x.sync(() => dk.checkContainer(b.id));
        await x.fromDocker(() => d.run([...map[action], ...(action === 'remove' ? ['-f', ...(b.volumes ? ['-v'] : [])] : []), id], { timeout: 120000 }));
        return reply(res, { toast: toast({ key: action === 'remove' ? 'toast.removed' : `toast.${action}`, params: { name: b.name || id } }), reload: ['view', 'file'] });
      }
      case 'compose': {
        const target = b.project && b.file ? { projectId: b.project, file: b.file } : { project: b.name };
        const base = await x.composeBase(target);
        const extra = x.composeArgs(b.action, { services: b.services || [], options: b.options || {} });
        if (['up', 'pull', 'build'].includes(b.action) && !base.hasFiles) throw ctx.error(400, 'files_missing', { project: base.label });
        const j = x.startJob({ title: `${b.action} · ${base.label}`, args: [...base.args, ...extra], cwd: base.cwd, meta: { target, action: b.action } });
        return reply(res, { set: { job: j.id }, open: 'job' });
      }
      case 'stopJob': {
        const j = x.jobs.get(String(b.id || ''));
        if (j && !j.done) try { j.child.kill('SIGINT'); } catch { /* già uscito */ }
        return reply(res, { reload: ['job'] });
      }
      case 'openYaml': {
        const f = x.fileOf(b.project, b.file);
        const text = x.readFile(f) ?? '';
        return reply(res, { set: { yaml: text, yamlHash: x.hashOf(text), yamlCheck: '' }, open: 'yaml' });
      }
      case 'validate': {
        const f = x.fileOf(b.project, b.file);
        const r = await x.validateText(f, String(b.text ?? ''));
        return reply(res, { set: { yamlCheck: r.ok ? '' : r.output }, toast: r.ok ? toast('compose.validOk') : toast('compose.validFailed', 'error') });
      }
      case 'saveYaml': {
        const f = x.fileOf(b.project, b.file);
        const r = x.saveText(f, String(b.text ?? ''), b.hash ?? null);
        return reply(res, { close: true, set: { yamlHash: r.hash }, reload: ['file', 'view'], toast: toast({ key: 'compose.saved', params: { file: f.rel } }) });
      }
      case 'fix':
      case 'addTemplate': {
        const f = x.fileOf(b.project, b.file);
        const text = x.readFile(f);
        if (text == null) throw ctx.error(404, 'file_not_found', { file: f.rel });
        const opx = req.params.op === 'fix' ? { op: 'fix', issue: b.issue || {} } : { op: 'addTemplate', template: String(b.template || '') };
        const r = await x.edit(f, text, [opx]);
        x.saveText(f, r.text, x.hashOf(text));
        return reply(res, { reload: ['file', 'view'], toast: toast(r.added ? { key: 'editor.applied', params: { service: r.added } } : { key: 'compose.saved', params: { file: f.rel } }) });
      }
      case 'newFile': {
        const f = x.fileOf(b.project, String(b.file || 'compose.yaml'));
        if (fs.existsSync(f.abs)) throw ctx.error(409, 'file_changed', { file: f.rel });
        x.saveText(f, 'services: {}\n', null);
        return reply(res, { close: true, set: { view: 'file', project: f.project.id, file: f.rel }, reload: ['view'], toast: toast({ key: 'compose.created', params: { file: f.rel } }) });
      }
      default: throw ctx.error(400, 'action_invalid', { action: String(req.params.op) });
    }
  }

  return { nativeView: view, nativeFile: file, nativeLogs: logs, nativeInspect: inspect, nativeJob: job, nativeOp: op };
};
