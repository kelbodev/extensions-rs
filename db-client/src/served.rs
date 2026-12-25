//! Un motore in Rust offerto da un eseguibile a parte (estensione installata): l'inverso di
//! [`crate::jsengine`]. Le richieste `provider.invoke` (`{ path, args?, handle? }`) arrivano a
//! `Extension::served_invoke` e qui diventano chiamate di [`Engine`]; pool, sessioni e flussi
//! restano nel processo con un handle (`{ $handle }`), i binari viaggiano come `{ $buffer }`.

use crate::engine::{EngineError, Pool, Session, StreamItem};
use crate::jsengine::{raw, to_js};
use crate::{engine::Engine, engine::Rows};
use kelbo_ext::{Result, js};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

type Step = std::result::Result<StreamItem, EngineError>;

enum Obj {
    Pool(Arc<dyn Pool>),
    Session(Arc<Mutex<Box<dyn Session>>>),
    Stream(Mutex<Receiver<Step>>),
}

/// Un motore servito: gli oggetti tenuti per handle
pub struct Served {
    engine: Arc<dyn Engine>,
    objects: Mutex<HashMap<u64, Arc<Obj>>>,
    next: AtomicU64,
}

/// La risposta di un errore del motore, come `engineError` di node-host; gli errori di Kelbo
/// tornano come errori della chiamata (il core li traduce con il catalogo dell'estensione)
fn failure(e: EngineError) -> Result<Value> {
    Ok(match e {
        EngineError::Api(e) => return Err(e),
        EngineError::Db { message, code } => {
            json!({ "error": { "db": { "message": message, "code": code } } })
        }
        EngineError::Ddl { key, params } => {
            json!({ "error": { "ddl": { "key": key, "params": params } } })
        }
        EngineError::Keyed { key, params } => {
            json!({ "error": { "keyed": { "key": key, "params": params } } })
        }
    })
}

fn text(a: &[Value], i: usize) -> String {
    js::string(a.get(i))
}

fn count(a: &[Value], i: usize) -> usize {
    js::number(a.get(i))
        .filter(|n| *n > 0.0)
        .map_or(0, |n| n as usize)
}

