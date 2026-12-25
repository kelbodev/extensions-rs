//! Classificazione delle istruzioni SQL (MySQL) prima di eseguirle (`sql.js`). Solo le letture
//! riconosciute possono partire senza conferma: tutto il resto, istruzioni sconosciute
//! comprese, è trattato come scrittura.

use kelbo_ext::js;
use kelbo_ext_db_client::sqltext::{Options, SqlText};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const READ_START: [&str; 9] = [
    "SELECT", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "WITH", "TABLE", "VALUES", "HELP",
];
const WRITE_WORDS: [&str; 29] = [
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "RENAME",
    "GRANT",
    "REVOKE",
    "LOAD",
    "CALL",
    "DO",
    "HANDLER",
    "IMPORT",
    "INSTALL",
    "UNINSTALL",
    "LOCK",
    "UNLOCK",
    "SET",
    "KILL",
    "SHUTDOWN",
    "FLUSH",
    "RESET",
    "PURGE",
    "OPTIMIZE",
    "REPAIR",
    "ANALYZE",
];
const NOT_IN_READS: [&str; 9] = [
    "SET", "DO", "ANALYZE", "LOCK", "RESET", "LOAD", "CALL", "HANDLER", "KILL",
];

/// Regole lessicali di MySQL: stringhe '…' e "…" con escape \, identificatori `…`, commenti
/// # e -- , commenti eseguibili /*! … */
pub static TEXT: LazyLock<SqlText> = LazyLock::new(|| {
    SqlText::new(Options {
        strings: vec!['\'', '"'],
        identifiers: vec![('`', '`')],
        backslash: true,
        hash_comments: true,
        exec_comments: true,
        ..Options::default()
    })
});

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap()
}

/// `s.replace(/;\s*$/, '')`
fn strip_semicolon(s: &str) -> String {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    SEMI.replacen(s, 1, "").into_owned()
}

/// `{ kind: 'read' | 'write' | 'empty' | 'invalid', verb, reason?, word? }`
pub fn classify(sql: Option<&Value>) -> Value {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Z_][A-Z0-9_$]*"));
    static LOCKS: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)(?-u:\b)FOR\s+(UPDATE|SHARE)(?-u:\b)|(?-u:\b)LOCK\s+IN\s+SHARE\s+MODE(?-u:\b)")
    });
    static CALLS: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_$]*)(?-u:\b)(\s*\()?"));
    let Some(Value::String(sql)) = sql else {
        return json!({ "kind": "invalid", "reason": "missing" });
    };
    let masked = strip_semicolon(js::trim(&TEXT.mask(sql)));
    if masked.is_empty() {
        return json!({ "kind": "empty", "reason": "empty" });
    }
    if masked.contains(';') {
        return json!({ "kind": "invalid", "reason": "single_statement" });
    }
    let upper = masked.to_uppercase();
    let words: Vec<&str> = WORDS.find_iter(&upper).map(|m| m.as_str()).collect();
    let verb = words.first().copied().unwrap_or("");
    let has = |w: &str| words.contains(&w);
    let write = |reason: Option<&str>, word: Option<&str>| {
        let mut out = json!({ "kind": "write", "verb": verb });
        if let Some(r) = reason {
            out["reason"] = r.into();
        }
        if let Some(w) = word {
            out["word"] = w.into();
        }
        out
    };
    let read = || json!({ "kind": "read", "verb": verb });
    if verb == "USE" {
        return json!({ "kind": "invalid", "verb": verb, "reason": "use_unsupported" });
    }
    if !READ_START.contains(&verb) {
        return write(None, None);
    }
    if verb == "SHOW" || verb == "HELP" {
        return read();
    }
    if verb == "EXPLAIN" || verb == "DESCRIBE" || verb == "DESC" {
        if !has("ANALYZE") {
            return read();
        }
        return if WRITE_WORDS.iter().any(|w| *w != "ANALYZE" && has(w)) {
            write(Some("explain_analyze_write"), None)
        } else {
            read()
        };
    }
    if has("INTO") {
        return write(Some("into"), None);
    }
    if LOCKS.is_match(&masked) {
        return write(Some("row_lock"), None);
    }
    let word = CALLS
        .captures_iter(&upper)
        .filter(|c| c.get(2).is_none())
        .map(|c| c.get(1).unwrap().as_str())
        .find(|w| WRITE_WORDS.contains(w) && !NOT_IN_READS.contains(w));
    if let Some(w) = word {
        return write(Some("write_word"), Some(w));
    }
    read()
}

