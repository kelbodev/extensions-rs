// Traduzioni di ogni estensione: cataloghi validi, chiavi usate presenti, nessun testo nel codice
const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { i18nProblems, validateManifest, extensionDirs } = require('../testkit');

for (const dir of extensionDirs()) {
  const code = path.basename(dir);
  test(`${code}: manifest valido, traduzioni complete e coerenti`, () => {
    const manifest = require(path.join(dir, 'setting.json'));
    assert.equal(manifest.code, code);
    validateManifest(manifest, code); // lancia un errore se non è valido
    assert.deepEqual(i18nProblems(dir), []);
  });
}
