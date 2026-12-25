// CodeIgniter per Intelephense: riconosce la versione del progetto e scrive le dichiarazioni che
// mancano al language server per le parti "magiche" del framework.
// - CodeIgniter 3: modelli, librerie e classi del core sono proprietà di $this create a runtime
//   ($this->load->model('user_model'); $this->user_model->find()): uno stub ridichiara CI_Controller
//   e CI_Model con un @property per ognuno (Intelephense unisce le due dichiarazioni della classe).
// - CodeIgniter 4: model('UserModel'), service('session') e config('App') con il nome breve
//   restituiscono una classe scelta a runtime: lo stub ridichiara le tre funzioni con un tipo di
//   ritorno condizionale per ogni nome del progetto (il nome della classe, ::class, resta generico).
// Si leggono solo file del progetto, con limiti di numero e dimensione; nello stub finiscono solo
// identificatori PHP validi.
const fs = require('fs');
const path = require('path');

const MAX_FILES = 5000;
const MAX_SIZE = 512 * 1024;
const IDENT = /^[A-Za-z_][A-Za-z0-9_]*$/;
const FQCN = /^\\?[A-Za-z_][A-Za-z0-9_]*(\\[A-Za-z_][A-Za-z0-9_]*)*$/;
const SKIP_DIRS = new Set(['.git', 'node_modules', 'vendor', 'cache', 'logs', 'writable', 'third_party']);

const read = (file, max = MAX_SIZE) => {
  try {
    const st = fs.statSync(file);
    return st.isFile() && st.size <= max ? fs.readFileSync(file, 'utf8') : null;
  } catch { return null; }
};
const isDir = dir => { try { return fs.statSync(dir).isDirectory(); } catch { return false; } };

// file .php di una cartella, ricorsivo (senza cache, log, vendor…), fino a MAX_FILES in tutto
function phpFiles(dir, out = [], budget = { n: MAX_FILES }) {
  let entries;
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return out; }
  for (const e of entries) {
    if (budget.n <= 0) break;
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { if (!SKIP_DIRS.has(e.name) && !e.name.startsWith('.')) phpFiles(full, out, budget); }
    else if (e.isFile() && e.name.endsWith('.php')) { out.push(full); budget.n--; }
  }
  return out;
}

// valore stringa di un'assegnazione PHP semplice: $nome = 'valore';
const phpString = (src, re) => { const m = src && re.exec(src); return m ? m[1] : null; };

