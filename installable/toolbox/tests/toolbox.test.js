// Coltellino: funzioni del pannello (vettori noti di MD5, SHA, HMAC; codifiche avanti e indietro;
// JWT firmati e verificati con HS, RS256, ES256; UUID v7; timestamp) e accesso ai token in memoria
// dell'HTTP client (elenco senza valori, valore solo con il vault sbloccato)
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');
const kit = require('../../testkit');
// in Rust (2.x): Kelbo 3 con l'eseguibile compilato; senza Kelbo 3 i test si saltano
if (kit.missing) { test('toolbox', { skip: kit.missing }, () => {}); return; }
const { startServer, i18nProblems } = kit;

const EXT = kit.build(path.join(__dirname, '..'));
const load = () => import(pathToFileURL(path.join(EXT, 'view.js')).href);
let srv;
before(async () => { srv = await startServer({ projects: [] }, { install: [EXT] }); });
after(() => srv?.stop());

test('traduzioni', () => assert.deepEqual(i18nProblems(EXT), []));

test('hash: vettori noti di MD5, SHA e HMAC', async () => {
  const c = await load();
  const hex = async (a, s, k) => c.toHex(await c.digest(a, c.toBytes(s), k ? c.toBytes(k) : null));
  const fox = 'The quick brown fox jumps over the lazy dog';
  assert.equal(await hex('md5', ''), 'd41d8cd98f00b204e9800998ecf8427e');
  assert.equal(await hex('md5', fox), '9e107d9d372bb6826bd81d3542a419d6');
  assert.equal(await hex('md5', 'a'.repeat(1000)), 'cabe45dcc9ae5b66ba86600cca6b8ba8');
  assert.equal(await hex('sha1', 'abc'), 'a9993e364706816aba3e25717850c26c9cd0d89d');
  assert.equal(await hex('sha256', 'abc'), 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
  assert.equal(await hex('sha256', fox, 'key'), 'f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8');
  assert.equal(await c.digest('md5', c.toBytes('x'), c.toBytes('k')), null);
});

test('codifiche avanti e indietro, testo non valido rifiutato', async () => {
  const c = await load();
  const s = 'Ciao è 😀 <a&b> "x"\n';
  for (const [k, codec] of Object.entries(c.CODECS)) assert.equal(codec.decode(codec.encode(s)), s, k);
  assert.equal(c.CODECS.base64.encode('è'), 'w6g=');
  assert.equal(c.CODECS.url.decode('a+b%20c'), 'a b c');
  assert.equal(c.CODECS.html.decode('&#x1F600;&#233;&nbsp;&unknown;'), '😀é &unknown;');
  assert.equal(c.CODECS.unicode.decode('\\u{1F600}\\u00e8'), '😀è');
  for (const [k, bad] of [['base64', '***'], ['hex', 'zz'], ['base64url', 'a+b'], ['json', '"x" 1']]) assert.throws(() => c.CODECS[k].decode(bad), Error, k);
});

test('JWT: decodifica, scadenza, firma e verifica HS256, RS256, ES256', async () => {
  const c = await load();
  const tok = await c.signJwt({ alg: 'HS384' }, { sub: '42', exp: Math.floor(Date.now() / 1000) - 10 }, 's3cret');
  const d = c.decodeJwt(`Bearer ${tok}`);
  assert.deepEqual([d.header.alg, d.header.typ, d.payload.sub, d.expired], ['HS384', 'JWT', '42', true]);
  assert.equal(await c.verifyJwt(tok, 's3cret'), true);
  assert.equal(await c.verifyJwt(tok, 'wrong'), false);
  assert.throws(() => c.decodeJwt('abc'), /jwt_parts/);
  assert.throws(() => c.decodeJwt('a.b.c'), /jwt_json/);
  // RS256 ed ES256 con chiavi generate qui: firma con la privata, verifica con la pubblica in PEM e JWK
  const { subtle } = globalThis.crypto;
  for (const [alg, gen, sign] of [
    ['RS256', { name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, { name: 'RSASSA-PKCS1-v1_5' }],
    ['ES256', { name: 'ECDSA', namedCurve: 'P-256' }, { name: 'ECDSA', hash: 'SHA-256' }],
  ]) {
    const kp = await subtle.generateKey(gen, true, ['sign', 'verify']);
    const input = `${c.b64urlEncodeBytes(c.toBytes(JSON.stringify({ alg, typ: 'JWT' })))}.${c.b64urlEncodeBytes(c.toBytes(JSON.stringify({ sub: 'x' })))}`;
    const sig = c.b64urlEncodeBytes(new Uint8Array(await subtle.sign(sign, kp.privateKey, c.toBytes(input))));
    const spki = c.bytesToBase64(new Uint8Array(await subtle.exportKey('spki', kp.publicKey)));
    const pem = `-----BEGIN PUBLIC KEY-----\n${spki.match(/.{1,64}/g).join('\n')}\n-----END PUBLIC KEY-----`;
    assert.equal(await c.verifyJwt(`${input}.${sig}`, pem), true, alg);
    assert.equal(await c.verifyJwt(`${input}.${sig}`, JSON.stringify(await subtle.exportKey('jwk', kp.publicKey))), true, `${alg} jwk`);
    assert.equal(await c.verifyJwt(`${input}.${sig.slice(0, -4)}AAAA`, pem), false, `${alg} alterato`);
  }
  await assert.rejects(c.verifyJwt(`${c.b64urlEncodeBytes(c.toBytes('{"alg":"RS256"}'))}.e30.x`, 'nope'), /jwt_key/);
  await assert.rejects(c.signJwt({ alg: 'RS256' }, {}, 'k'), /jwt_private_key/);
});

test('JWT: firma con chiave privata (.key) e voci in più nell\'header, verifica con la pubblica (.pub) in ogni formato', async () => {
  const c = await load();
  const nodeCrypto = require('crypto');
  // OpenSSH (.pub di ssh-keygen): stringhe con lunghezza a 4 byte, numeri come mpint
  const sshString = b => { const len = Buffer.alloc(4); len.writeUInt32BE(b.length); return Buffer.concat([len, b]); };
  const mpint = b => (b[0] & 0x80 ? Buffer.concat([Buffer.from([0]), b]) : b);
  const sshPub = (type, ...parts) => `${type} ${Buffer.concat([sshString(Buffer.from(type)), ...parts.map(sshString)]).toString('base64')} utente@host`;
  const rsa = nodeCrypto.generateKeyPairSync('rsa', { modulusLength: 2048 });
  const ec = nodeCrypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const ec384 = nodeCrypto.generateKeyPairSync('ec', { namedCurve: 'P-384' });
  const jwkOf = k => k.export({ format: 'jwk' });
  const rsaJwk = jwkOf(rsa.publicKey), ecJwk = jwkOf(ec.publicKey);
  const keys = {
    rsa: {
      priv: [rsa.privateKey.export({ type: 'pkcs8', format: 'pem' }), rsa.privateKey.export({ type: 'pkcs1', format: 'pem' }), JSON.stringify(jwkOf(rsa.privateKey))],
      pub: [rsa.publicKey.export({ type: 'spki', format: 'pem' }), rsa.publicKey.export({ type: 'pkcs1', format: 'pem' }), JSON.stringify(rsaJwk),
        sshPub('ssh-rsa', mpint(Buffer.from(rsaJwk.e, 'base64url')), mpint(Buffer.from(rsaJwk.n, 'base64url')))],
    },
    ec: {
      priv: [ec.privateKey.export({ type: 'pkcs8', format: 'pem' }), ec.privateKey.export({ type: 'sec1', format: 'pem' }), JSON.stringify(jwkOf(ec.privateKey))],
      pub: [ec.publicKey.export({ type: 'spki', format: 'pem' }), JSON.stringify(ecJwk),
        sshPub('ecdsa-sha2-nistp256', Buffer.from('nistp256'), Buffer.concat([Buffer.from([4]), Buffer.from(ecJwk.x, 'base64url'), Buffer.from(ecJwk.y, 'base64url')]))],
    },
  };
  const header = { kid: 'chiave-2026', x5t: 'abc', typ: 'at+jwt' };
  for (const [alg, kind] of [['RS256', 'rsa'], ['RS512', 'rsa'], ['PS384', 'rsa'], ['ES256', 'ec']]) {
    for (const priv of keys[kind].priv) {
      const tok = await c.signJwt({ ...header, alg }, { sub: '7' }, priv);
      const d = c.decodeJwt(tok);
      assert.deepEqual([d.header.alg, d.header.kid, d.header.x5t, d.header.typ], [alg, 'chiave-2026', 'abc', 'at+jwt'], `${alg} header`);
      for (const pub of keys[kind].pub) assert.equal(await c.verifyJwt(tok, pub), true, `${alg} ${priv.slice(0, 30)} → ${pub.slice(0, 30)}`);
      // firma riconosciuta anche da Node (JWS: ECDSA in r||s)
      const [h, p, sig] = tok.split('.');
      const opts = alg.startsWith('PS') ? { key: rsa.publicKey, padding: nodeCrypto.constants.RSA_PKCS1_PSS_PADDING, saltLength: 48 }
        : kind === 'ec' ? { key: ec.publicKey, dsaEncoding: 'ieee-p1363' } : rsa.publicKey;
      assert.equal(nodeCrypto.verify(`sha${alg.slice(2)}`, Buffer.from(`${h}.${p}`), opts, Buffer.from(sig, 'base64url')), true, `${alg} node`);
    }
  }
  // errori chiari: chiave cifrata, privata al posto della pubblica, chiave dell'altro tipo, curva diversa
  const encrypted = rsa.privateKey.export({ type: 'pkcs8', format: 'pem', cipher: 'aes-256-cbc', passphrase: 'x' });
  await assert.rejects(c.signJwt({ alg: 'RS256' }, {}, encrypted), /jwt_key_encrypted/);
  const tok = await c.signJwt({ alg: 'RS256' }, {}, keys.rsa.priv[0]);
  await assert.rejects(c.verifyJwt(tok, keys.rsa.priv[0]), /jwt_need_public/);
  await assert.rejects(c.signJwt({ alg: 'ES256' }, {}, keys.rsa.priv[1]), /jwt_key_mismatch/);
  await assert.rejects(c.verifyJwt(tok, keys.ec.pub[2]), /jwt_key_mismatch/);
  const es384 = await c.signJwt({ alg: 'ES384' }, {}, ec384.privateKey.export({ type: 'sec1', format: 'pem' }));
  assert.equal(await c.verifyJwt(es384, ec384.publicKey.export({ type: 'spki', format: 'pem' })), true);
  await assert.rejects(c.verifyJwt(es384, keys.ec.pub[2]), /jwt_key_mismatch/);
});

test('JSON: formattazione, compressione, chiavi in ordine, errori con riga e colonna', async () => {
  const m = await load();
  const r = m.jsonFormat('{"b":1,"a":{"d":[1,2],"c":null}}', { sort: true, indent: 4 });
  assert.equal(r.text, '{\n    "a": {\n        "c": null,\n        "d": [\n            1,\n            2\n        ]\n    },\n    "b": 1\n}');
  assert.equal(m.jsonFormat('{ "a" : [ 1 , 2 ] }', { minify: true }).text, '{"a":[1,2]}');
  assert.equal(m.jsonFormat('[1]', { indent: 'tab' }).text, '[\n\t1\n]');
  for (const [text, line, col] of [['{\n  "a": 1,\n  "b": [1, 2,]\n}', 3, 14], ['{"a" 1}', 1, 6], ['[1, 2', 1, 6], ['{"a":1} x', 1, 9], ['"\\x"', 1, 3], ['', 1, 1]]) {
    const e = m.jsonFormat(text).error;
    assert.deepEqual([e.line, e.col], [line, col], JSON.stringify(text));
    assert.ok(!/is not valid JSON/.test(e.message), e.message);
  }
  assert.equal(m.jsonErrorAt('{"a": [true, false, null, -1.5e3, "\\u00e8"]}'), -1);
});

test('confronto: righe con Myers, parti cambiate nella riga, opzioni, JSON per percorso', async () => {
  const m = await load();
  const d = m.diffText('a\nb\nc\nd', 'a\nB x\nc\ne\nf');
  assert.deepEqual(d.rows.map(r => r.type), ['eq', 'mod', 'eq', 'mod', 'ins']);
  assert.deepEqual([d.added, d.removed, d.same], [3, 2, false]);
  assert.deepEqual(d.rows[1].chars.right, [{ op: '+', text: 'B x' }]);
  assert.deepEqual(m.diffChars('const x = 1;', 'const y = 1;').left, [{ op: '=', text: 'const ' }, { op: '-', text: 'x' }, { op: '=', text: ' = 1;' }]);
  assert.equal(m.diffText('A  b', 'a b', { ignoreWhitespace: true, ignoreCase: true }).same, true);
  assert.equal(m.diffText('A  b', 'a b').same, false);
  assert.equal(m.diffText('', '').same, true);
  // Myers: lo script minimo (lunghezza dell'LCS) su un esempio noto
  const ops = m.myers('ABCABBA'.split(''), 'CBABAC'.split(''));
  assert.equal(ops.filter(o => o.op === '=').length, 4);
  assert.deepEqual(m.diffJson({ a: 1, b: { c: [1, 2] }, d: 'x', 'k-1': 0 }, { a: 1, b: { c: [1, 3, 4] }, e: true, 'k-1': 0 }), [
    { path: '$.b.c[1]', kind: 'changed', before: 2, after: 3 }, { path: '$.b.c[2]', kind: 'added', after: 4 },
    { path: '$.d', kind: 'removed', before: 'x' }, { path: '$.e', kind: 'added', after: true },
  ]);
  assert.deepEqual(m.diffJson({ 'a b': 1 }, { 'a b': 2 })[0].path, '$["a b"]');
});

test('generatori: UUID v4 e v7, stringhe casuali, timestamp', async () => {
  const c = await load();
  assert.match(c.uuid4(), /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  const u = c.uuid7(Date.UTC(2026, 0, 1));
  assert.match(u, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.equal(parseInt(u.replace(/-/g, '').slice(0, 12), 16), Date.UTC(2026, 0, 1));
  assert.ok(c.uuid7(1000) < c.uuid7(2000));
  assert.match(c.randomString(64, 'hex'), /^[0-9a-f]{64}$/);
  assert.equal(c.randomString(10).length, 10);
  assert.equal(c.parseTime('1731500000'), 1731500000000);
  assert.equal(c.parseTime('1731500000123'), 1731500000123);
  assert.equal(c.parseTime('2026-01-01T00:00:00Z'), Date.UTC(2026, 0, 1));
  assert.equal(c.parseTime('domani'), null);
});

test('token dell\'HTTP client: elenco senza valori, valore solo con il vault sbloccato', async () => {
  const api = (m, p, body) => srv.request(m, p, body !== undefined ? { body } : {});
  assert.deepEqual((await api('GET', '/api/ext/toolbox/http-tokens')).json, { available: true, tokens: [] });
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
  await api('POST', '/api/core/vault/lock', {});
  r = await api('GET', `/api/ext/toolbox/http-tokens/${s.id}/${u.id}`);
  assert.equal(r.status, 423);
  assert.equal((await api('GET', '/api/ext/toolbox/http-tokens/..%2Fx/y')).status, 400);
});

test('add-on facoltativo dell\'HTTP: pulsanti JSON e Confronta sulla risposta', async () => {
  const tb = (await srv.request('GET', '/api/core/extensions')).json.find(e => e.code === 'toolbox');
  assert.deepEqual([tb.state, tb.kinds, tb.addon.host, tb.addon.optional, tb.addonActive], ['ok', ['component', 'addon'], 'http-client', true, true]);
  // anche del Mock: un modulo per due host
  assert.deepEqual(tb.addons.map(a => [a.host, a.js, a.optional, a.active]), [['http-client', 'addon.js', true, true], ['mock-server', 'addon.js', true, true]]);
  const js = await srv.request('GET', '/ext/toolbox/addon.js');
  assert.equal(js.status, 200);
  assert.match(js.text, /addResponseAction/);
  assert.match(js.text, /addBodyAction/);
});
