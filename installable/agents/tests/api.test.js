// Agenti: configurazione con le sue regole ed esportazione, istruzioni per progetto e sezione,
// avvio nel terminale (servizio openSession) con gli argomenti del tipo, il server MCP di Kelbo e
// il contesto, senza che una shell rilegga il comando
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('agents', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, parseSse } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
const TERMINAL = kit.build(path.join(__dirname, '..', '..', 'terminal'));
const unix = process.platform !== 'win32';
let srv, dir, fake;
const api = (m, p, body) => srv.request(m, `/api/ext/agents${p}`, body !== undefined ? { body } : {});
const sleep = ms => new Promise(r => setTimeout(r, ms));

// testo di una sessione del terminale finché compare `until`
async function output(id, until, ms = 8000) {
  const ctrl = new AbortController();
  const res = await fetch(`http://127.0.0.1:${srv.port}/api/ext/terminal/sessions/${id}/stream`, { signal: ctrl.signal, headers: { Host: `127.0.0.1:${srv.port}` } });
  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let raw = '';
  const end = Date.now() + ms;
  try {
    while (Date.now() < end) {
      const { value, done } = await Promise.race([reader.read(), sleep(200).then(() => ({ value: null, done: false }))]);
      if (done) break;
      if (value) raw += dec.decode(value, { stream: true });
      if (parseSse(raw).filter(e => e.type === 'data').map(e => e.data).join('').includes(until)) break;
    }
  } finally { ctrl.abort(); }
  return parseSse(raw).filter(e => e.type === 'data').map(e => e.data).join('').replace(/\r/g, '');
}

before(async () => {
  dir = tmpDir('kelbo-agents-');
  // un "agente" finto: stampa i suoi argomenti, uno per riga tra [ ], e due variabili
  fake = path.join(tmpDir('kelbo-agents-bin-'), 'claude');
  fs.writeFileSync(fake, '#!/bin/sh\nfor a in "$@"; do printf "[%s]\\n" "$a"; done\nprintf "env:%s:%s:%s\\n" "$KELBO_A" "$GEMINI_CLI_SYSTEM_DEFAULTS_PATH" "$COPILOT_CUSTOM_INSTRUCTIONS_DIRS"\necho FINE\n');
  fs.chmodSync(fake, 0o755);
  // shell di login: /bin/sh, non quella di chi lancia i test (qui si provano argomenti e ambiente
  // dell'agente, non i profili della shell: quelli dei runner della CI non lasciano output)
  srv = await startServer({ projects: [{ id: 'demo', label: 'Demo', path: dir }] }, { install: [TERMINAL, EXT], env: { SHELL: '/bin/sh' } });
});
after(() => srv?.stop());

test('attiva, con il terminale', async () => {
  const ext = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'agents');
  assert.equal(ext.state, 'ok', JSON.stringify(ext));
  const r = (await api('GET', '/agents')).json;
  assert.deepEqual([r.agents, r.profiles, r.terminal, r.terminalReady], [[], ['claude', 'codex', 'gemini', 'copilot', 'other'], true, true]);
  // pulsante nell'header che apre la configurazione nel dialog (nessuna pagina)
  assert.deepEqual([ext.position, ext.icon, ext.frontend.panel], ['header', 'sparkles', false]);
  // add-on del Database (db-client è incluso) attivo; quello dell'editor no, qui non è installato
  assert.deepEqual(ext.addons.map(x => [x.host, x.active, x.points]), [['editor', false, ['dock', 'actions']], ['db-client', true, ['database-menu', 'table-menu', 'connection-actions']]]);
});

