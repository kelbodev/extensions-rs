// Traduzioni di ogni estensione: cataloghi validi, chiavi usate presenti, nessun testo nel codice
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { i18nProblems, validateManifest, extensionDirs } = require('../testkit');

const rustSources = d => (fs.existsSync(d) ? fs.readdirSync(d, { recursive: true }) : [])
  .filter(f => f.endsWith('.rs')).map(f => path.join(d, f));

for (const dir of extensionDirs()) {
  const code = path.basename(dir);
  test(`${code}: manifest valido, traduzioni complete e coerenti`, () => {
    const manifest = require(path.join(dir, 'setting.json'));
    assert.equal(manifest.code, code);
    // backend in Rust ("native": true): il validatore di Kelbo 2 vuole un modulo JavaScript
    const checked = { ...manifest };
    if (manifest.backend?.native) checked.backend = { ...manifest.backend, module: 'native' };
    // widget nativi (`ui`, Kelbo 3): il validatore di Kelbo 2 vuole un file `js`; il core li controlla
    if (checked.widgets) checked.widgets = checked.widgets.map(w => (w.ui && !w.js ? { ...w, js: w.ui } : w));
    validateManifest(checked, code); // lancia un errore se non è valido
    assert.deepEqual(i18nProblems(dir), []);
    // errori dei backend in Rust: ogni Error::new(.., "nome", ..) ha errors.<nome> nel catalogo
    const it = require(path.join(dir, 'i18n/it.json'));
    for (const f of rustSources(path.join(dir, 'src'))) {
      for (const [, name] of fs.readFileSync(f, 'utf8').matchAll(/Error::new\(\s*\d+,\s*"([a-z0-9_]+)"/g)) {
        assert.ok(`errors.${name}` in it, `${path.relative(dir, f)}: errors.${name} manca in i18n/it.json`);
      }
    }
  });
}
