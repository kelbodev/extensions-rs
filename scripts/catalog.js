#!/usr/bin/env node
// Catalogo index.json delle estensioni installabili di Kelbo 3, generato dai manifest delle
// cartelle di installable/ (una per estensione).
//   npm run catalog            riscrive index.json
//   npm run catalog -- --check controlla che index.json sia aggiornato e i manifest validi (CI)
const fs = require('fs');
const path = require('path');
const { validateManifest, extensionKinds } = require('kelbo/testkit');

const ROOT = path.join(__dirname, '..');
const REPO = 'https://github.com/kelbodev/extensions-rs.git';
const DIR = path.join(ROOT, 'installable');
const FILE = path.join(ROOT, 'index.json');

function build() {
  const folders = fs.readdirSync(DIR, { withFileTypes: true })
    .filter(d => d.isDirectory() && !d.name.startsWith('.') && fs.existsSync(path.join(DIR, d.name, 'setting.json')))
    .map(d => d.name).sort();
  const extensions = folders.map(folder => {
    const raw = JSON.parse(fs.readFileSync(path.join(DIR, folder, 'setting.json'), 'utf8'));
    let m;
    // il validatore è quello di Kelbo 2, che vuole il file web dei widget: un widget nativo
    // (`ui`, il file descritto della shell di Kelbo 3) conta come quel file
    const checked = { ...raw, widgets: (raw.widgets || []).map(w => (w.ui && !w.js ? { ...w, js: w.ui } : w)) };
    // e un modulo JavaScript per il backend: quello di un'estensione solo Kelbo 3 è l'eseguibile
    // la sezione nativa (`ui`) è un componente come quella web
    if (raw.frontend?.ui && !raw.frontend.js) checked.frontend = { ...raw.frontend, js: raw.frontend.ui };
    if (raw.backend?.executable && !raw.backend.module) checked.backend = { ...raw.backend, module: 'setting.json' };
    try { m = validateManifest(checked, folder); } catch (e) { throw new Error(`${folder}: ${e.message}`); }
    return {
      code: m.code, name: m.name, description: m.description || '', icon: m.icon || null,
      version: m.version, kelbo: m.kelbo, ...(raw.kelbo3 ? { kelbo3: raw.kelbo3 } : {}), kinds: extensionKinds(m), repo: REPO, path: `installable/${folder}`,
      // addon: un host (oggetto) o più host (lista), come nel manifest
      ...(m.addon ? (() => {
        const parts = (m.addons || [m.addon]).map(a => ({ host: a.host, version: a.version, ...(a.optional ? { optional: true } : {}) }));
        return { addon: parts.length === 1 ? parts[0] : parts }; // un oggetto, come prima, quando l'host è uno
      })() : {}),
    };
  });
  return JSON.stringify({ name: 'Kelbo 3 official extensions', extensions }, null, 2) + '\n';
}

const text = build();
if (process.argv.includes('--check')) {
  const current = fs.existsSync(FILE) ? fs.readFileSync(FILE, 'utf8') : '';
  if (current !== text) {
    console.error('index.json non aggiornato: esegui npm run catalog e fai il commit');
    process.exit(1);
  }
  console.log(`index.json aggiornato (${JSON.parse(text).extensions.length} estensioni)`);
} else {
  fs.writeFileSync(FILE, text);
  console.log(`index.json scritto (${JSON.parse(text).extensions.length} estensioni)`);
}
