// Quello che l'editor usa di CodeMirror 6, in un solo modulo ES (vedi build.js)
export { EditorState, EditorSelection, Compartment, StateEffect, StateField, RangeSet, RangeSetBuilder, Prec, Annotation, Transaction } from '@codemirror/state';
export { EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, dropCursor, rectangularSelection, crosshairCursor, highlightSpecialChars, gutter, GutterMarker, Decoration, ViewPlugin, WidgetType, scrollPastEnd, hoverTooltip, showTooltip, closeHoverTooltips } from '@codemirror/view';
export { defaultKeymap, history, historyKeymap, indentWithTab, toggleComment, undo, redo, cursorMatchingBracket, selectAll, insertNewlineAndIndent, indentMore, indentLess } from '@codemirror/commands';
export { syntaxHighlighting, HighlightStyle, indentOnInput, bracketMatching, foldGutter, foldKeymap, codeFolding, indentUnit, StreamLanguage, LanguageSupport, syntaxTree, getIndentUnit, foldable, ensureSyntaxTree } from '@codemirror/language';
export { search, SearchQuery, setSearchQuery, getSearchQuery, findNext, findPrevious, replaceNext, replaceAll, openSearchPanel, closeSearchPanel, searchPanelOpen, selectNextOccurrence, selectMatches, highlightSelectionMatches } from '@codemirror/search';
export { autocompletion, completionKeymap, closeBrackets, closeBracketsKeymap, completeAnyWord, startCompletion, acceptCompletion, insertCompletionText, pickedCompletion, closeCompletion } from '@codemirror/autocomplete';
export { linter, lintGutter, setDiagnostics, lintKeymap, openLintPanel, closeLintPanel, forceLinting, diagnosticCount, nextDiagnostic } from '@codemirror/lint';
export { tags, highlightTree } from '@lezer/highlight';
export { showMinimap } from '@replit/codemirror-minimap';
// anteprima Markdown
export { Marked } from 'marked';
export { StandardSQL, schemaCompletionSource, keywordCompletionSource } from '@codemirror/lang-sql';

import { javascript } from '@codemirror/lang-javascript';
import { parseMixed } from '@lezer/common';
import { html } from '@codemirror/lang-html';
import { css } from '@codemirror/lang-css';
import { sass } from '@codemirror/lang-sass';
import { less } from '@codemirror/lang-less';
import { json } from '@codemirror/lang-json';
import { phpLanguage } from '@codemirror/lang-php';
import { markdown } from '@codemirror/lang-markdown';
import { yaml } from '@codemirror/lang-yaml';
import { sql } from '@codemirror/lang-sql';
import { python } from '@codemirror/lang-python';
import { xml } from '@codemirror/lang-xml';
import { java } from '@codemirror/lang-java';
import { cpp } from '@codemirror/lang-cpp';
import { go } from '@codemirror/lang-go';
import { rust } from '@codemirror/lang-rust';
import { StreamLanguage, LanguageSupport } from '@codemirror/language';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { properties } from '@codemirror/legacy-modes/mode/properties';
import { toml } from '@codemirror/legacy-modes/mode/toml';
import { dockerFile } from '@codemirror/legacy-modes/mode/dockerfile';
import { diff } from '@codemirror/legacy-modes/mode/diff';
import { ruby } from '@codemirror/legacy-modes/mode/ruby';
import { lua } from '@codemirror/legacy-modes/mode/lua';
import { perl } from '@codemirror/legacy-modes/mode/perl';
import { r } from '@codemirror/legacy-modes/mode/r';
import { swift } from '@codemirror/legacy-modes/mode/swift';
import { kotlin, csharp, objectiveC, c } from '@codemirror/legacy-modes/mode/clike';
import { powerShell } from '@codemirror/legacy-modes/mode/powershell';
import { nginx } from '@codemirror/legacy-modes/mode/nginx';
import { cmake } from '@codemirror/legacy-modes/mode/cmake';

const legacy = mode => () => StreamLanguage.define(mode);

