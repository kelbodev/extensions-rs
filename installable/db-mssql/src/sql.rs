//! SQL Server (T-SQL): classificazione delle istruzioni e riconoscimento delle istruzioni di
//! schema (`sql.js`). Solo le letture riconosciute partono senza conferma. GO non è T-SQL (è il
//! separatore dei batch degli strumenti): rifiutato con un messaggio chiaro.

use kelbo_ext::js;
use kelbo_ext_db_client::sqltext::{Options, SqlText};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const READ_START: &[&str] = &["SELECT", "WITH"];
const BODY_WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "CREATE", "ALTER", "DROP", "TRUNCATE", "GRANT",
    "REVOKE", "DENY", "EXEC", "EXECUTE", "BULK",
];
/// funzioni che leggono o scrivono fuori dal database
const WRITE_FUNCTIONS: &[&str] = &["OPENROWSET", "OPENQUERY", "OPENDATASOURCE", "NEXT"];

const IDENT: &str = r#"(\[(?:[^\]]|\]\])+\]|"(?:[^"]|"")+"|[A-Za-z0-9_@#$]+)"#;

/// Stringhe '…' (anche N'…'), identificatori "…" e […]
pub static TEXT: LazyLock<SqlText> = LazyLock::new(|| {
    SqlText::new(Options {
        identifiers: vec![('"', '"'), ('[', ']')],
        ..Default::default()
    })
});

fn re(s: &str) -> Regex {
    Regex::new(s).expect("regex")
}

fn qualified() -> String {
    format!(r"{IDENT}(?:\s*\.\s*{IDENT}){{0,2}}")
}

fn unquote(id: &str) -> String {
    if let Some(rest) = id.strip_prefix('[') {
        rest[..rest.len() - 1].replace("]]", "]")
    } else if let Some(rest) = id.strip_prefix('"') {
        rest[..rest.len() - 1].replace("\"\"", "\"")
    } else {
        id.to_string()
    }
}

fn slug_of(v: &str) -> String {
    static NON: LazyLock<Regex> = LazyLock::new(|| re("[^a-z0-9]+"));
    let lower = v.to_lowercase();
    NON.replace_all(&lower, "_").trim_matches('_').to_string()
}

/// Ultima parte di un nome qualificato (database.schema.tabella)
fn last_name(text: &str) -> String {
    static ID: LazyLock<Regex> = LazyLock::new(|| re(IDENT));
    unquote(ID.find_iter(text).last().map_or("", |m| m.as_str()))
}

pub fn classify(sql: Option<&Value>) -> Value {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    static GO: LazyLock<Regex> = LazyLock::new(|| re(r"(?im)^\s*GO\s*$"));
    static WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Z_@#][A-Z0-9_@#$]*"));
    static CALLS: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_]*)\s*\("));
    static NEXT_VALUE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?-u:\b)NEXT\s+VALUE\s+FOR(?-u:\b)"));
    // suggerimenti di lock: una lettura che blocca righe
    static LOCK: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?-u:\b)WITH\s*\(\s*[^)]*(?-u:\b)(UPDLOCK|XLOCK|HOLDLOCK|TABLOCKX|PAGLOCK|ROWLOCK|SERIALIZABLE)(?-u:\b)",
        )
    });
    static ALL_WORDS: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_]*)(?-u:\b)(\s*\()?"));
    let Some(Value::String(sql)) = sql else {
        return json!({ "kind": "invalid", "reason": "missing" });
    };
    let masked_all = TEXT.mask(sql);
    let masked = SEMI.replace(js::trim(&masked_all), "").to_string();
    if masked.is_empty() {
        return json!({ "kind": "empty", "reason": "empty" });
    }
    if GO.is_match(&masked) {
        return json!({ "kind": "invalid", "verb": "GO", "reason": "go_unsupported" });
    }
    if masked.contains(';') {
        return json!({ "kind": "invalid", "reason": "single_statement" });
    }
    let upper = masked.to_uppercase();
    let words: Vec<&str> = WORDS.find_iter(&upper).map(|m| m.as_str()).collect();
    let verb = words.first().copied().unwrap_or("").to_string();
    let write = |reason: Option<&str>, word: Option<&str>| {
        let mut o = json!({ "kind": "write", "verb": verb });
        if let Some(r) = reason {
            o["reason"] = json!(r);
        }
        if let Some(w) = word {
            o["word"] = json!(w);
        }
        o
    };
    if verb == "USE" {
        return json!({ "kind": "invalid", "verb": verb, "reason": "use_unsupported" });
    }
    if !READ_START.contains(&verb.as_str()) {
        return write(None, None);
    }
    if let Some(f) = CALLS
        .captures_iter(&upper)
        .map(|c| c[1].to_string())
        .find(|w| WRITE_FUNCTIONS.contains(&w.as_str()))
    {
        return write(Some("write_function"), Some(&f));
    }
    if NEXT_VALUE.is_match(&upper) {
        return write(Some("write_function"), Some("NEXT VALUE FOR"));
    }
    if words.contains(&"INTO") {
        return write(Some("into"), None); // SELECT … INTO crea una tabella
    }
    if LOCK.is_match(&upper) {
        return write(Some("row_lock"), None);
    }
    if let Some(w) = ALL_WORDS
        .captures_iter(&upper)
        .filter(|c| c.get(2).is_none())
        .map(|c| c[1].to_string())
        .find(|w| BODY_WRITES.contains(&w.as_str()))
    {
        return write(Some("write_word"), Some(&w));
    }
    json!({ "kind": "read", "verb": verb })
}

