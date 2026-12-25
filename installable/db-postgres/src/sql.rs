//! PostgreSQL: classificazione delle istruzioni prima di eseguirle e riconoscimento delle
//! istruzioni di schema (`sql.js`). Solo le letture riconosciute partono senza conferma: tutto
//! il resto, istruzioni sconosciute comprese, è trattato come scrittura.

use kelbo_ext::js;
use kelbo_ext_db_client::sqltext::{Options, SqlText};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const READ_START: &[&str] = &["SELECT", "WITH", "SHOW", "EXPLAIN", "TABLE", "VALUES"];
/// parole che in una lettura indicano una scrittura (CTE che modificano dati, SELECT … INTO)
const BODY_WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "CREATE", "ALTER", "DROP", "TRUNCATE", "GRANT",
    "REVOKE", "COPY",
];
/// funzioni che cambiano qualcosa anche dentro una SELECT
const WRITE_FUNCTIONS: &[&str] = &[
    "NEXTVAL",
    "SETVAL",
    "PG_TERMINATE_BACKEND",
    "PG_CANCEL_BACKEND",
    "PG_RELOAD_CONF",
    "PG_ROTATE_LOGFILE",
    "LO_UNLINK",
    "LO_IMPORT",
    "LO_EXPORT",
    "LO_CREATE",
    "LO_FROM_BYTEA",
    "LO_PUT",
    "DBLINK_EXEC",
    "DBLINK",
    "PG_ADVISORY_LOCK",
    "PG_ADVISORY_XACT_LOCK",
    "PG_TRY_ADVISORY_LOCK",
    "PG_ADVISORY_UNLOCK_ALL",
    "PG_SWITCH_WAL",
    "SET_CONFIG",
    "PG_CREATE_RESTORE_POINT",
    "PG_PROMOTE",
    "PG_STAT_RESET",
    "PG_READ_FILE",
    "PG_READ_BINARY_FILE",
    "PG_LS_DIR",
    "PG_FILE_WRITE",
    "PG_LOGICAL_EMIT_MESSAGE",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_DROP_REPLICATION_SLOT",
    "TXID_CURRENT",
    "PG_CURRENT_XACT_ID",
];

const IDENT: &str = r#"("(?:[^"]|"")+"|[A-Za-z0-9_$]+)"#;

/// Stringhe E'…' e $tag$…$tag$ di PostgreSQL
pub static TEXT: LazyLock<SqlText> = LazyLock::new(|| {
    SqlText::new(Options {
        e_strings: true,
        dollar_quotes: true,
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
    match id.strip_prefix('"') {
        Some(rest) => rest[..rest.len() - 1].replace("\"\"", "\""),
        None => id.to_string(),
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
    static CALLS: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_$]*)\s*\("));
    static LOCK: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?-u:\b)FOR\s+(?:NO\s+KEY\s+UPDATE|UPDATE|KEY\s+SHARE|SHARE)(?-u:\b)")
    });
    static ALL_WORDS: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?-u:\b)([A-Z_][A-Z0-9_$]*)(?-u:\b)(\s*\()?"));
    let Some(Value::String(sql)) = sql else {
        return json!({ "kind": "invalid", "reason": "missing" });
    };
    let masked_all = TEXT.mask(sql);
    let masked = SEMI.replace(js::trim(&masked_all), "").to_string();
    if masked.is_empty() {
        return json!({ "kind": "empty", "reason": "empty" });
    }
    if masked.contains(';') {
        return json!({ "kind": "invalid", "reason": "single_statement" });
    }
    let upper = masked.to_uppercase();
    let words: Vec<&str> = WORDS.find_iter(&upper).map(|m| m.as_str()).collect();
    let verb = words.first().copied().unwrap_or("").to_string();
    let has = |w: &str| words.contains(&w);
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
    let read = || json!({ "kind": "read", "verb": verb });
    if !READ_START.contains(&verb.as_str()) {
        return write(None, None);
    }
    if verb == "SHOW" {
        return read();
    }
    if let Some(f) = CALLS
        .captures_iter(&upper)
        .map(|c| c[1].to_string())
        .find(|w| WRITE_FUNCTIONS.contains(&w.as_str()))
    {
        return write(Some("write_function"), Some(f.to_lowercase()));
    }
    // EXPLAIN senza ANALYZE non esegue l'istruzione; con ANALYZE la esegue
    if verb == "EXPLAIN" {
        if !has("ANALYZE") {
            return read();
        }
        return if words[1..].iter().any(|w| BODY_WRITES.contains(w)) {
            write(Some("explain_analyze_write"), None)
        } else {
            read()
        };
    }
    if has("INTO") {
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
        return write(Some("write_word"), Some(w));
    }
    read()
}