// SQL dentro i template di JavaScript/TypeScript, colorato come SQL: template con il tag sql (anche
// SQL, db.sql, un alias di String.raw…) o preceduti dal commento /*sql*/; le parti ${…} restano codice
const sqlParser = sql().language.parser;
const isSqlTag = text => /(^|\.)sql(\.\w+)?$/i.test(text.trim()); // sql, SQL, db.sql, sql.raw
const isSqlComment = text => /^\/\*\s*sql\s*\*\/$/i.test(text.trim());
const sqlInTemplates = parseMixed((ref, input) => {
  if (ref.name !== 'TemplateString') return null;
  const node = ref.node, parent = node.parent;
  let isSql = false;
  if (parent?.name === 'TaggedTemplateExpression' && parent.firstChild && parent.firstChild.to <= node.from) isSql = isSqlTag(input.read(parent.firstChild.from, parent.firstChild.to));
  if (!isSql) {
    const prev = (parent?.name === 'TaggedTemplateExpression' ? parent : node).prevSibling;
    isSql = !!prev && prev.name === 'BlockComment' && isSqlComment(input.read(prev.from, prev.to));
  }
  if (!isSql) return null;
  const overlay = [];
  let from = node.from + 1;
  for (let ch = node.firstChild; ch; ch = ch.nextSibling) {
    if (ch.name !== 'Interpolation') continue;
    if (ch.from > from) overlay.push({ from, to: ch.from });
    from = ch.to;
  }
  const end = input.read(node.to - 1, node.to) === '`' ? node.to - 1 : node.to;
  if (end > from) overlay.push({ from, to: end });
  return overlay.length ? { parser: sqlParser, overlay } : null;
});
const scriptLanguage = options => {
  const base = javascript(options);
  return new LanguageSupport(base.language.configure({ wrap: sqlInTemplates }), base.support);
};

