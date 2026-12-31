// API di Jira contro un finto Jira Cloud locale (KELBO_JIRA_TEST_URL): siti con il token cifrato,
// impostazioni del progetto, issue, inizio lavoro con il branch, transizioni, commenti, tempo
// lavorato, branch uniti nel principale, strumento MCP
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('jira', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, makeRepo, git, mcpClient } = kit;

const { jira, startJira, EMAIL, TOKEN, close } = require('./fake-jira');

const EXT = kit.build(path.join(__dirname, '..'));
let srv, repo;
before(async () => {
  const port = await startJira();
  repo = makeRepo(path.join(tmpDir(), 'shop'));
  srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: repo }, { id: 'nogit', label: 'Nogit', path: tmpDir() }] },
    { install: [EXT], env: { KELBO_JIRA_TEST_URL: `http://127.0.0.1:${port}` } });
});
after(() => { srv?.stop(); close(); });

const api = (method, p, body) => srv.request(method, `${p.startsWith('/vault') ? '/api/core' : '/api/ext/jira'}${p}`, { body });

test('siti: solo Jira Cloud, token cifrato con la master password', async () => {
  let r = await api('POST', '/sites', { url: 'acme.atlassian.net', email: EMAIL, token: TOKEN });
  assert.deepEqual([r.status, r.json.code], [423, 'core.vault_missing']);
  assert.equal((await api('POST', '/vault/init', { password: 'master-password-jira' })).status, 200);
  for (const url of ['https://evil.example', 'http://acme.atlassian.net', 'https://acme.atlassian.net.evil.example']) {
    r = await api('POST', '/sites', { url, email: EMAIL, token: TOKEN });
    assert.equal(r.json.code, 'jira.site_url', url);
  }
  assert.equal((await api('POST', '/sites', { url: 'acme.atlassian.net', email: 'no', token: TOKEN })).json.code, 'jira.email_invalid');
  assert.equal((await api('POST', '/sites', { url: 'acme.atlassian.net', email: EMAIL })).json.code, 'jira.token_required');
  r = await api('POST', '/sites', { url: 'Acme.atlassian.net/', email: EMAIL, token: TOKEN });
  assert.deepEqual(r.json, { id: 'acme', url: 'https://acme.atlassian.net', email: EMAIL });
  assert.equal((await api('POST', '/sites', { url: 'acme.atlassian.net', email: EMAIL, token: TOKEN })).status, 409);
  assert.doesNotMatch(JSON.stringify(srv.readConfig()), new RegExp(TOKEN));
  assert.ok(srv.readConfig().jiraSites[0].token.data);
  r = await api('GET', '/sites');
  assert.deepEqual(r.json.sites, [{ id: 'acme', url: 'https://acme.atlassian.net', email: EMAIL }]);
  r = await api('POST', '/sites/acme/test', {});
  assert.equal(r.json.displayName, 'Ada Lovelace');
  // email cambiata senza token: resta quello salvato
  assert.equal((await api('PUT', '/sites/acme', { url: 'acme.atlassian.net', email: EMAIL, token: '' })).status, 200);
  assert.equal((await api('POST', '/sites/acme/test', {})).status, 200);
});

test('impostazioni del progetto validate', async () => {
  let r = await api('GET', '/projects/shop');
  assert.equal(r.json.settings, null);
  assert.deepEqual([r.json.git.repo, r.json.git.branch], [true, 'main']);
  assert.equal((await api('GET', '/projects/shop/issues')).json.code, 'jira.not_configured');
  assert.equal((await api('PUT', '/projects/shop', { site: 'acme' })).json.code, 'jira.key_or_jql');
  assert.equal((await api('PUT', '/projects/shop', { site: 'acme', key: 'AB C' })).json.code, 'jira.project_key');
  assert.equal((await api('PUT', '/projects/shop', { site: 'acme', key: 'ABC', branchPattern: 'feat/{title}' })).json.code, 'jira.pattern_invalid');
  assert.equal((await api('PUT', '/projects/shop', { site: 'acme', jql: 'project = ABC order by rank' })).json.code, 'jira.jql_invalid');
  assert.equal((await api('PUT', '/projects/shop', { site: 'nope', key: 'ABC' })).status, 404);
  r = await api('PUT', '/projects/shop', { site: 'acme', key: 'abc', startTransition: 'In Progress', doneTransition: 'Done' });
  assert.equal(r.status, 200);
  assert.deepEqual(r.json.settings, { project: 'shop', site: 'acme', key: 'ABC', jql: '', branchPattern: 'features/{key}-{title}', startTransition: 'In Progress', doneTransition: 'Done', mainBranch: 'main', ignored: [] });
  assert.equal((await api('DELETE', '/sites/acme')).json.code, 'jira.site_in_use');
});

test('issue: mie, libere, dettaglio con descrizione, commenti e transizioni', async () => {
  let r = await api('GET', '/projects/shop/issues');
  assert.deepEqual(r.json.issues.map(i => [i.key, i.status, i.category]), [['ABC-1', 'To Do', 'new']]);
  const jql = jira.calls.findLast(c => c.url === '/rest/api/3/search/jql').body.jql;
  assert.equal(jql, 'project = "ABC" AND assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC');
  r = await api('GET', '/projects/shop/issues?scope=unassigned');
  assert.deepEqual(r.json.issues.map(i => i.key), ['ABC-2']);
  r = await api('POST', '/projects/shop/issues/ABC-2/assign', {});
  assert.equal(jira.assignee['ABC-2'], 'acc-1');
  r = await api('GET', '/projects/shop/issues/ABC-1');
  assert.equal(r.json.description, '### Criteri\n\n- colonne separate da ;');
  assert.equal(r.json.branchName, 'features/ABC-1-export-csv-degli-ordini');
  assert.deepEqual(r.json.transitions.map(x => x.to), ['In Progress', 'Done']);
  assert.equal((await api('GET', '/projects/shop/issues/abc-1')).json.code, 'jira.issue_key');
  assert.equal((await api('GET', '/projects/shop/issues/ABC-9')).json.code, 'jira.jira_not_found');
});

