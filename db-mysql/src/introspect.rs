//! Schema reale di un database da INFORMATION_SCHEMA (`introspect.js`), nel modello del
//! designer e di `ops`: `{ tables: { <nome>: definizione } }`.

use crate::ddl;
use crate::escape;
use kelbo_ext::js;
use kelbo_ext_db_client::jsval::js_key_order;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

type Row = Map<String, Value>;

static ENUM_INNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^\w+\((.*)\)$").unwrap());
static ENUM_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"'((?:[^']|'')*)'").unwrap());
static CURRENT_TS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^current_timestamp(\(\d*\))?$").unwrap());

/// "enum('a','b''c')" → ["a", "b'c"]
pub fn enum_values(column_type: &str) -> Vec<String> {
    let inner = ENUM_INNER
        .captures(column_type)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    ENUM_ITEM
        .captures_iter(&inner)
        .map(|m| m[1].replace("''", "'"))
        .collect()
}

/// MariaDB scrive i default tra apici e NULL come testo; MySQL no
fn default_of(raw: Option<&Value>, is_maria: bool) -> Value {
    let raw = match raw {
        None | Some(Value::Null) => return json!({ "kind": "none" }),
        Some(v) => js::string(Some(v)),
    };
    if is_maria && raw == "NULL" {
        return json!({ "kind": "none" });
    }
    if CURRENT_TS.is_match(&raw) {
        return json!({ "kind": "current_timestamp" });
    }
    let mut value = raw;
    if is_maria && value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        value = value[1..value.len() - 1].replace("''", "'");
    }
    json!({ "kind": "value", "value": value })
}

fn number(v: Option<&Value>) -> Value {
    // Number(x): null → 0, testo → numero
    let n = match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        v => js::number(v).unwrap_or(f64::NAN),
    };
    js::num(n)
}

fn has_ci(v: Option<&Value>, needle: &str) -> bool {
    js::string_or_undefined(v).to_lowercase().contains(needle)
}

