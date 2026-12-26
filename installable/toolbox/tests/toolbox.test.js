// Coltellino: le rotte dell'interfaccia nativa (vettori noti di MD5, SHA, HMAC; codifiche avanti e
// indietro; JWT firmati e verificati con HS, RS, PS, ES e chiavi di Node; JSON; confronto; UUID v7;
// timestamp) e accesso ai token in memoria dell'HTTP client (elenco senza valori, valore solo con il
// vault sbloccato)
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const kit = require('../../testkit');
// in Rust (2.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('toolbox', { skip: kit.missing }, () => {}); return; }
const { startServer, i18nProblems } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
let srv;
before(async () => { srv = await startServer({ projects: [] }, { install: [EXT] }); });
after(() => srv?.stop());

test('traduzioni', () => assert.deepEqual(i18nProblems(EXT), []));

const get = async (p, q) => (await srv.request('GET', `/api/ext/toolbox${p}?${new URLSearchParams(q)}`)).json;
const op = (name, body) => srv.request('POST', `/api/ext/toolbox/native/${name}`, { body });

test('interfaccia nativa: ui.json valido, niente pagina web né add-on', async () => {
  const tb = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'toolbox');
  assert.equal(tb.state, 'ok', JSON.stringify(tb.error));
  assert.equal((await srv.request('GET', '/ext/toolbox/view.js')).status, 404);
  assert.ok(!tb.addons?.length);
});

