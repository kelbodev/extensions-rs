// Language server PHP con l'editor: un progetto CodeIgniter 3, uno CodeIgniter 4 (framework ridotto
// all'essenziale) e uno PHP qualsiasi. Più la generazione degli stub, senza server.
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const http = require('http');
const kit = require('../../testkit');
// con l'editor, che è in Rust (Kelbo 3): senza Kelbo 3 i test si saltano
if (kit.missing) { test('language server', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;
const codeigniter = require('../codeigniter');

const EXT = path.join(__dirname, '..');
const EDITOR = kit.build(path.join(__dirname, '..', '..', 'editor'));
let srv;
const dirs = {};
const post = (project, op, body) => srv.request('POST', `/api/ext/editor/projects/${project}/lsp/${op}`, { body });

// eventi SSE del progetto finché non arriva quello cercato
function waitEvent(project, match, timeout = 60000) {
  return new Promise((ok, fail) => {
    const req = http.get({ host: '127.0.0.1', port: srv.port, path: `/api/ext/editor/projects/${project}/lsp/events`, headers: { Accept: 'text/event-stream', Host: `127.0.0.1:${srv.port}` } }, res => {
      let buf = '';
      res.setEncoding('utf8').on('data', d => {
        buf += d;
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const line = buf.slice(0, i).split('\n').find(l => l.startsWith('data: '));
          buf = buf.slice(i + 2);
          if (!line) continue;
          const ev = JSON.parse(line.slice(6));
          if (match(ev)) { clearTimeout(timer); req.destroy(); ok(ev); return; }
        }
      });
    });
    req.on('error', () => {});
    const timer = setTimeout(() => { req.destroy(); fail(new Error('no event')); }, timeout);
  });
}

function write(root, files) {
  for (const [rel, text] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(root, rel)), { recursive: true });
    fs.writeFileSync(path.join(root, rel), text);
  }
}

const CI3 = {
  'index.php': "<?php\n$system_path = 'system';\n$application_folder = 'application';\n",
  'system/core/CodeIgniter.php': "<?php\ndefine('CI_VERSION', '3.1.13');\n",
  'system/core/Controller.php': '<?php\nclass CI_Controller {\n\tpublic function __construct() {}\n}\n',
  'system/core/Model.php': '<?php\nclass CI_Model {\n\tpublic function __get($key) { return null; }\n}\n',
  'system/core/Loader.php': '<?php\nclass CI_Loader {\n\tpublic function model($model, $name = \'\', $db_conn = FALSE) { return $this; }\n\tpublic function library($library, $params = NULL, $object_name = NULL) { return $this; }\n}\n',
  'system/core/Input.php': '<?php\nclass CI_Input {\n\tpublic function post($index = NULL) { return null; }\n}\n',
  'system/libraries/Session/Session.php': '<?php\nclass CI_Session {\n\tpublic function userdata($key = NULL) { return null; }\n}\n',
  'system/database/DB_query_builder.php': '<?php\nclass CI_DB_query_builder {\n\tpublic function get($table = \'\') { return $this; }\n}\n',
  'application/config/config.php': "<?php\n$config['subclass_prefix'] = 'MY_';\n",
  'application/core/MY_Input.php': '<?php\nclass MY_Input extends CI_Input {\n\tpublic function json() { return []; }\n}\n',
  'application/models/User_model.php': '<?php\nclass User_model extends CI_Model {\n\t/** Utente per id */\n\tpublic function find(int $id): array { return []; }\n}\n',
  'application/models/admin/Role_model.php': '<?php\nclass Role_model extends CI_Model {\n\tpublic function all(): array { return []; }\n}\n',
  'application/logs/log-2026-01-01.php': "<?php defined('BASEPATH') OR exit('No direct script access allowed'); ?>\n",
  'application/controllers/Users.php': [
    '<?php',
    'class Users extends CI_Controller {',
    '\tpublic function index() {',
    "\t\t$this->load->model('user_model');",
    "\t\t$this->load->model('admin/role_model', 'roles');",
    '\t\t$u = $this->user_model->find(1);',
    '\t\t$r = $this->roles->all();',
    '\t\t$j = $this->input->json();',
    "\t\t$s = $this->session->userdata('x');",
    "\t\t$q = $this->db->get('users');",
    '\t\treturn [$u, $r, $j, $s, $q];',
    '\t}',
    '}',
    '',
  ].join('\n'),
};