fn list(a: &[Value], i: usize) -> Vec<Value> {
    a.get(i)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn object(a: &[Value], i: usize) -> Map<String, Value> {
    a.get(i)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn strings(v: &[Value]) -> Vec<String> {
    v.iter().map(|x| js::string(Some(x))).collect()
}

fn rows_json(r: Rows) -> Value {
    json!({
        "rows": r.rows.iter().map(|row| Value::Array(row.iter().map(to_js).collect())).collect::<Vec<_>>(),
        "fields": r.fields.iter().map(|f| json!({ "name": f })).collect::<Vec<_>>(),
    })
}

fn item_json(i: StreamItem) -> Value {
    match i {
        StreamItem::Fields(f) => json!({ "fields": f }),
        StreamItem::Row(r) => Value::Array(r.iter().map(to_js).collect()),
    }
}

/// I metodi del contratto (`engine.md`): per questi una lettura senza argomenti è `{ $function }`
const METHODS: &[&str] = &[
    "driver",
    "defaultSchema",
    "createPool",
    "closePool",
    "test",
    "acquire",
    "release",
    "query",
    "execute",
    "transaction",
    "stream",
    "sql.classify",
    "sql.splitStatements",
    "sql.schemaChange",
    "sql.describeParams",
    "sql.bindParams",
    "sql.countQuery",
    "quoteId",
    "qualify",
    "escape",
    "literal",
    "format",
    "asText",
    "page",
    "listDatabases",
    "listTables",
    "columns",
    "tableInfo",
    "createTableText",
    "introspect",
    "dml.insert",
    "dml.update",
    "dml.delete",
    "dml.deleteMany",
    "ddl.createTableSql",
    "schema.statements",
    "schema.diff",
    "schema.destructive",
    "schema.proposeName",
];

impl Served {
    pub fn new(engine: Arc<dyn Engine>) -> Served {
        Served {
            engine,
            objects: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
        }
    }

    fn keep(&self, o: Obj) -> Value {
        let h = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.objects.lock().expect("objects").insert(h, Arc::new(o));
        json!({ "$handle": h })
    }

    fn held(&self, v: Option<&Value>) -> Option<Arc<Obj>> {
        let h = v?.get("$handle")?.as_u64()?;
        self.objects.lock().expect("objects").get(&h).cloned()
    }

    fn pool(&self, v: Option<&Value>) -> std::result::Result<Arc<dyn Pool>, EngineError> {
        match self.held(v).as_deref() {
            Some(Obj::Pool(p)) => Ok(p.clone()),
            _ => Err(EngineError::Api(kelbo_ext::Error::internal(
                "pool sconosciuto",
            ))),
        }
    }

    /// `Extension::served_invoke`: `{ ok }`, `{ error }` o `{ missing: true }`
    pub fn invoke(&self, request: &Value) -> Result<Value> {
        let path = request["path"].as_str().unwrap_or("");
        let Some(args) = request["args"].as_array() else {
            return Ok(match path {
                "connection" => json!({ "ok": self.engine.connection() }),
                "dialect" => json!({ "ok": self.engine.dialect() }),
                "likeOperator" => match self.engine.like_operator() {
                    Ok(Some(v)) => json!({ "ok": v }),
                    _ => json!({ "missing": true }),
                },
                "search" => match self.engine.search("x") {
                    Ok(Some(_)) => json!({ "ok": { "$function": true } }),
                    _ => json!({ "missing": true }),
                },
                p if METHODS.contains(&p) => json!({ "ok": { "$function": true } }),
                _ => json!({ "missing": true }),
            });
        };
        match self.call(path, args) {
            Ok(Some(v)) => Ok(json!({ "ok": v })),
            Ok(None) => Ok(json!({ "missing": true })),
            Err(e) => failure(e),
        }
    }

    fn call(&self, path: &str, a: &[Value]) -> std::result::Result<Option<Value>, EngineError> {
        let e = &self.engine;
        let s = |v: String| Some(Value::String(v));
        Ok(match path {
            "driver" => Some(e.driver()),
            "defaultSchema" => Some(
                e.default_schema(a.first().unwrap_or(&Value::Null))?
                    .map_or(Value::Null, Value::String),
            ),
            "createPool" => {
                let ro = a.get(1).is_some_and(|o| o["readOnly"] == true);
                let pool = e.create_pool(a.first().unwrap_or(&Value::Null), ro)?;
                Some(self.keep(Obj::Pool(pool)))
            }
            "closePool" => {
                self.pool(a.first())?.close();
                Some(Value::Null)
            }
            "test" => Some(e.test(a.first().unwrap_or(&Value::Null))?),
            "acquire" => {
                let session = self.pool(a.first())?.acquire()?;
                Some(self.keep(Obj::Session(Arc::new(Mutex::new(session)))))
            }
            "release" => {
                if let Some(h) = a.first().and_then(|v| v["$handle"].as_u64()) {
                    self.objects.lock().expect("objects").remove(&h);
                }
                Some(Value::Null)
            }
            "query" => {
                let params = list(a, 2);
                Some(rows_json(
                    self.pool(a.first())?.query(&text(a, 1), &params)?,
                ))
            }
            "execute" => {
                let opts = a.get(3).cloned().unwrap_or(Value::Null);
                if let Some(Obj::Session(session)) = self.held(opts.get("session")).as_deref() {
                    let mut session = session.lock().expect("session");
                    Some(session.execute(&text(a, 1), count(a, 2))?)
                } else {
                    let pool = self.pool(a.first())?;
                    Some(pool.execute(&text(a, 1), count(a, 2), opts["readOnly"] == true)?)
                }
            }
            "transaction" => {
                let st = strings(&list(a, 1));
                Some(json!(self.pool(a.first())?.transaction(&st)?))
            }
            "stream" => {
                let pool = self.pool(a.first())?;
                let (sql, params) = (text(a, 1), list(a, 2));
                let (tx, rx): (SyncSender<Step>, Receiver<Step>) = sync_channel(256);
                std::thread::spawn(move || {
                    let r = pool.stream(&sql, &params, &mut |item| tx.send(Ok(item)).is_ok());
                    if let Err(err) = r {
                        let _ = tx.send(Err(err));
                    }
                });
                Some(self.keep(Obj::Stream(Mutex::new(rx))))
            }
            "sql.classify" => Some(e.classify(a.first())?),
            "sql.splitStatements" => Some(Value::Array(e.split_statements(&text(a, 0))?)),
            "sql.schemaChange" => Some(e.schema_change(&text(a, 0))?),
            "sql.describeParams" => Some(Value::Array(e.describe_params(&text(a, 0))?)),
            "sql.bindParams" => Some(e.bind_params(&text(a, 0), &object(a, 1))?),
            "sql.countQuery" => Some(e.count_query(&text(a, 0))?),
            "quoteId" => s(e.quote_id(&text(a, 0))?),
            "qualify" => s(e.qualify(&text(a, 0), &text(a, 1))?),
            "escape" => s(e.escape(a.first().unwrap_or(&Value::Null))?),
            "literal" => s(e.literal(&raw(a.first().cloned().unwrap_or(Value::Null)))?),
            "format" => s(e.format(&text(a, 0), &list(a, 1))?),
            "asText" => s(e.as_text(&text(a, 0))?),
            "search" => e.search(&text(a, 0))?.map(Value::String),
            "page" => {
                let (sql, params) = e.page(&text(a, 0), &list(a, 1), count(a, 2), count(a, 3))?;
                Some(json!({ "sql": sql, "params": params }))
            }
            "listDatabases" => {
                let ro = a.get(1).is_some_and(|o| o["readOnly"] == true);
                Some(Value::Array(self.pool(a.first())?.list_databases(ro)?))
            }
            "listTables" => Some(Value::Array(
                self.pool(a.first())?.list_tables(&text(a, 1))?,
            )),
            "columns" => Some(Value::Array(
                self.pool(a.first())?.columns(&text(a, 1), &text(a, 2))?,
            )),
            "tableInfo" => Some(self.pool(a.first())?.table_info(&text(a, 1), &text(a, 2))?),
            "createTableText" => s(self
                .pool(a.first())?
                .create_table_text(&text(a, 1), &text(a, 2))?),
            "introspect" => {
                let tables = a.get(2).and_then(Value::as_array).map(|t| strings(t));
                Some(
                    self.pool(a.first())?
                        .introspect(&text(a, 1), tables.as_deref())?,
                )
            }
            "dml.insert" => s(e.dml_insert(&text(a, 0), &object(a, 1))?),
            "dml.update" => s(e.dml_update(&text(a, 0), &object(a, 1), &object(a, 2))?),
            "dml.delete" => s(e.dml_delete(&text(a, 0), &object(a, 1))?),
            "dml.deleteMany" => {
                let pk = strings(&list(a, 1));
                s(e.dml_delete_many(&text(a, 0), &pk, &list(a, 2))?)
            }
            "ddl.createTableSql" => s(e.create_table_sql(&text(a, 0), a.get(1))?),
            "schema.statements" => Some(json!(e.schema_statements(&text(a, 0), a.get(1))?)),
            "schema.diff" => Some(e.schema_diff(
                a.first().unwrap_or(&Value::Null),
                a.get(1).unwrap_or(&Value::Null),
                a.get(2).unwrap_or(&Value::Null),
            )?),
            "schema.destructive" => Some(e.schema_destructive(
                a.first().unwrap_or(&Value::Null),
                a.get(1).unwrap_or(&Value::Null),
            )?),
            "schema.proposeName" => Some(e.schema_propose_name(a.first().unwrap_or(&Value::Null))?),
            _ => None,
        })
    }

    /// `Extension::served_handle`: `next` di un flusso (`{ done, value }` o `{ error }`), `drop`
    pub fn handle(&self, op: &str, handle: u64) -> Result<Value> {
        if op == "drop" {
            self.objects.lock().expect("objects").remove(&handle);
            return Ok(json!(true));
        }
        let obj = self.objects.lock().expect("objects").get(&handle).cloned();
        let Some(Obj::Stream(rx)) = obj.as_deref() else {
            return Ok(json!({ "done": true, "value": null }));
        };
        let step = rx.lock().expect("stream").recv();
        match step {
            Ok(Ok(item)) => Ok(json!({ "done": false, "value": item_json(item) })),
            Ok(Err(e)) => {
                self.objects.lock().expect("objects").remove(&handle);
                let mut v = failure(e)?;
                Ok(json!({ "error": v["error"].take() }))
            }
            Err(_) => {
                self.objects.lock().expect("objects").remove(&handle);
                Ok(json!({ "done": true, "value": null }))
            }
        }
    }
}
