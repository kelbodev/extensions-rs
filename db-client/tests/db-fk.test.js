// Chiavi esterne nella griglia: elenco delle chiavi (su una colonna), valori da scegliere con
// ricerca, descrizioni dei valori mostrati, campi mostrati scelti e salvati nella connessione.
// Con MySQL; saltato se mysqld non è installato.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { startServer } = require('../../testkit');
const { startMysql } = require('./mysql');

test('chiavi esterne: elenco, opzioni con ricerca, descrizioni, campi mostrati', async t => {
  const my = await startMysql();
  if (!my) return t.skip('mysqld non installato');
  const s = await startServer({ groups: [], servers: [], projects: [] });
  try {
    const api = (m, p, body) => s.request(m, `${p.startsWith('/vault') ? '/api/core' : '/api/ext/db-client'}${p}`, { body: body ?? (m === 'POST' ? {} : undefined) });
    await api('POST', '/vault/init', { password: 'master-password-db' });
    await api('POST', '/connections', { id: 'c', label: 'Locale', host: '127.0.0.1', port: my.port, database: 'app', user: 'devdock', password: 'devdock-pass' });
    const run = async sql => { let r = await api('POST', '/connections/c/query', { sql, database: 'app' }); if (r.status === 428) r = await api('POST', '/connections/c/query', { sql, database: 'app', confirm: r.json.token }); assert.ok(r.status < 300, r.text); };
    await run('CREATE TABLE fk_citta (id INT PRIMARY KEY, nome VARCHAR(50), provincia CHAR(2))');
    await run('CREATE TABLE fk_clienti (id INT PRIMARY KEY, codice INT, ragione_sociale VARCHAR(100), email VARCHAR(100), citta_id INT, CONSTRAINT fk_citta FOREIGN KEY (citta_id) REFERENCES fk_citta (id))');
    await run('CREATE TABLE fk_ordini (id INT PRIMARY KEY, cliente_id INT NOT NULL, totale DECIMAL(10,2), CONSTRAINT fk_cliente FOREIGN KEY (cliente_id) REFERENCES fk_clienti (id))');
    await run("INSERT INTO fk_citta VALUES (1, 'Verona', 'VR'), (2, 'Milano', 'MI')");
    await run("INSERT INTO fk_clienti VALUES (7, 100, 'Rossi Srl', 'info@rossi.it', 1), (8, 101, 'Bianchi Spa', 'b@b.it', 2), (9, 102, 'Verdi & C', NULL, 1)");
    await run('INSERT INTO fk_ordini VALUES (1, 7, 10), (2, 9, 20)');
    const base = '/connections/c/databases/app/tables';

    // chiavi esterne: campi mostrati automatici, i testi prima (codice è un numero)
    let r = await api('GET', `${base}/fk_ordini/foreign-keys`);
    assert.equal(r.status, 200, r.text);
    assert.deepEqual(r.json.foreignKeys.map(f => [f.column, f.refTable, f.refColumn, f.display, f.chosen]), [['cliente_id', 'fk_clienti', 'id', ['ragione_sociale', 'email'], false]]);
    assert.deepEqual(r.json.foreignKeys[0].columns, ['id', 'codice', 'ragione_sociale', 'email', 'citta_id']);

    // opzioni: ordinate per il primo campo mostrato, con ricerca su valore e campi
    r = await api('POST', `${base}/fk_ordini/fk-options`, { column: 'cliente_id' });
    assert.deepEqual(r.json.rows, [{ value: 8, labels: ['Bianchi Spa', 'b@b.it'] }, { value: 7, labels: ['Rossi Srl', 'info@rossi.it'] }, { value: 9, labels: ['Verdi & C', null] }]);
    assert.equal(r.json.more, false);
    r = await api('POST', `${base}/fk_ordini/fk-options`, { column: 'cliente_id', q: 'ross' });
    assert.deepEqual(r.json.rows.map(x => x.value), [7]);
    r = await api('POST', `${base}/fk_ordini/fk-options`, { column: 'cliente_id', q: '9' });
    assert.deepEqual(r.json.rows.map(x => x.value), [9], 'anche sul valore');
    assert.equal((await api('POST', `${base}/fk_ordini/fk-options`, { column: 'totale' })).status, 404);

    // descrizioni dei valori di una pagina (anche come testo, e un valore che non c'è)
    r = await api('POST', `${base}/fk_ordini/fk-labels`, { column: 'cliente_id', values: [7, '9', 42] });
    assert.deepEqual(r.json.labels, { 7: ['Rossi Srl', 'info@rossi.it'], 9: ['Verdi & C', null] });

    // campi scelti: salvati nella connessione per la tabella riferita, poi usati ovunque
    r = await api('PUT', '/connections/c/fk-display', { db: 'app', table: 'fk_clienti', columns: ['codice'] });
    assert.equal(r.status, 200, r.text);
    r = await api('GET', `${base}/fk_ordini/foreign-keys`);
    assert.deepEqual([r.json.foreignKeys[0].display, r.json.foreignKeys[0].chosen], [['codice'], true]);
    r = await api('POST', `${base}/fk_ordini/fk-labels`, { column: 'cliente_id', values: [7] });
    assert.deepEqual(r.json.labels, { 7: [100] });
    assert.deepEqual(s.readConfig().dbConnections[0].fkDisplay, { 'app.fk_clienti': ['codice'] });
    assert.equal((await api('PUT', '/connections/c/fk-display', { db: 'app', table: 'fk_clienti', columns: ['a', 'b', 'c', 'd'] })).json.code, 'db-client.fk_display_invalid');
    // la modifica della connessione non li perde; vuoto torna agli automatici
    await api('PUT', '/connections/c', { label: 'Locale 2' });
    assert.deepEqual(s.readConfig().dbConnections[0].fkDisplay, { 'app.fk_clienti': ['codice'] });
    await api('PUT', '/connections/c/fk-display', { db: 'app', table: 'fk_clienti', columns: [] });
    assert.equal(s.readConfig().dbConnections[0].fkDisplay, undefined);
    // più chiavi in una tabella; nessuna chiave → elenco vuoto
    r = await api('GET', `${base}/fk_clienti/foreign-keys`);
    assert.deepEqual(r.json.foreignKeys.map(f => [f.column, f.display]), [['citta_id', ['nome', 'provincia']]]);
    assert.deepEqual((await api('GET', `${base}/fk_citta/foreign-keys`)).json.foreignKeys, []);
  } finally {
    await s.stop();
    await my.stop();
  }
});