const CI4 = {
  'composer.json': JSON.stringify({ require: { php: '^8.1' } }),
  'vendor/codeigniter4/framework/system/CodeIgniter.php': "<?php\nnamespace CodeIgniter;\nclass CodeIgniter {\n    public const CI_VERSION = '4.6.3';\n}\n",
  'vendor/codeigniter4/framework/system/Model.php': '<?php\nnamespace CodeIgniter;\nclass Model {\n    public function findAll(): array { return []; }\n}\n',
  'vendor/codeigniter4/framework/system/Config/BaseConfig.php': '<?php\nnamespace CodeIgniter\\Config;\nclass BaseConfig {}\n',
  'vendor/codeigniter4/framework/system/Session/Session.php': '<?php\nnamespace CodeIgniter\\Session;\nclass Session {\n    /** Valore in sessione */\n    public function get(?string $key = null) { return null; }\n}\n',
  'vendor/codeigniter4/framework/system/Config/Services.php': [
    '<?php',
    'namespace CodeIgniter\\Config;',
    'use CodeIgniter\\Session\\Session;',
    'class Services {',
    '    public static function session(?\\Config\\Session $config = null, bool $getShared = true): Session { return new Session(); }',
    '}',
    '',
  ].join('\n'),
  'vendor/codeigniter4/framework/system/Common.php': [
    '<?php',
    'function model(string $name, bool $getShared = true, &$conn = null) { return null; }',
    'function service(string $name, ...$params): ?object { return null; }',
    'function config(string $name, bool $getShared = true) { return null; }',
    '',
  ].join('\n'),
  'app/Config/App.php': '<?php\nnamespace Config;\nuse CodeIgniter\\Config\\BaseConfig;\nclass App extends BaseConfig {\n    public string $baseURL = \'http://localhost/\';\n}\n',
  'app/Models/UserModel.php': '<?php\nnamespace App\\Models;\nuse CodeIgniter\\Model;\nclass UserModel extends Model {\n    /** Utenti attivi */\n    public function active(): array { return $this->findAll(); }\n}\n',
  'app/Controllers/Users.php': [
    '<?php',
    'namespace App\\Controllers;',
    'class Users {',
    '    public function index() {',
    "        $a = model('UserModel')->active();",
    "        $s = service('session')->get('k');",
    "        $c = config('App')->baseURL;",
    '        return [$a, $s, $c];',
    '    }',
    '}',
    '',
  ].join('\n'),
};

const PLAIN = {
  'src/Shapes.php': '<?php\nnamespace Demo;\nclass Shapes {\n    /** Somma delle aree */\n    public static function total(array $areas): float { return array_sum($areas); }\n}\n',
  'src/main.php': "<?php\nuse Demo\\Shapes;\n$t = Shapes::total([1, 2]);\n$n = strlen(42, 'x');\n",
};

function makeProject(name, files) {
  const dir = tmpDir(`kelbo-lspphp-${name}-`);
  write(dir, files);
  dirs[name] = dir;
  return { id: name, label: name, path: dir };
}

before(async () => {
  srv = await startServer({ projects: [makeProject('ci3', CI3), makeProject('ci4', CI4), makeProject('plain', PLAIN)] }, { install: [EDITOR, EXT] });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-php' } });
});
after(async () => { await srv?.stop(); for (const d of Object.values(dirs)) fs.rmSync(d, { recursive: true, force: true }); });

// file aperto nel server; poi richieste ripetute finché il progetto è indicizzato
async function openFile(project, rel) {
  const text = fs.readFileSync(path.join(dirs[project], rel), 'utf8');
  const r = await post(project, 'open', { path: rel, content: text, locale: 'en' });
  assert.equal(r.status, 200, r.text);
  const [s] = r.json.servers;
  assert.equal(s.state, 'ready', JSON.stringify(s));
  assert.equal(s.key, `${project}|lsp-php/php`);
  const lines = text.split('\n');
  const at = (needle, offset = 0) => { const line = lines.findIndex(l => l.includes(needle)); assert.ok(line >= 0, needle); return { line, character: lines[line].indexOf(needle) + offset }; };
  const req = async (method, params, ok = x => x) => {
    let last = null;
    for (let i = 0; i < 40; i++) {
      const x = await post(project, 'request', { server: s.key, path: rel, method, params });
      assert.equal(x.status, 200, x.text);
      last = x.json.result;
      if (last && ok(last)) return last;
      await new Promise(done => setTimeout(done, 500));
    }
    return last;
  };
  return { s, at, req };
}
const hoverText = async (f, needle, offset) => JSON.stringify((await f.req('textDocument/hover', { position: f.at(needle, offset) }, h => h.contents))?.contents || '');

