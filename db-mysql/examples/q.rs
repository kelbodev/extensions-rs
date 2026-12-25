//! Confronto con mysql2: `q <port> <user> <password> <db> <sql>…`, una riga JSON per query
use kelbo_ext_db_client::jsval::js_stringify;
use kelbo_ext_db_mysql::proto::{Cell, Conn, Event, Options, type_name};
use serde_json::{Value, json};
use std::time::Duration;

fn cell(c: &Cell) -> Value {
    match c {
        Cell::Null => Value::Null,
        Cell::Num(n) => serde_json::Number::from_f64(*n).map_or(json!("NaN"), Value::Number),
        Cell::Str(s) => json!(s),
        Cell::Bytes(b) => {
            json!({ "$bytes": b.iter().map(|x| format!("{x:02x}")).collect::<String>() })
        }
        Cell::Json(v) => v.clone(),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let o = Options {
        host: "127.0.0.1".into(),
        port: a[1].parse().unwrap(),
        user: a[2].clone(),
        password: a[3].clone(),
        database: (!a[4].is_empty()).then(|| a[4].clone()),
        connect_timeout: Duration::from_secs(8),
    };
    let mut c = match Conn::connect(&o) {
        Ok(c) => c,
        Err(e) => {
            println!("{}", json!({ "error": e.message, "code": e.code }));
            return;
        }
    };
    for sql in &a[5..] {
        let out = (|| -> Result<Value, kelbo_ext_db_mysql::proto::DbError> {
            c.send_query(sql, Some(Duration::from_secs(30)))?;
            let mut res = vec![];
            while let Some(ev) = c.next_event()? {
                match ev {
                    Event::Fields(f) => res.push(json!({ "fields": f.iter().map(|f| json!([f.name, type_name(f.column_type), f.charset, f.table, f.org_name])).collect::<Vec<_>>(), "rows": [] })),
                    Event::Row(r) => res.last_mut().unwrap()["rows"].as_array_mut().unwrap().push(Value::Array(r.iter().map(cell).collect())),
                    Event::Ok(k) => res.push(json!({ "affectedRows": k.affected_rows, "insertId": k.insert_id, "info": k.info, "warningStatus": k.warnings })),
                }
            }
            Ok(Value::Array(res))
        })();
        match out {
            Ok(v) => println!("{}", js_stringify(&v)),
            Err(e) => println!("{}", json!({ "error": e.message, "code": e.code })),
        }
    }
}
