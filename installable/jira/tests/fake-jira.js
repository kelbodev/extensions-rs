// Finto Jira Cloud per i test e le prove nel browser: REST API v3 con Basic auth
const http = require('http');

const EMAIL = 'ada@example.invalid', TOKEN = 'tok-segreto-123';
const AUTH = `Basic ${Buffer.from(`${EMAIL}:${TOKEN}`).toString('base64')}`;

// ---- finto Jira ----
const jira = { calls: [], comments: { 'ABC-1': [] }, worklogs: [], assignee: { 'ABC-1': 'acc-1', 'ABC-2': null }, status: { 'ABC-1': 'To Do', 'ABC-2': 'To Do' } };
const cat = s => (s === 'Done' ? 'done' : s === 'In Progress' ? 'indeterminate' : 'new');
const issue = key => ({ key, fields: {
  summary: key === 'ABC-1' ? 'Export CSV degli ordini' : 'Pagina di login', status: { name: jira.status[key], statusCategory: { key: cat(jira.status[key]) } },
  assignee: jira.assignee[key] ? { accountId: jira.assignee[key], displayName: 'Ada' } : null, issuetype: { name: 'Task' }, priority: { name: 'Medium' },
  updated: '2026-12-30T10:00:00.000+0000', labels: ['web'], reporter: { displayName: 'Bob' },
  description: { type: 'doc', content: [{ type: 'heading', attrs: { level: 3 }, content: [{ type: 'text', text: 'Criteri' }] }, { type: 'bulletList', content: [{ type: 'listItem', content: [{ type: 'paragraph', content: [{ type: 'text', text: 'colonne separate da ;' }] }] }] }] },
} });
let fake;
function startJira() {
  fake = http.createServer((req, res) => {
    let raw = '';
    req.on('data', c => { raw += c; });
    req.on('end', () => {
      const body = raw ? JSON.parse(raw) : null;
      jira.calls.push({ method: req.method, url: req.url, body });
      const send = (status, data) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(data === undefined ? '' : JSON.stringify(data)); };
      if (req.headers.authorization !== AUTH) return send(401, { errorMessages: ['unauthorized'] });
      const u = new URL(req.url, 'http://x');
      let m;
      if (u.pathname === '/rest/api/3/myself') return send(200, { accountId: 'acc-1', displayName: 'Ada Lovelace', emailAddress: EMAIL });
      if (u.pathname === '/rest/api/3/search/jql') {
        const keys = Object.keys(jira.status).filter(k => {
          if (/key in/.test(body.jql)) return body.jql.includes(`"${k}"`);
          if (jira.status[k] === 'Done') return false;
          return /currentUser/.test(body.jql) ? jira.assignee[k] === 'acc-1' : !jira.assignee[k];
        });
        return send(200, { issues: keys.map(issue) });
      }
      if ((m = u.pathname.match(/^\/rest\/api\/3\/issue\/([A-Z]+-\d+)(\/.*)?$/))) {
        const [, key, rest = ''] = m;
        if (!jira.status[key]) return send(404, { errorMessages: ['Issue does not exist'] });
        if (!rest && req.method === 'GET') return send(200, issue(key));
        if (rest === '/comment' && req.method === 'GET') return send(200, { comments: [...jira.comments[key] || []].reverse() });
        if (rest === '/comment') { (jira.comments[key] ||= []).push({ author: { displayName: 'Ada' }, created: '2026-12-31T09:00:00.000+0000', body: body.body }); return send(201, {}); }
        if (rest === '/assignee') { jira.assignee[key] = body.accountId; return send(204); }
        if (rest === '/transitions' && req.method === 'GET') return send(200, { transitions: [{ id: '11', name: 'Start', to: { name: 'In Progress' } }, { id: '31', name: 'Done', to: { name: 'Done' } }] });
        if (rest === '/transitions') { jira.status[key] = body.transition.id === '11' ? 'In Progress' : 'Done'; return send(204); }
        if (rest === '/worklog') { if (!body.timeSpentSeconds) return send(400, { errors: { timeSpent: 'required' } }); jira.worklogs.push({ key, ...body }); return send(201, {}); }
      }
      send(404, { errorMessages: ['nope'] });
    });
  });
  return new Promise(r => fake.listen(0, '127.0.0.1', () => r(fake.address().port)));
}

module.exports = { jira, startJira, EMAIL, TOKEN, close: () => fake?.close() };
