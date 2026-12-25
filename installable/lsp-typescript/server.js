// Language server TypeScript/JavaScript per l'Editor (capability "language-server" dell'editor,
// vedi editor/LSP.md). Usa il TypeScript del progetto, cercato dalla cartella del file in su:
// - TypeScript 7 o successivo (nativo): il suo language server, `tsc --lsp --stdio`;
// - fino a TypeScript 6: typescript-language-server (dipendenza di questa estensione) con il
//   tsserver del progetto, così i tipi sono quelli della versione che il progetto compila.
// Senza TypeScript nel progetto il server non parte e l'editor dice perché.
const fs = require('fs');
const path = require('path');

const EXTENSIONS = ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs'];
const LANGUAGE_IDS = { '.ts': 'typescript', '.mts': 'typescript', '.cts': 'typescript', '.tsx': 'typescriptreact', '.js': 'javascript', '.mjs': 'javascript', '.cjs': 'javascript', '.jsx': 'javascriptreact' };

// node_modules/typescript più vicino: { dir, version, major, bin }
function findTypescript(startDir) {
  for (let dir = startDir; ; dir = path.dirname(dir)) {
    const pkgFile = path.join(dir, 'node_modules', 'typescript', 'package.json');
    try {
      const pkg = JSON.parse(fs.readFileSync(pkgFile, 'utf8'));
      const bin = typeof pkg.bin === 'string' ? pkg.bin : pkg.bin?.tsc;
      return { dir: path.dirname(pkgFile), version: String(pkg.version || ''), major: parseInt(pkg.version, 10) || 0, bin: bin && path.join(path.dirname(pkgFile), bin) };
    } catch { /* qui non c'è */ }
    if (path.dirname(dir) === dir) return null;
  }
}

// cli di typescript-language-server installato con l'estensione
function languageServerCli() {
  const pkgFile = require.resolve('typescript-language-server/package.json');
  const pkg = JSON.parse(fs.readFileSync(pkgFile, 'utf8'));
  const bin = typeof pkg.bin === 'string' ? pkg.bin : pkg.bin['typescript-language-server'];
  return path.join(path.dirname(pkgFile), bin);
}

// nomi dei parametri accanto agli argomenti (inlay hints), con le chiavi dei due server: quelle di
// typescript-language-server (include…) e quelle di TypeScript 7 (come VS Code); niente nome quando
// l'argomento si chiama già come il parametro
const INLAY = {
  includeInlayParameterNameHints: 'all',
  includeInlayParameterNameHintsWhenArgumentMatchesName: false,
  parameterNames: { enabled: 'all', suppressWhenArgumentMatchesName: true },
};
const SETTINGS = { typescript: { inlayHints: INLAY }, javascript: { inlayHints: INLAY } };

module.exports = function createLspTypescript(ctx) {
  const typescript = {
    extensions: EXTENSIONS,
    languageId: file => LANGUAGE_IDS[path.extname(file).toLowerCase()] || 'typescript',
    start({ root, file }) {
      const ts = findTypescript(path.dirname(file || path.join(root, 'x')));
      if (!ts) return { unavailable: ctx.error(404, 'no_typescript') };
      if (ts.major >= 7) {
        if (!ts.bin || !fs.existsSync(ts.bin)) return { unavailable: ctx.error(404, 'no_tsc', { version: ts.version }) };
        return { command: process.execPath, args: [ts.bin, '--lsp', '--stdio'], settings: SETTINGS };
      }
      const tsserver = path.join(ts.dir, 'lib', 'tsserver.js');
      if (!fs.existsSync(tsserver)) return { unavailable: ctx.error(404, 'no_tsserver', { version: ts.version }) };
      return {
        command: process.execPath,
        args: [languageServerCli(), '--stdio'],
        settings: SETTINGS,
        initializationOptions: {
          tsserver: { path: tsserver },
          preferences: {
            includeCompletionsForModuleExports: true,
            includeCompletionsForImportStatements: true,
            includeCompletionsWithInsertText: true,
            importModuleSpecifierPreference: 'shortest',
            quotePreference: 'auto',
          },
        },
      };
    },
  };
  return { providers: { typescript } };
};

module.exports.findTypescript = findTypescript;
