// Rotte HTTP dei progetti CodeIgniter trovate dall'editor (routes.js): definizione, gruppi,
// resource, controller e instradamento automatico di CodeIgniter 3
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
// in Rust (3.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('editor: rotte', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
// un progetto per caso, letto dalla rotta GET /projects/:id/routes
const dirs = {};
function project(id, files) {
  const dir = tmpDir('kelbo-routes-');
  dirs[id] = dir;
  for (const [name, text] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), text);
  }
  return dir;
}
let srv;
const discoverPhpRoutes = async id => {
  const r = await srv.request('GET', `/api/ext/editor/projects/${id}/routes`);
  assert.equal(r.status, 200, r.text);
  return r.json;
};
const brief = routes => routes.map(r => `${r.method} ${r.path} @${r.file}:${r.line} → ${r.handler ? `${r.handler.name} ${r.handler.file}:${r.handler.line}` : '-'}`);

const CI4 = () => project('ci4', {
    'app/Config/Routes.php': [
      '<?php',
      "$routes->get('/', 'Home::index');",
      "// $routes->get('commentata', 'Home::index');",
      "$routes->match(['get', 'post'], 'login', [Users::class, 'login']);",
      "$routes->group('api', ['namespace' => 'App\\Controllers'], static function ($routes) {",
      "    /* una } nel commento */",
      "    $routes->get('users/(:num)', 'Users::show/$1');",
      "    $routes->resource('photos');",
      '});',
      "$routes->post('logout', '\\App\\Controllers\\Users::logout');",
    ].join('\n'),
    'app/Controllers/Home.php': '<?php\nnamespace App\\Controllers;\nclass Home extends BaseController\n{\n    public function index() {}\n}\n',
    'app/Controllers/Users.php': '<?php\nnamespace App\\Controllers;\nclass Users extends BaseController\n{\n    public function login() {}\n\n    public function show($id) {}\n\n    public function logout() {}\n}\n',
});
test('CodeIgniter 4: verbi, match, gruppi con commenti, resource', async () => {
  const r = await discoverPhpRoutes('ci4');
  assert.equal(r.framework, 'codeigniter4');
  const list = brief(r.routes);
  assert.ok(!list.some(x => x.includes('commentata')));
  for (const want of [
    'GET / @app/Config/Routes.php:2 → Home::index app/Controllers/Home.php:5',
    'GET /login @app/Config/Routes.php:4 → Users::login app/Controllers/Users.php:5',
    'POST /login @app/Config/Routes.php:4 → Users::login app/Controllers/Users.php:5',
    'GET /api/users/(:num) @app/Config/Routes.php:7 → Users::show app/Controllers/Users.php:7',
    'DELETE /api/photos/(:segment) @app/Config/Routes.php:8 → Photos::delete null:null',
    'POST /logout @app/Config/Routes.php:10 → Users::logout app/Controllers/Users.php:9',
  ]) assert.ok(list.includes(want), `${want}\n${list.join('\n')}`);
});

const CI3 = () => project('ci3', {
    'index.php': "<?php\n$application_folder = 'app3';\n",
    'app3/config/routes.php': "<?php\n$route['default_controller'] = 'welcome';\n$route['404_override'] = '';\n$route['utenti/(:num)'] = 'admin/users/edit/$1';\n$route['api/users']['POST'] = 'admin/users/create';\n",
    'app3/controllers/Welcome.php': '<?php\nclass Welcome extends CI_Controller {\n  public function index() {}\n}\n',
    'app3/controllers/admin/Users.php': '<?php\nclass Users extends CI_Controller {\n  public function edit($id) {}\n  public function create() {}\n  private function secret() {}\n  public function _remap() {}\n}\n',
});
test('CodeIgniter 3: routes.php, verbo, cartella dell\'applicazione e metodi pubblici', async () => {
  const r = await discoverPhpRoutes('ci3');
  assert.equal(r.framework, 'codeigniter3');
  const list = brief(r.routes);
  for (const want of [
    'ALL / @app3/config/routes.php:2 → welcome::index app3/controllers/Welcome.php:3',
    'ALL /utenti/(:num) @app3/config/routes.php:4 → users::edit app3/controllers/admin/Users.php:3',
    'POST /api/users @app3/config/routes.php:5 → users::create app3/controllers/admin/Users.php:4',
    'ALL /admin/users/edit @app3/controllers/admin/Users.php:3 → users::edit app3/controllers/admin/Users.php:3',
  ]) assert.ok(list.includes(want), `${want}\n${list.join('\n')}`);
  assert.ok(!list.some(x => /secret|_remap|404/.test(x)), list.join('\n'));
});

test('progetto senza CodeIgniter: nessuna rotta', async () => {
  assert.deepEqual(await discoverPhpRoutes('none'), { framework: null, routes: [] });
});

before(async () => {
  CI4(); CI3(); project('none', { 'index.js': '' });
  srv = await startServer({ projects: Object.entries(dirs).map(([id, p]) => ({ id, label: id, path: p })) }, { install: [EXT] });
  await srv.request('POST', '/api/core/vault/init', { body: { password: 'master-password-routes' } });
});
after(async () => { await srv?.stop(); for (const d of Object.values(dirs)) fs.rmSync(d, { recursive: true, force: true }); });
