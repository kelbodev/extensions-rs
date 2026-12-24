// Git: status, commit, grafo dei commit e operazioni remote per i repository
// dei progetti (risalendo dalla cartella del progetto fino a .git)
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

module.exports = function createGit(ctx) {
  const { isValidBranchName, isValidCommitHash, KEY_RE, isText } = ctx.lib.validate;

  function gitExec(cwd, args, opts = {}) {
    return new Promise((resolve, reject) => {
      const proc = spawn('git', args, { cwd, env: { ...process.env, GIT_TERMINAL_PROMPT: '0', GIT_OPTIONAL_LOCKS: '0' }, windowsHide: true, ...opts });
      let out = '', err = '';
      proc.stdout && proc.stdout.on('data', d => out += d.toString());
      proc.stderr && proc.stderr.on('data', d => err += d.toString());
      proc.on('close', code => {
        if (code === 0 || opts.allowFail) resolve({ out, err, code });
        else reject(new Error(err.trim() || out.trim() || `git exit ${code}`));
      });
      proc.on('error', reject);
    });
  }

  // ---- Validazione delle azioni git ----

  const GIT_ACTIONS = new Set(['commit', 'pull', 'push', 'push_force', 'pull_push', 'merge', 'merge_abort', 'merge_continue', 'fetch', 'checkout', 'checkout_new', 'branch_delete', 'stash', 'stash_pop']);
  const BRANCH_ACTIONS = new Set(['push', 'push_force', 'pull_push', 'merge', 'checkout', 'checkout_new', 'branch_delete']); // branch obbligatorio
  const REMOTE_ACTIONS = new Set(['pull', 'push', 'push_force', 'pull_push']);              // remote usato

  async function getGitRemotes(cwd) {
    const r = await gitExec(cwd, ['remote'], { allowFail: true });
    return r.out.split('\n').map(x => x.trim()).filter(Boolean);
  }

  // Restituisce l'errore (400) o null se i parametri sono validi
  async function validateGitAction(repoPath, { action, branch, remote, message }) {
    if (!GIT_ACTIONS.has(action)) return ctx.error(400, 'action_unsupported', { action: String(action) });
    if (BRANCH_ACTIONS.has(action) && !branch) return ctx.error(400, 'branch_required');
    if (branch != null && branch !== '' && !isValidBranchName(branch)) return ctx.error(400, 'branch_invalid', { branch: String(branch) });
    if (REMOTE_ACTIONS.has(action) && !(await getGitRemotes(repoPath)).includes(remote)) return ctx.error(400, 'remote_unknown', { remote: String(remote) });
    if (message != null && typeof message !== 'string') return ctx.error(400, 'message_invalid');
    return null;
  }

  // git status --porcelain -z: nomi file esatti (niente quoting), rinomine con path originale
  async function getGitStatus(cwd) {
    const r = await gitExec(cwd, ['status', '--porcelain', '-b', '-z'], { allowFail: true });
    const fields = r.out.split('\0');
    const header = fields[0].startsWith('## ') ? fields.shift() : '';
    const files = [];
    for (let i = 0; i < fields.length; i++) {
      const f = fields[i];
      if (!f) continue;
      const entry = { xy: f.slice(0, 2), name: f.slice(3) };
      if (/[RC]/.test(entry.xy)) entry.orig = fields[++i]; // rinomina/copia: segue il path originale
      files.push(entry);
    }
    return { header, files };
  }

  function findGitRoot(startPath) {
    let dir = startPath;
    while (true) {
      if (fs.existsSync(path.join(dir, '.git'))) return dir;
      const parent = path.dirname(dir);
      if (parent === dir) return null; // filesystem root, non trovato
      dir = parent;
    }
  }

  function getGitRepos() {
    const seen = new Set();
    const repos = [];
    for (const p of ctx.projects.list({ traits: ['git'] })) {
      const gitRoot = findGitRoot(p.path);
      if (!gitRoot || seen.has(gitRoot)) continue; // più progetti nella stessa repo: una sola voce
      seen.add(gitRoot);
      repos.push({ id: p.id, label: p.label, path: gitRoot, ...(p.folder ? { folder: p.folder } : {}) });
    }
    return repos;
  }

  // ---- parametri di push per progetto: { <progetto>: [{ id, label, args: ['-o', 'promote'] }] } ----
  // Solo parametri noti: -o/--push-option con un valore e alcune opzioni senza valore. Niente
  // remote, refspec o opzioni che fanno eseguire programmi (--receive-pack, --exec…): con un
  // remote locale verrebbero eseguiti su questa macchina
  const PUSH_FLAGS = new Set(['--tags', '--follow-tags', '--no-verify', '--force-with-lease', '--set-upstream', '-u', '--atomic', '--dry-run', '-n', '--signed', '--no-signed', '--verbose', '-v', '--quiet', '-q', '--no-follow-tags', '--prune']);
  const PUSH_OPTION_RE = /^[^\u0000-\u001f\u007f]{1,200}$/;
  const MAX_PRESETS = 20, MAX_ARGS = 20;
  // "-o promote --push-option=ci.skip --tags" → ['-o', 'promote', '--push-option=ci.skip', '--tags']
  // (virgolette per i valori con spazi); errore sul primo parametro non ammesso
  function parsePushArgs(input) {
    if (Array.isArray(input)) return checkPushArgs(input.map(String));
    const tokens = [];
    const re = /"([^"]*)"|'([^']*)'|(\S+)/g;
    let m;
    while ((m = re.exec(String(input ?? '')))) tokens.push(m[1] ?? m[2] ?? m[3]);
    return checkPushArgs(tokens);
  }
  // Anche la riga intera: "git push -o promote origin dev" → { args: ['-o', 'promote'], remote: 'origin',
  // branch: 'dev' }. Le parole che non sono opzioni sono remote e poi branch (al massimo due): il
  // remote deve esistere nel repository al momento del push, il branch è un nome valido
  const REMOTE_NAME_RE = /^[A-Za-z0-9][\w.-]{0,99}$/;
  function checkPushArgs(tokens) {
    const args = [], positional = [];
    if (tokens[0] === 'git' && tokens[1] === 'push') tokens = tokens.slice(2);
    else if (tokens[0] === 'push') tokens = tokens.slice(1);
    for (let i = 0; i < tokens.length; i++) {
      const tok = tokens[i];
      if (!tok.startsWith('-')) {
        if (positional.length >= 2) throw ctx.error(400, 'push_arg_invalid', { arg: tok.slice(0, 80) });
        const ok = positional.length === 0 ? REMOTE_NAME_RE.test(tok) : isValidBranchName(tok);
        if (!ok) throw ctx.error(400, positional.length === 0 ? 'push_remote_invalid' : 'push_branch_invalid', { value: tok.slice(0, 80) });
        positional.push(tok);
        continue;
      }
      if (tok === '-o' || tok === '--push-option') {
        const value = tokens[++i];
        if (value == null || !PUSH_OPTION_RE.test(value) || value.startsWith('-')) throw ctx.error(400, 'push_option_value', { option: tok });
        args.push('-o', value);
      } else if (/^--push-option=/.test(tok)) {
        const value = tok.slice('--push-option='.length);
        if (!PUSH_OPTION_RE.test(value)) throw ctx.error(400, 'push_option_value', { option: '--push-option' });
        args.push('-o', value);
      } else if (/^-o./.test(tok) && !tok.startsWith('-o-')) {
        const value = tok.slice(2);
        if (!PUSH_OPTION_RE.test(value)) throw ctx.error(400, 'push_option_value', { option: '-o' });
        args.push('-o', value);
      } else if (PUSH_FLAGS.has(tok)) args.push(tok);
      else throw ctx.error(400, 'push_arg_invalid', { arg: tok.slice(0, 80) });
    }
    if (!args.length && !positional.length) throw ctx.error(400, 'push_args_empty');
    if (args.length > MAX_ARGS * 2) throw ctx.error(400, 'push_args_too_many');
    return { args, ...(positional[0] ? { remote: positional[0] } : {}), ...(positional[1] ? { branch: positional[1] } : {}) };
  }
  // salvato: già nella forma normalizzata (-o valore, opzioni ammesse, remote e branch a parte)
  const presetTokens = p => [...(p.args || []).map(String), ...(p.remote ? [p.remote] : []), ...(p.branch ? [p.branch] : [])];
  const validPreset = p => p && KEY_RE.test(p.id || '') && isText(p.label, 60) && Array.isArray(p.args)
    && (p.branch == null || p.remote != null)
    && (() => { try { const n = checkPushArgs(presetTokens(p)); return JSON.stringify(n.args) === JSON.stringify(p.args) && (n.remote ?? null) === (p.remote ?? null) && (n.branch ?? null) === (p.branch ?? null); } catch { return false; } })();
  const config = {
    gitPushPresets: {
      empty: {},
      validate(value) {
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw ctx.error.config('push_presets_invalid', { id: '' });
        for (const [project, list] of Object.entries(value)) {
          if (!KEY_RE.test(project) || !Array.isArray(list) || list.length > MAX_PRESETS || !list.every(validPreset)
            || new Set(list.map(p => p.id)).size !== list.length) throw ctx.error.config('push_presets_invalid', { id: project });
        }
      },
    },
  };
  const presetsOf = id => ctx.config.get('gitPushPresets')?.[id] || [];

  // Comandi di ogni azione (commit a parte: dipende dai file selezionati).
  // optional: un errore non interrompe la sequenza (es. il fetch prima del push,
  // che aggiorna solo i remote-tracking ref).
  const ACTION_STEPS = {
    pull:       ({ remote, branch }) => [{ args: ['pull', remote, ...(branch ? [branch] : ['--rebase=false'])] }],
    push:       ({ remote, branch, pushArgs = [] }) => [{ args: ['fetch', remote], optional: true }, { args: ['push', ...pushArgs, remote, branch] }],
    push_force: ({ remote, branch }) => [{ args: ['push', '--force-with-lease', remote, branch] }],
    pull_push:  ({ remote, branch }) => [{ args: ['pull', remote, branch] }, { args: ['push', remote, branch] }],
    merge:      ({ branch, mode }) => [{ args: ['merge', ...(mode === 'no-ff' ? ['--no-ff'] : mode === 'squash' ? ['--squash'] : []), branch] }],
    merge_abort: () => [{ args: ['merge', '--abort'] }],
    fetch:      () => [{ args: ['fetch', '--all', '--prune'] }],
    checkout:   ({ branch }) => [{ args: ['checkout', branch, '--'] }],
    stash:      () => [{ args: ['stash'] }],
    stash_pop:  () => [{ args: ['stash', 'pop'] }],
  };

  // ---- merge ----

  const CONFLICT_XY = new Set(['UU', 'AA', 'DD', 'AU', 'UA', 'DU', 'UD']);
  const mergeInProgress = async cwd =>
    (await gitExec(cwd, ['rev-parse', '-q', '--verify', 'MERGE_HEAD'], { allowFail: true })).code === 0;

  // File in conflitto che contengono ancora i marcatori <<<<<<< / >>>>>>>
  async function unresolvedConflicts(cwd) {
    const names = (await getGitStatus(cwd)).files.filter(f => CONFLICT_XY.has(f.xy)).map(f => f.name);
    return names.filter(name => {
      try { return /^(<{7}|>{7})( |$)/m.test(fs.readFileSync(path.join(cwd, name), 'utf8')); }
      catch { return false; } // cancellato: si risolve con l'add
    });
  }

  // ---- cambio e creazione di branch: controlli prima di eseguire ----

  const refExists = async (cwd, ref) => (await gitExec(cwd, ['show-ref', '--verify', '--quiet', ref], { allowFail: true })).code === 0;

  // Modifiche ai file tracciati (i file non tracciati seguono il cambio di branch)
  const trackedChanges = async cwd => (await getGitStatus(cwd)).files.filter(f => f.xy !== '??').map(f => f.name);

  // Passi per checkout / checkout_new ({ steps }), oppure { error } da restituire subito
  async function prepareSwitch(cwd, { action, branch, startPoint, stash }) {
    let steps, target = branch, needsCleanTree = true;
    if (action === 'checkout_new') {
      if (await refExists(cwd, `refs/heads/${branch}`)) {
        return { error: ctx.error(409, 'exists', { branch }) };
      }
      if (startPoint != null && startPoint !== '') {
        if (typeof startPoint !== 'string' || startPoint.startsWith('-')
            || (await gitExec(cwd, ['rev-parse', '--verify', '--quiet', `${startPoint}^{commit}`], { allowFail: true })).code !== 0) {
          return { error: ctx.error(400, 'start_point_invalid', { startPoint: String(startPoint) }) };
        }
        steps = [{ args: ['checkout', '-b', branch, startPoint] }];
      } else {
        steps = [{ args: ['checkout', '-b', branch] }];
        needsCleanTree = false; // dal commit attuale: le modifiche restano dove sono
      }
    } else if (await refExists(cwd, `refs/heads/${branch}`)) {
      steps = [{ args: ['checkout', branch, '--'] }];
    } else if (await refExists(cwd, `refs/remotes/${branch}`)) {
      // branch remoto (es. origin/feature): copia locale che lo segue, se non c'è già
      target = branch.slice(branch.indexOf('/') + 1);
      steps = await refExists(cwd, `refs/heads/${target}`)
        ? [{ args: ['checkout', target, '--'] }]
        : [{ args: ['checkout', '--track', branch] }];
    } else {
      return { error: ctx.error(404, 'not_found', { branch }) };
    }

    if (needsCleanTree) {
      const dirty = await trackedChanges(cwd);
      if (dirty.length && !stash) {
        return { error: ctx.error(409, 'dirty', { count: dirty.length }, { files: dirty }) };
      }
      if (dirty.length) steps.unshift({ args: ['stash', 'push', '-m', `devdock → ${target}`] });
    }
    return { steps };
  }

  // Esegue un comando git mostrando "$ git …" e l'output; risolve con l'exit code
  function runStep(cwd, args, send) {
    return new Promise(resolve => {
      send('stdout', `$ git ${args.join(' ')}\n`);
      const proc = spawn('git', args, { cwd, env: { ...process.env, GIT_TERMINAL_PROMPT: '0' }, windowsHide: true });
      proc.stdout.on('data', d => send('stdout', d.toString()));
      proc.stderr.on('data', d => send('stderr', d.toString()));
      proc.on('error', e => { send('error', { error: e.message }); resolve(1); });
      proc.on('close', code => resolve(code ?? 1));
    });
  }

  // Esegue i passi in sequenza; si ferma al primo errore di un passo non opzionale
  async function runSteps(cwd, steps, send) {
    for (const step of steps) {
      const code = await runStep(cwd, step.args, send);
      if (code !== 0 && !step.optional) return code;
      // messaggio di Kelbo: { error, code, params } tradotto dal frontend
      if (code !== 0) send('notice', notice('step_failed', { command: step.args[0] }));
    }
    return 0;
  }

  const busyRepos = new Set(); // path dei repo con un'azione git in corso

  // Evento SSE con codice traducibile (stesso formato delle risposte di errore)
  const notice = (name, params = {}) => ({ error: ctx.error.message(name, params), code: `${ctx.code}.${name}`, params });
  const repoOr404 = req => {
    const repo = getGitRepos().find(r => r.id === req.params.id);
    if (!repo) throw ctx.error(404, 'repo_not_found');
    return repo;
  };

  // Sorveglianza di un repository al posto del polling (GET /repos/:id/watch, SSE): la pagina la
  // tiene aperta mentre mostra il repository (sezione a vista, widget nella dashboard) e riceve
  // "changed" quando cambia qualcosa: la cartella di git (commit, checkout, add, fetch, stash) o le
  // cartelle con file tracciati o nuovi (non quelle ignorate: node_modules e simili non costano
  // niente). Una cartella alla volta, non ricorsiva; cartelle nuove aggiunte quando compaiono.
  // GIT_OPTIONAL_LOCKS=0 in gitExec: git status non riscrive l'index, se no ogni lettura
  // farebbe un evento.
  const WATCH_DIRS = 3000, WATCH_MS = 300;
  async function watchRepo(req, res) {
    const repo = repoOr404(req);
    const watchers = new Map(); // cartella → watcher
    let closed = false, timer = null, rescanTimer = null;
    res.on('close', () => { closed = true; clearTimeout(timer); clearTimeout(rescanTimer); for (const w of watchers.values()) try { w.close(); } catch { /* già chiuso */ } });
    const send = ctx.sse(res);
    const later = () => { if (!timer && !closed) timer = setTimeout(() => { timer = null; send('changed', {}); }, WATCH_MS); };
    const watchDir = (abs, onEvent) => {
      if (watchers.has(abs) || watchers.size >= WATCH_DIRS) return;
      try {
        const w = fs.watch(abs, { persistent: false }, onEvent);
        w.on('error', () => { try { w.close(); } catch { /* già chiuso */ } watchers.delete(abs); });
        watchers.set(abs, w);
      } catch { /* sparita o limite del sistema */ }
    };
    const gitDir = (await gitExec(repo.path, ['rev-parse', '--absolute-git-dir'], { allowFail: true }).catch(() => null))?.out?.trim() || path.join(repo.path, '.git');
    // i .lock vanno e vengono a ogni comando: conta il file vero (index, HEAD, i rami)
    const onGit = (type, name) => { if (name && String(name).endsWith('.lock')) return; later(); };
    // cartelle dei file tracciati e di quelli nuovi non ignorati
    async function scan() {
      if (closed) return;
      const out = (await gitExec(repo.path, ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--directory'], { allowFail: true }).catch(() => null))?.out;
      if (closed) return;
      const dirs = new Set(['']);
      for (const f of String(out || '').split('\0')) {
        if (!f) continue;
        const parts = f.replace(/\/$/, '').split('/');
        for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
        if (f.endsWith('/')) dirs.add(f.slice(0, -1)); // cartella nuova
      }
      for (const d of dirs) {
        const abs = path.join(repo.path, ...d.split('/').filter(Boolean));
        watchDir(abs, (type, name) => {
          if (name === '.git') return;
          if (type === 'rename') { clearTimeout(rescanTimer); rescanTimer = setTimeout(scan, 1000); } // forse una cartella nuova
          later();
        });
      }
    }
    for (const d of [gitDir, path.join(gitDir, 'refs', 'heads')]) watchDir(d, onGit);
    await scan();
    if (!closed) send('ready', { watching: watchers.size });
  }

  // Branch, ahead/behind, modifiche, stash e merge in corso di un repository
  async function statusOf(repo) {
    const [branchR, { header, files }, stashR] = await Promise.all([
      gitExec(repo.path, ['rev-parse', '--abbrev-ref', 'HEAD'], { allowFail: true }),
      getGitStatus(repo.path),
      gitExec(repo.path, ['stash', 'list'], { allowFail: true }),
    ]);

    const branch = branchR.out.trim();

    // Parse ahead/behind dal ## branch
    const aheadM   = header.match(/\[ahead (\d+)/);
    const behindM  = header.match(/behind (\d+)/);
    const ahead    = aheadM  ? parseInt(aheadM[1])  : 0;
    const behind   = behindM ? parseInt(behindM[1]) : 0;

    const stashCount = stashR.out.trim().split('\n').filter(Boolean).length;

    // Merge in corso e file in conflitto (entrambi modificati, aggiunti o cancellati da un lato)
    const merging = await mergeInProgress(repo.path);
    const conflicts = files.filter(f => CONFLICT_XY.has(f.xy)).map(f => f.name);

    return { branch, ahead, behind, files, stashCount, merging, conflicts };
  }

  // ---- diff e merge editor ----

  const MAX_DIFF = 2 * 1024 * 1024;     // testo del diff restituito
  const MAX_FILE = 5 * 1024 * 1024;     // file letto o scritto dal merge editor

  // Solo file presenti in git status (niente percorsi arbitrari), dentro il repository
  async function changedFile(repo, file) {
    if (typeof file !== 'string' || !file || file.includes('\0')) throw ctx.error(400, 'file_required');
    const entry = (await getGitStatus(repo.path)).files.find(f => f.name === file);
    if (!entry) throw ctx.error(404, 'file_not_changed', { file });
    const abs = path.resolve(repo.path, file);
    if (abs !== repo.path && !abs.startsWith(repo.path + path.sep)) throw ctx.error(400, 'file_outside', { file });
    return { entry, abs };
  }

  const isBinary = buf => buf.subarray(0, 8000).includes(0);
  // Contenuto di un file del repository a un certo stadio dell'indice (":1:" base, ":2:" nostra,
  // ":3:" loro): null se non c'è (aggiunto o cancellato da un lato)
  async function stageText(cwd, stage, file) {
    const r = await new Promise(resolve => {
      const proc = spawn('git', ['show', `:${stage}:${file}`], { cwd, env: { ...process.env, GIT_TERMINAL_PROMPT: '0' }, windowsHide: true });
      const chunks = [];
      let size = 0;
      proc.stdout.on('data', d => { size += d.length; if (size <= MAX_FILE) chunks.push(d); });
      proc.on('close', code => resolve({ code, buf: Buffer.concat(chunks), size }));
      proc.on('error', () => resolve({ code: 1, buf: Buffer.alloc(0), size: 0 }));
    });
    if (r.code !== 0) return { text: null };
    if (r.size > MAX_FILE) return { text: null, tooLarge: true };
    if (isBinary(r.buf)) return { text: null, binary: true };
    return { text: r.buf.toString('utf8') };
  }

  // Diff del file rispetto a HEAD (indice e cartella insieme) con il contesto chiesto:
  // { patch, header, hunks: [{ head, lines }], binary, blocksAllowed }
  async function fileDiff(repo, entry, contextParam) {
    const context = contextParam === 'all' ? 100000 : Math.min(Math.max(parseInt(contextParam) || 3, 0), 1000);
    const base = ['--no-pager', '-c', 'core.quotepath=off', 'diff', '--no-color', '--no-ext-diff', `-U${context}`];
    const hasHead = (await gitExec(repo.path, ['rev-parse', '--verify', '-q', 'HEAD'], { allowFail: true })).code === 0;
    let r;
    if (entry.xy === '??' || !hasHead) {
      // non tracciato (o repository senza commit): tutto il file come aggiunto
      r = await gitExec(repo.path, [...base, '--no-index', '--', process.platform === 'win32' ? 'NUL' : '/dev/null', entry.name], { allowFail: true });
    } else {
      r = await gitExec(repo.path, [...base, '-M', 'HEAD', '--', ...(entry.orig ? [entry.orig] : []), entry.name], { allowFail: true });
    }
    if (r.code > 1) throw ctx.error(500, 'command_failed', { output: r.err.trim() });
    const patch = r.out;
    const binary = /^Binary files .* differ$/m.test(patch) || /^GIT binary patch$/m.test(patch);
    const lines = patch.split('\n');
    const first = lines.findIndex(l => l.startsWith('@@ '));
    const header = first === -1 ? '' : lines.slice(0, first).join('\n') + '\n';
    const hunks = [];
    for (const l of first === -1 ? [] : lines.slice(first)) {
      if (l.startsWith('@@ ')) { hunks.push({ head: l, lines: [] }); continue; }
      if (l === '' ) continue;
      if (hunks.length) hunks[hunks.length - 1].lines.push(l);
    }
    const blocksAllowed = hasHead && !binary && entry.xy !== '??' && !entry.orig && !/^(new|deleted) file mode/m.test(header) && hunks.length > 0;
    return { patch, header, hunks, binary, blocksAllowed };
  }

  // ---- modifiche di un commit rispetto al precedente (primo parent; tutto aggiunto per il primo) ----
  const MAX_COMMIT_FILES = 2000;
  async function commitParent(repo, hash) {
    const r = await gitExec(repo.path, ['rev-parse', '--verify', '-q', `${hash}^1`], { allowFail: true });
    return r.code === 0 ? r.out.trim() : null;
  }
  // [{ status: 'A'|'M'|'D'|'R'|'C'|'T', name, orig }] (orig: nome di prima, per rinominati e copiati)
  async function commitFiles(repo, hash, parent) {
    const args = parent
      ? ['-c', 'core.quotepath=off', 'diff', '--no-color', '--no-ext-diff', '--name-status', '-z', '-M', parent, hash, '--']
      : ['-c', 'core.quotepath=off', 'diff-tree', '--no-commit-id', '--root', '-r', '-z', '-M', '--name-status', hash, '--'];
    const r = await gitExec(repo.path, args, { allowFail: true });
    if (r.code !== 0) throw ctx.error(404, 'commit_not_found', { hash });
    const tok = r.out.split('\0').filter(s => s !== '');
    const files = [];
    for (let i = 0; i < tok.length && files.length < MAX_COMMIT_FILES;) {
      const status = tok[i++][0];
      if (status === 'R' || status === 'C') { files.push({ status, orig: tok[i], name: tok[i + 1] }); i += 2; }
      else { files.push({ status, name: tok[i], orig: null }); i += 1; }
    }
    return { files, truncated: tok.length > 0 && files.length >= MAX_COMMIT_FILES };
  }

  // Patch con un solo blocco di modifiche di un hunk, da applicare al contrario sulla cartella:
  // le altre modifiche del blocco restano come sono (le righe aggiunte diventano contesto,
  // quelle tolte non ci sono più nel file). Le righe "\ No newline" seguono la loro riga.
  function blockPatch(h, k) {
    const m = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(h.head);
    if (!m) return '';
    const out = [];
    let b = -1, inBlock = false, keep = false;
    for (const l of h.lines) {
      const t = l[0];
      if (t === '\\') { if (keep) out.push(l); continue; }
      if (t === ' ') { inBlock = false; out.push(l); keep = true; continue; }
      if (!inBlock) { b++; inBlock = true; }
      if (b === k) { out.push(l); keep = true; }
      else if (t === '+') { out.push(' ' + l.slice(1)); keep = true; }
      else keep = false; // riga tolta da un'altra modifica: nel file non c'è più
    }
    if (k < 0 || k > b) return '';
    const oldCount = out.filter(l => l[0] === ' ' || l[0] === '-').length;
    const newCount = out.filter(l => l[0] === ' ' || l[0] === '+').length;
    return `@@ -${m[1]},${oldCount} +${m[1]},${newCount} @@\n${out.join('\n')}\n`;
  }

  // Una sola operazione alla volta per repository (come le azioni)
  async function exclusive(repo, fn) {
    if (busyRepos.has(repo.path)) throw ctx.error(409, 'busy');
    busyRepos.add(repo.path);
    try { return await fn(); }
    catch (e) { if (e.status) throw e; throw ctx.error(500, 'command_failed', { output: e.message }); }
    finally { busyRepos.delete(repo.path); }
  }

  // Nome leggibile del commit che si sta unendo (branch, se c'è)
  async function mergeHeadName(cwd) {
    const r = await gitExec(cwd, ['name-rev', '--name-only', '--exclude=tags/*', 'MERGE_HEAD'], { allowFail: true });
    const name = r.out.trim();
    if (name && name !== 'undefined') return name.replace(/^remotes\//, '');
    return (await gitExec(cwd, ['rev-parse', '--short', 'MERGE_HEAD'], { allowFail: true })).out.trim() || 'MERGE_HEAD';
  }

  return {
    config,
    // Per le altre estensioni (es. db-client per le migration)
    services: { repos: getGitRepos },

    // Strumenti MCP (sola lettura)
    mcp: {
      async repos() {
        const list = [];
        for (const repo of getGitRepos()) {
          try {
            const st = await statusOf(repo);
            list.push({ id: repo.id, label: repo.label, path: repo.path, branch: st.branch, ahead: st.ahead, behind: st.behind, changedFiles: st.files.length, merging: st.merging });
          } catch (e) { list.push({ id: repo.id, label: repo.label, path: repo.path, error: e.message }); }
        }
        return { repos: list };
      },
      async status({ repo }) {
        const r = getGitRepos().find(x => x.id === repo);
        if (!r) throw ctx.error(404, 'repo_not_found');
        return { repo: r.id, ...await statusOf(r) };
      },
      async log({ repo, limit = 30 }) {
        const r = getGitRepos().find(x => x.id === repo);
        if (!r) throw ctx.error(404, 'repo_not_found');
        const n = Math.min(Math.max(parseInt(limit) || 30, 1), 500);
        const SEP = '\x1f';
        const out = await gitExec(r.path, ['log', `--format=%h${SEP}%an${SEP}%aI${SEP}%D${SEP}%s`, `-${n + 1}`], { allowFail: true });
        const lines = out.out.split('\n').filter(Boolean);
        return {
          repo: r.id,
          commits: lines.slice(0, n).map(l => { const [hash, author, date, refs, subject] = l.split(SEP); return { hash, author, date, refs: refs ? refs.split(', ') : [], subject }; }),
          truncated: lines.length > n,
        };
      },
    },

    handlers: {
      // Lista repos (da progetti NPM che hanno .git)
      watch: watchRepo,

      listRepos(req, res) {
        res.json(getGitRepos());
      },

      // Status: branch, ahead/behind, modifiche
      async status(req, res) {
        const repo = repoOr404(req);
        try { res.json(await statusOf(repo)); }
        catch (e) { throw ctx.error(500, 'command_failed', { output: e.message }); }
      },

      // Log per il grafo: commit di tutti i branch (--all) con parent e ref, più la mappa hash → branch
      async log(req, res) {
        const repo = repoOr404(req);
        const limit = Math.min(parseInt(req.query.limit) || 40, 2000);
        try {
          // Mappa hash-completo → [branch names] da tutti i ref (locali + remoti)
          const refMap = {}; // hash → [refname, ...]
          const localBranches = []; // per distinguere "feature/x" locale da "origin/x" remoto
          try {
            const refOut = await gitExec(repo.path, [
              'for-each-ref',
              '--format=%(objectname) %(refname) %(refname:short)',
              'refs/heads/', 'refs/remotes/',
            ], { allowFail: true });
            refOut.out.split('\n').filter(Boolean).forEach(line => {
              const [hash, full, name] = line.split(' ');
              if (!hash || !name || full.endsWith('/HEAD')) return; // origin/HEAD è solo un alias
              if (!refMap[hash]) refMap[hash] = [];
              refMap[hash].push(name);
              if (full.startsWith('refs/heads/')) localBranches.push(name);
            });
          } catch (_) {}

          const r = await gitExec(repo.path, [
            'log', '--all',
            `--pretty=format:%H%x01%h%x01%P%x01%s%x01%an%x01%aI%x01%d`,
            `-${limit}`,
          ], { allowFail: true });

          const rawLines = r.out.split('\n').filter(Boolean);
          const entries = rawLines.map(line => {
            const parts = line.split('\x01');
            const [hash, short, parents, subject, author, date, refs] = parts;
            // refs dal %d (branch tip nel range) + refs da for-each-ref (branch tip fuori range)
            const refsFromLog = refs ? refs.trim().replace(/[()]/g, '').split(', ').filter(Boolean) : [];
            const refsFromMap = (refMap[hash] || []).filter(n => !refsFromLog.some(r => r === n || r.endsWith(n)));
            return {
              hash,
              short,
              parents: parents ? parents.trim().split(' ').filter(Boolean) : [],
              subject,
              author,
              date, // ISO 8601: il frontend lo formatta nella lingua attiva
              refs: [...refsFromLog, ...refsFromMap],
            };
          });
          // Passa anche la mappa completa refs: il frontend la usa per nominare le lane
          // anche quando il tip del branch non è nei commit visualizzati
          res.json({ entries, refs: refMap, localBranches });
        } catch (e) {
          throw ctx.error(500, 'command_failed', { output: e.message });
        }
      },

      // Branch locali (upstream, ahead/behind, ultimo commit, già uniti in HEAD) e remoti
      async branches(req, res) {
        const repo = repoOr404(req);
        const SEP = '\x1f';
        const fmt = ['%(refname)', '%(refname:short)', '%(upstream:short)', '%(upstream:track)', '%(objectname:short)', '%(committerdate:iso-strict)', '%(subject)'].join(SEP);
        const [refs, current, merged] = await Promise.all([
          gitExec(repo.path, ['for-each-ref', `--format=${fmt}`, '--sort=-committerdate', 'refs/heads/', 'refs/remotes/'], { allowFail: true }),
          gitExec(repo.path, ['branch', '--show-current'], { allowFail: true }),
          gitExec(repo.path, ['branch', '--merged', 'HEAD', '--format=%(refname:short)'], { allowFail: true }),
        ]);
        const mergedSet = new Set(merged.out.split('\n').map(x => x.trim()).filter(Boolean));
        const local = [], remote = [];
        for (const line of refs.out.split('\n').filter(Boolean)) {
          const [full, name, upstream, track, hash, date, subject] = line.split(SEP);
          if (full.endsWith('/HEAD')) continue; // origin/HEAD è solo un alias
          const lastCommit = { hash, date, subject };
          if (full.startsWith('refs/heads/')) {
            const ahead = Number(/ahead (\d+)/.exec(track)?.[1] || 0);
            const behind = Number(/behind (\d+)/.exec(track)?.[1] || 0);
            local.push({ name, upstream: upstream || null, gone: track === '[gone]', ahead, behind, merged: mergedSet.has(name), lastCommit });
          } else {
            const slash = name.indexOf('/');
            remote.push({ name, remote: name.slice(0, slash), branch: name.slice(slash + 1), lastCommit });
          }
        }
        const localNames = new Set(local.map(b => b.name));
        for (const r of remote) r.hasLocal = localNames.has(r.branch);
        res.json({ current: current.out.trim() || null, detached: !current.out.trim(), local, remote });
      },

      // Anteprima del merge di un branch nel corrente: commit in arrivo, file, fast-forward
      async mergePreview(req, res) {
        const repo = repoOr404(req);
        const branch = String(req.query.branch || '');
        if (!isValidBranchName(branch) || (await gitExec(repo.path, ['rev-parse', '--verify', '--quiet', `${branch}^{commit}`], { allowFail: true })).code !== 0) {
          throw ctx.error(400, 'branch_invalid', { branch });
        }
        const SEP = '\x1f';
        const [log, diff, ff, upToDate] = await Promise.all([
          gitExec(repo.path, ['log', `--format=%h${SEP}%s${SEP}%an${SEP}%aI`, '-200', `HEAD..${branch}`, '--'], { allowFail: true }),
          gitExec(repo.path, ['diff', '--name-status', `HEAD...${branch}`, '--'], { allowFail: true }),
          gitExec(repo.path, ['merge-base', '--is-ancestor', 'HEAD', branch], { allowFail: true }),
          gitExec(repo.path, ['merge-base', '--is-ancestor', branch, 'HEAD'], { allowFail: true }),
        ]);
        res.json({
          branch,
          commits: log.out.split('\n').filter(Boolean).map(l => { const [hash, subject, author, date] = l.split(SEP); return { hash, subject, author, date }; }),
          files: diff.out.split('\n').filter(Boolean).map(l => { const [status, ...rest] = l.split('\t'); return { status, name: rest.join(' → ') }; }),
          fastForward: ff.code === 0,
          upToDate: upToDate.code === 0,
          merging: await mergeInProgress(repo.path),
        });
      },

      // Messaggio completo di un commit (subject + body) e file cambiati rispetto al precedente
      async commitMessage(req, res) {
        const repo = repoOr404(req);
        if (!isValidCommitHash(req.params.hash)) throw ctx.error(400, 'hash_invalid');
        let body;
        try {
          const r = await gitExec(repo.path, [
            'show', '--no-patch', '--format=%B', req.params.hash, '--',
          ], { allowFail: true });
          body = r.out.trim();
        } catch (e) {
          throw ctx.error(500, 'command_failed', { output: e.message });
        }
        const parent = await commitParent(repo, req.params.hash);
        const { files, truncated } = await commitFiles(repo, req.params.hash, parent);
        res.json({ body, parent, files, filesTruncated: truncated });
      },

      // Differenze di un file del commit rispetto al precedente: { file, orig, status, parent,
      // patch, binary, truncated }. context come in diff
      async commitDiff(req, res) {
        const repo = repoOr404(req);
        const hash = req.params.hash;
        if (!isValidCommitHash(hash)) throw ctx.error(400, 'hash_invalid');
        const parent = await commitParent(repo, hash);
        const entry = (await commitFiles(repo, hash, parent)).files.find(f => f.name === req.query.file);
        if (!entry) throw ctx.error(404, 'file_not_in_commit', { file: String(req.query.file ?? '') });
        const context = req.query.context === 'all' ? 100000 : 3;
        const paths = ['--', ...(entry.orig ? [entry.orig] : []), entry.name];
        const args = parent
          ? ['--no-pager', '-c', 'core.quotepath=off', 'diff', '--no-color', '--no-ext-diff', `-U${context}`, '-M', parent, hash, ...paths]
          : ['--no-pager', '-c', 'core.quotepath=off', 'diff-tree', '-p', '--no-color', '--no-ext-diff', '--no-commit-id', '--root', `-U${context}`, '-M', hash, ...paths];
        const r = await gitExec(repo.path, args, { allowFail: true });
        if (r.code !== 0) throw ctx.error(500, 'command_failed', { output: r.err.trim() });
        const patch = r.out;
        res.json({
          file: entry.name, orig: entry.orig, status: entry.status, parent,
          binary: /^Binary files .* differ$/m.test(patch) || /^GIT binary patch$/m.test(patch),
          truncated: patch.length > MAX_DIFF, patch: patch.length > MAX_DIFF ? patch.slice(0, MAX_DIFF) : patch,
        });
      },

      // Per il widget: ultimi commit del branch e commit non ancora su nessun remoto (quelli
      // che un push invierebbe), al massimo 50
      async summary(req, res) {
        const repo = repoOr404(req);
        const SEP = '\x1f';
        const fmtArgs = [`--format=%h${SEP}%an${SEP}%aI${SEP}%s`];
        const parse = out => out.split('\n').filter(Boolean).map(l => { const [hash, author, date, subject] = l.split(SEP); return { hash, author, date, subject }; });
        try {
          const [recent, outgoing] = await Promise.all([
            gitExec(repo.path, ['log', ...fmtArgs, '-5'], { allowFail: true }),
            gitExec(repo.path, ['log', ...fmtArgs, '-50', 'HEAD', '--not', '--remotes'], { allowFail: true }),
          ]);
          res.json({ recent: parse(recent.out), outgoing: parse(outgoing.out) });
        } catch (e) { throw ctx.error(500, 'command_failed', { output: e.message }); }
      },

      // Differenze di un file modificato rispetto all'ultimo commit (indice e cartella insieme):
      // { file, xy, patch, binary, truncated }. context: righe intorno alle modifiche, "all" = tutto
      async diff(req, res) {
        const repo = repoOr404(req);
        const { entry } = await changedFile(repo, req.query.file);
        const d = await fileDiff(repo, entry, req.query.context);
        res.json({
          file: entry.name, orig: entry.orig || null, xy: entry.xy, binary: d.binary,
          // si può riportare a HEAD una modifica alla volta: file tracciato, non rinominato, testo
          blocks: d.blocksAllowed,
          truncated: d.patch.length > MAX_DIFF, patch: d.patch.length > MAX_DIFF ? d.patch.slice(0, MAX_DIFF) : d.patch,
        });
      },

      // Tutte le modifiche del file tolte: com'è in HEAD (indice e cartella); un file nuovo viene
      // eliminato, uno rinominato torna al nome di prima
      async revertFile(req, res) {
        const repo = repoOr404(req);
        const { entry, abs } = await changedFile(repo, req.body?.file);
        if (CONFLICT_XY.has(entry.xy)) throw ctx.error(409, 'conflicted', { file: entry.name });
        await exclusive(repo, async () => {
          const inHead = async f => (await gitExec(repo.path, ['cat-file', '-e', `HEAD:${f}`], { allowFail: true })).code === 0;
          if (entry.xy === '??') { fs.rmSync(abs, { force: true }); return; }
          if (entry.orig) {
            await gitExec(repo.path, ['rm', '-q', '-f', '--', entry.name]);
            await gitExec(repo.path, ['restore', '--source=HEAD', '--staged', '--worktree', '--', entry.orig]);
            return;
          }
          if (await inHead(entry.name)) await gitExec(repo.path, ['restore', '--source=HEAD', '--staged', '--worktree', '--', entry.name]);
          else { await gitExec(repo.path, ['rm', '-q', '-f', '--', entry.name]); } // aggiunto all'indice, non in HEAD
        });
        res.json({ ok: true, ...(await statusOf(repo)) });
      },

      // Una sola modifica (blocco di righe tolte/aggiunte consecutive) riportata a HEAD.
      // { file, context, hunk, block, expect }: expect è il testo del blocco @@ come lo ha
      // mostrato l'interfaccia; se il file è cambiato nel frattempo la richiesta è rifiutata
      async revertBlock(req, res) {
        const repo = repoOr404(req);
        const { file, context, hunk, block, expect } = req.body || {};
        const { entry } = await changedFile(repo, file);
        if (CONFLICT_XY.has(entry.xy)) throw ctx.error(409, 'conflicted', { file: entry.name });
        const d = await fileDiff(repo, entry, context);
        if (!d.blocksAllowed) throw ctx.error(409, 'revert_block_unsupported', { file: entry.name });
        const h = d.hunks[Number(hunk)];
        if (!h || typeof expect !== 'string' || h.lines.join('\n') !== expect) throw ctx.error(409, 'diff_changed', { file: entry.name });
        const patch = `${d.header}${blockPatch(h, Number(block))}`;
        if (!patch) throw ctx.error(400, 'block_invalid');
        const tmp = path.join(require('os').tmpdir(), `kelbo-revert-${process.pid}-${Date.now()}.patch`);
        fs.writeFileSync(tmp, patch);
        try {
          await exclusive(repo, async () => {
            const r = await gitExec(repo.path, ['apply', '-R', '--recount', '--whitespace=nowarn', tmp], { allowFail: true });
            if (r.code !== 0) throw ctx.error(409, 'revert_failed', { output: (r.err || r.out).trim() });
            // se la modifica era anche in stage, la si toglie anche dall'indice
            await gitExec(repo.path, ['apply', '-R', '--recount', '--cached', '--whitespace=nowarn', tmp], { allowFail: true });
          });
        } finally { fs.rmSync(tmp, { force: true }); }
        res.json({ ok: true });
      },

      // File in conflitto: base, nostra, loro (dall'indice) e il file com'è ora (con i marcatori)
      async conflict(req, res) {
        const repo = repoOr404(req);
        const { entry, abs } = await changedFile(repo, req.query.file);
        if (!CONFLICT_XY.has(entry.xy)) throw ctx.error(409, 'not_conflicted', { file: entry.name });
        const [base, ours, theirs] = await Promise.all([1, 2, 3].map(n => stageText(repo.path, n, entry.name)));
        let working = null, binary = !!(ours.binary || theirs.binary), tooLarge = !!(ours.tooLarge || theirs.tooLarge);
        try {
          const st = fs.statSync(abs);
          if (st.size > MAX_FILE) tooLarge = true;
          else { const buf = fs.readFileSync(abs); if (isBinary(buf)) binary = true; else working = buf.toString('utf8'); }
        } catch { working = null; } // cancellato nella cartella
        const branch = (await gitExec(repo.path, ['branch', '--show-current'], { allowFail: true })).out.trim() || 'HEAD';
        res.json({
          file: entry.name, xy: entry.xy, binary, tooLarge,
          base: base.text, ours: ours.text, theirs: theirs.text, working,
          oursLabel: branch, theirsLabel: await mergeHeadName(repo.path),
        });
      },

      // Risoluzione: { file, content } scrive il file risolto, { file, delete: true } lo toglie;
      // poi git add (o git rm). Il contenuto non deve avere più marcatori di conflitto.
      async resolve(req, res) {
        const repo = repoOr404(req);
        const { file, content } = req.body || {};
        const { entry, abs } = await changedFile(repo, file);
        if (!CONFLICT_XY.has(entry.xy)) throw ctx.error(409, 'not_conflicted', { file: entry.name });
        if (busyRepos.has(repo.path)) throw ctx.error(409, 'busy');
        busyRepos.add(repo.path);
        try {
          if (req.body.delete === true) {
            await gitExec(repo.path, ['rm', '-q', '--', entry.name]);
          } else {
            if (typeof content !== 'string' || Buffer.byteLength(content) > MAX_FILE) throw ctx.error(400, 'content_invalid');
            if (/^(<{7}|>{7})( |$)/m.test(content)) throw ctx.error(400, 'markers_left');
            fs.writeFileSync(abs, content);
            await gitExec(repo.path, ['add', '--', entry.name]);
          }
        } catch (e) {
          if (e.status) throw e;
          throw ctx.error(500, 'command_failed', { output: e.message });
        } finally { busyRepos.delete(repo.path); }
        res.json({ ok: true, ...(await statusOf(repo)) });
      },

      // Profili di push del progetto: [{ id, label, args }]
      pushPresets(req, res) { res.json({ presets: presetsOf(repoOr404(req).id) }); },

      // [{ id?, label, args: "-o promote --tags" }]: parametri controllati (parsePushArgs)
      savePushPresets(req, res) {
        const repo = repoOr404(req);
        const list = req.body?.presets;
        if (!Array.isArray(list) || list.length > MAX_PRESETS) throw ctx.error(400, 'push_presets_invalid', { id: repo.id });
        const presets = list.map(p => {
          const label = String(p?.label ?? '').trim();
          if (!label || !isText(label, 60)) throw ctx.error(400, 'push_preset_label');
          const parsed = parsePushArgs(Array.isArray(p?.args) ? [...p.args, ...(p.remote ? [p.remote] : []), ...(p.branch ? [p.branch] : [])] : p?.args);
          return { id: KEY_RE.test(p?.id || '') ? p.id : crypto.randomBytes(4).toString('hex'), label, ...parsed };
        });
        const all = { ...(ctx.config.get('gitPushPresets') || {}) };
        if (presets.length) all[repo.id] = presets; else delete all[repo.id];
        ctx.config.set('gitPushPresets', all);
        res.json({ presets });
      },

      // Azione git (commit, pull, push, merge, fetch, checkout, stash) — output in streaming SSE.
      // Ogni azione è una sequenza di comandi git eseguiti uno dopo l'altro (runSteps).
      async action(req, res) {
        const repo = repoOr404(req);

        const { action, message, files = [], startPoint, stash, mode, preset } = req.body;
        let { branch, remote = 'origin' } = req.body;
        // push con i parametri di un profilo salvato del progetto (mai parametri arbitrari dal client);
        // remote e branch del profilo, se ci sono, al posto di quelli della barra
        let pushArgs = [];
        if (preset != null) {
          if (action !== 'push') throw ctx.error(400, 'push_preset_action');
          const p = presetsOf(repo.id).find(x => x.id === preset);
          if (!p) throw ctx.error(404, 'push_preset_not_found', { id: String(preset) });
          pushArgs = p.args;
          if (p.remote) remote = p.remote;
          if (p.branch) branch = p.branch;
        }
        if (action === 'merge' && mode != null && !['ff', 'no-ff', 'squash'].includes(mode)) throw ctx.error(400, 'merge_mode_invalid');

        // Validazione prima di aprire lo stream SSE, così l'errore arriva come JSON 400
        const invalid = await validateGitAction(repo.path, { action, branch, remote, message });
        if (invalid) throw invalid;

        // Merge: niente merge sopra un altro in corso; per concluderlo i conflitti vanno risolti
        let switchSteps = null;
        if (action === 'merge' && await mergeInProgress(repo.path)) {
          throw ctx.error(409, 'merging');
        }
        if (action === 'merge_abort' && !await mergeInProgress(repo.path)) throw ctx.error(409, 'no_merge');
        if (action === 'merge_continue') {
          if (!await mergeInProgress(repo.path)) throw ctx.error(409, 'no_merge');
          const left = await unresolvedConflicts(repo.path);
          if (left.length) throw ctx.error(409, 'conflicts', { count: left.length }, { files: left });
          const toAdd = (await getGitStatus(repo.path)).files.filter(f => CONFLICT_XY.has(f.xy)).map(f => f.name);
          switchSteps = [...(toAdd.length ? [{ args: ['add', '-A', '--', ...toAdd] }] : []), { args: ['commit', '--no-edit'] }];
        }

        // Eliminazione di un branch locale: mai quello corrente; se non è unito serve force
        if (action === 'branch_delete') {
          if (!await refExists(repo.path, `refs/heads/${branch}`)) throw ctx.error(404, 'local_not_found', { branch });
          const current = (await gitExec(repo.path, ['branch', '--show-current'], { allowFail: true })).out.trim();
          if (branch === current) throw ctx.error(409, 'current');
          const merged = (await gitExec(repo.path, ['merge-base', '--is-ancestor', branch, 'HEAD'], { allowFail: true })).code === 0;
          if (!merged && req.body.force !== true) {
            throw ctx.error(409, 'unmerged', { branch, current: current || 'HEAD' });
          }
          switchSteps = [{ args: ['branch', merged ? '-d' : '-D', branch] }];
        }

        // Cambio/creazione di branch: modifiche non committate, branch esistente o mancante
        if (action === 'checkout' || action === 'checkout_new') {
          const prepared = await prepareSwitch(repo.path, { action, branch, startPoint, stash: stash === true });
          if (prepared.error) throw prepared.error;
          switchSteps = prepared.steps;
        }

        // Una sola operazione git alla volta per repo: due push concorrenti si
        // contendono l'aggiornamento dei ref ("cannot lock ref ... but expected ...").
        // Il lock dura quanto i comandi, anche se il client si disconnette prima.
        if (busyRepos.has(repo.path)) throw ctx.error(409, 'busy');
        busyRepos.add(repo.path);

        const send = ctx.sse(res);
        try {
          let steps;
          if (action === 'commit') {
            // Solo file presenti in git status: un nome arbitrario potrebbe essere
            // un'opzione di git add o un path fuori dalle modifiche mostrate
            if (!Array.isArray(files)) { send('error', notice('files_invalid')); return; }
            const known = new Set((await getGitStatus(repo.path)).files.map(f => f.name));
            const unknown = files.filter(f => !known.has(f));
            if (unknown.length) { send('error', notice('files_unknown', { files: unknown.join(', ') })); return; }
            steps = [
              { args: files.length ? ['add', '-A', '--', ...files] : ['add', '-A'] },
              { args: ['commit', '-m', message || 'Update'] },
            ];
          } else {
            steps = switchSteps || ACTION_STEPS[action]({ remote, branch, mode, pushArgs });
          }
          send('exit', await runSteps(repo.path, steps, send));
        } finally {
          busyRepos.delete(repo.path);
          send.end();
        }
      },
    },
  };
};