// SQL dentro le stringhe di PHP: heredoc/nowdoc con etichetta SQL (<<<SQL), stringhe precedute dal
// commento /*sql*/ e stringhe che cominciano come una query (SELECT … FROM, INSERT INTO, UPDATE … SET,
// DELETE FROM…); le variabili interpolate ($id, {$x->y}) restano PHP
const SQL_UPPER_SELECT = /^\s*SELECT\s/; // SELECT in maiuscolo basta (si sta ancora scrivendo la query)
const SQL_START = /^\s*(?:select\s[\s\S]*\bfrom\b|insert\s+(?:ignore\s+)?into\s|update\s+[`"\w.]+\s+set\s|delete\s+from\s|replace\s+into\s|with\s+(?:recursive\s+)?\w+\s+as\s*\(|create\s+(?:or\s+replace\s+)?(?:temporary\s+)?(?:table|view|index|unique\s+index)\s|alter\s+table\s|drop\s+(?:table|view|index)\s|truncate\s+(?:table\s)?)/i;
const PHP_INTERPOLATION = new Set(['Interpolation', 'VariableName', 'MemberExpression', 'SubscriptExpression']);
function phpSqlOverlay(ref, input) {
  const node = ref.node;
  let from, to;
  if (ref.name === 'HeredocString') {
    const text = input.read(node.from, node.to);
    if (!/^<<<\s*(["']?)SQL\1\s*\n/i.test(text)) return null;
    from = node.from + text.indexOf('\n') + 1;
    to = node.from + text.lastIndexOf('\n');
  } else if (ref.name === 'String') {
    from = node.from + 1;
    to = node.to - 1;
    const prev = node.prevSibling;
    const marked = prev?.name === 'BlockComment' && isSqlComment(input.read(prev.from, prev.to));
    if (to <= from || (!marked && !(t => SQL_UPPER_SELECT.test(t) || SQL_START.test(t))(input.read(from, Math.min(to, from + 400))))) return null;
  } else return null;
  if (to <= from) return null;
  const overlay = [];
  let at = from;
  for (let ch = node.firstChild; ch; ch = ch.nextSibling) {
    if (!PHP_INTERPOLATION.has(ch.name) || ch.to <= from || ch.from >= to) continue;
    if (ch.from > at) overlay.push({ from: at, to: ch.from });
    at = Math.max(at, ch.to);
  }
  if (to > at) overlay.push({ from: at, to });
  return overlay.length ? { parser: sqlParser, overlay } : null;
}
// come php() di @codemirror/lang-php (PHP dentro l'HTML), più l'SQL nelle stringhe
const phpWithSql = () => {
  const htmlSupport = html({ matchClosingTags: false });
  const wrap = parseMixed((ref, input) => {
    if (ref.type.isTop) return { parser: htmlSupport.language.parser, overlay: n => n.name === 'Text' };
    return phpSqlOverlay(ref, input);
  });
  return new LanguageSupport(phpLanguage.configure({ wrap, top: 'Template' }), [htmlSupport.support]);
};
// File .http / .rest (formato di REST Client): ### tra le richieste, commenti, @variabili, riga
// METODO URL, intestazioni, corpo; {{variabili}} ovunque
const httpMode = {
  name: 'http',
  startState: () => ({ s: 'start' }),
  blankLine: st => { if (st.s === 'headers' || st.s === 'url') st.s = 'body'; },
  token(stream, st) {
    if (stream.sol()) {
      if (stream.match(/^\s*###/)) { stream.skipToEnd(); st.s = 'start'; return 'meta'; }
      if (st.s !== 'body' && stream.match(/^\s*(#|\/\/)/)) { stream.skipToEnd(); return 'comment'; }
      if (st.s === 'url' && !/^\s*[?&]/.test(stream.string)) st.s = 'headers';
      if (st.s === 'start') {
        if (stream.match(/^@[\w.-]+/)) return 'def';
        if (stream.match(/^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)(?=\s)/i)) { st.s = 'url'; return 'keyword'; }
        if (/^\s*(https?:\/\/|\{\{)/i.test(stream.string)) st.s = 'url';
      }
      if (st.s === 'headers' && stream.match(/^[^:\s]+(?=\s*:)/)) return 'attribute';
    }
    if (stream.match(/^\{\{[^}]*\}\}/)) return 'variable-2';
    if (st.s === 'url' && stream.match(/^\s*HTTP\/[\d.]+/)) return 'meta';
    stream.next();
    while (!stream.eol() && !stream.match(/^\{\{/, false) && !(st.s === 'url' && stream.match(/^\s+HTTP\//, false))) stream.next();
    return st.s === 'url' ? 'string' : null;
  },
};
// nome del linguaggio (quello che l'editor ricava dal nome del file) → supporto di CodeMirror
export const languages = {
  javascript: () => scriptLanguage({ jsx: true }),
  typescript: () => scriptLanguage({ typescript: true, jsx: true }),
  json: () => json(),
  html: () => html(),
  vue: () => html(),
  xml: () => xml(),
  css: () => css(),
  scss: () => sass(),
  sass: () => sass({ indented: true }),
  less: () => less(),
  php: () => phpWithSql(),
  markdown: () => markdown(),
  yaml: () => yaml(),
  sql: () => sql(),
  python: () => python(),
  java: () => java(),
  c: () => cpp(),
  cpp: () => cpp(),
  go: () => go(),
  rust: () => rust(),
  bash: legacy(shell),
  ini: legacy(properties),
  toml: legacy(toml),
  dockerfile: legacy(dockerFile),
  diff: legacy(diff),
  ruby: legacy(ruby),
  lua: legacy(lua),
  perl: legacy(perl),
  r: legacy(r),
  swift: legacy(swift),
  kotlin: legacy(kotlin),
  csharp: legacy(csharp),
  objectivec: legacy(objectiveC),
  clike: legacy(c),
  powershell: legacy(powerShell),
  nginx: legacy(nginx),
  cmake: legacy(cmake),
  http: () => StreamLanguage.define(httpMode),
};
