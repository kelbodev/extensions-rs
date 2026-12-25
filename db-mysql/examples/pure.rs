//! Confronto con il JavaScript: una richiesta JSON `[funzione, ...argomenti]` per riga
use kelbo_ext_db_client::jsval::js_stringify;
use kelbo_ext_db_mysql::{ddl, escape, introspect, ops, sql};
use serde_json::{Value, json};
use std::io::BufRead;

fn ddl_out(r: ddl::Result<Value>) -> Value {
    r.unwrap_or_else(|e| json!({ "ddl": e.key, "params": e.params }))
}

fn main() {
    let t = &*sql::TEXT;
    let d = &*ops::DIFF;
    for line in std::io::stdin().lock().lines() {
        let req: Vec<Value> = serde_json::from_str(&line.unwrap()).unwrap();
        let f = req[0].as_str().unwrap();
        let a = |i: usize| req.get(i + 1);
        let s = |i: usize| a(i).and_then(Value::as_str).unwrap_or("").to_string();
        let arr = |i: usize| a(i).and_then(Value::as_array).cloned().unwrap_or_default();
        let out = match f {
            "classify" => sql::classify(a(0)),
            "schemaChange" => sql::schema_change(a(0)),
            "mask" => json!(t.mask(&s(0))),
            "splitStatements" => Value::Array(
                t.split_statements(&s(0))
                    .iter()
                    .map(|x| x.to_json())
                    .collect(),
            ),
            "placeholders" => {
                Value::Array(t.placeholders(&s(0)).iter().map(|x| x.to_json()).collect())
            }
            "describeParams" => Value::Array(t.describe_params(&s(0))),
            "bindParams" => t.bind_params(&s(0), a(1).and_then(Value::as_object), &|v| {
                escape::escape(v)
            }),
            "countQuery" => t.count_query(&s(0)).unwrap_or(Value::Null),
            "createTableSql" => {
                ddl_out(ddl::create_table_sql(a(0), a(1).unwrap_or(&Value::Null)).map(Value::from))
            }
            "statements" => ddl_out(ops::statements(a(0), a(1)).map(|v| json!(v))),
            "destructive" => Value::Array(d.destructive(&arr(0), a(1))),
            "proposeName" => d.propose_name(&arr(0)),
            "diff" => d.diff(a(0), a(1), a(2)),
            "normalizeColumn" => Value::Object(d.normalize_column(a(0).unwrap_or(&Value::Null))),
            "escape" => json!(escape::escape(a(0))),
            "format" => json!(escape::format(&s(0), &arr(1))),
            "enumValues" => json!(introspect::enum_values(&s(0))),
            other => json!({ "unknown": other }),
        };
        println!("{}", js_stringify(&out));
    }
}