/// `{ table, operation }` per le istruzioni di schema; null se non riconosciuta
pub fn schema_change(sql: Option<&Value>) -> Value {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| re(r"/\*[\s\S]*?\*/"));
    static LINE: LazyLock<Regex> = LazyLock::new(|| re(r"--[^\n]*"));
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let q = qualified();
        vec![
            re(&format!(r"(?i)^CREATE\s+TABLE\s+({q})")),
            re(&format!(r"(?i)^DROP\s+TABLE\s+(?:IF\s+EXISTS\s+)?({q})")),
            re(&format!(
                r"(?i)^CREATE\s+(?:UNIQUE\s+)?(?:(?:NON)?CLUSTERED\s+)?INDEX\s+{IDENT}\s+ON\s+({q})"
            )),
            re(&format!(
                r"(?i)^DROP\s+INDEX\s+(?:IF\s+EXISTS\s+)?{IDENT}\s+ON\s+({q})"
            )),
            re(
                r"(?i)^EXEC(?:UTE)?\s+sp_rename\s+N?'([^']+)'\s*,\s*N?'([^']+)'(?:\s*,\s*N?'COLUMN')?",
            ),
            re(&format!(r"(?i)^ALTER\s+TABLE\s+({q})\s+([\s\S]*)$")),
        ]
    });
    static COLUMN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)'COLUMN'"));
    static CLAUSES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            format!(r"^ADD\s+CONSTRAINT\s+{IDENT}\s+FOREIGN\s+KEY"),
            format!(r"^ADD\s+(?:CONSTRAINT\s+{IDENT}\s+)?PRIMARY\s+KEY"),
            format!(r"^ADD\s+CONSTRAINT\s+{IDENT}\s+(?:UNIQUE|DEFAULT)"),
            format!(r"^ADD\s+{IDENT}"),
            format!(r"^DROP\s+CONSTRAINT\s+(?:IF\s+EXISTS\s+)?{IDENT}"),
            format!(r"^DROP\s+COLUMN\s+(?:IF\s+EXISTS\s+)?{IDENT}"),
            format!(r"^ALTER\s+COLUMN\s+{IDENT}"),
        ]
        .iter()
        .map(|s| re(&format!("(?i){s}")))
        .collect()
    });
    let Some(Value::String(sql)) = sql else {
        return Value::Null;
    };
    let a = BLOCK.replace_all(sql, " ");
    let b = LINE.replace_all(&a, " ");
    let clean = SEMI.replace(js::trim(&b), "").to_string();
    if let Some(m) = RULES[0].captures(&clean) {
        return json!({ "table": last_name(&m[1]), "operation": "create" });
    }
    if let Some(m) = RULES[1].captures(&clean) {
        return json!({ "table": last_name(&m[1]), "operation": "drop" });
    }
    if let Some(m) = RULES[2].captures(&clean) {
        return json!({ "table": last_name(&m[2]), "operation": format!("add_index_{}", slug_of(&unquote(&m[1]))) });
    }
    if let Some(m) = RULES[3].captures(&clean) {
        return json!({ "table": last_name(&m[2]), "operation": format!("drop_index_{}", slug_of(&unquote(&m[1]))) });
    }
    if let Some(m) = RULES[4].captures(&clean) {
        let mut parts: Vec<&str> = m[1].split('.').collect();
        if COLUMN.is_match(&clean) {
            let last = parts.pop().unwrap_or("");
            let table = parts
                .last()
                .copied()
                .filter(|t| !t.is_empty())
                .unwrap_or("schema");
            return json!({ "table": table, "operation": format!("rename_{}", slug_of(last)) });
        }
        return json!({ "table": parts.pop().unwrap_or(""), "operation": "rename" });
    }
    let Some(m) = RULES[5].captures(&clean) else {
        return Value::Null;
    };
    let table = last_name(&m[1]);
    let rest = m.get(m.len() - 1).map_or("", |x| x.as_str());
    let clause = js::trim(rest);
    let un = |x: &regex::Captures| slug_of(&unquote(x.get(1).map_or("", |m| m.as_str())));
    for (i, r) in CLAUSES.iter().enumerate() {
        if let Some(x) = r.captures(clause) {
            let op = match i {
                0 => format!("add_fk_{}", un(&x)),
                1 => "add_primary_key".into(),
                2 => format!("add_constraint_{}", un(&x)),
                3 => format!("add_{}", un(&x)),
                4 => format!("drop_constraint_{}", un(&x)),
                5 => format!("drop_{}", un(&x)),
                _ => format!("modify_{}", un(&x)),
            };
            return json!({ "table": table, "operation": op });
        }
    }
    json!({ "table": table, "operation": "alter" })
}

