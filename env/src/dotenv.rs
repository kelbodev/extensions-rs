//! File .env: lettura e riscrittura che conserva commenti, righe vuote e ordine (`dotenv.js` di
//! Kelbo 2). Il file è un elenco di righe; le voci (CHIAVE=valore) ricordano le righe che occupano
//! (un valore tra virgolette doppie può andare a capo), così una modifica tocca solo quelle.

use kelbo_ext::{Map, Value, js, json};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

// `.` di JavaScript non prende i terminatori di riga: qui lo stesso insieme
static ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\s*)(export\s+)?([A-Za-z_][A-Za-z0-9_.-]*)\s*=\s*([^\r\n\u{2028}\u{2029}]*)$")
        .unwrap()
});
static KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.-]{0,127}$").unwrap());
static PLAIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_./:@+,%=-]*$").unwrap());
static TRAILING_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+(#[^\r\n\u{2028}\u{2029}]*)$").unwrap());
static AFTER_QUOTE_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s+(#[^\r\n\u{2028}\u{2029}]*)$").unwrap());
static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\s*)").unwrap());

/// Errore di una modifica: `key` è il nome dell'errore (`errors.<key>`), con i suoi parametri
#[derive(Debug, Clone, PartialEq)]
pub struct EnvError {
    pub key: &'static str,
    pub params: Map<String, Value>,
}

fn env_error(key: &'static str, params: Value) -> EnvError {
    EnvError {
        key,
        params: params.as_object().cloned().unwrap_or_default(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: String,
    pub value: String,
    pub quote: String,
    pub exported: bool,
    pub comment: String,
    pub start: usize,
    /// compresa
    pub end: usize,
}

pub struct Parsed {
    pub lines: Vec<String>,
    pub entries: Vec<Entry>,
}

struct ParsedValue {
    value: String,
    quote: String,
    extra: usize,
    comment: String,
}

fn find_closing(s: &[char]) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == '\\' {
            i += 2;
            continue;
        }
        if s[i] == '"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn unescape(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' && i + 1 < c.len() {
            let r = match c[i + 1] {
                'n' => Some('\n'),
                'r' => Some('\r'),
                't' => Some('\t'),
                '"' => Some('"'),
                '\\' => Some('\\'),
                _ => None,
            };
            if let Some(r) = r {
                out.push(r);
                i += 2;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

// Valore dopo "=": tra virgolette (doppie con escape \n \" \\, singole e backtick letterali)
// o semplice (fino a " #", spazi tolti). rest: righe successive per i valori su più righe.
fn parse_value(text: &str, rest: &[String]) -> ParsedValue {
    let q = text.chars().next();
    if let Some(q @ ('"' | '\'' | '`')) = q {
        let mut body: String = text[q.len_utf8()..].to_string();
        let mut extra = 0;
        loop {
            let chars: Vec<char> = body.chars().collect();
            let end = if q == '"' {
                find_closing(&chars)
            } else {
                chars.iter().position(|&c| c == q)
            };
            if let Some(end) = end {
                let raw: String = chars[..end].iter().collect();
                let value = if q == '"' { unescape(&raw) } else { raw };
                let after: String = chars[end + 1..].iter().collect();
                let last = after.split('\n').next_back().unwrap_or("");
                let comment = AFTER_QUOTE_COMMENT
                    .captures(last)
                    .map(|c| c[1].to_string())
                    .unwrap_or_default();
                return ParsedValue {
                    value,
                    quote: q.to_string(),
                    extra,
                    comment,
                };
            }
            if extra >= rest.len() {
                return ParsedValue {
                    value: body,
                    quote: q.to_string(),
                    extra,
                    comment: String::new(),
                };
            }
            body.push('\n');
            body.push_str(&rest[extra]);
            extra += 1;
        }
    }
    let comment = TRAILING_COMMENT
        .captures(text)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let value = match TRAILING_COMMENT.find(text) {
        Some(m) => &text[..m.start()],
        None => text,
    };
    ParsedValue {
        value: value.trim().to_string(),
        quote: String::new(),
        extra: 0,
        comment,
    }
}

pub fn parse(text: &str) -> Parsed {
    let normalized = text.replace("\r\n", "\n");
    let mut lines: Vec<String> = normalized.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop(); // a capo finale
    }
    let mut entries = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        if let Some(m) = ENTRY_RE.captures(line)
            && !line.trim().starts_with('#')
        {
            let v = parse_value(&m[4], &lines[i + 1..]);
            entries.push(Entry {
                key: m[3].to_string(),
                value: v.value,
                quote: v.quote,
                exported: m.get(2).is_some(),
                comment: v.comment,
                start: i,
                end: i + v.extra,
            });
            i += v.extra;
        }
        i += 1;
    }
    Parsed { lines, entries }
}

/// Valore scritto nel file: semplice se possibile, altrimenti tra virgolette
pub fn format_value(v: &str, prefer_quote: &str) -> String {
    if prefer_quote == "'" && !v.contains('\'') && !v.contains('\n') {
        return format!("'{v}'");
    }
    if prefer_quote.is_empty() && PLAIN_RE.is_match(v) {
        return v.to_string();
    }
    format!(
        "\"{}\"",
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

// Riga di una voce: export e commento in linea dell'originale restano
fn entry_line(e: Option<&Entry>, key: &str, value: &str) -> String {
    let prefer = match e {
        Some(e) if e.quote != "\"" => e.quote.as_str(),
        _ => "",
    };
    let mut s = String::new();
    if e.is_some_and(|e| e.exported) {
        s.push_str("export ");
    }
    s.push_str(key);
    s.push('=');
    s.push_str(&format_value(value, prefer));
    if let Some(e) = e.filter(|e| !e.comment.is_empty()) {
        s.push(' ');
        s.push_str(&e.comment);
    }
    s
}

pub fn key_ok(key: &str) -> bool {
    KEY_RE.is_match(key)
}

#[derive(Default)]
struct Pending {
    value: Option<String>,
    to: Option<String>,
    delete: bool,
}

/// Applica le modifiche: `{ op: 'set', key, value }` (aggiunge in fondo se manca),
/// `{ op: 'rename', key, to }`, `{ op: 'delete', key }`. Restituisce il nuovo testo.
pub fn apply(text: &str, changes: &[Value]) -> Result<String, EnvError> {
    let Parsed { lines, entries } = parse(text);
    let mut out = lines.clone();
    let mut appended: Vec<String> = Vec::new();
    // l'ultima voce con quella chiave vince (come dotenv)
    let mut by_key: HashMap<&str, &Entry> = HashMap::new();
    for e in &entries {
        by_key.insert(e.key.as_str(), e);
    }
    // modifiche alle voci esistenti, per chiave, nell'ordine in cui arrivano
    let mut pending: Vec<(String, Pending)> = Vec::new();
    for ch in changes {
        let op = ch.get("op").and_then(Value::as_str).unwrap_or("");
        if !js::truthy(Some(ch)) || !["set", "rename", "delete"].contains(&op) {
            return Err(env_error("change_invalid", json!({})));
        }
        let key = js::string_or_empty(ch.get("key"));
        if !key_ok(&key) {
            return Err(env_error(
                "key_invalid",
                json!({ "key": js::string(ch.get("key")) }),
            ));
        }
        let to = js::string_or_empty(ch.get("to"));
        if op == "rename" && !key_ok(&to) {
            return Err(env_error(
                "key_invalid",
                json!({ "key": js::string(ch.get("to")) }),
            ));
        }
        let value = ch.get("value").and_then(Value::as_str);
        if op == "set" && value.is_none() {
            return Err(env_error("value_invalid", json!({ "key": key })));
        }
        let e = by_key.get(key.as_str()).copied();
        if op == "set" && e.is_none() {
            appended.push(entry_line(None, &key, value.unwrap_or("")));
            continue;
        }
        if e.is_none() {
            return Err(env_error("key_missing", json!({ "key": key })));
        }
        if op == "rename" && to != key && by_key.contains_key(to.as_str()) {
            return Err(env_error("key_exists", json!({ "key": to })));
        }
        let i = match pending.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                pending.push((key.clone(), Pending::default()));
                pending.len() - 1
            }
        };
        let st = &mut pending[i].1;
        match op {
            "set" => st.value = value.map(str::to_string),
            "rename" => st.to = Some(to),
            _ => st.delete = true,
        }
    }
    let mut replace: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for (key, st) in &pending {
        let e = by_key[key.as_str()];
        let lead = LEAD
            .captures(&lines[e.start])
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        let line = if st.delete {
            vec![]
        } else {
            let name = st.to.as_deref().unwrap_or(key);
            let value = st.value.as_deref().unwrap_or(&e.value);
            vec![format!("{lead}{}", entry_line(Some(e), name, value))]
        };
        replace.retain(|r| r.0 != e.start);
        replace.push((e.start, e.end, line));
    }
    replace.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (start, end, l) in replace {
        out.splice(start..=end, l);
    }
    if !appended.is_empty() {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.extend(appended);
    }
    Ok(if out.is_empty() {
        String::new()
    } else {
        out.join("\n") + "\n"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &str) -> Vec<(String, String)> {
        parse(text)
            .entries
            .into_iter()
            .map(|e| (e.key, e.value))
            .collect()
    }

    // gli stessi casi di env/tests/env.test.js per dotenv.js
    #[test]
    fn parser_commenti_export_virgolette_piu_righe() {
        let text = "# app\nAPP=Kelbo # nome\nexport HOST=localhost\n\nQ=\"a\\\"b\\nc\"\nM=\"riga1\nriga2\"\nS='x # y'\nE=\nDUP=1\nDUP=2\n";
        let mut last: Vec<(String, String)> = vec![];
        for (k, v) in values(text) {
            last.retain(|(x, _)| *x != k);
            last.push((k, v));
        }
        let want = [
            ("APP", "Kelbo"),
            ("HOST", "localhost"),
            ("Q", "a\"b\nc"),
            ("M", "riga1\nriga2"),
            ("S", "x # y"),
            ("E", ""),
            ("DUP", "2"),
        ];
        assert_eq!(
            last,
            want.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        );
        assert!(
            parse(text)
                .entries
                .iter()
                .find(|e| e.key == "HOST")
                .unwrap()
                .exported
        );
    }

    #[test]
    fn modifica_solo_le_righe_toccate() {
        let text = "# app\nAPP=Kelbo # nome\n\nM=\"riga1\nriga2\"\nexport HOST=localhost\n";
        let out = apply(
            text,
            &[
                json!({ "op": "set", "key": "APP", "value": "con spazi" }),
                json!({ "op": "delete", "key": "M" }),
                json!({ "op": "set", "key": "HOST", "value": "db.local" }),
                json!({ "op": "rename", "key": "HOST", "to": "DB_HOST" }),
                json!({ "op": "set", "key": "NUOVA", "value": "x" }),
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            "# app\nAPP=\"con spazi\" # nome\n\nexport DB_HOST=db.local\n\nNUOVA=x\n"
        );
        let err = |c: Value| apply(text, &[c]).unwrap_err().key;
        assert_eq!(
            err(json!({ "op": "rename", "key": "APP", "to": "HOST" })),
            "key_exists"
        );
        assert_eq!(err(json!({ "op": "delete", "key": "NO" })), "key_missing");
        assert_eq!(
            err(json!({ "op": "set", "key": "1X", "value": "" })),
            "key_invalid"
        );
        assert_eq!(err(json!({ "op": "boh", "key": "APP" })), "change_invalid");
        assert_eq!(err(json!(null)), "change_invalid");
        assert_eq!(
            err(json!({ "op": "set", "key": "APP", "value": 3 })),
            "value_invalid"
        );
        // valori particolari tornano uguali dopo la scrittura
        for value in ["a b", "x\"y", "riga\nnuova", "#hash", "back\\slash", ""] {
            let out = apply(
                "K=1\n",
                &[json!({ "op": "set", "key": "K", "value": value })],
            )
            .unwrap();
            assert_eq!(parse(&out).entries[0].value, value);
        }
    }

    #[test]
    fn virgolette_singole_e_commenti() {
        assert_eq!(
            apply(
                "A='x' # c\n",
                &[json!({ "op": "set", "key": "A", "value": "y z" })]
            )
            .unwrap(),
            "A='y z' # c\n"
        );
        // con un apice dentro, le virgolette doppie
        assert_eq!(
            apply(
                "A='x'\n",
                &[json!({ "op": "set", "key": "A", "value": "l'a" })]
            )
            .unwrap(),
            "A=\"l'a\"\n"
        );
        assert_eq!(values("A=1 #a #b\n"), vec![("A".into(), "1".into())]);
        assert_eq!(parse("A=1 #a #b\n").entries[0].comment, "#a #b");
        assert_eq!(apply("", &[]).unwrap(), "");
        // valore non chiuso: fino alla fine del file
        assert_eq!(values("A=\"x\nB=2\n"), vec![("A".into(), "x\nB=2".into())]);
        // indentazione conservata, \r\n letto
        assert_eq!(
            apply(
                "  A=1\r\nB=2\r\n",
                &[json!({ "op": "set", "key": "A", "value": "3" })]
            )
            .unwrap(),
            "  A=3\nB=2\n"
        );
    }
}
