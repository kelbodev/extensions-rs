//! SQLite: classificazione delle istruzioni e riconoscimento di quelle di schema (`sql.js`). Solo
//! le letture riconosciute partono senza conferma. PRAGMA è una lettura solo se interroga (senza
//! "=") uno dei pragma che non cambiano nulla.

use kelbo_ext::js;
use kelbo_ext_db_client::sqltext::{Options, SqlText};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const READ_START: &[&str] = &["SELECT", "WITH", "EXPLAIN", "VALUES", "PRAGMA"];
const BODY_WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "REPLACE", "CREATE", "ALTER", "DROP", "ATTACH", "DETACH",
    "VACUUM", "REINDEX",
];
const READ_PRAGMAS: &[&str] = &[
    "TABLE_INFO",
    "TABLE_XINFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "INDEX_XINFO",
    "FOREIGN_KEY_LIST",
    "FOREIGN_KEY_CHECK",
    "DATABASE_LIST",
    "COMPILE_OPTIONS",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
    "COLLATION_LIST",
    "FUNCTION_LIST",
    "MODULE_LIST",
    "PRAGMA_LIST",
    "PAGE_COUNT",
    "PAGE_SIZE",
    "FREELIST_COUNT",
    "SCHEMA_VERSION",
    "USER_VERSION",
    "APPLICATION_ID",
    "ENCODING",
    "JOURNAL_MODE",
    "FOREIGN_KEYS",
    "DATA_VERSION",
];
const WRITE_FUNCTIONS: &[&str] = &[
    "LOAD_EXTENSION",
    "WRITEFILE",
    "READFILE",
    "EDIT",
    "FTS3_TOKENIZER",
];

const IDENT: &str = r#"("(?:[^"]|"")+"|`(?:[^`]|``)+`|\[[^\]]+\]|[A-Za-z0-9_$]+)"#;

/// SQLite accetta anche `…` e […] come identificatori, per compatibilità
pub static TEXT: LazyLock<SqlText> = LazyLock::new(|| {
    SqlText::new(Options {
        identifiers: vec![('"', '"'), ('`', '`'), ('[', ']')],
        ..Default::default()
    })
});

fn re(s: &str) -> Regex {
    Regex::new(s).expect("regex")
}

fn qualified() -> String {
    format!(r"{IDENT}(?:\s*\.\s*{IDENT})?")
}

fn unquote(id: &str) -> String {
    if id.starts_with('"') || id.starts_with('`') {
        let q = &id[..1];
        let inner = &id[1..id.len() - 1];
        inner.replace(&format!("{q}{q}"), q)
    } else if let Some(rest) = id.strip_prefix('[') {
        rest[..rest.len() - 1].to_string()
    } else {
        id.to_string()
    }
}

fn last_part(a: Option<&str>, b: Option<&str>) -> String {
    unquote(b.filter(|b| !b.is_empty()).or(a).unwrap_or(""))
}

fn slug_of(v: &str) -> String {
    static NON: LazyLock<Regex> = LazyLock::new(|| re("[^a-z0-9]+"));
    let lower = v.to_lowercase();
    NON.replace_all(&lower, "_").trim_matches('_').to_string()
}

