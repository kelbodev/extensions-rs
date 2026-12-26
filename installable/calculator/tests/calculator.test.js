// Calcolatrice (Kelbo 3): il calcolo è in Rust (test in src/main.rs); qui le rotte della sezione
// nativa: risultato mentre si scrive, errori con la chiave del catalogo, tasti, cronologia
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('calculator', { skip: kit.missing }, () => {}); return; }
const { startServer, i18nProblems } = kit;

const DIR = kit.build(path.join(__dirname, '..'));
let srv;
before(async () => { srv = await startServer({ projects: [] }, { install: [DIR] }); });
after(() => srv?.stop());
const api = (m, p, body) => srv.request(m, `/api/ext/calculator${p}`, body !== undefined ? { body } : {});

test('traduzioni', () => assert.deepEqual(i18nProblems(DIR), []));

test('si carica con la sezione nativa', async () => {
  const ext = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'calculator');
  assert.equal(ext.state, 'ok', ext.error);
  assert.equal(ext.frontend.ui, 'ui.json');
});

test('risultato mentre si scrive: decimale, basi, errori', async () => {
  const ev = async e => (await api('GET', `/eval?expr=${encodeURIComponent(e)}`)).json;
  assert.deepEqual(await ev('0xff + 0b101'), { empty: false, dec: '260', hex: '0x104', bin: '0b1 0000 0100', int: true });
  assert.equal((await ev('0.1 + 0.2')).dec, '0.3');
  assert.equal((await ev('1 / 3')).int, false);
  assert.equal((await ev('')).empty, true);
  assert.deepEqual((await ev('foo(2)')).error, { code: 'calculator.unknown', params: { name: 'foo' } });
  assert.equal((await ev('1 / 0')).error.code, 'calculator.divZero');
  assert.equal((await ev('(1')).error.code, 'calculator.paren');
});

test('tasti, = in cronologia, ans, svuota', async () => {
  const key = async (expr, k) => (await api('POST', '/key', { expr, key: k })).json;
  assert.equal((await key('12', '+')).ui.set.expr, '12 + ');
  assert.equal((await key('12 + ', '3')).ui.set.expr, '12 + 3');
  assert.equal((await key('12 + 3', 'back')).ui.set.expr, '12 +');
  assert.equal((await api('POST', '/key', { expr: '1', key: 'rm -rf' })).status, 400);
  const eq = await key('12 × 3', 'equals');
  assert.equal(eq.ui.set.expr, '36');
  assert.deepEqual(eq.ui.reload, ['history']);
  assert.equal((await key('2 ×', 'ans')).ui.set.expr, '2 × 36');
  const bad = await api('POST', '/key', { expr: '1 +', key: 'equals' });
  assert.equal(bad.status, 400);
  assert.equal(bad.json.code, 'calculator.syntax');
  assert.deepEqual((await api('GET', '/history')).json.items, [{ expr: '12 × 3', result: '36' }]);
  await api('DELETE', '/history');
  assert.deepEqual((await api('GET', '/history')).json.items, []);
});
