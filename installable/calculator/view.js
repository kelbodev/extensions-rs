// Calcolatrice: espressioni con parentesi, potenze, funzioni, esadecimale e binario, cronologia.
// Add-on del core senza pannello (Kelbo 2.54): vive in una finestra mobile che non blocca la
// pagina, aperta dal pulsante nella barra di destra (launch) e dallo strumento rapido registrato
// nel core (Kelbo 2.53: intestazione degli output, barra del database); i numeri dell'output,
// delle risposte HTTP e delle celle del database ci arrivano con l'azione sui valori.
//
// La prima parte è il calcolo, senza DOM, esportato anche per i test.

// ---- calcolo ----

class CalcError extends Error {
  constructor(key, params = {}) { super(key); this.key = key; this.params = params; }
}

const FUNCTIONS = {
  sqrt: Math.sqrt, abs: Math.abs, round: Math.round, floor: Math.floor, ceil: Math.ceil,
  ln: Math.log, log: Math.log10, sin: Math.sin, cos: Math.cos, tan: Math.tan,
};
const CONSTANTS = { pi: Math.PI, e: Math.E };
const OP_ALIASES = { '×': '*', '÷': '/', '−': '-', '–': '-' };

function tokenize(text) {
  const tokens = [];
  const re = /\s*(?:(0x[0-9a-f]+|0b[01]+|(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)|([a-z]+)|([-+*/%^()×÷−–]))/iy;
  let i = 0;
  while (i < text.length) {
    if (/^\s+$/.test(text.slice(i))) break;
    re.lastIndex = i;
    const m = re.exec(text);
    if (!m) throw new CalcError('error.syntax');
    i = re.lastIndex;
    if (m[1]) {
      const raw = m[1].toLowerCase();
      tokens.push({ type: 'num', value: raw.startsWith('0x') ? parseInt(raw.slice(2), 16) : raw.startsWith('0b') ? parseInt(raw.slice(2), 2) : Number(raw) });
    } else if (m[2]) tokens.push({ type: 'name', value: m[2].toLowerCase() });
    else tokens.push({ type: 'op', value: OP_ALIASES[m[3]] || m[3] });
  }
  return tokens;
}

// expr := term (('+'|'-') term)* · term := unary (('*'|'/'|'%') unary)*
// unary := ('+'|'-') unary | power · power := primary ('^' unary)? · primary := num | name | name(expr) | (expr)
export function evaluate(text) {
  const tokens = tokenize(String(text ?? ''));
  if (!tokens.length) return null;
  let pos = 0;
  const peek = () => tokens[pos];
  const isOp = v => peek()?.type === 'op' && peek().value === v;
  const expect = v => { if (!isOp(v)) throw new CalcError(v === ')' ? 'error.paren' : 'error.syntax'); pos++; };

  function expr() {
    let v = term();
    while (isOp('+') || isOp('-')) { const op = tokens[pos++].value; const r = term(); v = op === '+' ? v + r : v - r; }
    return v;
  }
  function term() {
    let v = unary();
    while (isOp('*') || isOp('/') || isOp('%')) {
      const op = tokens[pos++].value;
      const r = unary();
      if (op !== '*' && r === 0) throw new CalcError('error.divZero');
      v = op === '*' ? v * r : op === '/' ? v / r : v % r;
    }
    return v;
  }
  function unary() {
    if (isOp('-')) { pos++; return -unary(); }
    if (isOp('+')) { pos++; return unary(); }
    return power();
  }
  function power() {
    const base = primary();
    if (isOp('^')) { pos++; return base ** unary(); }
    return base;
  }
  function primary() {
    const tk = peek();
    if (!tk) throw new CalcError('error.syntax');
    if (tk.type === 'num') { pos++; return tk.value; }
    if (tk.type === 'name') {
      pos++;
      if (Object.hasOwn(FUNCTIONS, tk.value)) { expect('('); const v = expr(); expect(')'); return FUNCTIONS[tk.value](v); }
      if (Object.hasOwn(CONSTANTS, tk.value)) return CONSTANTS[tk.value];
      throw new CalcError('error.unknown', { name: tk.value });
    }
    if (isOp('(')) { pos++; const v = expr(); expect(')'); return v; }
    throw new CalcError(isOp(')') ? 'error.paren' : 'error.syntax');
  }

  const value = expr();
  if (pos < tokens.length) throw new CalcError(isOp(')') ? 'error.paren' : 'error.syntax');
  if (!Number.isFinite(value)) throw new CalcError('error.range');
  return value;
}

// Risultato come testo riusabile in un'espressione, senza i residui della virgola mobile
// (0.1 + 0.2 → 0.3)
export function formatResult(value) {
  if (!Number.isFinite(value)) return '';
  const v = Number(value.toPrecision(15));
  return String(Object.is(v, -0) ? 0 : v);
}

// Esadecimale e binario di un intero (anche negativo, col segno davanti)
export function radixes(value) {
  if (!Number.isSafeInteger(value)) return null;
  const sign = value < 0 ? '-' : '';
  const n = Math.abs(value);
  return { hex: `${sign}0x${n.toString(16).toUpperCase()}`, bin: `${sign}0b${n.toString(2)}` };
}

// Aggiunge un numero in fondo all'espressione: dopo un operatore o una parentesi aperta va così
// com'è, dopo un numero o una parentesi chiusa con un "+" in mezzo
export function appendValue(expr, value) {
  const text = String(expr ?? '').replace(/\s+$/, '');
  const v = String(value).trim();
  if (!text) return v;
  if (/[-+*/%^(×÷−–]$/.test(text)) return `${text} ${v}`;
  return `${text} + ${v}`;
}

// ---- stato condiviso fra la sezione e la finestra mobile ----

const HISTORY_KEY = 'kelbo.calculator.history';
const POS_KEY = 'kelbo.calculator.window';
const HISTORY_MAX = 50;
const readStore = (key, fallback) => { try { return JSON.parse(localStorage.getItem(key)) ?? fallback; } catch { return fallback; } };
const writeStore = (key, value) => { try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* solo in questa sessione */ } };

function createStore() {
  const history = readStore(HISTORY_KEY, []);
  const state = {
    expr: '',
    last: null, // ultimo risultato confermato con =
    history: Array.isArray(history) ? history.filter(h => h && typeof h.expr === 'string' && typeof h.result === 'string').slice(0, HISTORY_MAX) : [],
  };
  const listeners = new Set();
  const emit = () => { for (const fn of listeners) fn(state); };
  return {
    state,
    subscribe(fn) { listeners.add(fn); return () => listeners.delete(fn); },
    setExpr(expr) { state.expr = expr; emit(); },
    commit() {
      let value;
      try { value = evaluate(state.expr); } catch { return false; }
      if (value === null) return false;
      const result = formatResult(value);
      if (state.expr.trim() !== result) {
        state.history.unshift({ expr: state.expr.trim(), result });
        state.history.length = Math.min(state.history.length, HISTORY_MAX);
        writeStore(HISTORY_KEY, state.history);
      }
      state.last = result;
      state.expr = result;
      emit();
      return true;
    },
    clearHistory() { state.history = []; writeStore(HISTORY_KEY, []); emit(); },
  };
}

// ---- interfaccia ----

const RESULT_ROWS = [['dec', 'DEC'], ['hex', 'HEX'], ['bin', 'BIN']];
// 0b1001111001000 → 0b1 0011 1100 1000 (solo per la lettura: si copia senza spazi)
export const groupBits = bin => bin.replace(/^(-?0b)([01]+)$/, (_, p, d) => p + d.replace(/\B(?=(?:[01]{4})+$)/g, ' '));

const KEYS = [
  ['clear', 'back', '(', ')'],
  ['7', '8', '9', '÷'],
  ['4', '5', '6', '×'],
  ['1', '2', '3', '−'],
  ['0', '.', '^', '+'],
  ['%', 'ans', 'equals'],
];
const INSERT = { '÷': ' / ', '×': ' * ', '−': ' - ', '+': ' + ', '%': ' % ', '^': '^' };

// Una calcolatrice dentro el: campo, anteprima del risultato, tastiera, cronologia
function mountCalculator(el, ctx, store, { compact = false } = {}) {
  const { esc, icon } = ctx.ui;
  const t = ctx.t;
  el.innerHTML = `
    <div class="calc ${compact ? 'calc-compact' : ''}">
      <input class="form-input calc-input" data-role="expr" spellcheck="false" autocomplete="off">
      <div class="calc-result">
        <div class="calc-error" data-role="error" hidden></div>
        ${RESULT_ROWS.map(([base, label]) => `<div class="calc-row calc-row-${base}" data-row="${base}" hidden>
          <span class="calc-row-label">${label}</span>
          <span class="calc-row-value" data-value="${base}"></span>
          <button class="btn btn-ghost btn-sm" data-copy="${base}"></button>
        </div>`).join('')}
      </div>
      <div class="calc-keys">${KEYS.map(row => row.map(k => {
        if (k === 'clear') return `<button class="calc-key calc-key-fn" data-key="clear">C</button>`;
        if (k === 'back') return `<button class="calc-key calc-key-fn" data-key="back">${icon('delete')}</button>`;
        if (k === 'equals') return `<button class="calc-key calc-key-eq" data-key="equals">=</button>`;
        if (k === 'ans') return `<button class="calc-key calc-key-fn" data-key="ans">ans</button>`;
        const op = /^[^\d.]$/.test(k);
        return `<button class="calc-key ${op ? 'calc-key-op' : ''}" data-key="${esc(k)}">${esc(k)}</button>`;
      }).join('')).join('')}</div>
      <div class="calc-history">
        <div class="calc-history-head"><span data-role="history-title"></span><button class="btn btn-ghost btn-sm" data-calc="clear-history"></button></div>
        <div class="calc-history-list" data-role="history"></div>
      </div>
    </div>`;
  const input = el.querySelector('[data-role="expr"]');
  const errorEl = el.querySelector('[data-role="error"]');
  const historyEl = el.querySelector('[data-role="history"]');
  const clearHistoryBtn = el.querySelector('[data-calc="clear-history"]');
  let current = null;   // risultato decimale, riusabile in un'espressione
  let copies = {};      // testo da copiare per riga: dec, hex, bin

  function texts() {
    input.placeholder = t('input.placeholder');
    input.setAttribute('aria-label', t('input.label'));
    input.title = t('help.title');
    for (const [base] of RESULT_ROWS) {
      const b = el.querySelector(`[data-copy="${base}"]`);
      b.innerHTML = icon('copy');
      b.title = t(`result.copy.${base}`);
      b.setAttribute('aria-label', t(`result.copy.${base}`));
    }
    el.querySelector('[data-key="clear"]').title = t('key.clear');
    el.querySelector('[data-key="back"]').title = t('key.back');
    el.querySelector('[data-key="equals"]').title = t('key.equals');
    el.querySelector('[data-key="ans"]').title = t('result.use');
    el.querySelector('[data-role="history-title"]').textContent = t('history.title');
    clearHistoryBtn.textContent = t('history.clear');
  }

  function render(state) {
    if (document.activeElement !== input || input.value !== state.expr) {
      const atEnd = input.selectionStart === input.value.length;
      input.value = state.expr;
      if (atEnd) input.setSelectionRange(input.value.length, input.value.length);
    }
    current = null;
    copies = {};
    errorEl.hidden = true;
    try {
      const v = evaluate(state.expr);
      if (v !== null) {
        current = formatResult(v);
        copies.dec = current;
        const r = radixes(Number(current));
        if (r) { copies.hex = r.hex; copies.bin = r.bin; }
      }
    } catch (e) {
      errorEl.textContent = e instanceof CalcError ? t(e.key, e.params) : t('error.syntax');
      errorEl.hidden = false;
    }
    // una riga per base, senza andare a capo (scorre se è lunga); il binario a gruppi di 4 cifre
    for (const [base] of RESULT_ROWS) {
      const row = el.querySelector(`[data-row="${base}"]`);
      row.hidden = copies[base] === undefined;
      if (!row.hidden) row.querySelector('.calc-row-value').textContent = base === 'bin' ? groupBits(copies[base]) : copies[base];
    }
    historyEl.innerHTML = state.history.length
      ? state.history.map((h, i) => `<button class="calc-history-item" data-history="${i}" title="${esc(t('history.reuse', { expr: h.expr }))}"><span class="calc-history-expr">${esc(h.expr)}</span><span class="calc-history-result">= ${esc(h.result)}</span></button>`).join('')
      : `<div class="calc-history-empty">${esc(t('history.empty'))}</div>`;
    clearHistoryBtn.hidden = !state.history.length;
  }

  // inserisce al cursore (o in fondo se il campo non ha il fuoco)
  function insert(text) {
    const s = store.state.expr;
    const focused = document.activeElement === input;
    const start = focused ? input.selectionStart : s.length;
    const end = focused ? input.selectionEnd : s.length;
    const next = s.slice(0, start) + text + s.slice(end);
    store.setExpr(next);
    const caret = start + text.length;
    input.focus();
    input.setSelectionRange(caret, caret);
  }

  el.addEventListener('click', e => {
    const key = e.target.closest('[data-key]')?.dataset.key;
    if (key) {
      if (key === 'clear') { store.setExpr(''); input.focus(); }
      else if (key === 'back') {
        const s = store.state.expr;
        const focused = document.activeElement === input;
        const start = focused ? input.selectionStart : s.length;
        const end = focused ? input.selectionEnd : s.length;
        if (start !== end) { store.setExpr(s.slice(0, start) + s.slice(end)); input.focus(); input.setSelectionRange(start, start); }
        else if (start > 0) {
          // un operatore inserito con gli spazi intorno si cancella in un colpo
          const cut = / [-+*/%] $/.test(s.slice(0, start)) ? 3 : 1;
          store.setExpr(s.slice(0, start - cut) + s.slice(end));
          input.focus();
          input.setSelectionRange(start - cut, start - cut);
        }
      }
      else if (key === 'equals') { store.commit(); input.focus(); }
      else if (key === 'ans') { if (store.state.last !== null) insert(store.state.last); }
      else insert(INSERT[key] ?? key);
      return;
    }
    const action = e.target.closest('[data-calc]')?.dataset.calc;
    const copy = e.target.closest('[data-copy]')?.dataset.copy;
    if (copy && copies[copy] !== undefined) {
      const text = copies[copy];
      navigator.clipboard?.writeText(text).then(() => ctx.ui.toast(t('result.copied', { value: text })));
    }
    if (action === 'clear-history') store.clearHistory();
    const h = e.target.closest('[data-history]');
    if (h) {
      const item = store.state.history[Number(h.dataset.history)];
      if (item) { store.setExpr(item.expr); input.focus(); }
    }
  });
  input.addEventListener('input', () => store.setExpr(input.value));
  input.addEventListener('keydown', e => {
    if (e.key === 'Enter') { e.preventDefault(); store.commit(); }
    else if (e.key === 'Escape' && input.value) { e.preventDefault(); e.stopPropagation(); store.setExpr(''); }
  });

  texts();
  render(store.state);
  const off = store.subscribe(render);
  return {
    focus() { input.focus(); input.setSelectionRange(input.value.length, input.value.length); },
    languageChanged() { texts(); render(store.state); },
    destroy() { off(); el.innerHTML = ''; },
  };
}

// Finestra mobile: sopra la pagina (anche sopra le finestre di dialogo) ma senza coprirla,
// trascinabile dalla barra del titolo, posizione ricordata dal browser
function createFloatingWindow(ctx, store) {
  let win = null, calc = null;
  const { esc, icon } = ctx.ui;

  function place(x, y) {
    const w = win.offsetWidth, h = win.offsetHeight;
    const left = Math.min(Math.max(0, x), Math.max(0, innerWidth - w));
    const top = Math.min(Math.max(0, y), Math.max(0, innerHeight - h));
    win.style.left = `${left}px`;
    win.style.top = `${top}px`;
    return { x: left, y: top };
  }

  function build() {
    win = document.createElement('div');
    win.className = 'calc-float';
    win.setAttribute('role', 'dialog');
    win.style.setProperty('--ext-color', ctx.ui.extColor(ctx.code, ctx.meta.color));
    win.innerHTML = `
      <div class="calc-float-head" data-role="drag">
        <span class="calc-float-title">${icon('calculator')} <span data-role="title"></span></span>
        <button class="btn btn-ghost btn-sm" data-float="close"></button>
      </div>
      <div class="calc-float-body"></div>`;
    document.body.appendChild(win);
    calc = mountCalculator(win.querySelector('.calc-float-body'), ctx, store, { compact: true });
    texts();

    win.querySelector('[data-float="close"]').addEventListener('click', close);
    win.addEventListener('keydown', e => { if (e.key === 'Escape') { e.stopPropagation(); close(); } });

    const head = win.querySelector('[data-role="drag"]');
    head.addEventListener('pointerdown', e => {
      if (e.button !== 0 || e.target.closest('button')) return;
      e.preventDefault(); // senza, il browser avvia il trascinamento nativo e annulla il puntatore
      const r = win.getBoundingClientRect();
      const dx = e.clientX - r.left, dy = e.clientY - r.top;
      head.setPointerCapture(e.pointerId);
      const move = ev => place(ev.clientX - dx, ev.clientY - dy);
      const up = () => {
        head.removeEventListener('pointermove', move);
        head.removeEventListener('pointerup', up);
        head.removeEventListener('pointercancel', up);
        const p = win.getBoundingClientRect();
        writeStore(POS_KEY, { x: Math.round(p.left), y: Math.round(p.top) });
      };
      head.addEventListener('pointermove', move);
      head.addEventListener('pointerup', up);
      head.addEventListener('pointercancel', up);
    });
    addEventListener('resize', onResize);
  }
  function texts() {
    if (!win) return;
    win.setAttribute('aria-label', ctx.t('window.title'));
    win.querySelector('[data-role="title"]').textContent = ctx.t('window.title');
    for (const [act, key, ic] of [['close', 'window.close', 'x']]) {
      const b = win.querySelector(`[data-float="${act}"]`);
      b.innerHTML = icon(ic);
      b.title = ctx.t(key);
      b.setAttribute('aria-label', ctx.t(key));
    }
  }
  const onResize = () => { if (win) { const r = win.getBoundingClientRect(); place(r.left, r.top); } };

  function open() {
    if (!win) {
      build();
      const saved = readStore(POS_KEY, null);
      if (saved && Number.isFinite(saved.x) && Number.isFinite(saved.y)) place(saved.x, saved.y);
      else place(innerWidth - win.offsetWidth - 24, 72);
    }
    calc.focus();
  }
  function close() {
    if (!win) return;
    removeEventListener('resize', onResize);
    calc.destroy();
    win.remove();
    win = null;
    calc = null;
  }
  return {
    open,
    close,
    isOpen: () => !!win,
    languageChanged() { texts(); calc?.languageChanged(); },
  };
}

export default {
  mount(ctx) {
    const store = createStore();
    const floating = createFloatingWindow(ctx, store);
    const offs = [];

    // pulsante negli output e nelle barre delle altre estensioni: apre o chiude la finestra
    const toggle = () => (floating.isOpen() ? floating.close() : floating.open());
    const addTool = () => ctx.ui.tools?.add({ id: 'open', icon: 'calculator', title: ctx.t('tool.title'), action: toggle });
    // un numero cliccato va in fondo all'espressione (aprendo la finestra se serve)
    const addValue = () => ctx.ui.values?.add({
      id: 'append', kind: 'number', icon: 'calculator', label: ctx.t('value.add'),
      action: value => {
        store.setExpr(appendValue(store.state.expr, value));
        floating.open();
      },
    });
    const register = () => { for (const off of offs.splice(0)) off?.(); offs.push(addTool(), addValue()); };
    register();

    // pulsante dell'estensione (barra di destra, header o tab) e ctx.open('calculator') delle altre
    this.launch = toggle;
    this.languageChanged = () => { register(); floating.languageChanged(); };
    this.unmount = () => { for (const off of offs.splice(0)) off?.(); floating.close(); };
  },
};