const versionOf = file => {
  const src = read(file);
  const m = src && /CI_VERSION['"]?\s*(?:,|=)\s*['"](\d+)\.(\d+)[^'"]*['"]/.exec(src);
  return m ? { major: Number(m[1]), version: /['"](\d[^'"]*)['"]/.exec(m[0])[1] } : null;
};

// Progetto CodeIgniter nella cartella o, partendo dal file, nelle cartelle sopra fino a root:
// { major: 3|4, version, base, system, app } oppure null
function detect(root, file) {
  const dirs = [];
  if (file) for (let d = path.dirname(file); d.startsWith(root) && d !== path.dirname(root); d = path.dirname(d)) dirs.push(d);
  if (!dirs.includes(root)) dirs.push(root);
  for (const base of dirs) {
    const found = detectIn(base);
    if (found) return found;
  }
  return null;
}
function detectIn(base) {
  // CodeIgniter 4: framework con Composer o nella cartella system
  for (const sys of [path.join(base, 'vendor', 'codeigniter4', 'framework', 'system'), path.join(base, 'system')]) {
    const v = versionOf(path.join(sys, 'CodeIgniter.php'));
    if (v?.major === 4 && isDir(path.join(base, 'app'))) return { major: 4, version: v.version, base, system: sys, app: path.join(base, 'app') };
  }
  // CodeIgniter 3: cartelle scritte in index.php ($system_path, $application_folder), poi quelle solite
  const index = read(path.join(base, 'index.php'));
  const sysName = phpString(index, /\$system_path\s*=\s*['"]([^'"]+)['"]/);
  const appName = phpString(index, /\$application_folder\s*=\s*['"]([^'"]+)['"]/);
  const inside = p => { const r = path.resolve(base, p); return r.startsWith(base) ? r : null; };
  const systems = [sysName && inside(sysName), path.join(base, 'system'), path.join(base, 'vendor', 'codeigniter', 'framework', 'system')].filter(Boolean);
  for (const sys of systems) {
    const v = versionOf(path.join(sys, 'core', 'CodeIgniter.php'));
    if (v?.major !== 3) continue;
    const app = (appName && inside(appName)) || path.join(base, 'application');
    if (isDir(app)) return { major: 3, version: v.version, base, system: sys, app };
  }
  return null;
}

const classIn = src => { const m = src && /^\s*(?:abstract\s+|final\s+)*class\s+([A-Za-z_]\w*)/m.exec(src); return m ? m[1] : null; };
const namespaceIn = src => { const m = src && /^\s*namespace\s+([\w\\]+)\s*;/m.exec(src); return m ? m[1] : ''; };

// ---------- CodeIgniter 3 ----------

const CI3_CORE = { benchmark: 'Benchmark', hooks: 'Hooks', config: 'Config', log: 'Log', utf8: 'Utf8', uri: 'URI', router: 'Router', output: 'Output', security: 'Security', input: 'Input', lang: 'Lang', load: 'Loader' };

function ci3Properties(ci) {
  const props = new Map(); // nome → classe
  const set = (name, cls) => { if (IDENT.test(name) && IDENT.test(cls) && !props.has(name)) props.set(name, cls); };
  const config = read(path.join(ci.app, 'config', 'config.php'));
  const prefix = phpString(config, /\$config\[\s*['"]subclass_prefix['"]\s*\]\s*=\s*['"](\w*)['"]/) ?? 'MY_';
  const extended = (dir, name) => (prefix && fs.existsSync(path.join(ci.app, dir, `${prefix}${name}.php`)) ? `${prefix}${name}` : null);

  for (const [prop, name] of Object.entries(CI3_CORE)) set(prop, extended('core', name) || `CI_${name}`);
  if (isDir(path.join(ci.system, 'database'))) {
    set('db', 'CI_DB_query_builder');
    set('dbforge', 'CI_DB_forge');
    set('dbutil', 'CI_DB_utility');
  }

  // librerie: quelle dell'applicazione prima di quelle di sistema con lo stesso nome
  const libs = new Map(); // nome minuscolo → classe
  for (const file of phpFiles(path.join(ci.app, 'libraries'))) {
    const base = path.basename(file, '.php');
    if (prefix && base.startsWith(prefix)) continue;
    const cls = classIn(read(file)) || base;
    if (!libs.has(base.toLowerCase())) libs.set(base.toLowerCase(), cls);
  }
  let sysLibs = [];
  try { sysLibs = fs.readdirSync(path.join(ci.system, 'libraries'), { withFileTypes: true }); } catch { /* niente librerie */ }
  for (const e of sysLibs) {
    // file (Email.php) o driver in una cartella con lo stesso nome (Session/Session.php)
    const name = e.isFile() && e.name.endsWith('.php') ? e.name.slice(0, -4)
      : e.isDirectory() && fs.existsSync(path.join(ci.system, 'libraries', e.name, `${e.name}.php`)) ? e.name : null;
    if (!name || !IDENT.test(name) || libs.has(name.toLowerCase())) continue;
    libs.set(name.toLowerCase(), extended('libraries', name) || `CI_${name}`);
  }

  // modelli: per nome del file, minuscolo (l'uso più comune) e com'è scritto
  const models = new Map();
  for (const file of phpFiles(path.join(ci.app, 'models'))) {
    const base = path.basename(file, '.php');
    const cls = classIn(read(file));
    if (!cls) continue;
    if (!models.has(base.toLowerCase())) models.set(base.toLowerCase(), cls);
  }
  for (const [name, cls] of models) { set(name, cls); set(cls, cls); }
  for (const [name, cls] of libs) set(name, cls);

  // nomi usati nel codice: $this->load->model('admin/User_model', 'users'), ->library('x', null, 'y')
  const modelCall = /->model\(\s*['"]([\w/]+)['"]\s*(?:,\s*['"](\w+)['"])?/g;
  const libraryCall = /->library\(\s*['"]([\w/]+)['"]\s*(?:,\s*[^,)]*,\s*['"](\w+)['"])?/g;
  for (const file of phpFiles(ci.app)) {
    const src = read(file);
    if (!src || !src.includes('->load->')) continue;
    for (const m of src.matchAll(modelCall)) {
      const base = m[1].split('/').pop();
      const cls = models.get(base.toLowerCase());
      if (cls) set(m[2] || base, cls);
    }
    for (const m of src.matchAll(libraryCall)) {
      const base = m[1].split('/').pop();
      const cls = libs.get(base.toLowerCase());
      if (cls) set(m[2] || base.toLowerCase(), cls);
    }
  }
  return props;
}

function ci3Stub(ci) {
  const props = [...ci3Properties(ci)].sort(([a], [b]) => a.localeCompare(b));
  const doc = props.map(([name, cls]) => ` * @property ${cls} $${name}`).join('\n');
  return `<?php
// Generato da Kelbo (lsp-php) per CodeIgniter ${ci.version}: proprietà che CodeIgniter crea a
// runtime, per il language server. Non è usato dal progetto e viene riscritto a ogni avvio.

/**
${doc}
 */
class CI_Controller {}

/**
${doc}
 */
class CI_Model {}
`;
}

// ---------- CodeIgniter 4 ----------

// classi di una cartella dell'app (senza sottocartelle): nome breve → nome completo
function ci4Classes(dir) {
  const out = new Map();
  let entries = [];
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return out; }
  for (const e of entries) {
    if (!e.isFile() || !e.name.endsWith('.php')) continue;
    const src = read(path.join(dir, e.name));
    const cls = classIn(src);
    if (!cls || cls !== e.name.slice(0, -4)) continue;
    const fq = `${namespaceIn(src)}\\${cls}`.replace(/^\\/, '');
    if (FQCN.test(fq)) out.set(cls, fq);
  }
  return out;
}

// servizi: metodi statici di Services (prima l'app, poi il framework) con il tipo di ritorno,
// risolto con il namespace e gli use del file
function ci4Services(ci) {
  const out = new Map();
  for (const file of [path.join(ci.app, 'Config', 'Services.php'), path.join(ci.system, 'Config', 'Services.php')]) {
    const src = read(file, 2 * MAX_SIZE);
    if (!src) continue;
    const ns = namespaceIn(src);
    const uses = new Map();
    for (const m of src.matchAll(/^\s*use\s+([\w\\]+)(?:\s+as\s+(\w+))?\s*;/gm)) uses.set(m[2] || m[1].split('\\').pop(), m[1]);
    const resolve = t => {
      if (!t || /^(self|static|object|mixed|null)$/i.test(t)) return null;
      if (t.startsWith('\\')) return t.slice(1);
      const [head, ...rest] = t.split('\\');
      if (uses.has(head)) return [uses.get(head), ...rest].join('\\');
      return ns ? `${ns}\\${t}` : t;
    };
    for (const m of src.matchAll(/(?:\/\*\*((?:(?!\*\/)[\s\S])*)\*\/\s*)?public\s+static\s+function\s+(\w+)\s*\(([^)]*(?:\([^)]*\)[^)]*)*)\)\s*(?::\s*\??([\\\w]+))?/g)) {
      const [, doc, name, , ret] = m;
      if (out.has(name) || /^(__|get|set|reset|inject|createRequest|serviceExists|buildServicesCache|discoverServices)/.test(name)) continue;
      const fromDoc = doc && /@return\s+\??([\\\w]+)/.exec(doc)?.[1];
      const cls = resolve(ret && !/^(object|mixed)$/i.test(ret) ? ret : fromDoc);
      if (cls && FQCN.test(cls) && IDENT.test(name)) out.set(name, cls);
    }
  }
  return out;
}

// tipo di ritorno condizionale: ($name is 'A' ? \X\A : ($name is 'B' ? \X\B : fallback))
const conditional = (map, fallback) => {
  let out = fallback;
  for (const [name, cls] of [...map].reverse()) out = `($name is '${name}' ? \\${cls} : ${out})`;
  return out;
};

function ci4Stub(ci) {
  const models = ci4Classes(path.join(ci.app, 'Models'));
  const configs = ci4Classes(path.join(ci.app, 'Config'));
  const services = ci4Services(ci);
  return `<?php
// Generato da Kelbo (lsp-php) per CodeIgniter ${ci.version}: tipi di model(), service() e config()
// con il nome breve, per il language server. Non è usato dal progetto e viene riscritto a ogni avvio.

/**
 * @template T of \\CodeIgniter\\Model
 * @param class-string<T>|string $name
 * @return ${conditional(models, '($name is class-string<T> ? T : object|null)')}
 */
function model(string $name, bool $getShared = true, ?\\CodeIgniter\\Database\\ConnectionInterface &$conn = null) {}

/**
 * @param array|bool|float|int|object|string|null ...$params
 * @return ${conditional(services, 'object|null')}
 */
function service(string $name, ...$params): ?object {}

/**
 * @template T of \\CodeIgniter\\Config\\BaseConfig
 * @param class-string<T>|string $name
 * @return ${conditional(configs, '($name is class-string<T> ? T : object|null)')}
 */
function config(string $name, bool $getShared = true) {}
`;
}

const stub = ci => (ci.major === 3 ? ci3Stub(ci) : ci4Stub(ci));

module.exports = { detect, stub, ci3Properties, ci4Services, ci4Classes };