test('agenti: regole, tipo dal comando, esportazione', async () => {
  const ok = { id: 'ag01abcd', name: 'Mio agente', command: 'claude --model opus' };
  let r = await api('PUT', '/agents', { agents: [ok] });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual(r.json.agents[0], { ...ok, profile: 'claude', mcp: true, mention: '@{path}', mentionLines: '@{path}#{start}-{end}' });
  for (const [bad, code] of [[{ ...ok, name: '' }, 'agent_name'], [{ ...ok, command: 'a\nrm -rf' }, 'agent_command'], [{ ...ok, command: 'claude "aperto' }, 'agent_command'],
    [{ ...ok, profile: 'x' }, 'agent_profile'], [{ ...ok, mention: 'x\u0007' }, 'agent_mention'], [{ ...ok, id: '../x' }, 'agent_name'], [{ ...ok, commands: [{ label: 'x', key: 'f13' }] }, 'agent_commands']]) {
    r = await api('PUT', '/agents', { agents: [bad] });
    assert.equal(r.json.code, `agents.${code}`, JSON.stringify(bad));
  }
  assert.equal((await api('PUT', '/agents', { agents: [ok, ok] })).json.code, 'agents.agents_invalid');
  r = await api('PUT', '/agents', { agents: [{ ...ok, profile: 'other', mcp: false, commands: [{ label: 'Modo', key: 'shift-tab' }] }] });
  assert.deepEqual([r.json.agents[0].profile, r.json.agents[0].mcp, r.json.agents[0].commands.length], ['other', false, 1]);
  const ex = await srv.request('GET', '/api/core/config/export?sections=agents');
  assert.equal(JSON.parse(ex.text).agents.agents[0].name, 'Mio agente');
});

test('istruzioni per progetto e sezione', async () => {
  let r = await api('PUT', '/prompts', { project: 'demo', section: 'db-client', prompt: 'Lavora sul database "shop".\nSolo lettura.' });
  assert.equal(r.status, 200, r.text);
  assert.deepEqual((await api('GET', '/prompts?project=demo')).json.prompts, { 'db-client': 'Lavora sul database "shop".\nSolo lettura.' });
  assert.equal((await api('PUT', '/prompts', { project: 'demo', section: 'DB', prompt: 'x' })).json.code, 'agents.section_invalid');
  assert.equal((await api('PUT', '/prompts', { project: 'nope', section: 'db', prompt: 'x' })).json.code, 'agents.project_not_found');
  assert.equal((await api('PUT', '/prompts', { project: 'demo', section: 'db', prompt: 'a\u0001' })).json.code, 'agents.prompt_invalid');
  assert.equal((await api('GET', '/prompts?project=..%2Fx')).status, 404);
  // vuote: tolte
  r = await api('PUT', '/prompts', { project: 'demo', section: 'tmp', prompt: 'x' });
  r = await api('PUT', '/prompts', { project: 'demo', section: 'tmp', prompt: '' });
  assert.deepEqual(Object.keys(r.json.prompts), ['db-client']);
});

