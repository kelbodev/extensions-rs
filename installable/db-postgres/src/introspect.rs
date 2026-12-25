//! PostgreSQL: struttura reale delle tabelle di uno schema dal catalogo (`introspect.js`), solo
//! letture con parametri, nello stesso modello del designer: `{ tables: { <nome>: definizione } }`.

use crate::ddl;
use crate::proto::Param;
use kelbo_ext::js;
use kelbo_ext_db_client::engine::EResult;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

/// Una lettura con parametri: righe come oggetti
pub type Query<'a> = dyn FnMut(&str, &[Param]) -> EResult<Vec<Map<String, Value>>> + 'a;

/// Un array di testi come parametro (`arrayString` di pg)
pub fn text_array(list: &[String]) -> Param {
    let items: Vec<String> = list
        .iter()
        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    Param::Text(format!("{{{}}}", items.join(",")))
}

/// Tipo del catalogo → tipo del designer, o None se il designer non lo gestisce (array, enum…)
fn designer_type(c: &Map<String, Value>) -> Option<String> {
    let dt = js::string_or_empty(c.get("data_type"));
    if dt == "ARRAY" || dt == "USER-DEFINED" {
        return None;
    }
    let t = ddl::canonical(&dt);
    ddl::kind_of(&t).map(|_| t)
}

/// Default del catalogo → `{ kind, value? }`
pub fn default_of(raw: Option<&Value>) -> Value {
    static NULL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)^NULL(::[0-9A-Za-z_\s"\[\]]+)?$"#).unwrap());
    static NOW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(CURRENT_TIMESTAMP|now\(\)|LOCALTIMESTAMP)$").unwrap());
    static STR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?s)^'((?:[^']|'')*)'(::[0-9A-Za-z_\s"\[\]]+)?$"#).unwrap());
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?[0-9]+(\.[0-9]+)?$").unwrap());
    static BOOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(true|false)$").unwrap());
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return json!({ "kind": "none" });
    };
    let s = js::string(Some(raw));
    let v = js::trim(&s);
    if NULL.is_match(v) {
        return json!({ "kind": "null" });
    }
    if NOW.is_match(v) {
        return json!({ "kind": "current_timestamp" });
    }
    if let Some(m) = STR.captures(v) {
        return json!({ "kind": "value", "value": m[1].replace("''", "'") });
    }
    if NUM.is_match(v) {
        return json!({ "kind": "value", "value": v });
    }
    if BOOL.is_match(v) {
        return json!({ "kind": "value", "value": v.to_lowercase() });
    }
    json!({ "kind": "expression", "value": v }) // gen_random_uuid(), espressioni
}

fn number(v: Option<&Value>) -> Value {
    js::num(js::number(v).unwrap_or(f64::NAN))
}

