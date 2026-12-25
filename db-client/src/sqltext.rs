//! Strumenti sul testo SQL comuni a tutti i motori (`sqltext.js`), configurati con le regole
//! lessicali del dialetto: istruzioni separate da ";", segnaposto `?` e `:nome`, conteggio delle
//! righe di una lettura. Le posizioni sono in caratteri; quelle restituite al frontend (`start`)
//! in unità UTF-16, come in JavaScript.

use kelbo_ext::js;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Regole lessicali di un dialetto (le opzioni di `sqlText(options)`)
#[derive(Clone, Debug)]
pub struct Options {
    /// Caratteri che aprono una stringa (default `'`)
    pub strings: Vec<char>,
    /// Apertura → chiusura degli identificatori quotati (default `"` → `"`), in ordine
    pub identifiers: Vec<(char, char)>,
    pub backslash: bool,
    pub e_strings: bool,
    pub dollar_quotes: bool,
    pub q_quotes: bool,
    pub hash_comments: bool,
    pub exec_comments: bool,
    pub count_alias: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            strings: vec!['\''],
            identifiers: vec![('"', '"')],
            backslash: false,
            e_strings: false,
            dollar_quotes: false,
            q_quotes: false,
            hash_comments: false,
            exec_comments: false,
            count_alias: " AS kelbo_count".into(),
        }
    }
}

impl Options {
    /// Opzioni da JSON, come le passa un motore JavaScript
    pub fn from_value(v: &Value) -> Options {
        let mut o = Options::default();
        let first = |s: &str| s.chars().next();
        if let Some(list) = v.get("strings").and_then(Value::as_array) {
            o.strings = list
                .iter()
                .filter_map(Value::as_str)
                .filter_map(first)
                .collect();
        }
        if let Some(map) = v.get("identifiers").and_then(Value::as_object) {
            o.identifiers = map
                .iter()
                .filter_map(|(k, c)| Some((first(k)?, first(c.as_str()?)?)))
                .collect();
        }
        let flag = |k: &str| v.get(k).is_some_and(|x| js::truthy(Some(x)));
        o.backslash = flag("backslash");
        o.e_strings = flag("eStrings");
        o.dollar_quotes = flag("dollarQuotes");
        o.q_quotes = flag("qQuotes");
        o.hash_comments = flag("hashComments");
        o.exec_comments = flag("execComments");
        if let Some(a) = v.get("countAlias").filter(|a| !a.is_null()) {
            o.count_alias = js::string(Some(a));
        }
        o
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    String,
    Ident,
    Line,
    Block,
    Exec,
    ExecEnd,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub end: usize,
    pub name: Option<String>,
}

/// Un segnaposto: posizioni in caratteri del testo
#[derive(Clone, Debug)]
pub struct Placeholder {
    pub start: usize,
    pub end: usize,
    /// Le stesse posizioni in unità UTF-16 (come in JavaScript)
    pub start16: usize,
    pub end16: usize,
    pub key: String,
    pub named: bool,
}

/// Un'istruzione: testo e posizione d'inizio (unità UTF-16)
#[derive(Clone, Debug)]
pub struct Statement {
    pub sql: String,
    pub start: usize,
}

#[derive(Clone, Debug)]
pub struct SqlText {
    o: Options,
}

const CLOSE_OF: [(char, char); 4] = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')];

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}
fn word_dollar(c: Option<char>) -> bool {
    word(c) || c == Some('$')
}
fn js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// Prima occorrenza di `pat` in `s` da `from` (indice in caratteri)
fn index_of(s: &[char], pat: &[char], from: usize) -> Option<usize> {
    if pat.is_empty() {
        return Some(from.min(s.len()));
    }
    (from..s.len().saturating_sub(pat.len() - 1)).find(|&i| s[i..i + pat.len()] == *pat)
}

/// Indice in caratteri di un indice in byte
fn char_at(s: &str, byte: usize) -> usize {
    s[..byte].chars().count()
}

