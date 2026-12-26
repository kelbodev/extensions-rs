// Interfaccia nativa: viste, scelta dei file, commit nel job, diff con annullamento del blocco,
// editor dei conflitti e widget
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { startServer, tmpDir, makeRepo, git } = require('../../testkit');

let srv, repo;
const id = 'r';
before(async () => {
  repo = makeRepo(path.join(tmpDir(), 'repo'));
  fs.writeFileSync(path.join(repo, 'a.txt'), 'uno\ndue\ntre\nquattro\ncinque\nsei\nsette\notto\nnove\ndieci\n');
  git(repo, 'add', '-A'); git(repo, '-c', 'user.name=T', '-c', 'user.email=t@example.invalid', 'commit', '-qm', 'righe');
  git(repo, 'config', 'user.name', 'T'); git(repo, 'config', 'user.email', 't@example.invalid');
  srv = await startServer({ projects: [{ id, label: 'Repo', path: repo }] });
});
after(() => srv.stop());

const get = async (p, q = {}) => (await srv.request('GET', `/api/ext/git/native/${p}?` + new URLSearchParams({ repo: id, ...q }))).json;
const op = (name, body = {}) => srv.request('POST', `/api/ext/git/native/${name}`, { body: { repo: id, ...body } });
async function waitJob() {
  for (let i = 0; i < 100; i++) {
    const j = await get('job', { repo: id });
    if (j.done) return j;
    await new Promise(r => setTimeout(r, 100));
  }
  throw new Error('job non finito');
}

test('vista, log e branch', async () => {
  const r = await get('repos');
  assert.deepEqual(r.repos.map(x => x.id), [id]);
  const v = await get('view');
  assert.equal(v.branch, 'main');
  assert.equal(v.hasFiles, false);
  const log = await get('log');
  assert.equal(log.entries[0].subject, 'righe');
  assert.equal(log.entries[0].refs[0].tone, 'success');
  const b = await get('branches');
  assert.equal(b.local.find(x => x.name === 'main').current, true);
});

test('scelta dei file e commit nel job', async () => {
  fs.writeFileSync(path.join(repo, 'n1.txt'), '1');
  fs.writeFileSync(path.join(repo, 'n2.txt'), '2');
  let v = await get('view');
  assert.equal(v.count, 2);
  assert.equal(v.files[0].label, 'U');
  assert.equal((await op('pick', { file: 'n1.txt' })).status, 200);
  v = await get('view');
  assert.equal(v.picked, 1);
  assert.equal(v.files.find(f => f.name === 'n1.txt').picked, true);
  assert.equal((await op('commit', { message: '  ' })).status, 400);
  const r = await op('commit', { message: 'solo n1' });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.equal(r.json.ui.open, 'job');
  const j = await waitJob();
  assert.equal(j.ok, true, j.text);
  v = await get('view');
  assert.deepEqual(v.files.map(f => f.name), ['n2.txt']);
  assert.equal(v.picked, 0);
  const c = await get('commit', { hash: (await get('log')).entries[0].hash });
  assert.deepEqual(c.files.map(f => f.name), ['n1.txt']);
  fs.rmSync(path.join(repo, 'n2.txt'));
});

test('azioni non ammesse e validazione del branch', async () => {
  assert.equal((await op('action', { action: 'rm' })).status, 400);
  const r = await op('action', { action: 'checkout', branch: '--upload-pack=x' });
  assert.equal(r.status, 400);
});

test('nuovo branch con modifiche: conferma con lo stash', async () => {
  fs.writeFileSync(path.join(repo, 'a.txt'), 'UNO\ndue\ntre\nquattro\ncinque\nsei\nsette\notto\nnove\nDIECI\n');
  const r = await op('action', { action: 'checkout_new', branch: 'feature/x', startPoint: 'main' });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.equal(r.json.ui.confirm.title, 'dirty.title');
  assert.equal(r.json.ui.then.body.stash, true);
  assert.match(r.json.ui.confirm.code, /a\.txt/);
});

test('diff con le righe e annullamento di un blocco', async () => {
  const d = await get('diff', { file: 'a.txt' });
  assert.equal(d.working, true);
  const reverts = d.rows.filter(x => x.revert);
  assert.equal(reverts.length, 2);
  assert.equal(d.rows.find(x => x.sign === '+').text, 'UNO');
  const r = await op('revertBlock', { file: 'a.txt', h: reverts[0].h, b: reverts[0].b, all: false });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.equal(fs.readFileSync(path.join(repo, 'a.txt'), 'utf8').split('\n')[0], 'uno');
  assert.equal(fs.readFileSync(path.join(repo, 'a.txt'), 'utf8').split('\n')[9], 'DIECI');
  assert.equal((await op('revert', { file: 'a.txt' })).status, 200);
  assert.equal((await get('view')).hasFiles, false);
});

test('conflitto: scelte per blocco e risoluzione', async () => {
  git(repo, 'checkout', '-q', '-b', 'altro');
  fs.writeFileSync(path.join(repo, 'a.txt'), 'uno\nLORO\ntre\nquattro\ncinque\nsei\nsette\notto\nnove\ndieci\n');
  git(repo, 'commit', '-qam', 'loro');
  git(repo, 'checkout', '-q', 'main');
  fs.writeFileSync(path.join(repo, 'a.txt'), 'uno\nNOSTRA\ntre\nquattro\ncinque\nsei\nsette\notto\nnove\ndieci\n');
  git(repo, 'commit', '-qam', 'nostra');
  const m = await op('action', { action: 'merge', branch: 'altro' });
  assert.equal(m.status, 200, JSON.stringify(m.json));
  const j = await waitJob();
  assert.equal(j.failed, true);
  const v = await get('view');
  assert.equal(v.merging, true);
  assert.deepEqual(v.conflicts, ['a.txt']);
  let c = await get('conflict', { file: 'a.txt' });
  assert.equal(c.count, 1);
  assert.equal(c.conflicts[0].ours, 'NOSTRA');
  assert.equal(c.conflicts[0].theirs, 'LORO');
  assert.equal((await op('choose', { file: 'a.txt', i: 0, choice: 'x' })).status, 400);
  await op('choose', { file: 'a.txt', i: 0, choice: 'theirs-ours' });
  c = await get('conflict', { file: 'a.txt' });
  assert.equal(c.allDone, true);
  assert.match(c.result, /^uno\nLORO\nNOSTRA\ntre/);
  const r = await op('resolve', { file: 'a.txt' });
  assert.equal(r.status, 200, JSON.stringify(r.json));
  assert.equal((await get('view')).hasConflicts, false);
  assert.equal((await op('action', { action: 'merge_continue' })).status, 200);
  assert.equal((await waitJob()).ok, true);
  assert.equal((await get('view')).merging, false);
});

test('widget del progetto', async () => {
  const w = (await srv.request('GET', `/api/ext/git/native/widget?project=${id}`)).json;
  assert.equal(w.branch, 'main');
  assert.equal(w.clean, true);
  assert.ok(w.recent.length > 0);
  const none = (await srv.request('GET', '/api/ext/git/native/widget?project=nessuno')).json;
  assert.equal(none.none, true);
});