pub fn classify(sql: Option<&Value>) -> Value {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    static WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Z_][A-Z0-9_$]*"));
    static PRAGMA: LazyLock<Regex> =
        LazyLock::new(|| re(r"^PRAGMA\s+(?:[A-Z_][A-Z0-9_]*\s*\.\s*)?([A-Z_][A-Z0-9_]*)"));
    static CALLS: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_]*)\s*\("));
    static ALL_WORDS: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_]*)(?-u:\b)(\s*\()?"));
    let Some(Value::String(sql)) = sql else {
        return json!({ "kind": "invalid", "reason": "missing" });
    };
    let masked_all = TEXT.mask(sql);
    let trimmed = js::trim(&masked_all);
    let masked = SEMI.replace(trimmed, "");
    if masked.is_empty() {
        return json!({ "kind": "empty", "reason": "empty" });
    }
    if masked.contains(';') {
        return json!({ "kind": "invalid", "reason": "single_statement" });
    }
    let upper = masked.to_uppercase();
    let verb = WORDS.find(&upper).map_or("", |m| m.as_str()).to_string();
    let write = |reason: Option<&str>, word: Option<String>| {
        let mut o = json!({ "kind": "write", "verb": verb });
        if let Some(r) = reason {
            o["reason"] = json!(r);
        }
        if let Some(w) = word {
            o["word"] = json!(w);
        }
        o
    };
    if !READ_START.contains(&verb.as_str()) {
        return write(None, None);
    }
    if verb == "PRAGMA" {
        let name = PRAGMA
            .captures(&upper)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str());
        let read = name.is_some_and(|n| READ_PRAGMAS.contains(&n))
            && !upper.contains('=')
            && !(name == Some("JOURNAL_MODE") && upper.contains('('));
        return if read {
            json!({ "kind": "read", "verb": verb })
        } else {
            write(None, None)
        };
    }
    if let Some(f) = CALLS
        .captures_iter(&upper)
        .map(|c| c[1].to_string())
        .find(|w| WRITE_FUNCTIONS.contains(&w.as_str()))
    {
        return write(Some("write_function"), Some(f.to_lowercase()));
    }
    if verb == "EXPLAIN" {
        return json!({ "kind": "read", "verb": verb }); // EXPLAIN in SQLite non esegue l'istruzione
    }
    if let Some(w) = ALL_WORDS
        .captures_iter(&upper)
        .filter(|c| c.get(2).is_none())
        .map(|c| c[1].to_string())
        .find(|w| BODY_WRITES.contains(&w.as_str()))
    {
        return write(Some("write_word"), Some(w));
    }
    json!({ "kind": "read", "verb": verb })
}

