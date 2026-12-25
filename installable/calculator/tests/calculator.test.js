// Calcolatrice: espressioni (precedenza, potenze, funzioni, esadecimale e binario, errori),
// formato del risultato, aggiunta dei numeri cliccati e caricamento in Kelbo
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');
const { startServer, i18nProblems } = require('../../testkit');

const EXT = path.join(__dirname, '..');
const load = () => import(pathToFileURL(path.join(EXT, 'view.js')).href);
let srv;
before(async () => { srv = await startServer({ projects: [] }, { install: [EXT] }); });
after(() => srv?.stop());

test('traduzioni', () => assert.deepEqual(i18nProblems(EXT), []));

test('si carica senza errori', async () => {
  const { json: list } = await srv.request('GET', '/api/core/extensions');
  const ext = list.find(e => e.code === 'calculator');
  assert.ok(ext, 'estensione elencata');
  assert.notEqual(ext.state, 'disabled', ext.error);
  assert.equal(ext.frontend.panel, false);
  assert.deepEqual(ext.kinds, ['addon']);
});

test('espressioni: precedenza, segni, potenze, funzioni, costanti', async () => {
  const { evaluate } = await load();
  assert.equal(evaluate('1 + 2 * 3'), 7);
  assert.equal(evaluate('(1 + 2) * 3'), 9);
  assert.equal(evaluate('10 / 4'), 2.5);
  assert.equal(evaluate('10 % 4'), 2);
  assert.equal(evaluate('2 ^ 3 ^ 2'), 512);
  assert.equal(evaluate('-2 ^ 2'), -4);
  assert.equal(evaluate('2 ^ -1'), 0.5);
  assert.equal(evaluate('5 - -3'), 8);
  assert.equal(evaluate('12 × 3 ÷ 4 − 1'), 8);
  assert.equal(evaluate('sqrt(16) + abs(-2)'), 6);
  assert.equal(evaluate('round(2.5) + floor(1.9) + ceil(1.1)'), 6);
  assert.equal(evaluate('log(1000)'), 3);
  assert.equal(evaluate('2 * PI'), 2 * Math.PI);
  assert.equal(evaluate('0xff + 0b101'), 260);
  assert.equal(evaluate('1.5e3 + .5'), 1500.5);
  assert.equal(evaluate(''), null);
  assert.equal(evaluate('   '), null);
});

test('espressioni: errori con la chiave del catalogo', async () => {
  const { evaluate } = await load();
  const key = expr => { try { evaluate(expr); return null; } catch (e) { return [e.key, e.params]; } };
  assert.deepEqual(key('1 +'), ['error.syntax', {}]);
  assert.deepEqual(key('(1 + 2'), ['error.paren', {}]);
  assert.deepEqual(key('1 + 2)'), ['error.paren', {}]);
  assert.deepEqual(key('1 / 0'), ['error.divZero', {}]);
  assert.deepEqual(key('5 % 0'), ['error.divZero', {}]);
  assert.deepEqual(key('foo(2)'), ['error.unknown', { name: 'foo' }]);
  assert.deepEqual(key('10 ^ 400'), ['error.range', {}]);
  assert.deepEqual(key('1 $ 2'), ['error.syntax', {}]);
  assert.deepEqual(key('alert(1)'), ['error.unknown', { name: 'alert' }]);
  assert.deepEqual(key('constructor'), ['error.unknown', { name: 'constructor' }]);
});

test('risultato: niente residui della virgola mobile, basi per gli interi', async () => {
  const { evaluate, formatResult, radixes } = await load();
  assert.equal(formatResult(evaluate('0.1 + 0.2')), '0.3');
  assert.equal(formatResult(evaluate('1 / 3')), '0.333333333333333');
  assert.equal(formatResult(-0), '0');
  assert.deepEqual(radixes(255), { hex: '0xFF', bin: '0b11111111' });
  assert.deepEqual(radixes(-10), { hex: '-0xA', bin: '-0b1010' });
  assert.equal(radixes(1.5), null);
  const { groupBits } = await load();
  assert.equal(groupBits('0b1001111001000'), '0b1 0011 1100 1000');
  assert.equal(groupBits('-0b1010'), '-0b1010');
  assert.equal(groupBits('0b11111111'), '0b1111 1111');
});

test('numero cliccato: in fondo all\'espressione, con un + dopo un numero', async () => {
  const { appendValue } = await load();
  assert.equal(appendValue('', '12'), '12');
  assert.equal(appendValue('12', '30'), '12 + 30');
  assert.equal(appendValue('12 * ', '3'), '12 * 3');
  assert.equal(appendValue('(', '-4'), '( -4');
  assert.equal(appendValue('(1 + 2)', '3.5'), '(1 + 2) + 3.5');
});