/// Conteggio: anche senza il suo ORDER BY finale (in SQL Server una sottoquery non può averlo
/// senza TOP/OFFSET)
pub fn count_query(sql: &str) -> Option<Value> {
    static ORDER: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)ORDER\s+BY(?-u:\b)"));
    let mut c = TEXT.count_query(sql)?;
    let full = c["sql"].as_str().unwrap_or("").to_string();
    let head = "SELECT COUNT(*) FROM (\n";
    let Some(end) = full.rfind("\n)") else {
        return Some(c);
    };
    let inner = &full[head.len()..end];
    let blank = TEXT.blank(inner);
    // l'ultimo ORDER BY
    let Some(m) = ORDER.find_iter(&blank).last() else {
        return Some(c);
    };
    let after = &blank[m.start()..];
    if after.contains(['(', ')']) {
        return Some(c);
    }
    let before = &blank[..m.start()];
    if before.matches('(').count() != before.matches(')').count() {
        return Some(c);
    }
    // stessa posizione in caratteri nel testo originale (blank ha la stessa lunghezza)
    let chars = before.chars().count();
    let kept: String = inner.chars().take(chars).collect();
    c["sql"] = json!(format!(
        "SELECT COUNT(*) FROM (\n{}\n) AS kelbo_count",
        kept.trim_end_matches(js_space)
    ));
    Some(c)
}

fn js_space(c: char) -> bool {
    js::trim(&c.to_string()).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Value {
        classify(Some(&json!(s)))
    }
    fn kind(s: &str) -> String {
        c(s)["kind"].as_str().unwrap().to_string()
    }
    fn sc(s: &str) -> Value {
        schema_change(Some(&json!(s)))
    }

    // tests/unit.test.js della versione JavaScript
    #[test]
    fn classificazione_mssql() {
        for s in [
            "SELECT 1",
            "SELECT TOP (10) * FROM [dbo].[t]",
            "WITH a AS (SELECT 1 AS x) SELECT * FROM a",
            "select 'drop table x' as t",
            "SELECT [update] FROM t",
            "SELECT * FROM t WITH (NOLOCK)",
            "SELECT N'it''s ; delete'",
        ] {
            assert_eq!(kind(s), "read", "{s}");
        }
        for s in [
            "INSERT INTO t VALUES (1)",
            "EXEC sp_who",
            "BEGIN TRAN",
            "unknown",
        ] {
            assert_eq!(kind(s), "write", "{s}");
        }
        assert_eq!(c("SELECT * INTO nuova FROM t")["reason"], "into");
        assert_eq!(c("SELECT * FROM t WITH (UPDLOCK)")["reason"], "row_lock");
        assert_eq!(
            c("SELECT * FROM OPENROWSET('x', 'y', 'z')"),
            json!({ "kind": "write", "verb": "SELECT", "reason": "write_function", "word": "OPENROWSET" })
        );
        assert_eq!(c("SELECT NEXT VALUE FOR s")["word"], "NEXT VALUE FOR");
        assert_eq!(c("SELECT 1\nGO")["reason"], "go_unsupported");
        assert_eq!(c("USE master")["reason"], "use_unsupported");
        assert_eq!(c("SELECT 1; SELECT 2")["reason"], "single_statement");
        assert_eq!(c("  ")["kind"], "empty");
    }

    #[test]
    fn istruzioni_di_schema() {
        assert_eq!(
            sc("ALTER TABLE [dbo].[ordini] ADD [note] NVARCHAR(100) NULL"),
            json!({ "table": "ordini", "operation": "add_note" })
        );
        assert_eq!(
            sc("CREATE UNIQUE NONCLUSTERED INDEX [IX Email] ON dbo.clienti (email)"),
            json!({ "table": "clienti", "operation": "add_index_ix_email" })
        );
        assert_eq!(
            sc("EXEC sp_rename N'dbo.t.a', N'b', N'COLUMN'"),
            json!({ "table": "t", "operation": "rename_a" })
        );
        assert_eq!(
            sc("EXEC sp_rename 'dbo.t', 'u'"),
            json!({ "table": "t", "operation": "rename" })
        );
        assert_eq!(
            sc("ALTER TABLE t ADD CONSTRAINT DF_t_a DEFAULT 1 FOR a"),
            json!({ "table": "t", "operation": "add_constraint_df_t_a" })
        );
        assert_eq!(sc("SELECT 1"), Value::Null);
    }

    #[test]
    fn conteggio_senza_order_by() {
        let q = count_query("SELECT * FROM t ORDER BY a").unwrap();
        assert_eq!(
            q["sql"],
            "SELECT COUNT(*) FROM (\nSELECT * FROM t\n) AS kelbo_count"
        );
        let q =
            count_query("SELECT * FROM t ORDER BY a OFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY").unwrap();
        assert_eq!(
            q["sql"],
            "SELECT COUNT(*) FROM (\nSELECT * FROM t\n) AS kelbo_count"
        );
        assert!(count_query("DELETE FROM t").is_none());
    }
}
