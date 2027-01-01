// Conversazioni: l'id della conversazione dell'agente nel registro di agents, l'elenco delle
// precedenti dai file dell'agente, la ripresa e la riapertura dopo un riavvio di Kelbo
const { test, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('agents', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
const TERMINAL = kit.build(path.join(__dirname, '..', '..', 'terminal'));
const unix = process.platform !== 'win32';
const sleep = ms => new Promise(r => setTimeout(r, ms));
let srv;
after(() => srv?.stop());

test('riapertura dopo un riavvio e conversazioni precedenti', { skip: !unix && 'shell POSIX', timeout: 120000 }, async () => {
  const dir = tmpDir('kelbo-agents-');
  const claudeDir = tmpDir('kelbo-agents-claude-');
  const log = path.join(tmpDir('kelbo-agents-log-'), 'argv.log');
  // "Claude Code" finto: scrive la conversazione (--session-id) come il vero, annota gli argomenti
  // e resta aperto
  const fake = path.join(tmpDir('kelbo-agents-bin-'), 'claude');
  fs.writeFileSync(fake, `#!/bin/sh
echo "$*" >> '${log}'
id=""; prev=""
for a in "$@"; do [ "$prev" = "--session-id" ] && id="$a"; prev="$a"; done
if [ -n "$id" ]; then mkdir -p "$CLAUDE_CONFIG_DIR/projects/p"; printf '{"type":"user","message":{"role":"user","content":"Sistema il login"}}\\n' > "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl"; fi
echo PRONTO; sleep 600
`);
  fs.chmodSync(fake, 0o755);
  const opts = { install: [TERMINAL, EXT], env: { SHELL: '/bin/sh', CLAUDE_CONFIG_DIR: claudeDir } };
  srv = await startServer({ projects: [{ id: 'demo', label: 'Demo', path: dir }] }, opts);
  const api = (m, p, body) => srv.request(m, `/api/ext/agents${p}`, body !== undefined ? { body } : {});
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: fake, profile: 'claude' }] });
  const r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', section: 'editor' });
  assert.equal(r.status, 200, r.text);
  const uuid = /--session-id ([0-9a-f-]{36})/.exec(await waitFor(() => read(log), /--session-id/))[1];
  // l'elenco dei file di Claude Code: la conversazione ripresa dal progetto
  // (la cartella dei progetti di Claude Code viene dal percorso: qui il finto usa "p", quindi
  // nell'elenco non c'è, ma la ripresa si fa lo stesso dal registro)
  const home = srv.home; const config = srv.configPath;
  await srv.stop();
  srv = await startServer({ projects: [] }, { ...opts, env: { ...opts.env, KELBO_HOME: home, KELBO_CONFIG: config } });
  // riaperta con --resume e la stessa etichetta (la sezione dell'editor la ritrova)
  await waitFor(() => read(log), new RegExp(`--resume ${uuid}`), 30000);
  const sessions = await waitFor(async () => (await srv.request('GET', '/api/ext/terminal/sessions')).json.sessions, s => s.some(x => x.tag === 'agents:ag01abcd:editor'), 10000);
  const s = sessions.find(x => x.tag === 'agents:ag01abcd:editor');
  assert.equal(s.projectId, 'demo');
  // chiusa dalla pagina: al prossimo riavvio non si riapre
  const api2 = (m, p, body) => srv.request(m, `/api/ext/agents${p}`, body !== undefined ? { body } : {});
  assert.equal((await api2('POST', '/closed', { session: s.id })).status, 200);
  await srv.request('POST', `/api/ext/terminal/sessions/${s.id}/close`, {});
  // ripresa a mano di un id non valido: rifiutata
  assert.equal((await api2('POST', '/resume', { agent: 'ag01abcd', project: 'demo', id: '--yolo' })).status, 400);
  await srv.stop();
  const before = read(log).split('\n').length;
  srv = await startServer({ projects: [] }, { ...opts, env: { ...opts.env, KELBO_HOME: home, KELBO_CONFIG: config } });
  await sleep(6000);
  assert.equal(read(log).split('\n').length, before, read(log));
});

test('conversazioni precedenti dai file di Claude Code', { skip: !unix && 'shell POSIX', timeout: 60000 }, async () => {
  const dir = fs.realpathSync(tmpDir('kelbo-agents-'));
  const claudeDir = tmpDir('kelbo-agents-claude-');
  const proj = path.join(claudeDir, 'projects', dir.replace(/[^A-Za-z0-9]/g, '-'));
  fs.mkdirSync(proj, { recursive: true });
  const id = '11111111-2222-4333-8444-555555555555';
  fs.writeFileSync(path.join(proj, `${id}.jsonl`), [{ type: 'user', message: { role: 'user', content: 'Aggiungi la paginazione' } }, { type: 'summary', summary: 'Paginazione degli ordini' }].map(x => JSON.stringify(x)).join('\n') + '\n');
  srv?.stop();
  srv = await startServer({ projects: [{ id: 'demo', label: 'Demo', path: dir }] }, { install: [TERMINAL, EXT], env: { SHELL: '/bin/sh', CLAUDE_CONFIG_DIR: claudeDir } });
  const api = (m, p, body) => srv.request(m, `/api/ext/agents${p}`, body !== undefined ? { body } : {});
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: 'claude', profile: 'claude' }] });
  const r = await api('GET', '/history?project=demo');
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.conversations.map(c => [c.agent, c.id, c.title, c.session]), [['ag01abcd', id, 'Paginazione degli ordini', null]]);
  assert.equal((await api('GET', '/history?project=nessuno')).status, 404);
});

function read(f) { try { return fs.readFileSync(f, 'utf8'); } catch { return ''; } }
async function waitFor(get, ok, ms = 10000) {
  const end = Date.now() + ms;
  let v;
  while (Date.now() < end) {
    v = await get();
    if (ok instanceof RegExp ? ok.test(v) : ok(v)) return v;
    await sleep(300);
  }
  assert.fail(`non arrivato: ${typeof v === 'string' ? v : JSON.stringify(v)}`);
}
