// Color picker attraverso Kelbo: palette (creazione, modifica, validazione, export e import,
// collegamenti al progetto), colori nei file di un progetto, strumenti MCP, traduzioni
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
// in Rust (2.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('color-picker', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir, mcpClient, i18nProblems } = kit;

const EXT = process.env.JS_BASELINE ? path.join(__dirname, '..') : kit.build(path.join(__dirname, '..'));
let srv, mcp, dir;
const api = (method, p, body) => srv.request(method, `/api/ext/color-picker${p}`, body !== undefined ? { body } : {});
const write = (rel, text) => { const f = path.join(dir, ...rel.split('/')); fs.mkdirSync(path.dirname(f), { recursive: true }); fs.writeFileSync(f, text); };

before(async () => {
  dir = tmpDir('kelbo-colors-');
  write('src/styles.scss', ':root {\n  --brand: #3B82F6;\n  --bg: rgb(255 255 255 / 50%);\n}\n$accent: #f0f;\n.a { color: var(--brand); border: 1px solid #3b82f6; }\n');
  write('src/app/app.html', '<a href="#top">#123</a><div style="color: hsl(210, 50%, 40%)"></div>\n');
  write('src/app/theme.ts', "export const primary = '#3b82f6';\n");
  write('node_modules/lib/x.css', '.x { color: #abcdef; }\n');
  write('dist/main.css', '.y { color: #fedcba; }\n');
  srv = await startServer({ projects: [{ id: 'web', label: 'Web', path: dir }] }, { install: [EXT] });
  mcp = await mcpClient(srv);
});
after(async () => { await mcp?.close(); await srv?.stop(); });

test('traduzioni', () => assert.deepEqual(i18nProblems(EXT), []));

// i colori nel testo (hex, rgb, hsl, nomi delle variabili) sono nei test Rust di src/main.rs

test('colori del progetto: conteggio, file, variabili; node_modules e dist esclusi', async () => {
  const r = await api('GET', '/projects/web/colors');
  assert.equal(r.status, 200, r.text);
  const byHex = Object.fromEntries(r.json.colors.map(c => [c.hex, c]));
  assert.equal(r.json.colors[0].hex, '#3b82f6');
  assert.equal(byHex['#3b82f6'].count, 3);
  assert.deepEqual(byHex['#3b82f6'].names, ['--brand']);
  assert.deepEqual(byHex['#3b82f6'].files.map(f => f.file).sort(), ['src/app/theme.ts', 'src/styles.scss']);
  assert.ok(byHex['#ffffff80'] && byHex['#ff00ff'] && byHex['#336699']);
  assert.ok(!byHex['#abcdef'] && !byHex['#fedcba']);
  assert.equal((await api('GET', '/projects/nope/colors')).status, 404);
});

test('palette: crea, modifica, valida, elimina; collegamenti del progetto', async () => {
  let r = await api('POST', '/palettes', { name: 'Brand', projectId: 'web', colors: [{ value: '#3B82F6', name: 'primary' }, { value: '#ffffff80' }] });
  assert.equal(r.status, 200, r.text);
  const id = r.json.id;
  assert.deepEqual(r.json.colors, [{ value: '#3b82f6', name: 'primary' }, { value: '#ffffff80' }]);
  r = await api('PUT', `/palettes/${id}`, { name: 'Brand 2', projectId: 'web', colors: [{ value: '#000000' }] });
  assert.equal(r.json.name, 'Brand 2');
  assert.deepEqual(srv.readConfig().colorPalettes.palettes.map(p => p.name), ['Brand 2']);
  for (const [body, code] of [
    [{ name: '', colors: [] }, 'color-picker.palette_name'],
    [{ name: 'x', colors: [{ value: 'red; }' }] }, 'color-picker.color_invalid'],
    [{ name: 'x', colors: 'no' }, 'color-picker.palette_colors'],
    [{ name: 'x', colors: [], projectId: 'nope' }, 'color-picker.project_not_found'],
  ]) assert.equal((await api('POST', '/palettes', body)).json.code, code);
  const links = (await srv.request('GET', '/api/core/projects/web/links')).json.links;
  assert.ok(links.some(l => l.code === 'color-picker' && l.key === 'links.palettes'));
  // import in unione: le palette nuove si aggiungono
  r = await srv.request('POST', '/api/core/config/import', { body: { mode: 'merge', config: { colorPalettes: { palettes: [{ id: 'abcdef123456', name: 'Importata', projectId: null, colors: [{ value: '#123456' }] }] } } } });
  assert.equal(r.status, 200, r.text);
  assert.equal((await api('GET', '/palettes')).json.palettes.length, 2);
  r = await srv.request('POST', '/api/core/config/import', { body: { mode: 'merge', config: { colorPalettes: { palettes: [{ id: 'x', name: 'Bad', colors: [] }] } } } });
  assert.equal(r.status, 400);
  assert.equal((await api('DELETE', `/palettes/${id}`)).status, 200);
  assert.equal((await api('DELETE', `/palettes/${id}`)).status, 404);
});

