// Kit di test delle estensioni installabili: quello di Kelbo 2 (require('kelbo/testkit')), ma
// il server è Kelbo 3 (KELBO_SERVER, oppure ../core-rs/target/release/kelbo accanto a questo
// repository) con le estensioni incluse di questo repository (KELBO3_EXTENSIONS per altre), e
// l'estensione sotto test ha il suo eseguibile compilato in bin/ (cargo build, ignorato da git).
// Senza Kelbo 3 i test di queste estensioni si saltano (in CI ci sono sempre).
const cp = require('child_process');
const fs = require('fs');
const path = require('path');

const ROOT = path.join(__dirname, '..'); // radice del workspace Cargo
const exe = n => (process.platform === 'win32' ? `${n}.exe` : n);

function find(envName, sibling) {
  const p = process.env[envName] || (fs.existsSync(sibling) ? sibling : null);
  return p ? path.resolve(p) : null;
}
const server = find('KELBO_SERVER', path.join(ROOT, '..', 'core-rs', 'target', 'release', exe('kelbo')));
const builtin = find('KELBO3_EXTENSIONS', ROOT);
const missing = !server ? 'Kelbo 3 non trovato (KELBO_SERVER)' : !builtin ? 'estensioni incluse di Kelbo 3 non trovate (KELBO3_EXTENSIONS)' : null;

// il testkit di Kelbo 2 avvia `node server.js`: qui parte Kelbo 3
const spawn = cp.spawn;
cp.spawn = function (command, args, options) {
  if (server && command === process.execPath && Array.isArray(args) && args.length === 1 && path.basename(args[0]) === 'server.js') {
    return spawn.call(this, server, ['--headless'], options);
  }
  return spawn.apply(this, arguments);
};
const kit = require('kelbo/testkit');

// Compila l'eseguibile dell'estensione (debug) e lo mette in <cartella>/bin/
function build(extDir) {
  const m = JSON.parse(fs.readFileSync(path.join(extDir, 'setting.json'), 'utf8'));
  const name = m.backend.executable;
  cp.execFileSync('cargo', ['build', '-q', '--bin', name], { cwd: ROOT, stdio: 'inherit' });
  const target = process.env.CARGO_TARGET_DIR || path.join(ROOT, 'target');
  fs.mkdirSync(path.join(extDir, 'bin'), { recursive: true });
  // file nuovo al posto del vecchio (che un processo rimasto acceso può ancora usare)
  const dest = path.join(extDir, 'bin', exe(name));
  fs.copyFileSync(path.join(target, 'debug', exe(name)), `${dest}.${process.pid}.new`);
  fs.renameSync(`${dest}.${process.pid}.new`, dest);
  return extDir;
}

module.exports = {
  ...kit,
  server, builtin, missing, build,
  startServer: (config, opts = {}) => kit.startServer(config, { extensions: builtin, ...opts }),
};