fn column(c: &Map<String, Value>) -> Value {
    static SERIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^nextval\(").unwrap());
    let ty = designer_type(c);
    let mut col = Map::new();
    col.insert(
        "name".into(),
        c.get("column_name").cloned().unwrap_or(Value::Null),
    );
    col.insert(
        "type".into(),
        match &ty {
            Some(t) => json!(t),
            None => c.get("udt_name").cloned().unwrap_or(Value::Null),
        },
    );
    let kind = ty.as_deref().and_then(ddl::kind_of);
    let present = |k: &str| c.get(k).is_some_and(|v| !v.is_null());
    if kind == Some("length") && present("character_maximum_length") {
        col.insert("length".into(), number(c.get("character_maximum_length")));
    } else if kind == Some("decimal") && present("numeric_precision") {
        col.insert("length".into(), number(c.get("numeric_precision")));
        col.insert("scale".into(), number(c.get("numeric_scale")));
    } else if kind == Some("temporal")
        && present("datetime_precision")
        && js::number(c.get("datetime_precision")) != Some(6.0)
    {
        col.insert("length".into(), number(c.get("datetime_precision")));
    }
    col.insert(
        "nullable".into(),
        json!(c.get("is_nullable") == Some(&json!("YES"))),
    );
    let identity = c.get("is_identity") == Some(&json!("YES"));
    let serial = SERIAL.is_match(&js::string_or_empty(c.get("column_default")));
    col.insert(
        "default".into(),
        if identity || serial {
            json!({ "kind": "none" })
        } else {
            default_of(c.get("column_default"))
        },
    );
    if identity || serial {
        col.insert("autoIncrement".into(), json!(true));
    }
    if js::truthy(c.get("comment")) {
        col.insert("comment".into(), c["comment"].clone());
    }
    if ty.is_none() {
        let udt = js::string_or_undefined(c.get("udt_name"));
        let unsupported = if c.get("data_type") == Some(&json!("ARRAY")) {
            format!("{}[]", udt.strip_prefix('_').unwrap_or(&udt))
        } else {
            udt
        };
        col.insert("unsupported".into(), json!(unsupported));
    }
    Value::Object(col)
}

fn list(v: Option<&Value>) -> Value {
    match v {
        Some(a @ Value::Array(_)) => a.clone(),
        _ => json!([]),
    }
}

/// tables: limita a queste tabelle (default: tutte quelle dello schema)
pub fn introspect(q: &mut Query, schema: &str, tables: Option<&[String]>) -> EResult<Value> {
    if tables.is_some_and(<[String]>::is_empty) {
        return Ok(json!({ "tables": {} }));
    }
    let only = |alias: &str| match tables {
        Some(_) => format!(" AND {alias} = ANY($2::text[])"),
        None => String::new(),
    };
    let mut params = vec![Param::Text(schema.to_string())];
    if let Some(t) = tables {
        params.push(text_array(t));
    }
    let table_rows = q(
        &format!(
            "SELECT c.relname AS name, obj_description(c.oid, 'pg_class') AS comment
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = $1 AND c.relkind IN ('r', 'p'){} ORDER BY c.relname",
            only("c.relname")
        ),
        &params,
    )?;
    let col_rows = q(
        &format!(
            "SELECT c.table_name, c.column_name, c.data_type, c.udt_name, c.character_maximum_length, c.numeric_precision, c.numeric_scale,
              c.datetime_precision, c.is_nullable, c.column_default, c.is_identity,
              col_description(format('%I.%I', c.table_schema, c.table_name)::regclass::oid, c.ordinal_position) AS comment
         FROM information_schema.columns c
        WHERE c.table_schema = $1{} ORDER BY c.table_name, c.ordinal_position",
            only("c.table_name")
        ),
        &params,
    )?;
    let idx_rows = q(
        &format!(
            "SELECT t.relname AS table_name, i.relname AS index_name, ix.indisunique AS is_unique, ix.indisprimary AS is_primary,
              (SELECT array_agg(a.attname ORDER BY k.ord)::text[]
                 FROM unnest(ix.indkey) WITH ORDINALITY AS k(attnum, ord)
                 JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum) AS columns,
              con.conname AS constraint_name
         FROM pg_index ix
         JOIN pg_class t ON t.oid = ix.indrelid
         JOIN pg_class i ON i.oid = ix.indexrelid
         JOIN pg_namespace n ON n.oid = t.relnamespace
         LEFT JOIN pg_constraint con ON con.conindid = ix.indexrelid AND con.contype IN ('p', 'u')
        WHERE n.nspname = $1{} ORDER BY t.relname, i.relname",
            only("t.relname")
        ),
        &params,
    )?;
    let fk_rows = q(
        &format!(
            "SELECT cl.relname AS table_name, con.conname AS name, rn.nspname AS ref_schema, rc.relname AS ref_table,
              con.confdeltype, con.confupdtype,
              (SELECT array_agg(a.attname ORDER BY u.ord)::text[] FROM unnest(con.conkey) WITH ORDINALITY u(n, ord)
                 JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = u.n) AS columns,
              (SELECT array_agg(a.attname ORDER BY u.ord)::text[] FROM unnest(con.confkey) WITH ORDINALITY u(n, ord)
                 JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = u.n) AS ref_columns
         FROM pg_constraint con
         JOIN pg_class cl ON cl.oid = con.conrelid JOIN pg_namespace n ON n.oid = cl.relnamespace
         JOIN pg_class rc ON rc.oid = con.confrelid JOIN pg_namespace rn ON rn.oid = rc.relnamespace
        WHERE con.contype = 'f' AND n.nspname = $1{} ORDER BY cl.relname, con.conname",
            only("cl.relname")
        ),
        &params,
    )?;
    let action = |v: Option<&Value>| match v.and_then(Value::as_str) {
        Some("r") => "RESTRICT",
        Some("c") => "CASCADE",
        Some("n") => "SET NULL",
        Some("d") => "SET DEFAULT",
        _ => "NO ACTION",
    };
    let mut result = Map::new();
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
    let table_of = |result: &mut Map<String, Value>, r: &Map<String, Value>| {
        let name = js::string(r.get("table_name"));
        result.contains_key(&name).then_some(name)
    };
    for c in &col_rows {
        if let Some(n) = table_of(&mut result, c) {
            result[&n]["columns"]
                .as_array_mut()
                .expect("columns")
                .push(column(c));
        }
    }
    for i in &idx_rows {
        let Some(n) = table_of(&mut result, i) else {
            continue;
        };
        let t = &mut result[&n];
        if js::truthy(i.get("is_primary")) {
            t["primaryKey"] = list(i.get("columns"));
            let pk_name = if js::truthy(i.get("constraint_name")) {
                i["constraint_name"].clone()
            } else {
                i.get("index_name").cloned().unwrap_or(Value::Null)
            };
            t["primaryKeyName"] = pk_name;
            continue;
        }
        let mut ix = Map::new();
        ix.insert(
            "name".into(),
            i.get("index_name").cloned().unwrap_or(Value::Null),
        );
        ix.insert("columns".into(), list(i.get("columns")));
        ix.insert("unique".into(), json!(js::truthy(i.get("is_unique"))));
        if js::truthy(i.get("constraint_name")) {
            ix.insert("constraint".into(), json!(true));
        }
        t["indexes"]
            .as_array_mut()
            .expect("indexes")
            .push(Value::Object(ix));
    }
    for f in &fk_rows {
        let Some(n) = table_of(&mut result, f) else {
            continue;
        };
        let mut fk = Map::new();
        fk.insert("name".into(), f.get("name").cloned().unwrap_or(Value::Null));
        fk.insert("columns".into(), list(f.get("columns")));
        fk.insert(
            "refTable".into(),
            f.get("ref_table").cloned().unwrap_or(Value::Null),
        );
        fk.insert("refColumns".into(), list(f.get("ref_columns")));
        if f.get("ref_schema") != Some(&json!(schema)) {
            fk.insert(
                "refDatabase".into(),
                f.get("ref_schema").cloned().unwrap_or(Value::Null),
            );
        }
        fk.insert("onDelete".into(), json!(action(f.get("confdeltype"))));
        fk.insert("onUpdate".into(), json!(action(f.get("confupdtype"))));
        result[&n]["foreignKeys"]
            .as_array_mut()
            .expect("foreignKeys")
            .push(Value::Object(fk));
    }
    Ok(json!({ "tables": result }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dal_catalogo() {
        let d = |s: &str| default_of(Some(&json!(s)));
        assert_eq!(d("NULL::character varying"), json!({ "kind": "null" }));
        assert_eq!(d("now()"), json!({ "kind": "current_timestamp" }));
        assert_eq!(
            d("'it''s'::text"),
            json!({ "kind": "value", "value": "it's" })
        );
        assert_eq!(d("-12.5"), json!({ "kind": "value", "value": "-12.5" }));
        assert_eq!(d("TRUE"), json!({ "kind": "value", "value": "true" }));
        assert_eq!(
            d("gen_random_uuid()"),
            json!({ "kind": "expression", "value": "gen_random_uuid()" })
        );
        assert_eq!(default_of(None), json!({ "kind": "none" }));
    }
}