/// Unità UTF-16 dei primi `n` caratteri
fn utf16_len(s: &[char], n: usize) -> usize {
    s[..n].iter().map(|c| c.len_utf16()).sum()
}

fn slice(s: &[char], from: usize, to: usize) -> String {
    s[from.min(s.len())..to.min(s.len())].iter().collect()
}

impl SqlText {
    pub fn new(o: Options) -> SqlText {
        SqlText { o }
    }

    /// Token alla posizione `i`, o None
    pub fn token_at(&self, s: &[char], i: usize) -> Option<Token> {
        let o = &self.o;
        let at = |k: usize| s.get(k).copied();
        let prev = if i == 0 { None } else { at(i - 1) };
        let (c, n) = (at(i)?, at(i + 1));
        if o.dollar_quotes && c == '$' {
            // ^\$([A-Za-z_][A-Za-z0-9_]*)?\$ nei primi 64 caratteri
            let mut j = i + 1;
            if at(j).is_some_and(|x| x.is_ascii_alphabetic() || x == '_') {
                j += 1;
                while j < i + 63 && word(at(j)) {
                    j += 1;
                }
            }
            if at(j) == Some('$') && j < i + 64 && !word(prev) {
                let tag: Vec<char> = s[i..=j].to_vec();
                let end = index_of(s, &tag, j + 1).map_or(s.len(), |k| k + tag.len());
                return Some(Token {
                    kind: Kind::String,
                    end,
                    name: None,
                });
            }
        }
        if o.q_quotes && (c == 'q' || c == 'Q') && n == Some('\'') && !word_dollar(prev) {
            let end = match at(i + 2) {
                Some(open) => {
                    let close = CLOSE_OF
                        .iter()
                        .find(|(a, _)| *a == open)
                        .map_or(open, |(_, b)| *b);
                    index_of(s, &[close, '\''], i + 3)
                }
                // q' alla fine: la chiusura "undefined'" non c'è
                None => None,
            };
            return Some(Token {
                kind: Kind::String,
                end: end.map_or(s.len(), |e| e + 2),
                name: None,
            });
        }
        let (mut start, mut quote, mut escapes) = (i, None, o.backslash);
        if o.e_strings && (c == 'E' || c == 'e') && n == Some('\'') && !word_dollar(prev) {
            quote = Some('\'');
            start = i + 1;
            escapes = true;
        } else if (c == 'N' || c == 'n') && n == Some('\'') && !word_dollar(prev) {
            quote = Some('\'');
            start = i + 1;
        } else if o.strings.contains(&c) {
            quote = Some(c);
        }
        if let Some(q) = quote {
            let mut j = start + 1;
            while j < s.len() {
                if s[j] == '\\' && escapes {
                    j += 2;
                    continue;
                }
                if s[j] == q {
                    if at(j + 1) == Some(q) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            return Some(Token {
                kind: Kind::String,
                end: (j + 1).min(s.len()),
                name: None,
            });
        }
        if let Some(&(_, close)) = o.identifiers.iter().find(|(a, _)| *a == c) {
            let mut j = i + 1;
            while j < s.len() {
                if s[j] == close {
                    if at(j + 1) == Some(close) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            let raw = slice(s, i + 1, j);
            let name = raw.replace(&format!("{close}{close}"), &close.to_string());
            return Some(Token {
                kind: Kind::Ident,
                end: (j + 1).min(s.len()),
                name: Some(name),
            });
        }
        if (c == '-' && n == Some('-') && at(i + 2).is_none_or(js_space))
            || (o.hash_comments && c == '#')
        {
            let end = index_of(s, &['\n'], i).unwrap_or(s.len());
            return Some(Token {
                kind: Kind::Line,
                end,
                name: None,
            });
        }
        if c == '/' && n == Some('*') {
            if o.exec_comments && at(i + 2) == Some('!') {
                let mut j = i + 3;
                while at(j).is_some_and(|d| d.is_ascii_digit()) {
                    j += 1;
                }
                return Some(Token {
                    kind: Kind::Exec,
                    end: j,
                    name: None,
                });
            }
            let end = index_of(s, &['*', '/'], i + 2).map_or(s.len(), |e| e + 2);
            return Some(Token {
                kind: Kind::Block,
                end,
                name: None,
            });
        }
        if o.exec_comments && c == '*' && n == Some('/') {
            return Some(Token {
                kind: Kind::ExecEnd,
                end: i + 2,
                name: None,
            });
        }
        None
    }

    /// Stringhe, identificatori quotati e commenti sostituiti (per classificare)
    pub fn mask(&self, sql: &str) -> String {
        let s: Vec<char> = sql.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < s.len() {
            match self.token_at(&s, i) {
                None => {
                    out.push(s[i]);
                    i += 1;
                }
                Some(tk) => {
                    out.push_str(match tk.kind {
                        Kind::String => " 'str' ",
                        Kind::Ident => " \"ident\" ",
                        _ => " ",
                    });
                    i = tk.end;
                }
            }
        }
        out
    }

    /// Istruzioni separate da ";" al primo livello, senza quelle vuote o di soli commenti
    pub fn split_statements(&self, sql: &str) -> Vec<Statement> {
        let s: Vec<char> = sql.chars().collect();
        let mut out = vec![];
        let (mut start, mut i) = (0, 0);
        let push = |out: &mut Vec<Statement>, start: usize, end: usize| {
            let text = slice(&s, start, end);
            if !js::trim(&self.mask(&text)).is_empty() {
                let chars: Vec<char> = text.chars().collect();
                let lead = chars.iter().take_while(|c| js_space(**c)).count();
                out.push(Statement {
                    sql: js::trim(&text).to_string(),
                    start: utf16_len(&s, start + lead),
                });
            }
        };
        while i < s.len() {
            if let Some(tk) = self.token_at(&s, i)
                && tk.kind != Kind::Exec
                && tk.kind != Kind::ExecEnd
            {
                i = tk.end;
                continue;
            }
            if s[i] == ';' {
                push(&mut out, start, i);
                i += 1;
                start = i;
                continue;
            }
            i += 1;
        }
        push(&mut out, start, s.len());
        out
    }

    /// Come `mask`, ma della stessa lunghezza: stringhe e commenti diventano spazi, un
    /// identificatore quotato resta riconoscibile come nome
    pub fn blank(&self, sql: &str) -> String {
        let s: Vec<char> = sql.chars().collect();
        let mut out = s.clone();
        let mut i = 0;
        while i < s.len() {
            let tk = match self.token_at(&s, i) {
                Some(tk) if tk.kind != Kind::Exec && tk.kind != Kind::ExecEnd => tk,
                _ => {
                    i += 1;
                    continue;
                }
            };
            for c in out.iter_mut().take(tk.end.min(s.len())).skip(i) {
                if *c != '\n' {
                    *c = ' ';
                }
            }
            if tk.kind == Kind::Ident {
                let name: Vec<char> = tk
                    .name
                    .unwrap_or_default()
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .take(tk.end.saturating_sub(i))
                    .collect();
                // splice(i, name.length, ...name): sostituisce senza cambiare la lunghezza
                for (k, c) in name.into_iter().enumerate() {
                    if i + k < out.len() {
                        out[i + k] = c;
                    }
                }
            }
            i = tk.end;
        }
        out.into_iter().collect()
    }

    /// Segnaposto fuori da stringhe e commenti: `?` → "#1", "#2"…; `:nome` → "nome"
    pub fn placeholders(&self, sql: &str) -> Vec<Placeholder> {
        let text: Vec<char> = self.blank(sql).chars().collect();
        let mut list = vec![];
        let (mut n, mut i) = (0, 0);
        while i < text.len() {
            if text[i] == '?' {
                n += 1;
                list.push(Placeholder {
                    start: i,
                    end: i + 1,
                    start16: 0,
                    end16: 0,
                    key: format!("#{n}"),
                    named: false,
                });
                i += 1;
                continue;
            }
            let prev = if i == 0 { None } else { Some(text[i - 1]) };
            if text[i] == ':'
                && !(word_dollar(prev) || prev == Some(':'))
                && text
                    .get(i + 1)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
            {
                let mut j = i + 2;
                while word(text.get(j).copied()) {
                    j += 1;
                }
                list.push(Placeholder {
                    start: i,
                    end: j,
                    start16: 0,
                    end16: 0,
                    key: slice(&text, i + 1, j),
                    named: true,
                });
                i = j;
                continue;
            }
            i += 1;
        }
        // posizioni UTF-16: somma delle unità dei caratteri prima
        let mut u16_at = Vec::with_capacity(text.len() + 1);
        let mut n16 = 0;
        for c in &text {
            u16_at.push(n16);
            n16 += c.len_utf16();
        }
        u16_at.push(n16);
        for p in &mut list {
            p.start16 = u16_at[p.start];
            p.end16 = u16_at[p.end];
        }
        list
    }

    /// Parametri da chiedere all'utente, uno per chiave: `[{ key, name, kind, guessed }]`
    pub fn describe_params(&self, sql: &str) -> Vec<Value> {
        let list = self.placeholders(sql);
        let text: Vec<char> = self.blank(sql).chars().collect();
        let mut out: Vec<Value> = vec![];
        let mut used: HashMap<String, usize> = HashMap::new();
        for p in list {
            if out.iter().any(|x| x["key"] == p.key.as_str()) {
                continue;
            }
            let (mut name, mut guessed) = (p.key.clone(), false);
            if !p.named {
                let g = guess_name(&text, &p);
                guessed = g.is_some();
                name = g.unwrap_or_else(|| format!("param_{}", &p.key[1..]));
                let seen = used.get(&name).copied().unwrap_or(0);
                used.insert(name.clone(), seen + 1);
                if seen > 0 {
                    name = format!("{name}_{}", seen + 1);
                }
            }
            let kind = if p.named { "named" } else { "positional" };
            out.push(json!({ "key": p.key, "name": name, "kind": kind, "guessed": guessed }));
        }
        out
    }

    /// Query con i valori al posto dei segnaposto: `{ sql }` oppure `{ missing: [chiavi] }`
    pub fn bind_params(
        &self,
        sql: &str,
        values: Option<&Map<String, Value>>,
        escape: &dyn Fn(Option<&Value>) -> String,
    ) -> Value {
        let list = self.placeholders(sql);
        let mut missing: Vec<String> = vec![];
        for p in &list {
            if !values.is_some_and(|v| v.contains_key(&p.key)) && !missing.contains(&p.key) {
                missing.push(p.key.clone());
            }
        }
        if !missing.is_empty() {
            return json!({ "missing": missing });
        }
        let mut out: Vec<char> = sql.chars().collect();
        for p in list.iter().rev() {
            let v = values.and_then(|v| v.get(&p.key));
            out.splice(p.start..p.end, escape(v).chars());
        }
        json!({ "sql": out.into_iter().collect::<String>() })
    }

    /// COUNT(*) di una SELECT senza il suo limite finale → `{ sql, limit }` o None
    pub fn count_query(&self, sql: &str) -> Option<Value> {
        static SEMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";\s*$").unwrap());
        static FIRST: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\s*([0-9A-Za-z_]+)").unwrap());
        static PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
            [
                Regex::new(r"(?i)(?-u:\b)LIMIT\s+([0-9]+)(?:\s*,\s*([0-9]+)|\s+OFFSET\s+([0-9]+))?\s*$").unwrap(),
                Regex::new(r"(?i)(?-u:\b)OFFSET\s+([0-9]+)\s+ROWS?\s+FETCH\s+(?:NEXT|FIRST)\s+([0-9]+)\s+ROWS?\s+ONLY\s*$").unwrap(),
                Regex::new(r"(?i)(?-u:\b)FETCH\s+(?:NEXT|FIRST)\s+([0-9]+)\s+ROWS?\s+ONLY\s*$").unwrap(),
            ]
        });
        let mut body: Vec<char> = js::trim(sql).chars().collect();
        let mut text = self.blank(&body.iter().collect::<String>());
        if let Some(m) = SEMI.find(&text) {
            let k = char_at(&text, m.start());
            body.truncate(k);
            text = text[..m.start()].to_string();
        }
        let first = FIRST.captures(&text).map(|c| c[1].to_uppercase());
        if first.as_deref() != Some("SELECT") && first.as_deref() != Some("WITH") {
            return None;
        }
        let top_level = |byte: usize| {
            let before = &text[..byte];
            before.matches('(').count() == before.matches(')').count()
        };
        let number = |s: Option<regex::Match>| {
            js::num(s.map_or(0.0, |m| m.as_str().parse::<f64>().unwrap_or(0.0)))
        };
        let mut limit = Value::Null;
        for (k, re) in PATTERNS.iter().enumerate() {
            let Some(m) = re.captures(&text) else {
                continue;
            };
            let whole = m.get(0).unwrap();
            if !top_level(whole.start()) {
                continue;
            }
            limit = match k {
                0 if m.get(2).is_some() => {
                    json!({ "count": number(m.get(2)), "offset": number(m.get(1)) })
                }
                0 => json!({ "count": number(m.get(1)), "offset": number(m.get(3)) }),
                1 => json!({ "count": number(m.get(2)), "offset": number(m.get(1)) }),
                _ => json!({ "count": number(m.get(1)), "offset": 0 }),
            };
            body.truncate(char_at(&text, whole.start()));
            let trimmed = body.iter().collect::<String>();
            body = trimmed.trim_end_matches(js_space).chars().collect();
            break;
        }
        let body: String = body.into_iter().collect();
        Some(
            json!({ "sql": format!("SELECT COUNT(*) FROM (\n{body}\n){}", self.o.count_alias), "limit": limit }),
        )
    }
}