test('stub di CodeIgniter 3: core esteso, librerie, modelli e nomi usati nel codice', () => {
  const ci = codeigniter.detect(dirs.ci3, path.join(dirs.ci3, 'application/controllers/Users.php'));
  assert.equal(ci.major, 3);
  assert.equal(ci.version, '3.1.13');
  const props = codeigniter.ci3Properties(ci);
  assert.equal(props.get('input'), 'MY_Input');
  assert.equal(props.get('load'), 'CI_Loader');
  assert.equal(props.get('session'), 'CI_Session');
  assert.equal(props.get('db'), 'CI_DB_query_builder');
  assert.equal(props.get('user_model'), 'User_model');
  assert.equal(props.get('roles'), 'Role_model');
  const stub = codeigniter.stub(ci);
  assert.match(stub, /class CI_Controller \{\}/);
  assert.match(stub, / \* @property User_model \$user_model\n/);
});

test('stub di CodeIgniter 4: modelli, servizi e configurazioni con il nome breve', () => {
  const ci = codeigniter.detect(dirs.ci4, path.join(dirs.ci4, 'app/Controllers/Users.php'));
  assert.equal(ci.major, 4);
  const stub = codeigniter.stub(ci);
  assert.match(stub, /\(\$name is 'UserModel' \? \\App\\Models\\UserModel : \(\$name is class-string<T> \? T : object\|null\)\)/);
  assert.match(stub, /\(\$name is 'session' \? \\CodeIgniter\\Session\\Session : object\|null\)/);
  assert.match(stub, /\(\$name is 'App' \? \\Config\\App :/);
  assert.equal(codeigniter.detect(dirs.plain, path.join(dirs.plain, 'src/main.php')), null);
});

test('CodeIgniter 3: proprietà di $this da modelli, librerie e core', { timeout: 120000 }, async () => {
  const f = await openFile('ci3', 'application/controllers/Users.php');
  assert.ok(f.s.capabilities.completion && f.s.capabilities.hover && f.s.capabilities.definition && f.s.capabilities.documentSymbol);
  assert.match(await hoverText(f, 'find(1)'), /User\\\\_model::find/);
  assert.match(await hoverText(f, 'all()'), /Role\\\\_model::all/);
  assert.match(await hoverText(f, 'json()'), /MY\\\\_Input::json/);
  assert.match(await hoverText(f, "userdata('x')"), /CI\\\\_Session::userdata/);
  assert.match(await hoverText(f, "get('users')"), /CI\\\\_DB\\\\_query\\\\_builder::get/);
  // vai alla definizione: nel file del modello
  const def = await f.req('textDocument/definition', { position: f.at('find(1)') }, d => d.length);
  assert.equal(def[0].path, 'application/models/User_model.php');
  // completamento dopo $this->
  const pos = f.at('$this->user_model', 7);
  const comp = await f.req('textDocument/completion', { position: pos, context: { triggerKind: 1 } }, c => (c.items || c).length);
  const labels = (comp.items || comp).map(i => i.label);
  for (const n of ['user_model', 'roles', 'session', 'db', 'input', 'load']) assert.ok(labels.includes(n), `${n}: ${labels.join(',')}`);
});

test('CodeIgniter 4: model(), service() e config() con il nome breve', { timeout: 120000 }, async () => {
  const f = await openFile('ci4', 'app/Controllers/Users.php');
  assert.match(await hoverText(f, 'active()'), /UserModel::active/);
  assert.match(await hoverText(f, "get('k')"), /Session::get/);
  assert.match(await hoverText(f, 'baseURL'), /App::\$baseURL/);
});

test('PHP qualsiasi: definizione in un altro file ed errori mentre si scrive', { timeout: 120000 }, async () => {
  // strlen() con due argomenti: errore del server sulla riga 4
  const error = waitEvent('plain', e => e.type === 'diagnostics' && e.data.path === 'src/main.php' && e.data.diagnostics.some(d => d.range.start.line === 3));
  const f = await openFile('plain', 'src/main.php');
  assert.match(await hoverText(f, 'total(', 1), /Somma delle aree/);
  const def = await f.req('textDocument/definition', { position: f.at('total(', 1) }, d => d.length);
  assert.equal(def[0].path, 'src/Shapes.php');
  await error;
  // struttura di un file
  const g = await openFile('plain', 'src/Shapes.php');
  const syms = await g.req('textDocument/documentSymbol', {}, x => x.length);
  assert.ok(JSON.stringify(syms).includes('"total"'), JSON.stringify(syms));
});