test('strumenti MCP: palette e colori del progetto', async () => {
  let r = await mcp.callTool({ name: 'color_picker_palettes', arguments: {} });
  assert.deepEqual(r.structuredContent.palettes.map(p => p.name), ['Importata']);
  r = await mcp.callTool({ name: 'color_picker_project_colors', arguments: { project: 'web', limit: 2 } });
  assert.equal(r.structuredContent.colors.length, 2);
  assert.equal(r.structuredContent.truncated, true);
});

test('sezione nativa: colore dai cursori, formati, sfumature, contrasto, palette, colori del progetto', async () => {
  let v = (await api('GET', '/native/view?h=210&s=66.67&v=60&a=100&bg=%23ffffff')).json;
  assert.equal(v.hex, '#336699');
  assert.deepEqual(v.formats.map(f => f.name), ['HEX', 'RGB', 'HSL', 'OKLCH', 'CSS']);
  assert.equal(v.shades.length, 11);
  assert.equal(v.shades.filter(s => s.base).length, 1);
  assert.equal(v.harmonies.length, 5);
  assert.equal(v.contrast.ratio, '6.00:1');
  assert.deepEqual(v.contrast.levels.map(l => l.pass), [true, false, true, true, true]);
  // un colore scritto → i cursori
  let r = (await api('POST', '/native/parse', { input: 'teal' })).json;
  assert.equal(r.ui.set.h, 180);
  assert.equal((await api('POST', '/native/parse', { input: 'nope' })).json.code, 'color-picker.color_invalid');
  // un colore scelto tra le sfumature: i suoi formati, il principale non cambia
  const picked = (await api('GET', '/native/view?h=210&s=66.67&v=60&a=100&bg=&pick=%239fc4ec')).json;
  assert.equal(picked.hex, '#336699');
  assert.equal(picked.pick.hex, '#9fc4ec');
  assert.ok(picked.pick.formats.some(f => f.value === 'rgb(159 196 236)'));
  assert.equal(v.pick, null);
  v = (await api('GET', '/native/view?h=180&s=100&v=50.2&a=100&bg=')).json;
  assert.equal(v.recent[0].hex, '#008080');
  // palette: nuova, colore aggiunto e tolto, eliminata
  r = (await api('POST', '/native/savePalette', { id: '', name: 'Brand', projectId: 'web', colors: v.shadeColors })).json;
  assert.equal(r.ui.close, true);
  let pal = (await api('GET', '/native/palettes')).json;
  const g = pal.groups.find(x => !x.general);
  const p = g.palettes.find(x => x.name === 'Brand');
  assert.equal(p.count, 11);
  assert.ok(p.css.includes('--brand-50:'));
  await api('POST', '/native/addColor', { id: p.id, hex: '#ff0000' });
  await api('POST', '/native/removeColor', { id: p.id, index: 0 });
  pal = (await api('GET', '/native/palettes')).json;
  assert.equal(pal.groups.find(x => !x.general).palettes.find(x => x.id === p.id).colors.at(-1).hex, '#ff0000');
  const scan = (await api('GET', '/native/scan?project=web')).json;
  assert.ok(scan.has && scan.rows[0].hex.startsWith('#'));
  const w = (await api('GET', '/native/widget?project=web')).json;
  assert.ok(w.colors.length > 0 && w.palettes.some(x => x.name === 'Brand'));
  await api('POST', '/native/deletePalette', { id: p.id });
  assert.ok(!JSON.stringify((await api('GET', '/native/palettes')).json).includes(p.id));
});