/// Testo senza commenti (le stringhe restano: servono i nomi tra backtick)
fn strip_comments(sql: &str) -> String {
    static LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(--\s|#)[^\n]*"));
    // /\/\*(?!!)[\s\S]*?\*\//g: i commenti /* … */ che non sono /*! … */
    let s: Vec<char> = sql.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        if s[i] == '/'
            && s.get(i + 1) == Some(&'*')
            && s.get(i + 2) != Some(&'!')
            && let Some(k) =
                (i + 2..s.len().saturating_sub(1)).find(|&k| s[k] == '*' && s[k + 1] == '/')
        {
            out.push(' ');
            i = k + 2;
            continue;
        }
        out.push(s[i]);
        i += 1;
    }
    let out = LINE.replace_all(&out, " ");
    strip_semicolon(js::trim(&out))
}

const IDENT: &str = r"(`(?:[^`]|``)+`|[A-Za-z0-9_$]+)";

fn qualified() -> String {
    format!(r"{IDENT}(?:\s*\.\s*{IDENT})?")
}

fn unquote(id: &str) -> String {
    if id.starts_with('`') {
        let inner: Vec<char> = id.chars().collect();
        let inner: String = inner[1..inner.len().saturating_sub(1)].iter().collect();
        inner.replace("``", "`")
    } else {
        id.to_string()
    }
}

/// `db.tabella` → tabella
fn last_part(a: Option<regex::Match>, b: Option<regex::Match>) -> String {
    unquote(b.or(a).map_or("", |m| m.as_str()))
}

fn slug_of(v: &str) -> String {
    static NON: LazyLock<Regex> = LazyLock::new(|| re("[^a-z0-9]+"));
    let lower = v.to_lowercase();
    let s = NON.replace_all(&lower, "_");
    s.trim_matches('_').to_string()
}

