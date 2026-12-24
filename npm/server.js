// NPM: script di package.json dei progetti (del core, ctx.projects) eseguiti come
// processi tracciati in un process group dedicato, dipendenze.
const { spawn, execFileSync } = require('child_process');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const MAX_LOG_LINES = 500;
const WIN = process.platform === 'win32';

module.exports = function createNpm(ctx) {
  const { NPM_NAME_RE, KEY_RE } = ctx.lib.validate;
  const { getPortsForPgid } = ctx.lib.ports;
  const { commandLine } = ctx.lib.system; // npm.cmd su Windows: node + npm-cli.js, senza shell
  const tunnels = ctx.require('tunnels'); // opzionale: tunnel SSH avviati insieme agli script
  const MAX_TUNNELS = 20;

  // ---- tunnel collegati ai progetti: { <progetto>: [<chiave del server tunnel>, …] } ----
  const config = {
    npmTunnels: {
      empty: {},
      validate(value) {
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw ctx.error.config('not_an_object');
        for (const [project, keys] of Object.entries(value)) {
          if (!KEY_RE.test(project)) throw ctx.error.config('project_id', { id: project });
          if (!Array.isArray(keys) || keys.length > MAX_TUNNELS || !keys.every(k => typeof k === 'string' && KEY_RE.test(k)) || new Set(keys).size !== keys.length) {
            throw ctx.error.config('tunnel_list', { id: project });
          }
        }
      },
    },
  };
  const linkedTunnels = () => ctx.config.get('npmTunnels') || {};

  // Prima di avviare uno script: i tunnel del progetto pronti (avviati se serve). Un tunnel che
  // non parte non blocca lo script: il motivo finisce nell'output, prima del comando
  async function tunnelsPrelude(p) {
    const keys = linkedTunnels()[p.id] || [];
    if (!keys.length) return '';
    if (!tunnels) return `! tunnel: ${ctx.error.message('tunnels_unavailable')}\n`;
    const results = await Promise.allSettled(keys.map(async k => {
      const srv = tunnels.getServer(k);
      if (!srv) throw ctx.error(400, 'tunnel_unknown', { tunnel: k });
      return tunnels.ensureTunnel(k);
    }));
    return results.map((r, i) => (r.status === 'fulfilled'
      ? `$ tunnel ${r.value.label} → 127.0.0.1:${r.value.port}\n`
      : `! tunnel ${tunnels.getServer(keys[i])?.label || keys[i]}: ${r.reason?.message || r.reason}\n`)).join('');
  }

  const processes = new Map(); // id → { id, projectId, projectLabel, script, args, pid, process, startedAt, logs[], running, exitCode }

  // ---- progetti ----

  const getProject = id => ctx.projects.get(id);

  // package.json del progetto (null se assente o non valido)
  function readPackage(p) {
    try { return JSON.parse(fs.readFileSync(path.join(p.path, 'package.json'), 'utf8')); } catch { return null; }
  }

  // ---- processi tracciati ----

  // Avvisi alle pagine (ctx.events, Kelbo 2.59) al posto del polling: "processes" quando un
  // processo parte, finisce, si ferma, sparisce dall'elenco o cambia porte
  let notifyTimer = null;
  const emitNow = () => { clearTimeout(notifyTimer); notifyTimer = null; ctx.events?.emit('processes'); };
  const notify = () => { if (!notifyTimer) notifyTimer = setTimeout(emitNow, 100); };
  // la fine di un processo non si fonde con la sua partenza (script brevi, meno di 100 ms): le
  // pagine vedono "partito" e poi "finito"
  const notifyEnd = () => { if (notifyTimer) emitNow(); notify(); };
  // Le porte si aprono dopo l'avvio, di solito con un messaggio nell'output ("listening on…"):
  // ricontrollate a ogni output (al più una volta al secondo) e qualche secondo dopo l'avvio
  function checkPorts(pd, delay = 1000) {
    if (pd.portsTimer) return;
    pd.portsTimer = setTimeout(() => {
      pd.portsTimer = null;
      if (!pd.running || processes.get(pd.id) !== pd) return;
      const key = getPortsForPgid(pd.pid).join(',');
      if (key !== pd.portsKey) { pd.portsKey = key; notify(); }
    }, delay);
    pd.portsTimer.unref?.();
  }

  // stream dei log aperti su un processo (processStream): svegliati a ogni riga, alla fine e alla
  // rimozione, niente controlli a intervalli
  const wake = pd => { for (const fn of pd.listeners || []) { try { fn(); } catch { /* stream chiuso */ } } };
  function log(pd, text) {
    pd.logs.push({ ts: Date.now(), seq: (pd.seq = (pd.seq || 0) + 1), text });
    if (pd.logs.length > MAX_LOG_LINES) pd.logs.splice(0, pd.logs.length - MAX_LOG_LINES);
    wake(pd);
  }

  // Avvia (o riavvia) npm con pd.args in un process group dedicato. Gli eventi di un
  // processo sostituito da un riavvio vengono ignorati: altrimenti la sua chiusura
  // segnerebbe come terminato il processo nuovo.
  function spawnNpm(pd, cwd, header = '') {
    let proc;
    try {
      const c = commandLine('npm', pd.args);
      // su Windows niente process group: lo si ferma con taskkill /T
      proc = spawn(c.command, c.args, { cwd, env: { ...process.env }, detached: !WIN, windowsHide: true, shell: c.shell });
    } catch (err) {
      pd.process = null; pd.pid = null; pd.running = false; pd.exitCode = null;
      pd.startedAt = new Date().toISOString();
      log(pd, `${header}$ npm ${pd.args.join(' ')}\n[error: ${err.message}]`);
      notify();
      return;
    }
    pd.process = proc; pd.pid = proc.pid;
    pd.startedAt = new Date().toISOString();
    pd.running = true; pd.exitCode = null; pd.portsKey = '';
    log(pd, `${header}$ npm ${pd.args.join(' ')} (pid ${proc.pid})\n`);
    notify();
    for (const ms of [3000, 10000]) setTimeout(() => { if (pd.process === proc) checkPorts(pd, 0); }, ms).unref?.();
    const current = () => pd.process === proc;
    proc.stdout.on('data', d => { log(pd, d.toString()); checkPorts(pd); });
    proc.stderr.on('data', d => { log(pd, d.toString()); checkPorts(pd); });
    proc.on('close', code => {
      if (!current()) return;
      pd.running = false; pd.exitCode = code;
      log(pd, `\n[exit ${code}]`); // sveglia anche gli stream, che vedono running false
      notifyEnd();
    });
    proc.on('error', err => { if (current()) { pd.running = false; log(pd, `\n[error: ${err.message}]`); notifyEnd(); } });
  }

  function startNpm(p, script, args, header = '') {
    const pd = {
      id: crypto.randomUUID(), projectId: p.id, projectLabel: p.label,
      script, args, pid: null, process: null,
      startedAt: null, logs: [], running: false, exitCode: null,
    };
    processes.set(pd.id, pd);
    spawnNpm(pd, p.path, header);
    return pd;
  }

  // Ferma l'intero process group (anche i figli che tengono occupata la porta)
  // force: SIGKILL invece di SIGTERM (processi che non rispondono)
  function killGroup(pd, force = false) {
    const signal = force ? 'SIGKILL' : 'SIGTERM';
    if (WIN) {
      // npm su Windows lascia figli (cmd.exe, ng serve…): taskkill /T chiude tutto l'albero
      if (!pd.process || !pd.pid) return;
      try { execFileSync('taskkill', ['/pid', String(pd.pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true }); } catch { try { pd.process.kill(); } catch {} }
      return;
    }
    try {
      if (pd.process && pd.pid) process.kill(-pd.pid, signal);
    } catch {
      try { pd.process && pd.process.kill(signal); } catch {}
    }
  }

  const publicProcess = pd => ({
    id: pd.id, projectId: pd.projectId, projectLabel: pd.projectLabel,
    script: pd.script, pid: pd.pid, ports: pd.running ? getPortsForPgid(pd.pid) : [],
    startedAt: pd.startedAt, running: pd.running, exitCode: pd.exitCode,
  });

  // Avvii degli script per progetto (per il widget "più usati"): nella cartella dati di Kelbo
  // su questo computer, non in config.json → { <progetto>: { <script>: { count, last } } }
  const usageFile = () => path.join(ctx.dataDir(), 'runs.json');
  const readUsage = () => { try { return JSON.parse(fs.readFileSync(usageFile(), 'utf8')) || {}; } catch { return {}; } };
  function countRun(projectId, script) {
    const all = readUsage();
    const entry = ((all[projectId] ||= {})[script] ||= { count: 0, last: null });
    entry.count++;
    entry.last = new Date().toISOString();
    try { fs.writeFileSync(usageFile(), JSON.stringify(all)); } catch (e) { ctx.log.warn('contatore degli script non salvato:', e.message); }
  }

  const projectOr404 = req => {
    const p = getProject(req.params.id);
    if (!p) throw ctx.error(404, 'project_not_found', { id: req.params.id });
    return p;
  };
  const processOr404 = req => {
    const pd = processes.get(req.params.id);
    if (!pd) throw ctx.error(404, 'process_not_found');
    return pd;
  };

  return {
    config,
    // collegamenti mostrati nel pannello Progetti
    // si fermano al riavvio di Kelbo (conferma dell'aggiornamento)
    running: () => {
      const list = [...processes.values()].filter(pd => pd.running);
      return list.length ? [{ key: 'running.processes', params: { count: list.length, names: list.map(pd => `${pd.projectLabel} ${pd.script}`).slice(0, 5).join(', ') } }] : [];
    },
    projectLinks: project => ((linkedTunnels()[project.id] || []).length
      ? [{ key: 'links.tunnels', params: { count: linkedTunnels()[project.id].length } }] : []),
    services: {
      readPackage,
      // per l'estensione ports: processi avviati da Kelbo (pid = process group) e arresto
      processes: () => [...processes.values()].filter(pd => pd.running).map(pd => ({ id: pd.id, pid: pd.pid, project: pd.projectLabel, projectId: pd.projectId, script: pd.script })),
      stopProcess(id, { force = false } = {}) {
        const pd = processes.get(id);
        if (!pd) return false;
        killGroup(pd, force);
        pd.running = false;
        processes.delete(pd.id); notify(); wake(pd);
        return true;
      },
    },

    // Strumenti MCP: lettura, più avvio e arresto degli script (come dall'interfaccia)
    mcp: {
      projects() {
        return {
          projects: ctx.projects.list({ traits: ['node'] }).map(p => {
            const pkg = readPackage(p);
            return { id: p.id, label: p.label, path: p.path, name: pkg?.name || null, scripts: pkg?.scripts || {} };
          }),
        };
      },
      processes() {
        return { processes: [...processes.values()].map(publicProcess) };
      },
      async run({ project, script }) {
        const p = getProject(project);
        if (!p) throw ctx.error(404, 'project_not_found', { id: String(project) });
        if (typeof script !== 'string' || !script) throw ctx.error(400, 'script_required');
        let args;
        if (script === 'install') args = ['install'];
        else {
          if (!Object.hasOwn(readPackage(p)?.scripts || {}, script)) throw ctx.error(400, 'script_not_defined', { script });
          args = ['run', script];
        }
        const pd = startNpm(p, script, args, await tunnelsPrelude(p));
        return { started: true, process: publicProcess(pd) };
      },
      stop({ process: id }) {
        const pd = processes.get(id);
        if (!pd) throw ctx.error(404, 'process_not_found');
        killGroup(pd);
        pd.running = false;
        processes.delete(pd.id); notify(); wake(pd);
        return { stopped: true, id };
      },
      output({ process: id, lines = 100 }) {
        const pd = processes.get(id);
        if (!pd) throw ctx.error(404, 'process_not_found');
        const n = Math.min(Math.max(parseInt(lines) || 100, 1), 2000);
        const text = pd.logs.map(l => l.text).join('').split('\n');
        return { ...publicProcess(pd), output: text.slice(-n).join('\n'), truncated: text.length > n };
      },
    },

    handlers: {
      packageInfo(req, res) {
        const p = projectOr404(req);
        if (!fs.existsSync(path.join(p.path, 'package.json'))) {
          return res.json({ name: null, scripts: {}, dependencies: {}, devDependencies: {} });
        }
        const pkg = readPackage(p);
        if (!pkg) throw ctx.error(500, 'package_invalid');
        res.json({
          name: pkg.name || null,
          version: pkg.version || null,
          scripts: pkg.scripts || {},
          dependencies: pkg.dependencies || {},
          devDependencies: pkg.devDependencies || {},
        });
      },

      // Versioni installate (da node_modules/<pkg>/package.json); nomi non validi ignorati
      installedVersions(req, res) {
        const p = projectOr404(req);
        const names = Array.isArray(req.body.packages) ? req.body.packages : [];
        const result = {};
        for (const name of names) {
          if (typeof name !== 'string' || !NPM_NAME_RE.test(name)) continue;
          try {
            result[name] = JSON.parse(fs.readFileSync(path.join(p.path, 'node_modules', name, 'package.json'), 'utf8')).version || null;
          } catch {
            result[name] = null;
          }
        }
        res.json(result);
      },

      // npm outdated --json esce con codice 1 se ci sono aggiornamenti: l'output resta valido
      outdated(req, res) {
        const p = projectOr404(req);
        let out;
        try {
          const c = commandLine('npm', ['outdated', '--json']);
          out = execFileSync(c.command, c.args, { cwd: p.path, encoding: 'utf8', timeout: 30000, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true, shell: c.shell });
        } catch (e) {
          out = e.stdout || '{}';
        }
        try { res.json(JSON.parse(out || '{}')); }
        catch { ctx.error.send(res, 500, 'outdated_invalid'); }
      },

      // Tunnel collegati al progetto: { tunnels: [chiavi], available } (available: c'è l'estensione)
      getTunnels(req, res) {
        const p = projectOr404(req);
        res.json({ tunnels: linkedTunnels()[p.id] || [], available: !!tunnels });
      },
      setTunnels(req, res) {
        const p = projectOr404(req);
        const keys = req.body?.tunnels;
        if (!Array.isArray(keys) || keys.length > MAX_TUNNELS || !keys.every(k => typeof k === 'string' && KEY_RE.test(k))) throw ctx.error(400, 'tunnel_list', { id: p.id });
        const list = [...new Set(keys)];
        if (list.length && !tunnels) throw ctx.error(400, 'tunnels_unavailable');
        const unknown = list.find(k => !tunnels.getServer(k));
        if (unknown) throw ctx.error(400, 'tunnel_unknown', { tunnel: unknown });
        const all = { ...linkedTunnels() };
        if (list.length) all[p.id] = list; else delete all[p.id];
        ctx.config.set('npmTunnels', all);
        res.json({ tunnels: list, available: !!tunnels });
      },

      // Solo "install" o script definiti in package.json; prima i tunnel del progetto
      async runScript(req, res) {
        const p = projectOr404(req);
        const { script } = req.body;
        if (typeof script !== 'string' || !script) throw ctx.error(400, 'script_required');
        let args;
        if (script === 'install') {
          args = ['install'];
        } else {
          const scripts = readPackage(p)?.scripts || {};
          if (!Object.hasOwn(scripts, script)) throw ctx.error(400, 'script_not_defined', { script });
          args = ['run', script];
        }
        const pd = startNpm(p, script, args, await tunnelsPrelude(p));
        countRun(p.id, script);
        res.json({ id: pd.id, pid: pd.pid });
      },

      // Quello che "Esegui" fa prima di uno script, per chi lo esegue altrove (l'add-on del
      // terminale): i tunnel collegati al progetto avviati. { log, failed }: righe come nell'output
      async prepare(req, res) {
        const p = projectOr404(req);
        const log = await tunnelsPrelude(p);
        res.json({ log, failed: log.split('\n').filter(l => l.startsWith('! ')).map(l => l.slice(2)) });
      },

      // Avvii degli script del progetto: { <script>: { count, last } }
      usage(req, res) {
        const p = projectOr404(req);
        res.json({ scripts: readUsage()[p.id] || {} });
      },

      // npm update <pkg>: solo pacchetti dichiarati in package.json
      updatePackage(req, res) {
        const p = projectOr404(req);
        const name = req.body.package;
        const pkg = readPackage(p) || {};
        const declared = { ...pkg.dependencies, ...pkg.devDependencies };
        if (typeof name !== 'string' || !NPM_NAME_RE.test(name) || !Object.hasOwn(declared, name)) {
          throw ctx.error(400, 'package_not_declared', { name: String(name) });
        }
        const pd = startNpm(p, `update ${name}`, ['update', name]);
        res.json({ id: pd.id, pid: pd.pid });
      },

      listProcesses(req, res) {
        res.json([...processes.values()].map(publicProcess));
      },

      stopProcess(req, res) {
        const pd = processOr404(req);
        killGroup(pd);
        pd.running = false;
        processes.delete(pd.id); notify(); wake(pd);
        res.json({ ok: true });
      },

      async restartProcess(req, res) {
        const pd = processOr404(req);
        const p = getProject(pd.projectId);
        if (!p) throw ctx.error(400, 'project_gone');
        const prelude = await tunnelsPrelude(p); // prima di fermarlo: intanto continua a girare
        killGroup(pd);
        spawnNpm(pd, p.path, `\n--- ↻ ---\n${prelude}`);
        res.json({ ok: true, pid: pd.pid });
      },

      // Toglie dalla lista un processo già terminato
      dismissProcess(req, res) {
        const pd = processOr404(req);
        if (pd.running) throw ctx.error(409, 'process_running');
        processes.delete(pd.id); notify(); wake(pd);
        res.json({ ok: true });
      },

      processLogs(req, res) {
        const pd = processOr404(req);
        res.json({ running: pd.running, exitCode: pd.exitCode, logs: pd.logs.slice(-200) });
      },

      // Log in streaming: prima lo storico, poi le righe nuove ogni 100ms. Ogni evento porta il
      // numero dell'ultima riga (id SSE): riconnettendosi con Last-Event-ID si riceve solo il seguito
      processStream(req, res) {
        const pd = processOr404(req);
        const send = ctx.sse(res);
        const resume = /^\d{1,15}$/.test(req.get('Last-Event-ID') || '') ? Number(req.get('Last-Event-ID')) : null;
        let lastSeq = resume ?? 0;
        const flush = type => {
          const fresh = pd.logs.filter(l => l.seq > lastSeq);
          if (!fresh.length) return;
          lastSeq = fresh[fresh.length - 1].seq;
          send(type, fresh.map(l => l.text).join(''), lastSeq);
        };
        flush(resume == null ? 'history' : 'stdout');
        // exit: { exitCode } oppure { removed: true }; il testo lo compone il frontend
        if (!pd.running) { send('exit', { exitCode: pd.exitCode, ended: true }); send.end(); return; }

        // righe raccolte per un attimo (un processo che scrive molto non manda un evento per riga)
        let pending = null;
        const onWake = () => {
          if (pending) return;
          pending = setTimeout(() => {
            pending = null;
            if (processes.get(pd.id) !== pd) { stopListening(); send('exit', { removed: true }); send.end(); return; }
            flush('stdout');
            if (!pd.running) { stopListening(); send('exit', { exitCode: pd.exitCode }); send.end(); }
          }, 50);
        };
        const stopListening = () => { clearTimeout(pending); pd.listeners?.delete(onWake); };
        (pd.listeners ||= new Set()).add(onWake);
        req.on('close', stopListening);
      },
    },

    shutdown() {
      for (const pd of processes.values()) killGroup(pd);
    },
  };
};
