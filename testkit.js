// Kit di test delle estensioni incluse in Kelbo 3: quello di Kelbo 2 (require('kelbo/testkit')),
// con due differenze. Il server è l'eseguibile di Kelbo 3 (KELBO_SERVER, oppure
// ../core-rs/target/release/kelbo accanto a questo repository) in modalità --headless, e le
// estensioni incluse sono le cartelle di questo repository, non quelle del pacchetto di Kelbo 2.
const cp = require('child_process');
const fs = require('fs');
const path = require('path');

const ROOT = __dirname;

function kelboServer() {
  const exe = process.platform === 'win32' ? 'kelbo.exe' : 'kelbo';
  const sibling = path.join(ROOT, '..', 'core-rs', 'target', 'release', exe);
  const server = process.env.KELBO_SERVER || (fs.existsSync(sibling) ? sibling : null);
  if (!server) throw new Error(`KELBO_SERVER: percorso dell'eseguibile di Kelbo 3 (oppure compilalo in ${sibling})`);
  return path.resolve(server);
}

// il testkit di Kelbo 2 avvia `node server.js`: qui parte Kelbo 3
const spawn = cp.spawn;
cp.spawn = function (command, args, options) {
  if (command === process.execPath && Array.isArray(args) && args.length === 1 && path.basename(args[0]) === 'server.js') {
    return spawn.call(this, kelboServer(), ['--headless'], options);
  }
  return spawn.apply(this, arguments);
};

const kit = require('kelbo/testkit');
const GIT_IDENTITY = {
  GIT_AUTHOR_NAME: 'Kelbo Test', GIT_AUTHOR_EMAIL: 'test@example.invalid',
  GIT_COMMITTER_NAME: 'Kelbo Test', GIT_COMMITTER_EMAIL: 'test@example.invalid',
};
const kelbo2 = path.dirname(require.resolve('kelbo/package.json'));

module.exports = {
  ...kit,
  ROOT,
  BUILTIN_DIR: ROOT,
  // opts.extensions: cartella delle estensioni incluse (default questo repository; null = nessuna).
  // Un'identità Git di prova: i commit e i merge fatti da Kelbo nei repository temporanei non
  // dipendono dalla configurazione di chi lancia i test (in CI non ce n'è)
  startServer: (config, opts = {}) => kit.startServer(config, {
    extensions: ROOT,
    ...opts,
    env: { ...GIT_IDENTITY, ...opts.env },
  }),
  // cifratura del vault di Kelbo 2, per i test che preparano connessioni con la password
  vaultCrypto: require(path.join(kelbo2, 'lib', 'vault-crypto')),
  // estensioni di questo repository (cartelle con un setting.json)
  extensionDirs: () => fs.readdirSync(ROOT).sort()
    .map(n => path.join(ROOT, n))
    .filter(d => fs.existsSync(path.join(d, 'setting.json'))),
};