const COL: &str = r"(?:[A-Za-z0-9_$]+\s*\.\s*)?([A-Za-z_][A-Za-z0-9_$]*)";

/// Nome di un `?` ricavato dal testo intorno, o None
fn guess_name(text: &[char], p: &Placeholder) -> Option<String> {
    static RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let b = r"(?-u:\b)";
        [
            format!(r"(?i){COL}\s*(?:=|<=>|<>|!=|<=|>=|<|>|{b}NOT\s+LIKE{b}|{b}LIKE{b}|{b}I?LIKE{b}|{b}REGEXP{b})\s*$"),
            format!(r"(?i){COL}\s+(?:NOT\s+)?IN\s*\((?:[^()]*,)?\s*$"),
            format!(r"(?i){COL}\s+(?:NOT\s+)?BETWEEN\s*$"),
            format!(r"(?i){COL}\s+(?:NOT\s+)?BETWEEN\s+\S+\s+AND\s*$"),
            format!(r"(?i){b}OFFSET\s*$"),
            format!(r"(?i){b}LIMIT\s*$"),
            format!(r"(?i){b}LIMIT\s+\S+\s*,\s*$"),
            format!(r"(?i){b}FETCH\s+(?:NEXT|FIRST)\s*$"),
            format!(r"(?i){b}TOP\s*\(?\s*$"),
            format!(r"(?i)^\s*(?:=|<>|!=|<=|>=|<|>)\s*{COL}"),
            format!(r"(?i){b}INSERT\s+(?:IGNORE\s+)?(?:INTO\s+)?\S+\s*\(([^()]*)\)\s*VALUES\s*(?:\([^()]*\)\s*,\s*)*\(([^()]*)$"),
            r"^\s*,".to_string(),
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    });
    let before = slice(text, 0, p.start);
    let after = slice(text, p.end, text.len());
    let cap = |k: usize, s: &str| RES[k].captures(s).map(|c| c[1].to_string());
    if let Some(m) = cap(0, &before) {
        return Some(m);
    }
    if let Some(m) = cap(1, &before) {
        return Some(m);
    }
    if let Some(m) = cap(2, &before) {
        return Some(format!("{m}_min"));
    }
    if let Some(m) = cap(3, &before) {
        return Some(format!("{m}_max"));
    }
    if RES[4].is_match(&before) {
        return Some("offset".into());
    }
    if RES[5].is_match(&before) {
        return Some(
            if RES[11].is_match(&after) {
                "offset"
            } else {
                "limit"
            }
            .into(),
        );
    }
    if RES[6].is_match(&before) || RES[7].is_match(&before) || RES[8].is_match(&before) {
        return Some("limit".into());
    }
    if let Some(m) = cap(9, &after) {
        return Some(m);
    }
    if let Some(c) = RES[10].captures(&before) {
        let cols: Vec<String> = c[1].split(',').map(|x| js::trim(x).to_string()).collect();
        let k = c[2].matches(',').count();
        return cols.get(k).filter(|s| !s.is_empty()).cloned();
    }
    None
}

