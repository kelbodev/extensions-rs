// Documenti: cartelle virtuali, collegamenti (mai copie), navigatore, testo estratto e ricerca,
// modifica di md e txt con le codifiche, file spostati, niente nel config.json
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const kit = require('../../testkit');
if (kit.missing) { test('documents', { skip: kit.missing }, () => {}); return; }
const { startServer, tmpDir } = kit;

const FIX = path.join(__dirname, 'fixtures');
const EXT = kit.build(path.join(__dirname, '..'));
let srv, proj, outside;
before(async () => {
  proj = fs.realpathSync(tmpDir());
  fs.mkdirSync(path.join(proj, 'docs/analisi'), { recursive: true });
  fs.mkdirSync(path.join(proj, 'node_modules/x'), { recursive: true });
  fs.mkdirSync(path.join(proj, '.nascosta'), { recursive: true });
  for (const f of ['Specifiche.docx', 'Costi.xlsx', 'Kickoff.pptx', 'Verbale.pdf', 'scansione.pdf', 'Schema rete.png']) {
    fs.copyFileSync(path.join(FIX, f), path.join(proj, 'docs', f));
  }
  fs.writeFileSync(path.join(proj, 'docs/analisi/README.md'), '# Analisi\n\nIl perché della scelta: affidabilità.\n');
  fs.writeFileSync(path.join(proj, 'docs/analisi/codice.rs'), 'fn main() {}');
  fs.writeFileSync(path.join(proj, 'node_modules/x/README.md'), 'dipendenza');
  fs.writeFileSync(path.join(proj, '.nascosta/segreto.md'), 'segreto');
  outside = fs.realpathSync(tmpDir());
  fs.writeFileSync(path.join(outside, 'appunti.txt'), Buffer.from('Riunione con l\'ufficio acquisti\r\nprezzo concordato: 30 \x80\r\n', 'latin1'));
  srv = await startServer({ projects: [{ id: 'shop', label: 'Shop', path: proj }] }, { install: [EXT] });
});
after(() => srv?.stop());

const api = (method, p, body) => srv.request(method, `/api/ext/documents${p}`, { body });
const S = '/spaces/shop';
// attende che il backend abbia indicizzato tutto (stato diverso da "pending")
async function settled(space = S) {
  for (let i = 0; i < 200; i++) {
    const r = await api('GET', space);
    if (r.json.docs.every(d => d.status !== 'pending')) return r.json;
    await new Promise(res => setTimeout(res, 100));
  }
  throw new Error('indicizzazione non finita');
}
const byName = (sp, name) => sp.docs.find(d => d.name === name);

test('cartelle virtuali: annidate, nomi unici, niente cicli, spazi validati', async () => {
  assert.equal((await api('GET', '/spaces/nope')).status, 404);
  assert.equal((await api('GET', '/spaces/..%2Fx')).json.code, 'documents.space_invalid');
  let r = await api('POST', `${S}/folders`, { name: '  Analisi  ' });
  const analisi = r.json.folders[0].id;
  assert.equal(r.json.folders[0].name, 'Analisi');
  r = await api('POST', `${S}/folders`, { name: 'Contratti', parent: analisi });
  const contratti = r.json.folders.find(f => f.name === 'Contratti').id;
  assert.equal((await api('POST', `${S}/folders`, { name: 'Analisi' })).status, 409);
  assert.equal((await api('POST', `${S}/folders`, { name: '' })).json.code, 'documents.folder_name_required');
  assert.equal((await api('POST', `${S}/folders`, { name: 'x', parent: 999 })).status, 404);
  assert.equal((await api('PUT', `${S}/folders/${analisi}`, { parent: contratti })).json.code, 'documents.folder_cycle');
  r = await api('PUT', `${S}/folders/${contratti}`, { name: 'Contratti 2026', parent: null });
  assert.deepEqual(r.json.folders.map(f => [f.name, f.parent]), [['Analisi', null], ['Contratti 2026', null]]);
  // la cartella di un altro spazio non si usa
  r = await api('POST', '/spaces/%40general/folders', { name: 'Generale' });
  assert.equal(r.status, 200);
  assert.equal((await api('POST', `${S}/folders`, { name: 'y', parent: r.json.folders[0].id })).status, 404);
});

