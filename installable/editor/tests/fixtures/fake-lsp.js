// Language server finto per i test: completamento, hover, firma, definizione, riferimenti,
// rinomina e problemi (una riga con "bad"). Testo dei file aperti tenuto in memoria.
const { fileURLToPath, pathToFileURL } = require('url');
const path = require('path');
const docs = new Map();
let root = null, settings = null, locale = null;
let buf = Buffer.alloc(0);
const send = msg => {
  const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...msg }));
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
};
const wordAt = (uri, pos) => {
  const line = (docs.get(uri) || '').split('\n')[pos.line] || '';
  let a = pos.character, b = pos.character;
  while (a > 0 && /\w/.test(line[a - 1])) a--;
  while (b < line.length && /\w/.test(line[b])) b++;
  return { word: line.slice(a, b), a, b };
};
const diagnose = uri => {
  const diagnostics = [];
  (docs.get(uri) || '').split('\n').forEach((l, i) => {
    const c = l.indexOf('bad');
    if (c >= 0) diagnostics.push({ range: { start: { line: i, character: c }, end: { line: i, character: c + 3 } }, severity: 1, message: `bad thing (${locale})`, code: 1001, source: 'fake' });
  });
  send({ method: 'textDocument/publishDiagnostics', params: { uri, diagnostics } });
};
let cfgId = 1000;
function handle(m) {
  const p = m.params || {};
  switch (m.method) {
    case 'initialize':
      root = fileURLToPath(p.rootUri); locale = p.locale || null;
      return send({ id: m.id, result: { capabilities: {
        textDocumentSync: 1, completionProvider: { triggerCharacters: ['.'], resolveProvider: true }, hoverProvider: true,
        signatureHelpProvider: { triggerCharacters: ['('], retriggerCharacters: [','] }, definitionProvider: true, referencesProvider: true,
        renameProvider: { prepareProvider: true },
      } } });
    case 'initialized':
      return send({ id: cfgId++, method: 'workspace/configuration', params: { items: [{ section: 'fake.option' }] } });
    case 'textDocument/didOpen': docs.set(p.textDocument.uri, p.textDocument.text); return diagnose(p.textDocument.uri);
    case 'textDocument/didChange': docs.set(p.textDocument.uri, p.contentChanges[0].text); return diagnose(p.textDocument.uri);
    case 'textDocument/didClose': docs.delete(p.textDocument.uri); return undefined;
    case 'textDocument/completion':
      return send({ id: m.id, result: { isIncomplete: false, items: [
        { label: 'fakeOne', kind: 2, detail: '() => void', data: 1 },
        { label: 'fakeTwo', kind: 6, detail: 'number', data: 2 },
        { label: 'settingIs', kind: 21, detail: String(settings) },
      ] } });
    case 'completionItem/resolve':
      return send({ id: m.id, result: { ...p, documentation: { kind: 'markdown', value: `Docs of **${p.label}**` }, additionalTextEdits: p.label === 'fakeOne' ? [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 0 } }, newText: 'import { fakeOne } from "./x";\n' }] : [] } });
    case 'textDocument/hover': {
      const w = wordAt(p.textDocument.uri, p.position);
      return send({ id: m.id, result: w.word ? { contents: { kind: 'markdown', value: `\`\`\`ts\nconst ${w.word}: number\n\`\`\`\nHover of *${w.word}*` } } : null });
    }
    case 'textDocument/signatureHelp':
      return send({ id: m.id, result: { signatures: [{ label: 'sum(a: number, b: number): number', parameters: [{ label: [4, 13] }, { label: [15, 24] }] }], activeSignature: 0, activeParameter: (p.context && p.context.triggerCharacter === ',') ? 1 : 0 } });
    case 'textDocument/definition':
      return send({ id: m.id, result: [{ targetUri: pathToFileURL(path.join(root, 'src', 'def.ts')).href, targetRange: { start: { line: 1, character: 0 }, end: { line: 1, character: 20 } }, targetSelectionRange: { start: { line: 1, character: 13 }, end: { line: 1, character: 18 } } }] });
    case 'textDocument/references':
      return send({ id: m.id, result: [
        { uri: pathToFileURL(path.join(root, 'src', 'def.ts')).href, range: { start: { line: 1, character: 13 }, end: { line: 1, character: 18 } } },
        { uri: p.textDocument.uri, range: { start: p.position, end: p.position } },
        { uri: pathToFileURL('/elsewhere/lib.d.ts').href, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } } },
      ] });
    case 'textDocument/prepareRename': {
      const w = wordAt(p.textDocument.uri, p.position);
      return send({ id: m.id, result: w.word ? { range: { start: { line: p.position.line, character: w.a }, end: { line: p.position.line, character: w.b } }, placeholder: w.word } : null });
    }
    case 'textDocument/rename': {
      const w = wordAt(p.textDocument.uri, p.position);
      const changes = {};
      for (const [uri, text] of docs) {
        const edits = [];
        text.split('\n').forEach((l, i) => { let at = -1; while ((at = l.indexOf(w.word, at + 1)) >= 0) edits.push({ range: { start: { line: i, character: at }, end: { line: i, character: at + w.word.length } }, newText: p.newName }); });
        if (edits.length) changes[uri] = edits;
      }
      return send({ id: m.id, result: { changes } });
    }
    case 'shutdown': return send({ id: m.id, result: null });
    case 'exit': return process.exit(0);
    default:
      if (m.id !== undefined && m.method === undefined && m.id >= 1000) { settings = m.result && m.result[0]; return undefined; }
      if (m.id !== undefined && m.method) return send({ id: m.id, error: { code: -32601, message: 'no' } });
      return undefined;
  }
}
process.stdin.on('data', d => {
  buf = Buffer.concat([buf, d]);
  for (;;) {
    const h = buf.indexOf('\r\n\r\n');
    if (h < 0) return;
    const len = Number(/Content-Length: (\d+)/i.exec(buf.slice(0, h).toString())[1]);
    if (buf.length < h + 4 + len) return;
    const msg = JSON.parse(buf.slice(h + 4, h + 4 + len).toString());
    buf = buf.slice(h + 4 + len);
    if (process.env.FAKE_LSP_CRASH && msg.method === 'textDocument/hover') process.exit(3);
    handle(msg);
  }
});