pub fn schema_change(sql: &str) -> Value {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| re(r"/\*[\s\S]*?\*/"));
    static LINE: LazyLock<Regex> = LazyLock::new(|| re(r"--[^\n]*"));
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let q = qualified();
        vec![
            re(&format!(
                r"(?i)^CREATE\s+(?:TEMP(?:ORARY)?\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?{q}"
            )),
            re(&format!(r"(?i)^DROP\s+TABLE\s+(?:IF\s+EXISTS\s+)?{q}")),
            re(&format!(
                r"(?i)^CREATE\s+(?:UNIQUE\s+)?INDEX\s+(?:IF\s+NOT\s+EXISTS\s+)?{q}\s+ON\s+{IDENT}"
            )),
            re(&format!(r"(?i)^DROP\s+INDEX\s+(?:IF\s+EXISTS\s+)?{q}")),
            re(&format!(r"(?i)^ALTER\s+TABLE\s+{q}\s+([\s\S]*)$")),
        ]
    });
    static CLAUSES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        vec![
            re(&format!(r"(?i)^RENAME\s+(?:COLUMN\s+)?{IDENT}\s+TO")),
            re(r"(?i)^RENAME\s+TO\s+"),
            re(&format!(r"(?i)^ADD\s+(?:COLUMN\s+)?{IDENT}")),
            re(&format!(r"(?i)^DROP\s+(?:COLUMN\s+)?{IDENT}")),
        ]
    });
    let a = BLOCK.replace_all(sql, " ");
    let b = LINE.replace_all(&a, " ");
    let clean = SEMI.replace(js::trim(&b), "").to_string();
    let g = |c: &regex::Captures, i: usize| c.get(i).map(|m| m.as_str().to_string());
    let part = |c: &regex::Captures, i: usize| {
        last_part(
            c.get(i).map(|m| m.as_str()),
            c.get(i + 1).map(|m| m.as_str()),
        )
    };
    if let Some(m) = RULES[0].captures(&clean) {
        return json!({ "table": part(&m, 1), "operation": "create" });
    }
    if let Some(m) = RULES[1].captures(&clean) {
        return json!({ "table": part(&m, 1), "operation": "drop" });
    }
    if let Some(m) = RULES[2].captures(&clean) {
        let table = unquote(&g(&m, 3).unwrap_or_default());
        return json!({ "table": table, "operation": format!("add_index_{}", slug_of(&part(&m, 1))) });
    }
    if let Some(m) = RULES[3].captures(&clean) {
        return json!({ "table": "schema", "operation": format!("drop_index_{}", slug_of(&part(&m, 1))) });
    }
    let Some(m) = RULES[4].captures(&clean) else {
        return Value::Null;
    };
    let table = part(&m, 1);
    let rest = g(&m, 3).unwrap_or_default();
    let clause = js::trim(&rest);
    let op = |i: usize, x: &regex::Captures| match i {
        0 => format!("rename_{}", slug_of(&unquote(&x[1]))),
        1 => "rename".to_string(),
        2 => format!("add_{}", slug_of(&unquote(&x[1]))),
        _ => format!("drop_{}", slug_of(&unquote(&x[1]))),
    };
    for (i, r) in CLAUSES.iter().enumerate() {
        if let Some(x) = r.captures(clause) {
            return json!({ "table": table, "operation": op(i, &x) });
        }
    }
    json!({ "table": table, "operation": "alter" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(s: &str) -> String {
        classify(Some(&json!(s)))["kind"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn classificazione_sqlite() {
        for s in [
            "SELECT 1",
            "PRAGMA table_info(t)",
            "PRAGMA main.index_list(\"t\")",
            "EXPLAIN QUERY PLAN SELECT * FROM t",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "VALUES (1)",
        ] {
            assert_eq!(kind(s), "read", "{s}");
        }
        for s in [
            "PRAGMA journal_mode = WAL",
            "PRAGMA foreign_keys = OFF",
            "PRAGMA optimize",
            "ATTACH 'x.db' AS x",
            "VACUUM",
            "INSERT INTO t DEFAULT VALUES",
            "REPLACE INTO t VALUES (1)",
            "WITH a AS (SELECT 1) DELETE FROM t",
        ] {
            assert_eq!(kind(s), "write", "{s}");
        }
        assert_eq!(
            classify(Some(&json!("SELECT load_extension('x')"))),
            json!({ "kind": "write", "verb": "SELECT", "reason": "write_function", "word": "load_extension" })
        );
        assert_eq!(
            classify(Some(&json!("SELECT replace(a, 'x', 'y'), 1 FROM t"))),
            json!({ "kind": "read", "verb": "SELECT" })
        );
        assert_eq!(
            classify(None),
            json!({ "kind": "invalid", "reason": "missing" })
        );
        assert_eq!(
            classify(Some(&json!(" ; "))),
            json!({ "kind": "empty", "reason": "empty" })
        );
        assert_eq!(
            classify(Some(&json!("SELECT 1; SELECT 2"))),
            json!({ "kind": "invalid", "reason": "single_statement" })
        );
    }

    #[test]
    fn istruzioni_di_schema() {
        let c = |s: &str| schema_change(s);
        assert_eq!(
            c("CREATE TABLE IF NOT EXISTS main.\"Ordini\" (id)"),
            json!({ "table": "Ordini", "operation": "create" })
        );
        assert_eq!(
            c("drop table [x y]"),
            json!({ "table": "x y", "operation": "drop" })
        );
        assert_eq!(
            c("CREATE UNIQUE INDEX ix_a ON t (a)"),
            json!({ "table": "t", "operation": "add_index_ix_a" })
        );
        assert_eq!(
            c("DROP INDEX main.ix_a;"),
            json!({ "table": "schema", "operation": "drop_index_ix_a" })
        );
        assert_eq!(
            c("ALTER TABLE t RENAME COLUMN a TO b"),
            json!({ "table": "t", "operation": "rename_a" })
        );
        assert_eq!(
            c("ALTER TABLE t RENAME TO u"),
            json!({ "table": "t", "operation": "rename" })
        );
        assert_eq!(
            c("/* x */ ALTER TABLE `t` ADD COLUMN \"Nuova Col\" TEXT -- c"),
            json!({ "table": "t", "operation": "add_nuova_col" })
        );
        assert_eq!(
            c("ALTER TABLE t DROP c"),
            json!({ "table": "t", "operation": "drop_c" })
        );
        assert_eq!(c("SELECT 1"), Value::Null);
    }
}
