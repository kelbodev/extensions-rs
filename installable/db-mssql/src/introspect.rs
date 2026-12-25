//! SQL Server: struttura delle tabelle di uno schema dal catalogo sys.*, nel modello del
//! designer (`introspect.js`)

use crate::ddl;
use kelbo_ext::js;
use kelbo_ext_db_client::engine::EResult;
use kelbo_ext_db_client::jsval::js_key_order;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Una lettura con i parametri @p1, @p2…: righe come oggetti
pub type Query<'a> = dyn FnMut(&str, &[Value]) -> EResult<Vec<Map<String, Value>>> + 'a;

fn balanced(s: &str) -> bool {
    let mut d = 0i32;
    for ch in s.chars() {
        if ch == '(' {
            d += 1;
        } else if ch == ')' {
            d -= 1;
            if d < 0 {
                return false;
            }
        }
    }
    d == 0
}

/// "((0))", "(N'x')", "(getdate())" → { kind, value? }
pub fn default_of(def: Option<&Value>) -> Value {
    static NULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^NULL$").unwrap());
    static NOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(getdate|sysdatetime|current_timestamp|sysdatetimeoffset)(\(\))?$")
            .unwrap()
    });
    static STR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)^N?'((?:[^']|'')*)'$").unwrap());
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?[0-9]+(\.[0-9]+)?$").unwrap());
    let Some(def) = def.filter(|d| !d.is_null()) else {
        return json!({ "kind": "none" });
    };
    let mut v = js::trim(&js::string(Some(def))).to_string();
    while v.starts_with('(') && v.ends_with(')') && v.len() >= 2 && balanced(&v[1..v.len() - 1]) {
        v = js::trim(&v[1..v.len() - 1]).to_string();
    }
    if NULL.is_match(&v) {
        return json!({ "kind": "null" });
    }
    if NOW.is_match(&v) {
        return json!({ "kind": "current_timestamp" });
    }
    if let Some(m) = STR.captures(&v) {
        return json!({ "kind": "value", "value": m[1].replace("''", "'") });
    }
    if NUM.is_match(&v) {
        return json!({ "kind": "value", "value": v });
    }
    json!({ "kind": "expression", "value": v })
}

fn num(v: Option<&Value>) -> f64 {
    js::number(v).unwrap_or(f64::NAN)
}

fn num_text(n: f64) -> String {
    js::number_to_string(n)
}

/// Tipo leggibile: nvarchar(80), decimal(10,2), varchar(MAX)
pub fn type_label(c: &Map<String, Value>) -> String {
    let t = js::string(c.get("type_name")).to_lowercase();
    let max = num(c.get("max_length"));
    let max_text = |half: bool| {
        if max == -1.0 {
            "MAX".to_string()
        } else if half {
            num_text(max / 2.0)
        } else {
            num_text(max)
        }
    };
    match t.as_str() {
        "varchar" | "char" | "varbinary" | "binary" => format!("{t}({})", max_text(false)),
        "nvarchar" | "nchar" => format!("{t}({})", max_text(true)),
        "decimal" | "numeric" => format!(
            "{t}({},{})",
            js::string(c.get("precision")),
            js::string(c.get("scale"))
        ),
        "datetime2" | "time" | "datetimeoffset" => format!("{t}({})", js::string(c.get("scale"))),
        _ => t,
    }
}

pub fn column(c: &Map<String, Value>) -> Value {
    let ty = ddl::canonical(&js::string(c.get("type_name")));
    let kind = ddl::kind_of(&ty);
    let mut col = Map::new();
    col.insert(
        "name".into(),
        c.get("column_name").cloned().unwrap_or(Value::Null),
    );
    col.insert(
        "type".into(),
        if kind.is_some() {
            json!(ty)
        } else {
            c.get("type_name").cloned().unwrap_or(Value::Null)
        },
    );
    let max = num(c.get("max_length"));
    match kind {
        Some("length") => {
            let v = if max == -1.0 {
                json!("MAX")
            } else if ty == "NVARCHAR" || ty == "NCHAR" {
                js::num(max / 2.0)
            } else {
                c.get("max_length").cloned().unwrap_or(Value::Null)
            };
            col.insert("length".into(), v);
        }
        Some("decimal") => {
            col.insert(
                "length".into(),
                c.get("precision").cloned().unwrap_or(Value::Null),
            );
            col.insert(
                "scale".into(),
                c.get("scale").cloned().unwrap_or(Value::Null),
            );
        }
        Some("temporal") if c.get("scale") != Some(&json!(7)) => {
            col.insert(
                "length".into(),
                c.get("scale").cloned().unwrap_or(Value::Null),
            );
        }
        _ => {}
    }
    col.insert("nullable".into(), json!(js::truthy(c.get("is_nullable"))));
    let identity = js::truthy(c.get("is_identity"));
    col.insert(
        "default".into(),
        if identity {
            json!({ "kind": "none" })
        } else {
            default_of(c.get("default_definition"))
        },
    );
    if js::truthy(c.get("default_name")) {
        col.insert("defaultName".into(), c["default_name"].clone());
    }
    if identity {
        col.insert("autoIncrement".into(), json!(true));
    }
    if js::truthy(c.get("comment")) {
        col.insert("comment".into(), c["comment"].clone());
    }
    if kind.is_none() {
        col.insert("unsupported".into(), json!(type_label(c)));
    }
    Value::Object(col)
}