test('inizio lavoro: branch, assegnazione, transizione; nome del branch validato', async () => {
  assert.equal((await api('POST', '/projects/shop/issues/ABC-1/start', { branch: '--force' })).json.code, 'jira.branch_invalid');
  assert.equal((await api('POST', '/projects/shop/issues/ABC-1/start', { branch: 'a..b' })).json.code, 'jira.branch_invalid');
  assert.equal((await api('POST', '/projects/nogit/issues/ABC-1/start', { branch: 'x' })).status, 409); // non configurato
  // issue inesistente: nessun branch creato
  assert.equal((await api('POST', '/projects/shop/issues/ABC-9/start', { branch: 'features/ABC-9' })).status, 404);
  assert.doesNotMatch(git(repo, 'branch'), /ABC-9/);
  const r = await api('POST', '/projects/shop/issues/ABC-1/start', { branch: 'features/ABC-1-export-csv' });
  assert.deepEqual(r.json, { branch: 'features/ABC-1-export-csv', created: true, transition: 'Start', transitionMissing: false });
  assert.equal(git(repo, 'branch', '--show-current').trim(), 'features/ABC-1-export-csv');
  assert.equal(jira.status['ABC-1'], 'In Progress');
  const g = (await api('GET', '/projects/shop')).json.git;
  assert.deepEqual([g.branch, g.key], ['features/ABC-1-export-csv', 'ABC-1']);
});

test('commenti con i link, tempo lavorato', async () => {
  assert.equal((await api('POST', '/projects/shop/issues/ABC-1/comment', { text: '  ' })).json.code, 'jira.comment_required');
  let r = await api('POST', '/projects/shop/issues/ABC-1/comment', { text: 'Branch: https://github.com/acme/shop/tree/x\nfatto' });
  assert.equal(r.json.comments[0].text, 'Branch: https://github.com/acme/shop/tree/x\n\nfatto');
  const sent = jira.comments['ABC-1'][0].body;
  assert.equal(sent.content[0].content[1].marks[0].attrs.href, 'https://github.com/acme/shop/tree/x');
  assert.equal((await api('POST', '/projects/shop/issues/ABC-1/worklog', { minutes: 0 })).json.code, 'jira.minutes_invalid');
  assert.equal((await api('POST', '/projects/shop/issues/ABC-1/worklog', { minutes: 30, started: 'ieri' })).json.code, 'jira.started_invalid');
  r = await api('POST', '/projects/shop/issues/ABC-1/worklog', { minutes: 30, started: '2026-12-31T09:00Z', comment: 'export' });
  assert.equal(r.status, 200);
  assert.deepEqual([jira.worklogs[0].timeSpentSeconds, jira.worklogs[0].started], [1800, '2026-12-31T09:00:00.000+0000']);
});

test('branch unito nel principale: proposta di chiusura, poi chiusa o ignorata', async () => {
  fs.writeFileSync(path.join(repo, 'export.csv'), 'a;b\n');
  git(repo, 'add', '.'); git(repo, 'commit', '-qm', 'export');
  git(repo, 'switch', '-q', 'main'); git(repo, 'merge', '-q', '--no-ff', '-m', 'merge', 'features/ABC-1-export-csv');
  git(repo, 'branch', 'features/ABC-2-login'); // senza commit: anche lui "unito"
  let r = await api('GET', '/projects/shop/finished');
  assert.deepEqual(r.json.branches.map(b => [b.key, b.reason]).sort(), [['ABC-1', 'merged'], ['ABC-2', 'merged']]);
  r = await api('POST', '/projects/shop/issues/ABC-1/finish', {});
  assert.deepEqual(r.json, { transition: 'Done' });
  assert.equal(jira.status['ABC-1'], 'Done');
  assert.equal((await api('POST', '/projects/shop/issues/ABC-2/ignore', {})).status, 200);
  r = await api('GET', '/projects/shop/finished');
  assert.deepEqual(r.json.branches, []);
});

test('strumento MCP jira_issue, token sbagliato, vault bloccato', async () => {
  const client = await mcpClient(srv);
  try {
    const { tools } = await client.listTools();
    assert.equal(tools.find(t => t.name === 'jira_issue')?.annotations.readOnlyHint, true);
    const r = await client.callTool({ name: 'jira_issue', arguments: { key: 'ABC-1' } });
    assert.equal(r.structuredContent.summary, 'Export CSV degli ordini');
    assert.match(r.structuredContent.description, /colonne separate/);
    assert.equal(r.structuredContent.comments.length, 1);
  } finally { await client.close(); }
  assert.equal((await api('PUT', '/sites/acme', { url: 'acme.atlassian.net', email: EMAIL, token: 'sbagliato' })).status, 200);
  assert.equal((await api('GET', '/projects/shop/issues')).json.code, 'jira.jira_auth');
  assert.equal((await api('POST', '/vault/lock', {})).status, 200);
  assert.equal((await api('GET', '/projects/shop/issues')).status, 423);
});
