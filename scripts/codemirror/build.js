#!/usr/bin/env node
// installable/editor/vendor/codemirror.min.js da entry.mjs: dipendenze con le versioni fisse di package.json,
// un solo modulo ES minimizzato. Uso: npm run vendor:codemirror (dalla radice del repository)
const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const here = __dirname;
const out = path.join(here, '..', '..', 'installable', 'editor', 'vendor', 'codemirror.min.js');
const npm = process.platform === 'win32' ? 'npm.cmd' : 'npm';
execFileSync(npm, ['install', '--no-audit', '--no-fund', '--no-package-lock'], { cwd: here, stdio: 'inherit', shell: process.platform === 'win32' });
const esbuild = require(path.join(here, 'node_modules', 'esbuild'));

// Ritocchi a moduli di terzi, con le versioni fisse: se il testo cercato non c'è più il build si
// ferma (da rivedere quando si aggiorna la dipendenza)
const PATCHES = [{
  // minimappa: la riga intera colorata solo per errori e avvisi, non per info e suggerimenti
  // (come le variabili inutilizzate, che altrimenti la coprono di grigio)
  file: /@replit[\\/]codemirror-minimap[\\/]dist[\\/]index\.js$/,
  find: 'forEachDiagnostic(update.state, (diagnostic, from, to) => {',
  add: '\n            if (diagnostic.severity !== "error" && diagnostic.severity !== "warning") return;',
}];
const patches = {
  name: 'patches',
  setup(build) {
    build.onLoad({ filter: /\.js$/ }, args => {
      const p = PATCHES.find(x => x.file.test(args.path));
      if (!p) return undefined;
      const src = fs.readFileSync(args.path, 'utf8');
      if (src.split(p.find).length !== 2) throw new Error(`patch non applicabile a ${args.path}: «${p.find}»`);
      return { contents: src.replace(p.find, p.find + p.add), loader: 'js' };
    });
  },
};

(async () => {
await esbuild.build({
  entryPoints: [path.join(here, 'entry.mjs')],
  bundle: true, format: 'esm', minify: true, target: ['es2020'], legalComments: 'none',
  outfile: out, plugins: [patches],
});
const pkg = require('./package.json');
const versions = Object.entries(pkg.devDependencies).filter(([n]) => n !== 'esbuild').map(([n, v]) => `${n}@${v}`).join(', ');
const code = fs.readFileSync(out, 'utf8');
fs.writeFileSync(out, `/*! CodeMirror 6 (MIT, https://codemirror.net), Lezer (MIT) and marked (MIT, https://marked.js.org): ${versions} */\n${code}`);
console.log(`${path.relative(process.cwd(), out)}: ${(fs.statSync(out).size / 1024).toFixed(0)} KB`);
})().catch(e => { console.error(e.message); process.exit(1); });