test('avvio: argomenti del tipo, istruzioni del progetto, contesto, MCP di Kelbo', { skip: !unix && 'shell POSIX' }, async () => {
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: `KELBO_A=uno ${fake} --x 'a b'`, profile: 'claude' }] });
  let r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', section: 'db-client', prompt: 'predefinite', context: { connection: 'shop', table: 'orders' } });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.json.mcp, true);
  assert.deepEqual([r.json.session.title, r.json.session.tag, r.json.session.projectId], ['Finto · Demo', 'agents:ag01abcd:db-client', 'demo']);
  const text = await output(r.json.session.id, 'FINE');
  const args = [...text.matchAll(/^\[([\s\S]*?)\]$/gm)].map(m => m[1]);
  // senza output: lo stato della sessione (shell, uscita) per capire perché
  const state = async () => JSON.stringify((await srv.request('GET', '/api/ext/terminal/sessions')).json.sessions.find(x => x.id === r.json.session.id));
  assert.deepEqual(args.slice(0, 3), ['--x', 'a b', '--mcp-config'], text || `nessun output: ${await state()}`);
  // configurazione MCP: il ponte kelbo mcp, nessun token
  const cfg = JSON.parse(fs.readFileSync(args[3], 'utf8'));
  assert.deepEqual(cfg.mcpServers.kelbo.args, ['mcp']);
  assert.equal(cfg.mcpServers.kelbo.env.KELBO_PORT, String(srv.port));
  assert.doesNotMatch(JSON.stringify(cfg), /token/i);
  // istruzioni: quelle scritte per il progetto (non le predefinite), poi il contesto
  assert.equal(args[4], '--append-system-prompt');
  assert.match(text, /Lavora sul database "shop"\.\nSolo lettura\.\n\nContext from Kelbo[^\n]*\n- project: Demo \(/);
  assert.match(text, /- connection: shop\n- table: orders\]/);
  assert.doesNotMatch(text, /predefinite/);
  assert.match(text, /env:uno::\n/);
  // stessa sessione? la pagina la ritrova dall'etichetta; una nuova ne apre un'altra
  const sessions = (await srv.request('GET', '/api/ext/terminal/sessions')).json.sessions;
  assert.ok(sessions.some(s => s.tag === 'agents:ag01abcd:db-client'));
  await srv.request('POST', `/api/ext/terminal/sessions/${r.json.session.id}/close`, {});

  // tipo gemini: primo messaggio e MCP nelle impostazioni predefinite di sistema
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: fake, profile: 'gemini' }] });
  r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', prompt: 'ciao' });
  let out = await output(r.json.session.id, 'FINE');
  assert.match(out, /\[-i\]\n\[ciao\n\nContext from Kelbo/);
  assert.match(out, /env::[^\n]*gemini-defaults\.json:\n/);
  await srv.request('POST', `/api/ext/terminal/sessions/${r.json.session.id}/close`, {});

  // tipo copilot: MCP in più da un file, istruzioni in un AGENTS.md di una cartella per le istruzioni
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: fake, profile: 'copilot' }] });
  r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', prompt: 'ciao copilot' });
  out = await output(r.json.session.id, 'FINE');
  const cargs = [...out.matchAll(/^\[([\s\S]*?)\]$/gm)].map(m => m[1]);
  assert.equal(cargs[0], '--additional-mcp-config');
  const ccfg = JSON.parse(fs.readFileSync(cargs[1].slice(1), 'utf8'));
  assert.deepEqual([ccfg.mcpServers.kelbo.type, ccfg.mcpServers.kelbo.tools, ccfg.mcpServers.kelbo.args], ['local', ['*'], ['mcp']]);
  const idir = /env:::([^\n]+)\n/.exec(out)?.[1];
  assert.ok(idir, out);
  assert.match(fs.readFileSync(path.join(idir, 'AGENTS.md'), 'utf8'), /^ciao copilot\n\nContext from Kelbo/);
  await srv.request('POST', `/api/ext/terminal/sessions/${r.json.session.id}/close`, {});

  // altro, senza MCP e senza istruzioni: solo il comando; il pre-prompt torna da incollare
  await api('PUT', '/agents', { agents: [{ id: 'ag01abcd', name: 'Finto', command: fake, profile: 'other', mcp: false }] });
  r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', title: 'Altro' });
  assert.deepEqual([r.json.input, r.json.mcp, r.json.session.title], [null, false, 'Finto · Altro']);
  out = await output(r.json.session.id, 'FINE');
  assert.doesNotMatch(out, /^\[/m);
  await srv.request('POST', `/api/ext/terminal/sessions/${r.json.session.id}/close`, {});
  r = await api('POST', '/start', { agent: 'ag01abcd', project: 'demo', section: 'notes', prompt: 'scrivi' });
  assert.match(r.json.input, /^scrivi\n\nContext from Kelbo/);
  await srv.request('POST', `/api/ext/terminal/sessions/${r.json.session.id}/close`, {});

  for (const [body, code] of [[{ agent: 'nope', project: 'demo' }, 'agent_missing'], [{ agent: 'ag01abcd', project: 'nope' }, 'project_not_found'],
    [{ agent: 'ag01abcd', project: 'demo', section: '../x' }, 'section_invalid'], [{ agent: 'ag01abcd', project: 'demo', context: { 'a b': 'x' } }, 'context_invalid'],
    [{ agent: 'ag01abcd', project: 'demo', context: { a: 'x\ny' } }, 'context_invalid'], [{ agent: 'ag01abcd', project: 'demo', prompt: 'a\u0000' }, 'prompt_invalid']]) {
    r = await api('POST', '/start', body);
    assert.equal(r.json.code, `agents.${code}`, JSON.stringify(body));
  }
});
