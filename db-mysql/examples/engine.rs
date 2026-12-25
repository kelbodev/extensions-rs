#![allow(clippy::result_large_err)]
//! Confronto con engine.js: `engine <port> <user> <password> <database>`, una richiesta JSON
//! `[metodo, ...argomenti]` per riga su stdin
use kelbo_ext_db_client::engine::{Engine, EngineError, Raw, StreamItem};
use kelbo_ext_db_client::jsval::js_stringify;
use kelbo_ext_db_mysql::engine::MysqlEngine;
use serde_json::{Value, json};
use std::io::BufRead;

fn raw(r: &Raw) -> Value {
    match r {
        Raw::Bytes(b) => {
            json!({ "$bytes": b.iter().map(|x| format!("{x:02x}")).collect::<String>() })
        }
        Raw::Value(v) => v.clone(),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let o = json!({ "host": "127.0.0.1", "port": a[1].parse::<u16>().unwrap(), "user": a[2], "password": a[3], "database": a[4], "connectTimeout": 8000 });
    let e = MysqlEngine;
    let pool = e.create_pool(&o, false).unwrap();
    let ro = e.create_pool(&o, true).unwrap();
    for line in std::io::stdin().lock().lines() {
        let req: Vec<Value> = serde_json::from_str(&line.unwrap()).unwrap();
        let f = req[0].as_str().unwrap();
        let g = |i: usize| req.get(i + 1).cloned().unwrap_or(Value::Null);
        let s = |i: usize| g(i).as_str().unwrap_or("").to_string();
        let obj = |i: usize| g(i).as_object().cloned().unwrap_or_default();
        let arr = |i: usize| g(i).as_array().cloned().unwrap_or_default();
        let out: Result<Value, EngineError> = (|| {
            Ok(match f {
                "test" => e.test(&o)?,
                "listDatabases" => json!(pool.list_databases(g(0) == true)?),
                "listTables" => json!(pool.list_tables(&s(0))?),
                "columns" => json!(pool.columns(&s(0), &s(1))?),
                "tableInfo" => pool.table_info(&s(0), &s(1))?,
                "createTableText" => json!(pool.create_table_text(&s(0), &s(1))?),
                "introspect" => {
                    let t: Option<Vec<String>> = g(1).as_array().map(|l| {
                        l.iter()
                            .map(|x| x.as_str().unwrap_or("").to_string())
                            .collect()
                    });
                    pool.introspect(&s(0), t.as_deref())?
                }
                "execute" => {
                    let p = if g(2) == true { &ro } else { &pool };
                    let mut v =
                        p.execute(&s(0), g(1).as_u64().unwrap_or(1000) as usize, g(3) == true)?;
                    v["ms"] = json!(0);
                    v
                }
                "session" => {
                    let mut ses = pool.acquire()?;
                    let mut out = vec![];
                    for q in arr(0) {
                        match ses.execute(q.as_str().unwrap_or(""), 2) {
                            Ok(mut v) => {
                                v["ms"] = json!(0);
                                out.push(v)
                            }
                            Err(EngineError::Db { message, code }) => {
                                out.push(json!({ "error": message, "code": code }))
                            }
                            Err(x) => out.push(json!(format!("{x:?}"))),
                        }
                    }
                    json!(out)
                }
                "query" => {
                    let r = pool.query(&s(0), &arr(1))?;
                    json!({ "fields": r.fields, "rows": r.rows.iter().map(|r| r.iter().map(Raw::cell).collect::<Vec<_>>()).collect::<Vec<_>>() })
                }
                "transaction" => {
                    let st: Vec<String> = arr(0)
                        .iter()
                        .map(|x| x.as_str().unwrap_or("").to_string())
                        .collect();
                    json!(pool.transaction(&st)?)
                }
                "stream" => {
                    let mut items = vec![];
                    let stop = g(2).as_u64().unwrap_or(u64::MAX) as usize;
                    pool.stream(&s(0), &arr(1), &mut |it| {
                        items.push(match it {
                            StreamItem::Fields(f) => json!({ "fields": f }),
                            StreamItem::Row(r) => Value::Array(r.iter().map(raw).collect()),
                        });
                        items.len() < stop
                    })?;
                    json!(items)
                }
                "insert" => json!(e.dml_insert(&s(0), &obj(1))?),
                "update" => json!(e.dml_update(&s(0), &obj(1), &obj(2))?),
                "delete" => json!(e.dml_delete(&s(0), &obj(1))?),
                "deleteMany" => {
                    let pk: Vec<String> = arr(1)
                        .iter()
                        .map(|x| x.as_str().unwrap_or("").to_string())
                        .collect();
                    json!(e.dml_delete_many(&s(0), &pk, &arr(2))?)
                }
                "literal" => {
                    let v = g(0);
                    let r = match v.get("$bytes").and_then(Value::as_str) {
                        Some(h) => Raw::Bytes(
                            (0..h.len())
                                .step_by(2)
                                .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
                                .collect(),
                        ),
                        None => Raw::Value(v),
                    };
                    json!(e.literal(&r)?)
                }
                "page" => {
                    let (q, p) = e.page(
                        &s(0),
                        &arr(1),
                        g(2).as_u64().unwrap() as usize,
                        g(3).as_u64().unwrap() as usize,
                    )?;
                    json!({ "sql": q, "params": p })
                }
                "dialect" => e.dialect(),
                "connection" => e.connection(),
                _ => json!("?"),
            })
        })();
        let v = match out {
            Ok(v) => v,
            Err(EngineError::Db { message, code }) => json!({ "error": message, "code": code }),
            Err(EngineError::Ddl { key, params }) => json!({ "ddl": key, "params": params }),
            Err(x) => json!(format!("{x:?}")),
        };
        println!("{}", js_stringify(&v));
    }
    pool.close();
    ro.close();
}
