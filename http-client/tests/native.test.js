// Interfaccia nativa: albero della sezione, richiesta aperta e salvata dallo stato, invio con la
// risposta conservata, ambienti, cartelle, utenze con il token e widget
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const http = require('http');
const { startServer } = require('../../testkit');

let srv, up, sec;
before(async () => {
  up = http.createServer((q, r) => { r.setHeader('content-type', 'application/json'); r.end(JSON.stringify({ path: q.url, method: q.method, auth: q.headers.authorization || null })); });
  await new Promise(ok => up.listen(0, '127.0.0.1', ok));
  srv = await startServer({ projects: [{ id: 'app', label: 'App', path: __dirname }] });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-test' } });
});
after(() => { srv.stop(); up.close(); });

const get = async (p, q = {}) => (await srv.request('GET', `/api/ext/http-client/native/${p}?` + new URLSearchParams(q))).json;
const op = async (name, body = {}) => {
  const r = await srv.request('POST', `/api/ext/http-client/native/${name}`, { body });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  return r.json.ui;
};

test('sezione, ambiente e albero', async () => {
  const ui = await op('saveSection', { id: '', label: 'API', baseUrl: `http://127.0.0.1:${up.address().port}`, vars: 'versione=v1\n# spenta=1', project: 'app' });
  sec = ui.set.sec;
  assert.ok(sec);
  const s = await get('section', { sec });
  assert.equal(s.label, 'API');
  assert.equal(s.hasProject, true);
  assert.deepEqual(s.vars.map(v => v.name), ['baseUrl', 'versione', 'spenta']);
  await op('saveEnv', { sec, id: '', label: 'Dev', baseUrl: '', vars: 'versione=v2' });
  const s2 = await get('section', { sec });
  assert.equal(s2.envList[0].active, true);
  assert.deepEqual(s2.vars.find(v => v.name === 'versione'), { name: 'versione', value: 'v2', env: true });
  assert.equal((await op('select', { sec })).set.env, s2.env);
  await op('saveFolder', { sec, id: '', label: 'Utenti' });
  const list = await get('sections', { sec });
  assert.equal(list.sections[0].open, true);
  assert.deepEqual(list.sections[0].rows.map(r => r.kind), ['folder']);
});

test('richiesta: nuova, modificata, inviata e salvata', async () => {
  const opened = (await op('newRequest', { sec, label: 'Utenti' })).set;
  assert.equal(opened.rMethod, 'GET');
  assert.equal(opened.rUrl, '{{baseUrl}}/');
  const draft = { sec, id: opened.req, label: 'Elenco', method: 'POST', url: '{{baseUrl}}/{{versione}}/users', bodyType: 'json', body: '{"a":1}',
    query: 'pagina=2\n# debug=1', headers: 'Accept: application/json', userType: '', file: '', form: '', folder: '' };
  await op('send', draft);
  const res = await get('response', { sec, req: opened.req });
  assert.equal(res.ok, true);
  assert.equal(res.statusText, '200 OK');
  assert.equal(res.tone, 'success');
  assert.equal(JSON.parse(res.body).path, '/v2/users?pagina=2');
  assert.match(res.body, /\n {2}"method": "POST"/);
  const saved = await op('save', draft);
  assert.equal(saved.toast.kind, 'success');
  const back = (await op('open', { sec, id: opened.req })).set;
  assert.equal(back.rLabel, 'Elenco');
  assert.equal(back.rQuery, 'pagina=2\n# debug=1');
  assert.equal(back.rHeaders, 'Accept: application/json');
  const rows = (await get('sections', { sec, req: opened.req })).sections[0].rows;
  assert.deepEqual(rows.find(r => r.kind === 'request'), { kind: 'request', request: true, id: opened.req, label: 'Elenco', method: 'POST', tone: 'warning', depth: 0, active: true });
  await op('send', { ...draft, url: 'http://127.0.0.1:1/x' });
  const failed = await get('response', { sec, req: opened.req });
  assert.equal(failed.failed, true);
  assert.match(failed.error.code, /^http-client\./);
});

test('utenze con il token incollato', async () => {
  await op('saveUser', { sec, id: '', label: 'admin', type: 'manual', header: '', format: '' });
  const users = await get('users', { sec });
  assert.equal(users.rows[0].manual, true);
  assert.equal(users.rows[0].hasToken, false);
  const uid = users.rows[0].id;
  await op('setToken', { sec, id: uid, token: 'abc123', expiresAt: '' });
  assert.equal((await get('users', { sec })).rows[0].hasToken, true);
  const r = (await op('newRequest', { sec, label: 'Me', userType: uid })).set;
  await op('send', { sec, id: r.req, label: 'Me', method: 'GET', url: '{{baseUrl}}/me', bodyType: 'none', body: '', query: '', headers: '', userType: uid, file: '', form: '', folder: '' });
  assert.equal(JSON.parse((await get('response', { sec, req: r.req })).body).auth, 'Bearer abc123');
  await op('forgetToken', { sec, id: uid });
  assert.equal((await get('users', { sec })).rows[0].hasToken, false);
  await op('saveUser', { sec, id: '', label: 'sso', type: 'oauth', issuer: 'https://id.example.invalid', clientId: 'kelbo', scope: 'openid', flow: 'pkce', redirectUri: 'http://127.0.0.1:8765/callback', header: '', format: '' });
  const conf = (await srv.request('GET', '/api/ext/http-client/sections')).json.find(x => x.id === sec);
  const sso = conf.userTypes.find(u => u.label === 'sso');
  await srv.request('PUT', `/api/ext/http-client/sections/${sec}/users/${sso.id}`, { body: { ...sso, auth: { ...sso.auth, container: 'lavoro' } } });
  await op('saveUser', { sec, id: sso.id, label: 'sso2', type: 'oauth', issuer: 'https://id.example.invalid', clientId: 'kelbo', scope: 'openid email', flow: 'code', redirectUri: 'http://127.0.0.1:8765/cb', header: '', format: '' });
  const kept = (await srv.request('GET', '/api/ext/http-client/sections')).json.find(x => x.id === sec).userTypes.find(u => u.id === sso.id);
  assert.equal(kept.label, 'sso2');
  assert.equal(kept.auth.scope, 'openid email');
  assert.equal(kept.auth.flow, 'code');
  assert.equal(kept.auth.redirectUri, 'http://127.0.0.1:8765/cb');
  assert.equal(kept.auth.container, 'lavoro');
  const tree = (await get('sections', { sec })).sections[0].rows;
  assert.deepEqual(tree.filter(x => x.kind === 'user').map(x => x.label), ['admin', 'sso2', null]);
});

test('widget e invio della richiesta salvata', async () => {
  const w = await get('widget', { project: 'app' });
  assert.ok(w.rows.length >= 2);
  const row = w.rows.find(x => x.label === 'Elenco');
  await op('sendSaved', { sec: row.sec, id: row.id });
  const again = await get('widget', { project: 'app' });
  assert.equal(again.rows.find(x => x.id === row.id).status, '200 OK');
  assert.equal((await get('widget', { project: 'altro' })).none, true);
  assert.ok((await get('projects')).options.some(o => o.value === 'app'));
});