/// Virgole al primo livello (fuori da parentesi e stringhe)
fn top_level_commas(text: &str) -> usize {
    let s: Vec<char> = text.chars().collect();
    let (mut depth, mut n, mut q, mut i) = (0i64, 0, None, 0);
    while i < s.len() {
        let c = s[i];
        if let Some(qc) = q {
            if c == qc {
                q = None;
            } else if c == '\\' {
                i += 1;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' | '`' => q = Some(c),
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => n += 1,
            _ => {}
        }
        i += 1;
    }
    n
}

/// `{ table, operation }` di un'istruzione di schema, o null
pub fn schema_change(sql: Option<&Value>) -> Value {
    type Rule = (Regex, fn(&regex::Captures) -> String);
    static HEAD: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let q = qualified();
        vec![
            re(&format!(
                r"(?i)^CREATE\s+(?:TEMPORARY\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?{q}"
            )),
            re(&format!(
                r"(?i)^DROP\s+(?:TEMPORARY\s+)?TABLE\s+(?:IF\s+EXISTS\s+)?{q}"
            )),
            re(&format!(r"(?i)^RENAME\s+TABLE\s+{q}")),
            re(&format!(
                r"(?i)^CREATE\s+(?:UNIQUE\s+|FULLTEXT\s+|SPATIAL\s+)?INDEX\s+{IDENT}\s+ON\s+{q}"
            )),
            re(&format!(r"(?i)^DROP\s+INDEX\s+{IDENT}\s+ON\s+{q}")),
            re(&format!(
                r"(?i)^ALTER\s+(?:ONLINE\s+|IGNORE\s+)?TABLE\s+{q}\s+([\s\S]*)$"
            )),
        ]
    });
    static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
        let q = qualified();
        vec![
            (
                re(&format!(
                    r"(?i)^ADD\s+(?:CONSTRAINT\s+{IDENT}\s+)?FOREIGN\s+KEY"
                )),
                |x| match x.get(1) {
                    Some(m) => format!("add_fk_{}", slug_of(&unquote(m.as_str()))),
                    None => "add_fk".into(),
                },
            ),
            (
                re(&format!(
                    r"(?i)^ADD\s+(?:CONSTRAINT\s+{IDENT}\s+)?PRIMARY\s+KEY"
                )),
                |_| "add_primary_key".into(),
            ),
            (
                re(&format!(
                    r"(?i)^ADD\s+(?:CONSTRAINT\s+{IDENT}\s+)?(?:UNIQUE\s+)?(?:INDEX|KEY)\s+{IDENT}"
                )),
                |x| format!("add_index_{}", slug_of(&unquote(&x[2]))),
            ),
            (
                re(r"(?i)^ADD\s+(?:UNIQUE|INDEX|KEY|FULLTEXT|SPATIAL)(?-u:\b)"),
                |_| "add_index".into(),
            ),
            (re(&format!(r"(?i)^ADD\s+(?:COLUMN\s+)?{IDENT}")), |x| {
                format!("add_{}", slug_of(&unquote(&x[1])))
            }),
            (re(&format!(r"(?i)^DROP\s+FOREIGN\s+KEY\s+{IDENT}")), |x| {
                format!("drop_fk_{}", slug_of(&unquote(&x[1])))
            }),
            (re(r"(?i)^DROP\s+PRIMARY\s+KEY"), |_| {
                "drop_primary_key".into()
            }),
            (re(&format!(r"(?i)^DROP\s+(?:INDEX|KEY)\s+{IDENT}")), |x| {
                format!("drop_index_{}", slug_of(&unquote(&x[1])))
            }),
            (re(&format!(r"(?i)^DROP\s+(?:COLUMN\s+)?{IDENT}")), |x| {
                format!("drop_{}", slug_of(&unquote(&x[1])))
            }),
            (re(&format!(r"(?i)^MODIFY\s+(?:COLUMN\s+)?{IDENT}")), |x| {
                format!("modify_{}", slug_of(&unquote(&x[1])))
            }),
            (
                re(&format!(r"(?i)^CHANGE\s+(?:COLUMN\s+)?{IDENT}\s+{IDENT}")),
                |x| {
                    let (a, b) = (unquote(&x[1]), unquote(&x[2]));
                    if a == b {
                        format!("modify_{}", slug_of(&a))
                    } else {
                        format!("rename_{}", slug_of(&a))
                    }
                },
            ),
            (re(&format!(r"(?i)^RENAME\s+COLUMN\s+{IDENT}")), |x| {
                format!("rename_{}", slug_of(&unquote(&x[1])))
            }),
            (re(&format!(r"(?i)^RENAME\s+(?:TO|AS)?\s*{q}")), |_| {
                "rename".into()
            }),
        ]
    });
    let Some(Value::String(sql)) = sql else {
        return Value::Null;
    };
    let text = strip_comments(sql);
    let ops = ["create", "drop", "rename"];
    for (k, op) in ops.iter().enumerate() {
        if let Some(m) = HEAD[k].captures(&text) {
            return json!({ "table": last_part(m.get(1), m.get(2)), "operation": op });
        }
    }
    if let Some(m) = HEAD[3].captures(&text) {
        return json!({ "table": last_part(m.get(2), m.get(3)), "operation": format!("add_index_{}", slug_of(&unquote(&m[1]))) });
    }
    if let Some(m) = HEAD[4].captures(&text) {
        return json!({ "table": last_part(m.get(2), m.get(3)), "operation": format!("drop_index_{}", slug_of(&unquote(&m[1]))) });
    }
    let Some(m) = HEAD[5].captures(&text) else {
        return Value::Null;
    };
    let table = last_part(m.get(1), m.get(2));
    let clause = js::trim(&m[3]).to_string();
    if top_level_commas(&clause) > 0 {
        return json!({ "table": table, "operation": "alter" });
    }
    for (pattern, op) in RULES.iter() {
        if let Some(x) = pattern.captures(&clause) {
            return json!({ "table": table, "operation": op(&x) });
        }
    }
    json!({ "table": table, "operation": "alter" })
}
