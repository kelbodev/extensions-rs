// Language server PHP per l'Editor (capability "language-server" dell'editor, vedi editor/LSP.md):
// Intelephense, installato con l'estensione, sul progetto. Per CodeIgniter 3 e 4 scrive a ogni
// avvio uno stub con quello che il framework crea a runtime (vedi codeigniter.js), nella cartella
// dati dell'estensione, e lo passa al server come includePaths: il progetto non viene toccato.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const codeigniter = require('./codeigniter');

const EXTENSIONS = ['.php', '.phtml', '.inc'];

// cartelle da non indicizzare: quelle predefinite di Intelephense, più cache e log di CodeIgniter
// (i log di CodeIgniter 3 sono file .php)
const EXCLUDE = [
  '**/.git/**', '**/.svn/**', '**/.hg/**', '**/CVS/**', '**/.DS_Store/**', '**/node_modules/**', '**/bower_components/**',
  '**/vendor/**/{Tests,tests}/**', '**/.history/**', '**/vendor/**/vendor/**',
  '**/writable/**', '**/application/cache/**', '**/application/logs/**',
];

function intelephenseCli() {
  try {
    const pkgFile = require.resolve('intelephense/package.json');
    const pkg = JSON.parse(fs.readFileSync(pkgFile, 'utf8'));
    const bin = typeof pkg.bin === 'string' ? pkg.bin : pkg.bin?.intelephense;
    const file = path.join(path.dirname(pkgFile), bin || 'lib/intelephense.js');
    return fs.existsSync(file) ? file : null;
  } catch { return null; }
}

// versione di PHP dal composer.json del progetto (require.php: "^7.4", ">=8.1"…), per non segnalare
// come errori le differenze tra versioni
function phpVersion(dir) {
  try {
    const req = JSON.parse(fs.readFileSync(path.join(dir, 'composer.json'), 'utf8'))?.require?.php;
    const m = typeof req === 'string' && /(\d+)\.(\d+)/.exec(req);
    return m ? `${m[1]}.${m[2]}.0` : null;
  } catch { return null; }
}

module.exports = function createLspPhp(ctx) {
  const php = {
    extensions: EXTENSIONS,
    languageId: () => 'php',
    start({ root, file }) {
      const cli = intelephenseCli();
      if (!cli) return { unavailable: ctx.error(404, 'no_intelephense') };
      const data = ctx.dataDir();
      const id = crypto.createHash('sha1').update(root).digest('hex').slice(0, 16);
      const environment = {};

      const ci = codeigniter.detect(root, file);
      if (ci) {
        const dir = path.join(data, 'stubs', id);
        try {
          fs.mkdirSync(dir, { recursive: true });
          const tmp = path.join(dir, `.codeigniter.${process.pid}.tmp`);
          fs.writeFileSync(tmp, codeigniter.stub(ci));
          fs.renameSync(tmp, path.join(dir, 'codeigniter.php'));
          environment.includePaths = [dir];
        } catch (e) { ctx.log.warn(`stub CodeIgniter non scritto: ${e.message}`); }
      }
      const version = phpVersion(ci?.base || root) || phpVersion(root);
      if (version) environment.phpVersion = version;

      return {
        command: process.execPath,
        args: [cli, '--stdio'],
        initializationOptions: {
          storagePath: path.join(data, 'cache'),
          globalStoragePath: path.join(data, 'global'),
        },
        settings: {
          intelephense: {
            environment,
            files: { exclude: EXCLUDE, maxSize: 1000000 },
            telemetry: { enabled: false },
          },
        },
      };
    },
  };
  return { providers: { php } };
};
