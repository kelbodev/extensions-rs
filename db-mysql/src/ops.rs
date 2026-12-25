//! Modifiche di schema come elenco di operazioni (`ops.js`): da qui l'SQL eseguito e il
//! contenuto dei file di migration (stesso testo). ALTER consecutivi sulla stessa tabella
//! diventano un solo ALTER TABLE.

use crate::ddl::{self, Result, fail, quote};
use kelbo_ext::js;
use kelbo_ext_db_client::schemadiff::{Options, SchemaDiff};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

pub const OPS: [&str; 15] = [
    "create_table",
    "drop_table",
    "rename_table",
    "add_column",
    "modify_column",
    "rename_column",
    "drop_column",
    "add_index",
    "drop_index",
    "add_primary_key",
    "drop_primary_key",
    "add_fk",
    "drop_fk",
    "table_options",
    "raw",
];

/// Confronto e avvisi comuni ai motori, con i tipi di MySQL
pub static DIFF: LazyLock<SchemaDiff> = LazyLock::new(|| {
    SchemaDiff::new(Options {
        type_kinds: ddl::type_kinds(),
        ..Default::default()
    })
});

/// Le colonne di indici e chiavi in ALTER le verifica MySQL
fn any_column(_: &Value) -> bool {
    true
}

fn name(n: Option<&Value>) -> Result<String> {
    if !ddl::name_or_empty_ok(n) {
        let s = match n {
            None | Some(Value::Null) => String::new(),
            v => js::string(v),
        };
        return fail("name", json!({ "name": s }));
    }
    Ok(quote(n))
}

fn position(after: Option<&Value>) -> Result<String> {
    Ok(match after {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) if s.is_empty() => " FIRST".into(),
        a => format!(" AFTER {}", name(a)?),
    })
}

fn or_empty(v: Option<&Value>) -> Value {
    if js::truthy(v) {
        v.cloned().unwrap_or(Value::Null)
    } else {
        Value::Object(Map::new())
    }
}

/// Clausola di ALTER TABLE per un'operazione (None se non è un ALTER)
fn alter_clause(op: &Value) -> Result<Option<String>> {
    let g = |k: &str| op.get(k);
    let null = Value::Null;
    let column = g("column").unwrap_or(&null);
    Ok(Some(match g("op").and_then(Value::as_str).unwrap_or("") {
        "add_column" => format!(
            "ADD COLUMN {}{}",
            ddl::column_sql(column)?,
            position(g("after"))?
        ),
        "modify_column" => {
            let cname = column.get("name");
            if js::truthy(cname) && !ddl::strict_eq(cname, g("name")) {
                format!(
                    "CHANGE COLUMN {} {}{}",
                    name(g("name"))?,
                    ddl::column_sql(column)?,
                    position(g("after"))?
                )
            } else {
                format!(
                    "MODIFY COLUMN {}{}",
                    ddl::column_sql(column)?,
                    position(g("after"))?
                )
            }
        }
        "rename_column" => format!("RENAME COLUMN {} TO {}", name(g("from"))?, name(g("to"))?),
        "drop_column" => format!("DROP COLUMN {}", name(g("name"))?),
        "add_index" => format!(
            "ADD {}",
            ddl::index_sql(&or_empty(g("index")), &any_column)?
        ),
        "drop_index" => format!("DROP INDEX {}", name(g("name"))?),
        "add_primary_key" => {
            format!(
                "ADD PRIMARY KEY ({})",
                ddl::column_list(&any_column, g("columns"), "primary_key", None)?
            )
        }
        "drop_primary_key" => "DROP PRIMARY KEY".into(),
        "add_fk" => format!("ADD {}", ddl::fk_sql(&or_empty(g("fk")), &any_column)?),
        "drop_fk" => format!("DROP FOREIGN KEY {}", name(g("name"))?),
        "table_options" => {
            let mut def = Map::new();
            if let Some(e) = g("engine") {
                def.insert("engine".into(), e.clone());
            }
            if let Some(c) = g("comment") {
                def.insert("comment".into(), c.clone());
            }
            let opts = ddl::table_options_sql(&Value::Object(def))?
                .trim()
                .to_string();
            if opts.is_empty() {
                return fail("nothing", json!({}));
            }
            opts
        }
        _ => return Ok(None),
    }))
}

pub fn validate(ops: Option<&Value>) -> Result<()> {
    let Some(list) = ops.and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return fail("no_operations", json!({}));
    };
    if list.len() > 500 {
        return fail("too_many_operations", json!({}));
    }
    for op in list {
        let kind = op.get("op");
        if !op.is_object()
            || !kind
                .and_then(Value::as_str)
                .is_some_and(|k| OPS.contains(&k))
        {
            let k = if op.is_object() {
                js::string_or_undefined(kind)
            } else {
                "undefined".into()
            };
            // un op non oggetto ma "truthy" (numero, stringa) ha op undefined
            return fail("operation", json!({ "op": k }));
        }
        if kind.and_then(Value::as_str) == Some("raw") {
            let ok = op
                .get("sql")
                .and_then(Value::as_str)
                .is_some_and(|s| !js::trim(s).is_empty());
            if !ok {
                return fail("raw_sql", json!({}));
            }
            continue;
        }
        name(op.get("table"))?;
    }
    Ok(())
}

/// Istruzioni SQL dalle operazioni, nell'ordine
pub fn statements(db: Option<&Value>, ops: Option<&Value>) -> Result<Vec<String>> {
    validate(ops)?;
    let list = ops.and_then(Value::as_array).cloned().unwrap_or_default();
    let qdb = quote(db);
    let mut out = vec![];
    let mut alter: Option<(Value, Vec<String>)> = None;
    let flush = |alter: &mut Option<(Value, Vec<String>)>, out: &mut Vec<String>| {
        if let Some((table, clauses)) = alter.take() {
            out.push(format!(
                "ALTER TABLE {qdb}.{}\n  {}",
                quote(Some(&table)),
                clauses.join(",\n  ")
            ));
        }
    };
    for op in &list {
        let table = op.get("table").cloned().unwrap_or(Value::Null);
        if let Some(clause) = alter_clause(op)? {
            if let Some((t, _)) = &alter
                && (!ddl::strict_eq(Some(t), Some(&table)) || js::truthy(op.get("newStatement")))
            {
                flush(&mut alter, &mut out);
            }
            alter
                .get_or_insert_with(|| (table.clone(), vec![]))
                .1
                .push(clause);
            continue;
        }
        flush(&mut alter, &mut out);
        match op.get("op").and_then(Value::as_str).unwrap_or("") {
            "create_table" => {
                let mut def = match op.get("definition") {
                    Some(Value::Object(m)) => m.clone(),
                    _ => Map::new(),
                };
                def.insert("name".into(), table.clone());
                out.push(ddl::create_table_sql(db, &Value::Object(def))?);
            }
            "drop_table" => out.push(format!("DROP TABLE {qdb}.{}", name(Some(&table))?)),
            "rename_table" => out.push(format!(
                "RENAME TABLE {qdb}.{} TO {qdb}.{}",
                name(Some(&table))?,
                name(op.get("to"))?
            )),
            "raw" => {
                let sql = js::trim(op.get("sql").and_then(Value::as_str).unwrap_or(""));
                // /;\s*$/ su un testo già senza spazi in fondo: l'ultimo ";"
                out.push(sql.strip_suffix(';').unwrap_or(sql).to_string());
            }
            _ => {}
        }
    }
    flush(&mut alter, &mut out);
    Ok(out)
}