test('navigatore: radici, scorciatoie, solo tipi supportati, nascosti a richiesta', async () => {
  let r = await api('GET', '/browse?project=shop');
  assert.deepEqual(r.json.roots, [{ name: '/', path: '/' }]);
  assert.equal(r.json.shortcuts[0].path, proj);
  r = await api('GET', `/browse?path=${encodeURIComponent(path.join(proj, 'docs/analisi'))}`);
  assert.deepEqual(r.json.entries.map(e => [e.name, e.kind]), [['README.md', 'md']]);
  r = await api('GET', `/browse?path=${encodeURIComponent(proj)}`);
  assert.deepEqual(r.json.entries.map(e => e.name), ['docs', 'node_modules']);
  r = await api('GET', `/browse?path=${encodeURIComponent(proj)}&hidden=1`);
  assert.deepEqual(r.json.entries.map(e => e.name), ['.nascosta', 'docs', 'node_modules']);
  assert.equal(r.json.parent, path.dirname(proj));
  assert.equal((await api('GET', '/browse?path=relativo')).json.code, 'documents.path_invalid');
  assert.equal((await api('GET', `/browse?path=${encodeURIComponent(path.join(proj, 'nope'))}`)).status, 404);
  r = await api('GET', `/browse/count?path=${encodeURIComponent(proj)}`);
  assert.deepEqual([r.json.count, r.json.over], [7, false]); // node_modules e nascosti esclusi
});

test('collegamenti: relativi al progetto o assoluti, testo estratto, mai copiati, mai nel config', async () => {
  const sp0 = (await api('GET', S)).json;
  const analisi = sp0.folders.find(f => f.name === 'Analisi').id;
  let r = await api('POST', `${S}/docs`, { folder: analisi, paths: [path.join(proj, 'docs/analisi/codice.rs')] });
  assert.equal(r.json.code, 'documents.type_unsupported');
  r = await api('POST', `${S}/docs`, { folder: analisi, paths: [path.join(proj, 'docs/Verbale.pdf'), path.join(outside, 'appunti.txt')] });
  assert.deepEqual([r.json.added, r.json.skipped], [2, 0]);
  r = await api('POST', `${S}/docs`, { folder: analisi, paths: [path.join(proj, 'docs/Verbale.pdf')] });
  assert.deepEqual([r.json.added, r.json.skipped], [0, 1]);
  // una cartella intera: le sottocartelle diventano cartelle virtuali
  r = await api('POST', `${S}/docs`, { dir: path.join(proj, 'docs') });
  assert.deepEqual([r.json.added, r.json.skipped], [7, 0]);
  const sp = await settled();
  const docsF = sp.folders.find(f => f.name === 'docs' && f.parent === null);
  assert.ok(sp.folders.find(f => f.name === 'analisi' && f.parent === docsF.id));
  const pdf = sp.docs.find(d => d.name === 'Verbale.pdf' && d.folder === analisi);
  assert.deepEqual([pdf.base, pdf.path, pdf.status, pdf.parts], ['project', 'docs/Verbale.pdf', 'ok', 2]);
  const txt = byName(sp, 'appunti.txt');
  assert.deepEqual([txt.base, txt.path], ['abs', path.join(outside, 'appunti.txt')]);
  assert.equal(byName(sp, 'scansione.pdf').chars, 0);
  assert.deepEqual([byName(sp, 'Schema rete.png').kind, byName(sp, 'Schema rete.png').chars], ['image', 0]);
  assert.ok(byName(sp, 'Kickoff.pptx').chars > 10);
  // i file restano dove sono; nel config.json niente
  assert.ok(fs.existsSync(path.join(proj, 'docs/Verbale.pdf')));
  assert.doesNotMatch(JSON.stringify(srv.readConfig()), /Verbale|documents/);
  assert.ok(fs.existsSync(path.join(srv.home, 'data', 'documents', 'documents.sqlite')));
});