pub fn columns_sql(filter: &str) -> String {
    format!(
        "
  SELECT t.name AS table_name, c.name AS column_name, ty.name AS type_name, c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity,
         dc.definition AS default_definition, dc.name AS default_name, CAST(ep.value AS nvarchar(4000)) AS comment, c.column_id
    FROM sys.columns c
    JOIN sys.tables t ON t.object_id = c.object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    JOIN sys.types ty ON ty.user_type_id = c.user_type_id
    LEFT JOIN sys.default_constraints dc ON dc.parent_object_id = c.object_id AND dc.parent_column_id = c.column_id
    LEFT JOIN sys.extended_properties ep ON ep.major_id = c.object_id AND ep.minor_id = c.column_id AND ep.name = 'MS_Description'
   WHERE s.name = @p1{filter} ORDER BY t.name, c.column_id"
    )
}

fn get(r: &Map<String, Value>, k: &str) -> Value {
    r.get(k).cloned().unwrap_or(Value::Null)
}

/// `String(a || 'NO_ACTION').replace(/_/g, ' ')`
fn action(a: Option<&Value>) -> String {
    let s = if js::truthy(a) {
        js::string(a)
    } else {
        "NO_ACTION".into()
    };
    s.replace('_', " ")
}

/// tables: limita a queste tabelle (default: tutte quelle dello schema)
pub fn introspect(q: &mut Query, schema: &str, tables: Option<&[String]>) -> EResult<Value> {
    if tables.is_some_and(<[String]>::is_empty) {
        return Ok(json!({ "tables": {} }));
    }
    let mut result = Map::new();
    let list: Vec<Option<&String>> = match tables {
        Some(t) => t.iter().map(Some).collect(),
        None => vec![None],
    };
    for table in list {
        let filter = if table.is_some() {
            " AND t.name = @p2"
        } else {
            ""
        };
        let mut params = vec![json!(schema)];
        if let Some(t) = table {
            params.push(json!(t));
        }
        let table_rows = q(
            &format!(
                "SELECT t.name, CAST(ep.value AS nvarchar(4000)) AS comment FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id
           LEFT JOIN sys.extended_properties ep ON ep.major_id = t.object_id AND ep.minor_id = 0 AND ep.name = 'MS_Description'
          WHERE s.name = @p1{filter} ORDER BY t.name"
            ),
            &params,
        )?;
        let col_rows = q(&columns_sql(filter), &params)?;
        let idx_rows = q(
            &format!(
                "SELECT t.name AS table_name, i.name AS index_name, i.is_unique, i.is_primary_key, i.is_unique_constraint, c.name AS column_name
           FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id JOIN sys.schemas s ON s.schema_id = t.schema_id
           JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 0
           JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
          WHERE s.name = @p1{filter} AND i.type > 0 ORDER BY t.name, i.name, ic.key_ordinal"
            ),
            &params,
        )?;
        let fk_rows = q(
            &format!(
                "SELECT t.name AS table_name, fk.name, rs.name AS ref_schema, rt.name AS ref_table, pc.name AS column_name, rc.name AS ref_column,
                fk.delete_referential_action_desc AS on_delete, fk.update_referential_action_desc AS on_update
           FROM sys.foreign_keys fk JOIN sys.tables t ON t.object_id = fk.parent_object_id JOIN sys.schemas s ON s.schema_id = t.schema_id
           JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id JOIN sys.schemas rs ON rs.schema_id = rt.schema_id
           JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id
           JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id
           JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id
          WHERE s.name = @p1{filter} ORDER BY t.name, fk.name, fkc.constraint_column_id"
            ),
            &params,
        )?;
        for t in &table_rows {
            let mut def = Map::new();
            if js::truthy(t.get("comment")) {
                def.insert("comment".into(), t["comment"].clone());
            }
            for k in ["columns", "primaryKey", "indexes", "foreignKeys"] {
                def.insert(k.into(), json!([]));
            }
            result.insert(js::string(t.get("name")), Value::Object(def));
        }
        let name_of = |r: &Map<String, Value>| js::string(r.get("table_name"));
        for c in &col_rows {
            if let Some(t) = result.get_mut(&name_of(c)) {
                t["columns"]
                    .as_array_mut()
                    .expect("columns")
                    .push(column(c));
            }
        }
        // indice → posizione nella lista della tabella
        let mut idx: HashMap<(String, String), usize> = HashMap::new();
        for i in &idx_rows {
            let tn = name_of(i);
            let Some(t) = result.get_mut(&tn) else {
                continue;
            };
            if js::truthy(i.get("is_primary_key")) {
                t["primaryKey"]
                    .as_array_mut()
                    .expect("primaryKey")
                    .push(get(i, "column_name"));
                t.as_object_mut()
                    .expect("tabella")
                    .insert("primaryKeyName".into(), get(i, "index_name"));
                continue;
            }
            let k = (tn, js::string(i.get("index_name")));
            let list = t["indexes"].as_array_mut().expect("indexes");
            let pos = *idx.entry(k).or_insert_with(|| {
                let mut ix = Map::new();
                ix.insert("name".into(), get(i, "index_name"));
                ix.insert("columns".into(), json!([]));
                ix.insert("unique".into(), json!(js::truthy(i.get("is_unique"))));
                if js::truthy(i.get("is_unique_constraint")) {
                    ix.insert("constraint".into(), json!(true));
                }
                list.push(Value::Object(ix));
                list.len() - 1
            });
            list[pos]["columns"]
                .as_array_mut()
                .expect("columns")
                .push(get(i, "column_name"));
        }
        let mut fks: HashMap<(String, String), usize> = HashMap::new();
        for f in &fk_rows {
            let tn = name_of(f);
            let Some(t) = result.get_mut(&tn) else {
                continue;
            };
            let k = (tn, js::string(f.get("name")));
            let list = t["foreignKeys"].as_array_mut().expect("foreignKeys");
            let pos = *fks.entry(k).or_insert_with(|| {
                let mut fk = Map::new();
                fk.insert("name".into(), get(f, "name"));
                fk.insert("columns".into(), json!([]));
                fk.insert("refTable".into(), get(f, "ref_table"));
                fk.insert("refColumns".into(), json!([]));
                if f.get("ref_schema") != Some(&json!(schema)) {
                    fk.insert("refDatabase".into(), get(f, "ref_schema"));
                }
                fk.insert("onDelete".into(), json!(action(f.get("on_delete"))));
                fk.insert("onUpdate".into(), json!(action(f.get("on_update"))));
                list.push(Value::Object(fk));
                list.len() - 1
            });
            list[pos]["columns"]
                .as_array_mut()
                .expect("columns")
                .push(get(f, "column_name"));
            list[pos]["refColumns"]
                .as_array_mut()
                .expect("refColumns")
                .push(get(f, "ref_column"));
        }
    }
    Ok(json!({ "tables": js_key_order(Value::Object(result)) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dal_catalogo() {
        let d = |s: &str| default_of(Some(&json!(s)));
        assert_eq!(d("((0))"), json!({ "kind": "value", "value": "0" }));
        assert_eq!(d("(N'l''x')"), json!({ "kind": "value", "value": "l'x" }));
        assert_eq!(d("(getdate())"), json!({ "kind": "current_timestamp" }));
        assert_eq!(d("(NULL)"), json!({ "kind": "null" }));
        assert_eq!(
            d("(newid())"),
            json!({ "kind": "expression", "value": "newid()" })
        );
        assert_eq!(
            d("((1)+(2))"),
            json!({ "kind": "expression", "value": "(1)+(2)" })
        );
        assert_eq!(default_of(None), json!({ "kind": "none" }));
    }
}