test('hash: vettori noti di MD5, SHA e HMAC, esadecimale e Base64', async () => {
  let r = await get('/native/hash', { text: 'abc', key: '', format: 'hex' });
  assert.deepEqual(r.rows.map(x => [x.name, x.value]).slice(0, 3), [
    ['MD5', '900150983cd24fb0d6963f7d28e17f72'], ['SHA1', 'a9993e364706816aba3e25717850c26c9cd0d89d'],
    ['SHA256', 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad']]);
  r = await get('/native/hash', { text: 'The quick brown fox jumps over the lazy dog', key: 'key', format: 'base64' });
  assert.deepEqual([r.rows[0].ok, r.rows[2].name, r.rows[2].value], [false, 'HMAC-SHA256', '97yD9DBThCSxMpjmqm+xQ+9NWaFJRhdZl0edvC0aPNg=']);
});

test('codifiche avanti e indietro, testo non valido rifiutato', async () => {
  const text = 'Ciao è <b>&"\'</b> 😀 a+b=c';
  for (const codec of ['base64', 'base64url', 'url', 'html', 'hex', 'unicode', 'json']) {
    const e = await get('/native/codec', { codec, direction: 'encode', text });
    assert.equal(e.other, 'decode');
    const d = await get('/native/codec', { codec, direction: 'decode', text: e.out });
    assert.equal(d.out, text, codec);
  }
  const bad = await get('/native/codec', { codec: 'base64', direction: 'decode', text: '@@' });
  assert.equal(bad.error.code, 'toolbox.codec_invalid');
});

test('JWT: decodifica, scadenza, firma e verifica con HS, RS, PS ed ES', async () => {
  const nodeCrypto = require('crypto');
  const exp = Math.floor(Date.now() / 1000) + 3600;
  let r = await op('sign', { header: '{"kid": "k1"}', payload: JSON.stringify({ sub: 'x', exp }), alg: 'HS256', key: 'segreto' });
  const token = r.json.ui.set.jwt;
  const d = await get('/native/jwt', { token: `Bearer ${token}` });
  assert.deepEqual([d.alg, d.hmac, d.valid, d.expired, JSON.parse(d.header).kid, d.times[0].name], ['HS256', true, true, false, 'k1', 'exp']);
  r = await op('verify', { token, key: 'segreto' });
  assert.equal(r.json.ui.set.jwtVerify.ok, true);
  r = await op('verify', { token, key: 'altro' });
  assert.equal(r.json.ui.set.jwtVerify.ok, false);
  assert.equal((await get('/native/jwt', { token: 'a.b.c.d' })).error.code, 'toolbox.jwt_parts');
  // chiavi di Node: firma qui e verifica con Node, firma con Node e verifica qui
  const rsa = nodeCrypto.generateKeyPairSync('rsa', { modulusLength: 2048 });
  const ec = nodeCrypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
  for (const [alg, pair, fmt, sign] of [
    ['RS256', rsa, 'pkcs1', { algorithm: 'sha256' }],
    ['PS256', rsa, 'pkcs8', { algorithm: 'sha256', padding: nodeCrypto.constants.RSA_PKCS1_PSS_PADDING, saltLength: 32 }],
    ['ES256', ec, 'sec1', { algorithm: 'sha256', dsaEncoding: 'ieee-p1363' }],
  ]) {
    const priv = pair.privateKey.export({ type: fmt, format: 'pem' });
    const pub = pair.publicKey.export({ type: 'spki', format: 'pem' });
    r = await op('sign', { header: '', payload: '{"sub": "kelbo"}', alg, key: priv });
    assert.equal(r.status, 200, `${alg}: ${JSON.stringify(r.json)}`);
    const t = r.json.ui.set.jwt;
    const [h, p, sig] = t.split('.');
    const v = { ...sign, key: pair.publicKey };
    assert.ok(nodeCrypto.verify(v.algorithm, Buffer.from(`${h}.${p}`), v, Buffer.from(sig, 'base64url')), alg);
    assert.equal((await op('verify', { token: t, key: pub })).json.ui.set.jwtVerify.ok, true, alg);
    // firmato da Node, con la chiave pubblica in JWK
    const input = `${Buffer.from(JSON.stringify({ alg, typ: 'JWT' })).toString('base64url')}.${Buffer.from('{"a":1}').toString('base64url')}`;
    const s = nodeCrypto.sign(sign.algorithm, Buffer.from(input), { ...sign, key: pair.privateKey }).toString('base64url');
    const jwk = JSON.stringify(pair.publicKey.export({ format: 'jwk' }));
    assert.equal((await op('verify', { token: `${input}.${s}`, key: jwk })).json.ui.set.jwtVerify.ok, true, `${alg} jwk`);
    if (alg === 'RS256') {
      // chiave pubblica OpenSSH (ssh-rsa) e PKCS#1, costruite dalla JWK
      const j = pair.publicKey.export({ format: 'jwk' });
      const part = b => { const x = Buffer.from(b, 'base64url'); const m = x[0] & 0x80 ? Buffer.concat([Buffer.from([0]), x]) : x; const l = Buffer.alloc(4); l.writeUInt32BE(m.length); return Buffer.concat([l, m]); };
      const head = Buffer.from('ssh-rsa'); const hl = Buffer.alloc(4); hl.writeUInt32BE(head.length);
      const ssh = `ssh-rsa ${Buffer.concat([hl, head, part(j.e), part(j.n)]).toString('base64')} prova`;
      assert.equal((await op('verify', { token: t, key: ssh })).json.ui.set.jwtVerify.ok, true, 'ssh-rsa');
      const pkcs1 = pair.publicKey.export({ type: 'pkcs1', format: 'pem' });
      assert.equal((await op('verify', { token: t, key: pkcs1 })).json.ui.set.jwtVerify.ok, true, 'pkcs1');
    }
  }
  r = await op('sign', { header: '', payload: '{}', alg: 'ES256', key: rsa.privateKey.export({ type: 'pkcs8', format: 'pem' }) });
  assert.equal(r.json.code, 'toolbox.jwt_key_mismatch');
  r = await op('sign', { header: '', payload: '{', alg: 'HS256', key: 'k' });
  assert.equal(r.json.code, 'toolbox.json_invalid');
});

test('JSON: formattazione, compressione, chiavi in ordine, errori con riga e colonna', async () => {
  let r = await get('/native/json', { text: '{"b":1,"a":[1,2]}', action: 'format', indent: '4', sort: 'true' });
  assert.deepEqual([r.ok, r.type, r.text], [true, 'object', '{\n    "a": [\n        1,\n        2\n    ],\n    "b": 1\n}']);
  r = await get('/native/json', { text: '{ "a" : 1 }', action: 'minify' });
  assert.equal(r.text, '{"a":1}');
  r = await get('/native/json', { text: 'a"b', action: 'escape' });
  assert.equal(r.text, '"a\\"b"');
  r = await get('/native/json', { text: '"a\\nb"', action: 'unescape' });
  assert.equal(r.text, 'a\nb');
  r = await get('/native/json', { text: '{\n  "a": 1,\n  b: 2\n}', action: 'format' });
  assert.deepEqual([r.error.code, r.error.params.line, r.error.params.col], ['toolbox.json_error_at', 3, 3]);
  assert.match(r.snippet, /\^$/);
});

test('confronto: righe con Myers, righe uguali piegate, opzioni, JSON per percorso', async () => {
  const left = Array.from({ length: 20 }, (_, i) => `riga ${i}`).join('\n');
  const right = left.replace('riga 1\n', 'riga UNO\n') + '\nfine';
  let r = await get('/native/diff', { left, right, mode: 'text' });
  assert.deepEqual([r.added, r.removed, r.same], ['+2', '−1', false]);
  assert.ok(r.rows.some(x => x.fold && x.hidden > 0));
  r = await get('/native/diff', { left, right, mode: 'text', all: 'true' });
  assert.ok(!r.rows.some(x => x.fold));
  r = await get('/native/diff', { left: 'A\nb', right: 'a\nb', mode: 'text', case: 'true' });
  assert.equal(r.same, true);
  r = await get('/native/diff', { left: '{"a":1,"b":[1,2]}', right: '{"b":[1],"a":2,"c":true}', mode: 'json' });
  assert.deepEqual(r.changes.map(c => `${c.kind} ${c.path}`), ['changed $.a', 'removed $.b[1]', 'added $.c']);
  r = await get('/native/diff', { left: '{', right: '{}', mode: 'json' });
  assert.equal(r.error.code, 'toolbox.diff_left_invalid');
});

test('generatori: UUID v4 e v7, stringhe casuali, timestamp', async () => {
  let r = await op('uuids', { version: '7', count: '3' });
  const list = r.json.ui.set.uuids.split('\n');
  assert.equal(list.length, 3);
  for (const u of list) assert.match(u, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  r = await op('uuids', { version: '4', count: 500 });
  assert.equal(r.json.ui.set.uuids.split('\n').length, 100);
  r = await op('random', { length: '40', charset: 'hex' });
  assert.match(r.json.ui.set.rand, /^[0-9a-f]{40}$/);
  r = await get('/native/time', { t: '1731500000' });
  assert.deepEqual(r.rows.map(x => x.value).slice(0, 4).filter((_, i) => i !== 1), ['2024-11-13T12:13:20.000Z', '1731500000', '1731500000000']);
  assert.equal((await get('/native/time', { t: 'ieri' })).invalid, true);
  r = await op('now', {});
  assert.match(r.json.ui.set.timeIn, /^\d{10}$/);
});

test('token dell\'HTTP client: elenco senza valori, valore solo con il vault sbloccato', async () => {
  const api = (m, p, body) => srv.request(m, p, body !== undefined ? { body } : {});
  assert.deepEqual((await api('GET', '/api/ext/toolbox/http-tokens')).json, { available: true, tokens: [] });
  assert.equal((await api('GET', '/api/ext/toolbox/native/tokens')).json.has, false);
  await api('POST', '/api/core/vault/init', { password: 'master-password-tb' });
  const s = (await api('POST', '/api/ext/http-client/sections', { label: 'API' })).json;
  const u = (await api('POST', `/api/ext/http-client/sections/${s.id}/users`, { label: 'Admin', auth: { type: 'manual' } })).json;
  let r = await api('GET', '/api/ext/toolbox/http-tokens');
  assert.deepEqual(r.json.tokens.map(x => [x.sectionLabel, x.userLabel, x.hasToken]), [['API', 'Admin', false]]);
  assert.equal((await api('GET', `/api/ext/toolbox/http-tokens/${s.id}/${u.id}`)).json.code, 'toolbox.token_not_found');
  const jwt = 'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln';
  await api('POST', `/api/ext/http-client/sections/${s.id}/users/${u.id}/token`, { token: jwt });
  r = await api('GET', '/api/ext/toolbox/http-tokens');
  assert.equal(r.json.tokens[0].hasToken, true);
  assert.ok(!JSON.stringify(r.json).includes(jwt), 'l\'elenco non contiene il token');
  r = await api('GET', `/api/ext/toolbox/http-tokens/${s.id}/${u.id}`);
  assert.deepEqual([r.json.token, r.json.section, r.json.user, r.json.source], [jwt, 'API', 'Admin', 'manual']);
  // nell'interfaccia nativa: le voci della scelta e il token nel campo (vault sbloccato)
  const opts = (await api('GET', '/api/ext/toolbox/native/tokens')).json;
  assert.deepEqual(opts.options.map(o => [o.value, o.label]), [[`${s.id}/${u.id}`, 'API · Admin']]);
  r = await api('POST', '/api/ext/toolbox/native/httpToken', { value: opts.options[0].value });
  assert.deepEqual([r.json.ui.set.jwt, r.json.ui.set.jwtSource], [jwt, 'API · Admin']);
  await api('POST', '/api/core/vault/lock', {});
  r = await api('GET', `/api/ext/toolbox/http-tokens/${s.id}/${u.id}`);
  assert.equal(r.status, 423);
  assert.equal((await api('GET', '/api/ext/toolbox/http-tokens/..%2Fx/y')).status, 400);
});

