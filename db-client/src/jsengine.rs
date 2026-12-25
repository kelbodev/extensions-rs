//! Un motore JavaScript (estensione con la capacità `db-engine` caricata da node-host) visto come
//! [`Engine`]: ogni metodo è una chiamata `provider.invoke`; pool, sessioni e flussi restano in
//! node-host con un handle (`{ $handle }`), i binari viaggiano come `{ $buffer: base64 }`.

use crate::engine::{EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem};
use kelbo_ext::{Ctx, Error};
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};

const CAPABILITY: &str = "db-engine";

pub struct JsEngine {
    ctx: Arc<dyn Ctx>,
    id: String,
    connection: OnceLock<Value>,
    dialect: OnceLock<Value>,
}

/// Il risultato di `provider.invoke`: Some(valore), None se il metodo o la proprietà non c'è
fn answer(v: Value) -> EResult<Option<Value>> {
    if v.get("missing") == Some(&json!(true)) {
        return Ok(None);
    }
    if let Some(e) = v.get("error") {
        if let Some(body) = e.get("api").and_then(Value::as_object) {
            let status = e["status"].as_u64().unwrap_or(500) as u16;
            return Err(EngineError::Api(Error::with_body(status, body.clone())));
        }
        if let Some(d) = e.get("ddl") {
            return Err(EngineError::Ddl {
                key: kelbo_ext::js::string(d.get("key")),
                params: d["params"].clone(),
            });
        }
        if let Some(d) = e.get("keyed") {
            return Err(EngineError::Keyed {
                key: kelbo_ext::js::string(d.get("key")),
                params: d["params"].clone(),
            });
        }
        let d = &e["db"];
        return Err(EngineError::Db {
            message: kelbo_ext::js::string(d.get("message")),
            code: d.get("code").and_then(Value::as_str).map(str::to_string),
        });
    }
    Ok(Some(v.get("ok").cloned().unwrap_or(Value::Null)))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let Some(v) = B64.iter().position(|x| *x == c) else {
            continue;
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Un valore di una cella da node-host: `{ $buffer }` sono byte
pub fn raw(v: Value) -> Raw {
    if let Value::Object(m) = &v
        && m.len() == 1
        && let Some(Value::String(b)) = m.get("$buffer")
    {
        return Raw::Bytes(b64_decode(b));
    }
    Raw::Value(v)
}

pub fn to_js(r: &Raw) -> Value {
    match r {
        Raw::Bytes(b) => json!({ "$buffer": b64_encode(b) }),
        Raw::Value(v) => v.clone(),
    }
}

/// Un oggetto tenuto da node-host: si dimentica quando Rust non lo usa più
struct Handle {
    ctx: Arc<dyn Ctx>,
    id: String,
    value: Value,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(h) = self.value["$handle"].as_u64() {
            let _ = self.ctx.provider_handle(CAPABILITY, &self.id, "drop", h);
        }
    }
}

impl JsEngine {
    pub fn new(ctx: Arc<dyn Ctx>, id: &str) -> JsEngine {
        JsEngine {
            ctx,
            id: id.to_string(),
            connection: OnceLock::new(),
            dialect: OnceLock::new(),
        }
    }

    fn invoke(&self, path: &str, args: Option<Vec<Value>>, handle: bool) -> EResult<Option<Value>> {
        let mut req = Map::new();
        req.insert("path".into(), json!(path));
        if let Some(a) = args {
            req.insert("args".into(), Value::Array(a));
        }
        if handle {
            req.insert("handle".into(), json!(true));
        }
        answer(
            self.ctx
                .provider_invoke(CAPABILITY, &self.id, Value::Object(req))?,
        )
    }

    /// Un metodo che deve esserci
    fn call(&self, path: &str, args: Vec<Value>) -> EResult<Value> {
        self.invoke(path, Some(args), false)?.ok_or_else(|| {
            EngineError::Api(Error::internal(format!(
                "il motore {} non ha {path}()",
                self.id
            )))
        })
    }

    fn call_text(&self, path: &str, args: Vec<Value>) -> EResult<String> {
        Ok(kelbo_ext::js::string(Some(&self.call(path, args)?)))
    }

    fn get(&self, path: &str) -> EResult<Option<Value>> {
        self.invoke(path, None, false)
    }

    fn keep(self: &Arc<Self>, path: &str, args: Vec<Value>) -> EResult<Handle> {
        let v = self.invoke(path, Some(args), true)?.ok_or_else(|| {
            EngineError::Api(Error::internal(format!(
                "il motore {} non ha {path}()",
                self.id
            )))
        })?;
        Ok(Handle {
            ctx: self.ctx.clone(),
            id: self.id.clone(),
            value: v,
        })
    }
}

/// Riferimento condiviso al motore, per pool e sessioni
pub struct Shared(Arc<JsEngine>);

impl Shared {
    pub fn new(ctx: Arc<dyn Ctx>, id: &str) -> Shared {
        Shared(Arc::new(JsEngine::new(ctx, id)))
    }
}

struct JsPool {
    engine: Arc<JsEngine>,
    pool: Handle,
}

struct JsSession {
    engine: Arc<JsEngine>,
    pool: Value,
    session: Handle,
}

impl Drop for JsSession {
    fn drop(&mut self) {
        let _ = self
            .engine
            .call("release", vec![self.session.value.clone()]);
    }
}

impl Session for JsSession {
    fn execute(&mut self, sql: &str, limit: usize) -> EResult<Value> {
        self.engine.call(
            "execute",
            vec![
                self.pool.clone(),
                json!(sql),
                json!(limit),
                json!({ "session": self.session.value }),
            ],
        )
    }
}

fn list(v: Value) -> Vec<Value> {
    match v {
        Value::Array(l) => l,
        _ => vec![],
    }
}

fn field_name(f: &Value) -> String {
    match f {
        Value::String(s) => s.clone(),
        other => kelbo_ext::js::string(other.get("name")),
    }
}

impl Pool for JsPool {
    fn close(&self) {
        let _ = self.engine.call("closePool", vec![self.pool.value.clone()]);
    }

    fn acquire(&self) -> EResult<Box<dyn Session>> {
        let session = self.engine.keep("acquire", vec![self.pool.value.clone()])?;
        Ok(Box::new(JsSession {
            engine: self.engine.clone(),
            pool: self.pool.value.clone(),
            session,
        }))
    }

    fn query(&self, sql: &str, params: &[Value]) -> EResult<Rows> {
        let r = self.engine.call(
            "query",
            vec![
                self.pool.value.clone(),
                json!(sql),
                json!(params),
                json!({ "rowsAsArray": true }),
            ],
        )?;
        let fields: Vec<String> = r["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .map(field_name)
            .collect();
        let rows = list(r["rows"].clone())
            .into_iter()
            .map(|row| match row {
                Value::Array(cells) => cells.into_iter().map(raw).collect(),
                // un motore che non rispetta rowsAsArray: i valori nell'ordine dei campi
                Value::Object(m) => {
                    if fields.is_empty() {
                        m.into_iter().map(|(_, v)| raw(v)).collect()
                    } else {
                        fields
                            .iter()
                            .map(|f| raw(m.get(f).cloned().unwrap_or(Value::Null)))
                            .collect()
                    }
                }
                other => vec![raw(other)],
            })
            .collect();
        Ok(Rows { fields, rows })
    }

    fn execute(&self, sql: &str, limit: usize, read_only: bool) -> EResult<Value> {
        let mut args = vec![self.pool.value.clone(), json!(sql), json!(limit)];
        if read_only {
            args.push(json!({ "readOnly": true }));
        }
        self.engine.call("execute", args)
    }

    fn transaction(&self, statements: &[String]) -> EResult<f64> {
        let v = self.engine.call(
            "transaction",
            vec![self.pool.value.clone(), json!(statements)],
        )?;
        Ok(kelbo_ext::js::number(Some(&v)).unwrap_or(0.0))
    }

    fn stream(
        &self,
        sql: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()> {
        let it = self.engine.keep(
            "stream",
            vec![self.pool.value.clone(), json!(sql), json!(params)],
        )?;
        let Some(h) = it.value["$handle"].as_u64() else {
            return Ok(());
        };
        loop {
            let step = self
                .engine
                .ctx
                .provider_handle(CAPABILITY, &self.engine.id, "next", h)?;
            if let Some(e) = step.get("error") {
                answer(json!({ "error": e }))?;
            }
            if step["done"] == true {
                return Ok(());
            }
            let item = match step["value"].clone() {
                Value::Array(cells) => StreamItem::Row(cells.into_iter().map(raw).collect()),
                v => StreamItem::Fields(
                    v["fields"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(field_name)
                        .collect(),
                ),
            };
            if !sink(item) {
                return Ok(()); // il drop di `it` chiude il generatore
            }
        }
    }

    fn list_databases(&self, read_only: bool) -> EResult<Vec<Value>> {
        let mut args = vec![self.pool.value.clone()];
        if read_only {
            args.push(json!({ "readOnly": true }));
        }
        Ok(list(self.engine.call("listDatabases", args)?))
    }

    fn list_tables(&self, db: &str) -> EResult<Vec<Value>> {
        Ok(list(self.engine.call(
            "listTables",
            vec![self.pool.value.clone(), json!(db)],
        )?))
    }

    fn columns(&self, db: &str, table: &str) -> EResult<Vec<Value>> {
        Ok(list(self.engine.call(
            "columns",
            vec![self.pool.value.clone(), json!(db), json!(table)],
        )?))
    }

    fn table_info(&self, db: &str, table: &str) -> EResult<Value> {
        self.engine.call(
            "tableInfo",
            vec![self.pool.value.clone(), json!(db), json!(table)],
        )
    }

    fn create_table_text(&self, db: &str, table: &str) -> EResult<String> {
        self.engine.call_text(
            "createTableText",
            vec![self.pool.value.clone(), json!(db), json!(table)],
        )
    }

    fn introspect(&self, db: &str, tables: Option<&[String]>) -> EResult<Value> {
        let t = tables.map_or(Value::Null, |t| json!(t));
        self.engine
            .call("introspect", vec![self.pool.value.clone(), json!(db), t])
    }
}

impl Engine for Shared {
    fn driver(&self) -> Value {
        match self.0.invoke("driver", Some(vec![]), false) {
            Ok(Some(v)) if kelbo_ext::js::truthy(Some(&v)) => v,
            _ => Value::Null,
        }
    }

    fn connection(&self) -> Value {
        self.0
            .connection
            .get_or_init(|| {
                self.0
                    .get("connection")
                    .ok()
                    .flatten()
                    .unwrap_or(Value::Null)
            })
            .clone()
    }

    fn dialect(&self) -> Value {
        self.0
            .dialect
            .get_or_init(|| self.0.get("dialect").ok().flatten().unwrap_or(Value::Null))
            .clone()
    }

    fn default_schema(&self, conn: &Value) -> EResult<Option<String>> {
        let v = match self.0.get("defaultSchema")? {
            Some(f) if f.get("$function") == Some(&json!(true)) => {
                self.0.call("defaultSchema", vec![conn.clone()])?
            }
            Some(v) => v,
            None => return Ok(None),
        };
        Ok(kelbo_ext::js::truthy(Some(&v)).then(|| kelbo_ext::js::string(Some(&v))))
    }

    fn create_pool(&self, options: &Value, read_only: bool) -> EResult<Arc<dyn Pool>> {
        let pool = self.0.keep(
            "createPool",
            vec![options.clone(), json!({ "readOnly": read_only })],
        )?;
        Ok(Arc::new(JsPool {
            engine: self.0.clone(),
            pool,
        }))
    }

    fn test(&self, options: &Value) -> EResult<Value> {
        self.0.call("test", vec![options.clone()])
    }

    fn classify(&self, sql: Option<&Value>) -> EResult<Value> {
        self.0
            .call("sql.classify", vec![sql.cloned().unwrap_or(Value::Null)])
    }
    fn split_statements(&self, sql: &str) -> EResult<Vec<Value>> {
        Ok(list(self.0.call("sql.splitStatements", vec![json!(sql)])?))
    }
    fn schema_change(&self, sql: &str) -> EResult<Value> {
        self.0.call("sql.schemaChange", vec![json!(sql)])
    }
    fn describe_params(&self, sql: &str) -> EResult<Vec<Value>> {
        Ok(list(self.0.call("sql.describeParams", vec![json!(sql)])?))
    }
    fn bind_params(&self, sql: &str, values: &Map<String, Value>) -> EResult<Value> {
        self.0.call(
            "sql.bindParams",
            vec![json!(sql), Value::Object(values.clone())],
        )
    }
    fn count_query(&self, sql: &str) -> EResult<Value> {
        self.0.call("sql.countQuery", vec![json!(sql)])
    }
    fn quote_id(&self, name: &str) -> EResult<String> {
        self.0.call_text("quoteId", vec![json!(name)])
    }
    fn qualify(&self, db: &str, table: &str) -> EResult<String> {
        self.0.call_text("qualify", vec![json!(db), json!(table)])
    }
    fn escape(&self, v: &Value) -> EResult<String> {
        self.0.call_text("escape", vec![v.clone()])
    }
    fn literal(&self, v: &Raw) -> EResult<String> {
        self.0.call_text("literal", vec![to_js(v)])
    }
    fn format(&self, template: &str, params: &[Value]) -> EResult<String> {
        self.0
            .call_text("format", vec![json!(template), json!(params)])
    }
    fn as_text(&self, column: &str) -> EResult<String> {
        self.0.call_text("asText", vec![json!(column)])
    }
    fn search(&self, column: &str) -> EResult<Option<String>> {
        match self.0.get("search")? {
            Some(f) if f.get("$function") == Some(&json!(true)) => {
                Ok(Some(self.0.call_text("search", vec![json!(column)])?))
            }
            _ => Ok(None),
        }
    }
    fn like_operator(&self) -> EResult<Option<String>> {
        Ok(self
            .0
            .get("likeOperator")?
            .filter(|v| kelbo_ext::js::truthy(Some(v)))
            .map(|v| kelbo_ext::js::string(Some(&v))))
    }
    fn page(
        &self,
        sql: &str,
        params: &[Value],
        limit: usize,
        offset: usize,
    ) -> EResult<(String, Vec<Value>)> {
        let r = self.0.call(
            "page",
            vec![json!(sql), json!(params), json!(limit), json!(offset)],
        )?;
        Ok((
            kelbo_ext::js::string(r.get("sql")),
            list(r["params"].clone()),
        ))
    }
    fn dml_insert(&self, from: &str, values: &Map<String, Value>) -> EResult<String> {
        self.0.call_text(
            "dml.insert",
            vec![json!(from), Value::Object(values.clone())],
        )
    }
    fn dml_update(
        &self,
        from: &str,
        values: &Map<String, Value>,
        key: &Map<String, Value>,
    ) -> EResult<String> {
        self.0.call_text(
            "dml.update",
            vec![
                json!(from),
                Value::Object(values.clone()),
                Value::Object(key.clone()),
            ],
        )
    }
    fn dml_delete(&self, from: &str, key: &Map<String, Value>) -> EResult<String> {
        self.0
            .call_text("dml.delete", vec![json!(from), Value::Object(key.clone())])
    }
    fn dml_delete_many(&self, from: &str, pk: &[String], keys: &[Value]) -> EResult<String> {
        self.0
            .call_text("dml.deleteMany", vec![json!(from), json!(pk), json!(keys)])
    }
    fn create_table_sql(&self, db: &str, definition: Option<&Value>) -> EResult<String> {
        self.0.call_text(
            "ddl.createTableSql",
            vec![json!(db), definition.cloned().unwrap_or(Value::Null)],
        )
    }
    fn schema_statements(&self, db: &str, operations: Option<&Value>) -> EResult<Vec<String>> {
        let v = self.0.call(
            "schema.statements",
            vec![json!(db), operations.cloned().unwrap_or(Value::Null)],
        )?;
        Ok(list(v)
            .iter()
            .map(|s| kelbo_ext::js::string(Some(s)))
            .collect())
    }
    fn schema_diff(&self, from: &Value, to: &Value, renames: &Value) -> EResult<Value> {
        self.0.call(
            "schema.diff",
            vec![from.clone(), to.clone(), renames.clone()],
        )
    }
    fn schema_destructive(&self, operations: &Value, before: &Value) -> EResult<Value> {
        self.0.call(
            "schema.destructive",
            vec![operations.clone(), before.clone()],
        )
    }
    fn schema_propose_name(&self, operations: &Value) -> EResult<Value> {
        self.0.call("schema.proposeName", vec![operations.clone()])
    }
}