impl Placeholder {
    /// `{ start, end, key, kind, name? }` come in JavaScript
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("start".into(), Value::from(self.start16));
        m.insert("end".into(), Value::from(self.end16));
        m.insert("key".into(), Value::from(self.key.clone()));
        m.insert(
            "kind".into(),
            Value::from(if self.named { "named" } else { "positional" }),
        );
        if self.named {
            m.insert("name".into(), Value::from(self.key.clone()));
        }
        Value::Object(m)
    }
}

impl Statement {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("sql".into(), Value::from(self.sql.clone()));
        m.insert("start".into(), Value::from(self.start));
        Value::Object(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql() -> SqlText {
        SqlText::new(Options {
            strings: vec!['\'', '"'],
            identifiers: vec![('`', '`')],
            backslash: true,
            hash_comments: true,
            exec_comments: true,
            ..Options::default()
        })
    }

    #[test]
    fn istruzioni_e_segnaposto() {
        let t = mysql();
        let st = t.split_statements("SELECT ';' ; -- x\n ; é UPDATE t SET a = 1 /*!50000 ; */");
        assert_eq!(st.len(), 2);
        assert_eq!(st[1].sql, "é UPDATE t SET a = 1 /*!50000");
        assert_eq!(st[1].start, 21);
        let p = t.describe_params("SELECT * FROM t WHERE a = ? AND b IN (?, ?) LIMIT ?, ? -- ?\n AND :x AND c::int AND :x");
        let names: Vec<&str> = p.iter().map(|x| x["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["a", "b", "b_2", "offset", "limit", "x"]);
        let b = t.bind_params(
            "a = ? AND b = :n",
            Some(json!({"#1": 1, "n": "x"}).as_object().unwrap()),
            &|v| js::string(v),
        );
        assert_eq!(b, json!({"sql": "a = 1 AND b = x"}));
        assert_eq!(
            t.bind_params("?", None, &|_| String::new()),
            json!({"missing": ["#1"]})
        );
        let c = t.count_query(" SELECT * FROM t LIMIT 10, 5 ; ").unwrap();
        assert_eq!(
            c,
            json!({"sql": "SELECT COUNT(*) FROM (\nSELECT * FROM t\n) AS kelbo_count", "limit": {"count": 5, "offset": 10}})
        );
        assert!(t.count_query("UPDATE t SET a = 1").is_none());
        assert_eq!(t.blank("a `x y` 'z'"), "a x_y      ");
    }
}