pub fn column(c: &Row, is_maria: bool) -> Value {
    let g = |k: &str| c.get(k);
    let ty = js::string_or_undefined(g("DATA_TYPE")).to_uppercase();
    let kind = ddl::type_kind(&ty);
    let mut col = Map::new();
    col.insert(
        "name".into(),
        g("COLUMN_NAME").cloned().unwrap_or(Value::Null),
    );
    col.insert("type".into(), json!(ty));
    match kind {
        Some("length") => {
            col.insert("length".into(), number(g("CHARACTER_MAXIMUM_LENGTH")));
        }
        Some("decimal") => {
            col.insert("length".into(), number(g("NUMERIC_PRECISION")));
            col.insert("scale".into(), number(g("NUMERIC_SCALE")));
        }
        Some("temporal") => {
            let p = number(g("DATETIME_PRECISION"));
            if p.as_f64().is_some_and(|n| n != 0.0) {
                col.insert("length".into(), p);
            }
        }
        Some("values") => {
            let values = enum_values(&js::string_or_undefined(g("COLUMN_TYPE")));
            col.insert("values".into(), json!(values));
        }
        _ => {}
    }
    if has_ci(g("COLUMN_TYPE"), "unsigned") {
        col.insert("unsigned".into(), json!(true));
    }
    let nullable = g("IS_NULLABLE").and_then(Value::as_str) == Some("YES");
    col.insert("nullable".into(), json!(nullable));
    col.insert("default".into(), default_of(g("COLUMN_DEFAULT"), is_maria));
    if has_ci(g("EXTRA"), "auto_increment") {
        col.insert("autoIncrement".into(), json!(true));
    }
    if has_ci(g("EXTRA"), "on update current_timestamp") {
        col.insert("onUpdateCurrentTimestamp".into(), json!(true));
    }
    if js::truthy(g("COLUMN_COMMENT")) {
        col.insert(
            "comment".into(),
            g("COLUMN_COMMENT").cloned().unwrap_or(Value::Null),
        );
    }
    if kind.is_none() {
        // tipo che il designer non gestisce (es. GEOMETRY)
        col.insert(
            "unsupported".into(),
            g("COLUMN_TYPE").cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(col)
}

fn key(v: Option<&Value>) -> String {
    js::string_or_undefined(v)
}

/// `q`: una lettura (SQL già con i parametri) → righe come oggetti.
/// `tables`: limita a queste tabelle (default: tutte)
pub fn introspect<E>(
    q: &mut dyn FnMut(&str) -> Result<Vec<Row>, E>,
    db: &Value,
    tables: Option<&[Value]>,
) -> Result<Value, E> {
    let version = q("SELECT VERSION() AS version")?;
    let is_maria = version
        .first()
        .is_some_and(|r| has_ci(r.get("version"), "mariadb"));
    let only = if tables.is_some() {
        " AND TABLE_NAME IN (?)"
    } else {
        ""
    };
    let mut params = vec![db.clone()];
    if let Some(t) = tables {
        if t.is_empty() {
            return Ok(json!({ "tables": {} }));
        }
        params.push(Value::Array(t.to_vec()));
    }
    let run = |q: &mut dyn FnMut(&str) -> Result<Vec<Row>, E>, sql: String| {
        q(&escape::format(&sql, &params))
    };
    let table_rows = run(
        q,
        format!(
            "SELECT TABLE_NAME, ENGINE, TABLE_COMMENT FROM information_schema.TABLES
              WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'{only} ORDER BY TABLE_NAME"
        ),
    )?;
    let col_rows = run(q, format!("SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, COLUMN_TYPE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE,
                    DATETIME_PRECISION, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT
               FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ?{only} ORDER BY TABLE_NAME, ORDINAL_POSITION"))?;
    let idx_rows = run(q, format!("SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME FROM information_schema.STATISTICS
              WHERE TABLE_SCHEMA = ?{only} ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX"))?;
    let fk_only = only.replacen("TABLE_NAME", "k.TABLE_NAME", 1);
    let fk_rows = run(q, format!("SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME,
                    k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE
               FROM information_schema.KEY_COLUMN_USAGE k
               JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                 ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME
              WHERE k.TABLE_SCHEMA = ?{fk_only} AND k.REFERENCED_TABLE_NAME IS NOT NULL
              ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"))?;

    let mut result = Map::new();
    for t in &table_rows {
        let mut def = Map::new();
        if js::truthy(t.get("ENGINE")) {
            def.insert("engine".into(), t["ENGINE"].clone());
        }
        if js::truthy(t.get("TABLE_COMMENT")) {
            def.insert("comment".into(), t["TABLE_COMMENT"].clone());
        }
        for k in ["columns", "primaryKey", "indexes", "foreignKeys"] {
            def.insert(k.into(), json!([]));
        }
        result.insert(key(t.get("TABLE_NAME")), Value::Object(def));
    }
    let push =
        |result: &mut Map<String, Value>, table: &str, list: &str, v: Value| -> Option<usize> {
            let a = result.get_mut(table)?.get_mut(list)?.as_array_mut()?;
            a.push(v);
            Some(a.len() - 1)
        };
    for c in &col_rows {
        push(
            &mut result,
            &key(c.get("TABLE_NAME")),
            "columns",
            column(c, is_maria),
        );
    }
    let mut indexes: HashMap<(String, String), usize> = HashMap::new();
    for i in &idx_rows {
        let table = key(i.get("TABLE_NAME"));
        if !result.contains_key(&table) {
            continue;
        }
        let col = i.get("COLUMN_NAME").cloned().unwrap_or(Value::Null);
        if i.get("INDEX_NAME").and_then(Value::as_str) == Some("PRIMARY") {
            push(&mut result, &table, "primaryKey", col);
            continue;
        }
        let k = (table.clone(), key(i.get("INDEX_NAME")));
        let pos = match indexes.get(&k) {
            Some(p) => *p,
            None => {
                let non_unique = number(i.get("NON_UNIQUE"));
                let ix = json!({ "name": i.get("INDEX_NAME").cloned().unwrap_or(Value::Null), "columns": [], "unique": non_unique.as_f64() == Some(0.0) });
                let p = push(&mut result, &table, "indexes", ix).unwrap_or(0);
                indexes.insert(k, p);
                p
            }
        };
        if let Some(cols) = result[&table]["indexes"][pos]["columns"].as_array_mut() {
            cols.push(col);
        }
    }
    let mut fks: HashMap<(String, String), usize> = HashMap::new();
    for f in &fk_rows {
        let table = key(f.get("TABLE_NAME"));
        if !result.contains_key(&table) {
            continue;
        }
        let g = |k: &str| f.get(k).cloned().unwrap_or(Value::Null);
        let k = (table.clone(), key(f.get("CONSTRAINT_NAME")));
        let pos = match fks.get(&k) {
            Some(p) => *p,
            None => {
                let mut fk = Map::new();
                fk.insert("name".into(), g("CONSTRAINT_NAME"));
                fk.insert("columns".into(), json!([]));
                fk.insert("refTable".into(), g("REFERENCED_TABLE_NAME"));
                fk.insert("refColumns".into(), json!([]));
                if f.get("REFERENCED_TABLE_SCHEMA") != Some(db) {
                    fk.insert("refDatabase".into(), g("REFERENCED_TABLE_SCHEMA"));
                }
                fk.insert("onDelete".into(), g("DELETE_RULE"));
                fk.insert("onUpdate".into(), g("UPDATE_RULE"));
                let p = push(&mut result, &table, "foreignKeys", Value::Object(fk)).unwrap_or(0);
                fks.insert(k, p);
                p
            }
        };
        let fk = &mut result[&table]["foreignKeys"][pos];
        if let Some(a) = fk["columns"].as_array_mut() {
            a.push(g("COLUMN_NAME"));
        }
        if let Some(a) = fk["refColumns"].as_array_mut() {
            a.push(g("REFERENCED_COLUMN_NAME"));
        }
    }
    // chiavi nell'ordine di un oggetto JavaScript (tabelle con nome numerico per prime)
    let mut tables_obj = Map::new();
    for (k, v) in js_key_order(Value::Object(result))
        .as_object()
        .cloned()
        .unwrap_or_default()
    {
        tables_obj.insert(k, v);
    }
    Ok(json!({ "tables": tables_obj }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valori_di_enum() {
        assert_eq!(enum_values("enum('a','b''c')"), vec!["a", "b'c"]);
        assert_eq!(enum_values("set('x,y','')"), vec!["x,y", ""]);
        assert!(enum_values("int").is_empty());
    }
}