test('ricerca: accenti, prefissi, parti, descrizioni, filtri; la sintassi FTS non passa', async () => {
  let r = await api('GET', '/search?q=perche%20affid');
  assert.deepEqual(r.json.results.map(x => x.name), ['README.md']);
  assert.match(r.json.results[0].hits[0].snippet, /\u0001perché\u0002/);
  r = await api('GET', '/search?q=migrazione&space=shop');
  const pdfHits = r.json.results.filter(x => x.name === 'Verbale.pdf');
  assert.equal(pdfHits.length, 2); // collegato in due cartelle
  assert.equal(pdfHits[0].hits[0].label, 'page:2');
  r = await api('GET', '/search?q=licenze&kind=sheet');
  assert.equal(r.json.results[0].hits[0].label, 'sheet:Preventivo');
  r = await api('GET', '/search?q=licenze&kind=pdf');
  assert.equal(r.json.results.length, 0);
  r = await api('GET', '/search?q=calendario');
  assert.equal(r.json.results[0].hits[0].label, 'slide:2');
  // tutte le parole nel documento, in qualunque ordine, anche in pagine diverse, tutte come
  // prefissi; anche una nel nome del file e le altre nel contenuto
  r = await api('GET', '/search?q=migraz%20riun&space=shop');
  assert.deepEqual([...new Set(r.json.results.map(x => x.name))], ['Verbale.pdf']);
  assert.deepEqual(new Set(r.json.results[0].hits.map(h => h.label)), new Set(['page:1', 'page:2']));
  r = await api('GET', '/search?q=verbale%20cloud&space=shop');
  assert.deepEqual([...new Set(r.json.results.map(x => [x.name, x.nameMatch].join()))], ['Verbale.pdf,false']);
  r = await api('GET', '/search?q=migrazione%20inesistente');
  assert.equal(r.json.results.length, 0);
  // per nome
  r = await api('GET', '/search?q=schema');
  assert.deepEqual(r.json.results.map(x => [x.name, x.nameMatch]), [['Schema rete.png', true]]);
  // descrizione scritta a mano: immagini e scansioni si trovano
  const sp = (await api('GET', S)).json;
  const scan = byName(sp, 'scansione.pdf');
  assert.equal((await api('PUT', `${S}/docs/${scan.id}`, { description: 'x'.repeat(4001) })).json.code, 'documents.description_invalid');
  r = await api('PUT', `${S}/docs/${scan.id}`, { description: 'Contratto di manutenzione firmato dal fornitore' });
  assert.equal(byName(r.json, 'scansione.pdf').description, 'Contratto di manutenzione firmato dal fornitore');
  r = await api('GET', '/search?q=manutenzione%20fornit');
  assert.deepEqual(r.json.results.map(x => x.name), ['scansione.pdf']);
  assert.equal(r.json.results[0].hits[0].label, 'description');
  // filtro per cartella (con le sottocartelle)
  const docsF = sp.folders.find(f => f.name === 'docs').id;
  r = await api('GET', `/search?q=migrazione&space=shop&folder=${docsF}`);
  assert.equal(r.json.results.length, 1);
  for (const q of ['a" OR "b', 'NEAR(x y)', '*', 'col:valore', '"']) {
    assert.equal((await api('GET', `/search?q=${encodeURIComponent(q)}`)).status, 200, q);
  }
});

test('md e txt: modifica con la versione, codifica e fine riga mantenute, reindicizzati', async () => {
  const sp = (await api('GET', S)).json;
  const txt = byName(sp, 'appunti.txt');
  let r = await api('GET', `${S}/docs/${txt.id}`);
  assert.deepEqual([r.json.content.encoding, r.json.content.eol], ['windows-1252', 'crlf']);
  assert.equal(r.json.content.text, 'Riunione con l\'ufficio acquisti\nprezzo concordato: 30 €\n');
  const version = r.json.content.version;
  assert.equal((await api('PUT', `${S}/docs/${txt.id}/text`, { text: 'prezzo 30 ¥ 日本', version })).json.code, 'documents.encoding_lost');
  r = await api('PUT', `${S}/docs/${txt.id}/text`, { text: 'Riunione con l\'ufficio vendite\nprezzo: 40 €\n', version });
  assert.equal(r.status, 200);
  assert.deepEqual(fs.readFileSync(path.join(outside, 'appunti.txt')), Buffer.from('Riunione con l\'ufficio vendite\r\nprezzo: 40 \x80\r\n', 'latin1'));
  // versione vecchia: il file è cambiato, non si sovrascrive
  assert.equal((await api('PUT', `${S}/docs/${txt.id}/text`, { text: 'x', version })).status, 409);
  r = await api('GET', '/search?q=vendite');
  assert.deepEqual(r.json.results.map(x => x.name), ['appunti.txt']);
  assert.equal((await api('GET', '/search?q=acquisti')).json.results.length, 0);
  const pdf = byName(sp, 'Verbale.pdf');
  assert.equal((await api('PUT', `${S}/docs/${pdf.id}/text`, { text: 'x', version })).json.code, 'documents.not_editable');
  // fogli e slide: il testo estratto nel dettaglio
  r = await api('GET', `${S}/docs/${byName(sp, 'Costi.xlsx').id}`);
  assert.deepEqual(r.json.extracted, [{ label: 'sheet:Preventivo', text: 'Voce\tImporto\nLicenze server\t1250\n' }]);
});