/// `{ table, operation }` per le istruzioni di schema; null se non riconosciuta
pub fn schema_change(sql: &str) -> Value {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| re(r"/\*[\s\S]*?\*/"));
    static LINE: LazyLock<Regex> = LazyLock::new(|| re(r"--\s[^\n]*"));
    static SEMI: LazyLock<Regex> = LazyLock::new(|| re(r";\s*$"));
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let q = qualified();
        vec![
            re(&format!(
                r"(?i)^CREATE\s+(?:(?:GLOBAL|LOCAL)\s+)?(?:TEMP(?:ORARY)?\s+|UNLOGGED\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?{q}"
            )),
            re(&format!(r"(?i)^DROP\s+TABLE\s+(?:IF\s+EXISTS\s+)?{q}")),
            re(&format!(
                r"(?i)^CREATE\s+(?:UNIQUE\s+)?INDEX\s+(?:CONCURRENTLY\s+)?(?:IF\s+NOT\s+EXISTS\s+)?{IDENT}\s+ON\s+(?:ONLY\s+)?{q}"
            )),
            re(&format!(
                r"(?i)^DROP\s+INDEX\s+(?:CONCURRENTLY\s+)?(?:IF\s+EXISTS\s+)?{q}"
            )),
            re(&format!(
                r"(?i)^ALTER\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?{q}\s+([\s\S]*)$"
            )),
        ]
    });
    static CLAUSES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            format!(r"^RENAME\s+COLUMN\s+{IDENT}"),
            r"^RENAME\s+TO\s+".to_string(),
            format!(r"^RENAME\s+{IDENT}\s+TO"),
            format!(r"^ADD\s+CONSTRAINT\s+{IDENT}\s+FOREIGN\s+KEY"),
            r"^ADD\s+FOREIGN\s+KEY".to_string(),
            format!(r"^ADD\s+(?:CONSTRAINT\s+{IDENT}\s+)?PRIMARY\s+KEY"),
            format!(r"^ADD\s+CONSTRAINT\s+{IDENT}\s+UNIQUE"),
            format!(r"^ADD\s+(?:COLUMN\s+)?(?:IF\s+NOT\s+EXISTS\s+)?{IDENT}"),
            format!(r"^DROP\s+CONSTRAINT\s+(?:IF\s+EXISTS\s+)?{IDENT}"),
            format!(r"^DROP\s+(?:COLUMN\s+)?(?:IF\s+EXISTS\s+)?{IDENT}"),
            format!(r"^ALTER\s+(?:COLUMN\s+)?{IDENT}"),
        ]
        .iter()
        .map(|s| re(&format!("(?i){s}")))
        .collect()
    });
    let a = BLOCK.replace_all(sql, " ");
    let b = LINE.replace_all(&a, " ");
    let clean = SEMI.replace(js::trim(&b), "").to_string();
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
        return json!({ "table": part(&m, 2), "operation": format!("add_index_{}", slug_of(&unquote(&m[1]))) });
    }
    if let Some(m) = RULES[3].captures(&clean) {
        return json!({ "table": "schema", "operation": format!("drop_index_{}", slug_of(&part(&m, 1))) });
    }
    let Some(m) = RULES[4].captures(&clean) else {
        return Value::Null;
    };
    let table = part(&m, 1);
    let rest = m.get(3).map_or("", |x| x.as_str());
    let clause = js::trim(rest);
    // più clausole separate da virgole al primo livello
    let (mut depth, mut commas) = (0i32, 0);
    for ch in TEXT.blank(clause).chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    if commas > 0 {
        return json!({ "table": table, "operation": "alter" });
    }
    let un = |x: &regex::Captures| slug_of(&unquote(x.get(1).map_or("", |m| m.as_str())));
    for (i, r) in CLAUSES.iter().enumerate() {
        if let Some(x) = r.captures(clause) {
            let op = match i {
                0 | 2 => format!("rename_{}", un(&x)),
                1 => "rename".into(),
                3 => format!("add_fk_{}", un(&x)),
                4 => "add_fk".into(),
                5 => "add_primary_key".into(),
                6 => format!("add_index_{}", un(&x)),
                7 => format!("add_{}", un(&x)),
                8 => format!("drop_constraint_{}", un(&x)),
                9 => format!("drop_{}", un(&x)),
                _ => format!("modify_{}", un(&x)),
            };
            return json!({ "table": table, "operation": op });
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
    fn c(s: &str) -> Value {
        classify(Some(&json!(s)))
    }

    // tests/unit.test.js della versione JavaScript
    #[test]
    fn classificazione_postgres() {
        for s in [
            "SELECT 1",
            "select 'drop table x' as t",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "SHOW search_path",
            "EXPLAIN SELECT * FROM t",
            "TABLE t",
            "VALUES (1), (2)",
            "SELECT $$ DELETE FROM x $$",
            "SELECT E'it\\'s ; delete'",
            "SELECT \"update\" FROM t",
            "SELECT now()::date",
            "SELECT replace(a, 'x', 'y') FROM t",
        ] {
            assert_eq!(kind(s), "read", "{s}");
        }
        for s in [
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "DELETE FROM t",
            "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
            "CREATE TABLE x (a int)",
            "COPY t TO STDOUT",
            "DO $$ BEGIN END $$",
            "VACUUM",
            "SET search_path TO x",
            "CALL p()",
            "BEGIN",
            "unknown thing",
        ] {
            assert_eq!(kind(s), "write", "{s}");
        }
        assert_eq!(
            c("SELECT nextval('s')"),
            json!({ "kind": "write", "verb": "SELECT", "reason": "write_function", "word": "nextval" })
        );
        assert_eq!(
            c("SELECT pg_terminate_backend(1)")["reason"],
            "write_function"
        );
        assert_eq!(c("SELECT * INTO nuova FROM t")["reason"], "into");
        assert_eq!(c("SELECT * FROM t FOR NO KEY UPDATE")["reason"], "row_lock");
        assert_eq!(
            c("WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d")["reason"],
            "write_word"
        );
        assert_eq!(
            c("EXPLAIN ANALYZE DELETE FROM t")["reason"],
            "explain_analyze_write"
        );
        assert_eq!(kind("EXPLAIN ANALYZE SELECT 1"), "read");
        assert_eq!(c("SELECT 1; SELECT 2")["reason"], "single_statement");
    }

    #[test]
    fn istruzioni_di_schema() {
        assert_eq!(
            schema_change("ALTER TABLE public.ordini ADD COLUMN note text"),
            json!({ "table": "ordini", "operation": "add_note" })
        );
        assert_eq!(
            schema_change("CREATE UNIQUE INDEX ix_email ON \"clienti\" (email)"),
            json!({ "table": "clienti", "operation": "add_index_ix_email" })
        );
        assert_eq!(
            schema_change("ALTER TABLE t ALTER COLUMN a TYPE bigint"),
            json!({ "table": "t", "operation": "modify_a" })
        );
        assert_eq!(
            schema_change("ALTER TABLE t ADD CONSTRAINT fk_x FOREIGN KEY (a) REFERENCES u (b)"),
            json!({ "table": "t", "operation": "add_fk_fk_x" })
        );
        assert_eq!(
            schema_change("ALTER TABLE t ADD a int, ADD b int"),
            json!({ "table": "t", "operation": "alter" })
        );
        assert_eq!(
            schema_change("DROP INDEX CONCURRENTLY s.ix"),
            json!({ "table": "schema", "operation": "drop_index_ix" })
        );
        assert_eq!(schema_change("SELECT 1"), Value::Null);
    }
}
