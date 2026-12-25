// Language service di Angular per l'Editor (capability "language-server", vedi editor/LSP.md):
// @angular/language-server, lo stesso dell'estensione di VS Code. Lavora sui template (.html dei
// componenti e template inline nei .ts) accanto al server TypeScript, che resta quello dei .ts.
// Usa il @angular/language-service e il TypeScript del progetto quando ci sono, altrimenti quelli
// installati con l'estensione; vale solo per i progetti Angular (angular.json o @angular/core).
const fs = require('fs');
const path = require('path');

const EXTENSIONS = ['.html', '.ts'];
const LANGUAGE_IDS = { '.html': 'html', '.ts': 'typescript' };
// Node richiesto da @angular/language-server
const NODE_OK = ([maj, min]) => (maj === 22 && min >= 22) || (maj === 24 && min >= 15) || maj >= 26;

const readJson = f => { try { return JSON.parse(fs.readFileSync(f, 'utf8')); } catch { return null; } };

// cartelle dal file in su fino alla radice del progetto (o a quella del disco)
function* upFrom(file, root) {
  const stop = root ? path.resolve(root) : null;
  for (let dir = path.dirname(path.resolve(file)); ; dir = path.dirname(dir)) {
    yield dir;
    if (dir === stop || path.dirname(dir) === dir) return;
  }
}

// progetto Angular: angular.json, o @angular/core installato (workspace Nx, librerie)
function isAngular(file, root) {
  for (const dir of upFrom(file, root)) {
    if (fs.existsSync(path.join(dir, 'angular.json')) || fs.existsSync(path.join(dir, 'node_modules', '@angular', 'core', 'package.json'))) return true;
  }
  return false;
}

// node_modules più vicini che contengono un pacchetto: { modules, version }
function findPackage(file, root, name) {
  for (const dir of upFrom(file, root)) {
    const modules = path.join(dir, 'node_modules');
    const pkg = readJson(path.join(modules, ...name.split('/'), 'package.json'));
    if (pkg) return { modules, version: String(pkg.version || '') };
  }
  return null;
}

// node_modules dove npm ha messo le dipendenze dell'estensione (@angular/language-server con il suo
// @angular/language-service e il suo typescript)
function bundled() {
  const pkgFile = require.resolve('@angular/language-server/package.json');
  const pkg = readJson(pkgFile);
  const dir = path.dirname(pkgFile);
  const bin = typeof pkg.bin === 'string' ? pkg.bin : pkg.bin.ngserver;
  const modulesOf = name => { try { return path.dirname(path.dirname(path.dirname(require.resolve(`${name}/package.json`, { paths: [dir] })))); } catch { return null; } };
  return { bin: path.join(dir, bin), ngModules: modulesOf('@angular/language-service'), tsModules: path.dirname(path.dirname(require.resolve('typescript/package.json', { paths: [dir] }))) };
}

const version = v => String(v).split('.').map(n => parseInt(n, 10) || 0);
const atLeast = (v, maj, min = 0) => { const [a, b] = version(v); return a > maj || (a === maj && b >= min); };

function args({ root, file }) {
  const core = findPackage(file, root, '@angular/core');
  if (!core) return { unavailable: ['no_angular', {}] };
  if (!atLeast(core.version, 14)) return { unavailable: ['old_angular', { version: core.version }] };
  const own = bundled();
  // prima quelli del progetto (gli stessi errori di ng build), poi quelli dell'estensione
  const ng = findPackage(file, root, '@angular/language-service');
  const ts = findPackage(file, root, 'typescript');
  const ngProbe = [ng?.modules, own.ngModules].filter(Boolean);
  const tsProbe = [ts?.modules, own.tsModules].filter(Boolean);
  const list = [own.bin, '--stdio', '--tsProbeLocations', tsProbe.join(','), '--ngProbeLocations', ngProbe.join(','), '--angularCoreVersion', core.version];
  if (!atLeast(core.version, 17)) list.push('--disableBlockSyntax');
  if (!atLeast(core.version, 18, 1)) list.push('--disableLetSyntax');
  return { args: list, core: core.version };
}

module.exports = function createLspAngular(ctx) {
  const angular = {
    extensions: EXTENSIONS,
    languageId: file => LANGUAGE_IDS[path.extname(file).toLowerCase()] || 'html',
    applies: ({ root, file }) => isAngular(file, root),
    start({ root, file }) {
      if (!NODE_OK(version(process.versions.node))) return { unavailable: ctx.error(404, 'old_node', { version: process.versions.node }) };
      const r = args({ root, file: file || path.join(root, 'x') });
      if (r.unavailable) return { unavailable: ctx.error(404, ...r.unavailable) };
      return { command: process.execPath, args: r.args };
    },
  };
  return { providers: { angular } };
};

module.exports.isAngular = isAngular;
module.exports.args = args;