test('file originale: tipo, niente script, niente fuori da vendor/', async () => {
  const sp = (await api('GET', S)).json;
  let r = await api('GET', `${S}/docs/${byName(sp, 'Verbale.pdf').id}/raw`);
  assert.equal(r.status, 200);
  assert.equal(r.headers['content-type'], 'application/pdf');
  assert.match(r.headers['content-security-policy'], /sandbox/);
  assert.equal(Number(r.headers['content-length']), fs.statSync(path.join(proj, 'docs/Verbale.pdf')).size);
  r = await api('GET', `${S}/docs/${byName(sp, 'Schema rete.png').id}/raw?download=1`);
  assert.equal(r.headers['content-disposition'], "attachment; filename*=UTF-8''Schema%20rete.png");
  // immagini citate dal Markdown, relative al file: solo immagini
  const md = sp.docs.find(d => d.name === 'README.md').id;
  r = await api('GET', `${S}/docs/${md}/asset?path=${encodeURIComponent('../Schema rete.png')}`);
  assert.deepEqual([r.status, r.headers['content-type']], [200, 'image/png']);
  assert.equal((await api('GET', `${S}/docs/${md}/asset?path=..%2FVerbale.pdf`)).json.code, 'documents.type_unsupported');
  assert.equal((await api('GET', `${S}/docs/${md}/asset?path=${encodeURIComponent('/etc/passwd')}`)).json.code, 'documents.path_invalid');
  assert.equal((await api('GET', `${S}/docs/${byName(sp, 'Verbale.pdf').id}/asset?path=x.png`)).json.code, 'documents.not_markdown');
  assert.equal((await api('GET', '/vendor/pdf.min.mjs')).status, 200);
  assert.equal((await api('GET', '/vendor/fonts/LiberationSans-Regular.ttf')).status, 200);
  for (const p of ['/vendor/setting.json', '/vendor/..%2Fsetting.json', '/vendor/fonts/..%2F..%2Fsetting.json', '/vendor/fonts/.hidden']) {
    assert.equal((await api('GET', p)).status, 404, p);
  }
});

test('file spostato: non trovato, proposto dove è finito (stesso contenuto), ricollegato', async () => {
  const sp = (await api('GET', S)).json;
  const doc = sp.docs.find(d => d.name === 'Specifiche.docx');
  fs.mkdirSync(path.join(proj, 'archivio'));
  fs.renameSync(path.join(proj, 'docs/Specifiche.docx'), path.join(proj, 'archivio/Requisiti v2.docx'));
  let r = await api('GET', `${S}/docs/${doc.id}`);
  assert.equal(r.json.status, 'pending');
  let after = await settled();
  assert.equal(after.docs.find(d => d.id === doc.id).status, 'missing');
  r = await api('GET', `${S}/docs/${doc.id}/candidates`);
  assert.deepEqual(r.json.candidates.map(c => [c.rel, c.sameContent]), [['archivio/Requisiti v2.docx', true]]);
  r = await api('POST', `${S}/docs/${doc.id}/relink`, { path: r.json.candidates[0].path });
  after = await settled();
  const d = after.docs.find(x => x.id === doc.id);
  assert.deepEqual([d.status, d.path, d.name], ['ok', 'archivio/Requisiti v2.docx', 'Requisiti v2.docx']);
  assert.equal((await api('GET', '/search?q=fatturazione')).json.results[0].id, doc.id);
});

test('cartella tolta: con sottocartelle e collegamenti, i file restano; testo non più cercabile', async () => {
  let sp = (await api('GET', S)).json;
  const docsF = sp.folders.find(f => f.name === 'docs').id;
  const r = await api('DELETE', `${S}/folders/${docsF}`);
  assert.equal(r.json.folders.some(f => f.name === 'analisi'), false);
  assert.ok(fs.existsSync(path.join(proj, 'docs/Costi.xlsx')));
  assert.equal((await api('GET', '/search?q=licenze')).json.results.length, 0);
  // Verbale.pdf resta collegato in Analisi
  assert.equal((await api('GET', '/search?q=migrazione')).json.results.length, 1);
  sp = (await api('GET', S)).json;
  const analisi = sp.folders.find(f => f.name === 'Analisi').id;
  assert.ok(sp.docs.every(d => d.folder === analisi || d.folder === null));
});
