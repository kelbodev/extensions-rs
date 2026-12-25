//! Motore SQLite della sezione Database (`engine.js`): un file .sqlite/.db aperto com'è (le
//! modifiche dell'applicazione si vedono subito), con SQLite incluso nell'eseguibile. Il livello
//! sotto la connessione è lo schema di SQLite: main e i database collegati con ATTACH. Valori,
//! errori e opzioni di apertura sono quelli di node:sqlite che usava la versione JavaScript.

use crate::{ddl, sql};
use kelbo_ext::js;
use kelbo_ext_db_client::engine::{
    EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem,
};
use kelbo_ext_db_client::jsengine::raw as from_js;
use kelbo_ext_db_client::jsval::js_key_order;
use kelbo_ext_db_client::schemadiff::{Options, SchemaDiff};
use rusqlite::config::DbConfig;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OpenFlags, Statement};
use serde_json::{Map, Value, json};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

pub type Fail = EngineError;

const KEYWORDS: &str = "ABORT ALL ALTER AND AS ASC ATTACH AUTOINCREMENT BEGIN BETWEEN BLOB BY CASCADE CASE CAST CHECK COLLATE COLUMN COMMIT CONFLICT
CONSTRAINT CREATE CROSS CURRENT_DATE CURRENT_TIMESTAMP DEFAULT DELETE DESC DETACH DISTINCT DROP ELSE END ESCAPE EXCEPT EXISTS EXPLAIN FOREIGN
FROM FULL GLOB GROUP HAVING IF IN INDEX INNER INSERT INTEGER INTERSECT INTO IS JOIN KEY LEFT LIKE LIMIT MATCH NOT NULL OFFSET ON OR ORDER
OUTER PRAGMA PRIMARY REAL REFERENCES REINDEX RENAME REPLACE RETURNING RIGHT ROLLBACK SELECT SET TABLE TEXT THEN TO TRANSACTION TRIGGER
UNION UNIQUE UPDATE USING VACUUM VALUES VIEW WHEN WHERE WITH WITHOUT";

/// Il valore intero più grande che un numero JavaScript rappresenta esattamente
const MAX_SAFE: i64 = 9_007_199_254_740_991;

fn db(message: impl Into<String>, code: Option<&str>) -> EngineError {
    EngineError::Db {
        message: message.into(),
        code: code.map(str::to_string),
    }
}

/// Errore del database come `errorInfo`: il codice esteso di SQLite (`SQLITE_2067`)
fn sql_err(e: rusqlite::Error) -> EngineError {
    match e {
        rusqlite::Error::SqliteFailure(f, msg) => {
            let message = msg.unwrap_or_else(|| f.to_string());
            db(message, Some(&format!("SQLITE_{}", f.extended_code)))
        }
        // errore di prepare: il messaggio di SQLite, senza il testo e la posizione aggiunti
        rusqlite::Error::SqlInputError { error, msg, .. } => {
            db(msg, Some(&format!("SQLITE_{}", error.extended_code)))
        }
        other => db(other.to_string(), None),
    }
}

fn ddl_err(e: ddl::DdlError) -> EngineError {
    EngineError::Ddl {
        key: e.key,
        params: e.params,
    }
}

/// Un valore letto: interi come numeri (oltre 2^53 un errore, come node:sqlite), binari come byte
fn read(v: ValueRef) -> EResult<Raw> {
    Ok(match v {
        ValueRef::Null => Raw::Value(Value::Null),
        ValueRef::Integer(i) if i.abs() > MAX_SAFE => {
            return Err(db(
                format!("Value is too large to be represented as a JavaScript number: {i}"),
                Some("ERR_OUT_OF_RANGE"),
            ));
        }
        ValueRef::Integer(i) => Raw::Value(json!(i)),
        ValueRef::Real(f) => Raw::Value(js::num(f)),
        ValueRef::Text(t) => Raw::Value(Value::String(String::from_utf8_lossy(t).into_owned())),
        ValueRef::Blob(b) => Raw::Bytes(b.to_vec()),
    })
}

/// Parametri come li lega node:sqlite: numeri come REAL, `{ $buffer }` come BLOB
fn bind(st: &mut Statement, params: &[Value]) -> EResult<()> {
    for (i, p) in params.iter().enumerate() {
        let v = match p {
            Value::Null => SqlValue::Null,
            Value::Number(n) => SqlValue::Real(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => SqlValue::Text(s.clone()),
            Value::Bool(_) => {
                return Err(db(
                    format!(
                        "Provided value cannot be bound to SQLite parameter {}.",
                        i + 1
                    ),
                    Some("ERR_INVALID_ARG_TYPE"),
                ));
            }
            other => match from_js(other.clone()) {
                Raw::Bytes(b) => SqlValue::Blob(b),
                Raw::Value(_) => SqlValue::Null,
            },
        };
        st.raw_bind_parameter(i + 1, v).map_err(sql_err)?;
    }
    Ok(())
}

/// Esegue fino in fondo (`run()`): righe toccate
fn run(conn: &Connection, st: &mut Statement) -> EResult<u64> {
    let mut rows = st.raw_query();
    while rows.next().map_err(sql_err)?.is_some() {}
    Ok(conn.changes())
}

fn names(st: &Statement) -> Vec<String> {
    st.column_names().iter().map(|s| (*s).to_string()).collect()
}

/// `path.basename(file)`
fn basename(file: &str) -> String {
    let seps: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let t = file.trim_end_matches(seps);
    t.rsplit(seps).next().unwrap_or("").to_string()
}

fn open(file: &str, read_only: bool) -> EResult<Connection> {
    if file.is_empty() {
        return Err(db("no file", Some("SQLITE_CANTOPEN")));
    }
    if !std::path::Path::new(file).is_file() {
        return Err(db(
            format!("file not found: {file}"),
            Some("SQLITE_CANTOPEN"),
        ));
    }
    let mode = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    };
    let c = Connection::open_with_flags(file, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(sql_err)?;
    // come DatabaseSync: chiavi esterne attive, stringhe solo tra apici singoli
    c.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, true)
        .map_err(sql_err)?;
    c.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)
        .map_err(sql_err)?;
    c.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)
        .map_err(sql_err)?;
    c.execute_batch("PRAGMA busy_timeout = 5000")
        .map_err(sql_err)?;
    Ok(c)
}

struct Inner {
    file: String,
    read_only: bool,
    /// Il database aperto alla prima richiesta (una sola connessione)
    conn: Mutex<Option<Connection>>,
}

impl Inner {
    fn with<T>(&self, f: impl FnOnce(&Connection) -> EResult<T>) -> EResult<T> {
        let mut g = self.conn.lock().expect("sqlite");
        if g.is_none() {
            *g = Some(open(&self.file, self.read_only)?);
        }
        f(g.as_ref().expect("aperto"))
    }

    /// Righe come oggetti (le colonne con lo stesso nome: l'ultima)
    fn rows(&self, text: &str, params: &[Value]) -> EResult<Vec<Map<String, Value>>> {
        self.with(|c| rows_of(c, text, params))
    }

    fn query(&self, text: &str, params: &[Value]) -> EResult<Rows> {
        self.with(|c| {
            let mut st = c.prepare(text).map_err(sql_err)?;
            let fields = names(&st);
            bind(&mut st, params)?;
            let n = st.column_count();
            let mut out = vec![];
            let mut rows = st.raw_query();
            while let Some(r) = rows.next().map_err(sql_err)? {
                // Object.values della riga di node:sqlite: un valore per nome, prima gli indici
                let mut m = Map::new();
                for (i, name) in fields.iter().enumerate().take(n) {
                    let v = read(r.get_ref(i).map_err(sql_err)?)?;
                    m.insert(name.clone(), v.cell());
                }
                let Value::Object(m) = js_key_order(Value::Object(m)) else {
                    unreachable!()
                };
                out.push(m.into_iter().map(|(_, v)| Raw::Value(v)).collect());
            }
            Ok(Rows { fields, rows: out })
        })
    }

    fn execute(&self, text: &str, limit: usize, read_only: bool) -> EResult<Value> {
        self.with(|c| {
            let started = Instant::now();
            let ms = |s: Instant| s.elapsed().as_millis() as u64;
            if sql::TEXT.split_statements(text).len() > 1 {
                exec_many(c, text)?;
                return Ok(json!({ "kind": "result", "ms": ms(started), "affectedRows": 0, "changedRows": null, "insertId": null, "warningStatus": 0, "info": "" }));
            }
            if read_only {
                c.execute_batch("BEGIN").map_err(sql_err)?;
            }
            let r = (|| {
                let mut st = c.prepare(text).map_err(sql_err)?;
                if st.column_count() > 0 {
                    let columns: Vec<Value> = st
                        .columns_with_metadata()
                        .iter()
                        .zip(st.columns())
                        .map(|(m, col)| {
                            let table = m.table_name().filter(|t| !t.is_empty());
                            json!({
                                "name": m.name(),
                                "table": table,
                                "db": if table.is_some() { m.database_name().filter(|d| !d.is_empty()) } else { None },
                                "column": m.origin_name().filter(|c| !c.is_empty()),
                                "type": col.decl_type().unwrap_or(""),
                            })
                        })
                        .collect();
                    let n = st.column_count();
                    let mut out = vec![];
                    let mut truncated = false;
                    let mut rows = st.raw_query();
                    while let Some(r) = rows.next().map_err(sql_err)? {
                        if out.len() >= limit {
                            truncated = true;
                            break;
                        }
                        let mut cells = vec![];
                        for i in 0..n {
                            cells.push(read(r.get_ref(i).map_err(sql_err)?)?.cell());
                        }
                        out.push(Value::Array(cells));
                    }
                    return Ok(json!({
                        "kind": "rows", "ms": ms(started), "truncated": truncated, "rowCount": out.len(),
                        "columns": columns, "rows": out,
                    }));
                }
                let changes = run(c, &mut st)?;
                let id = c.last_insert_rowid();
                Ok(json!({
                    "kind": "result", "ms": ms(started), "affectedRows": changes, "changedRows": null,
                    "insertId": if id != 0 { json!(id) } else { Value::Null }, "warningStatus": 0, "info": "",
                }))
            })();
            if read_only {
                let _ = c.execute_batch("ROLLBACK");
            }
            r
        })
    }
}

fn rows_of(c: &Connection, text: &str, params: &[Value]) -> EResult<Vec<Map<String, Value>>> {
    let mut st = c.prepare(text).map_err(sql_err)?;
    let fields = names(&st);
    bind(&mut st, params)?;
    let mut out = vec![];
    let mut rows = st.raw_query();
    while let Some(r) = rows.next().map_err(sql_err)? {
        let mut m = Map::new();
        for (i, name) in fields.iter().enumerate() {
            let v = match read(r.get_ref(i).map_err(sql_err)?)? {
                Raw::Value(v) => v,
                b => b.cell(),
            };
            m.insert(name.clone(), v);
        }
        out.push(m);
    }
    Ok(out)
}

/// Più istruzioni in un testo (DDL generato): così come sono se gestiscono la transazione,
/// altrimenti in una
fn exec_many(c: &Connection, text: &str) -> EResult<()> {
    static PRAGMA_FK: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)^\s*PRAGMA\s+foreign_keys").unwrap());
    static BEGIN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?im)^\s*BEGIN(?-u:\b)").unwrap());
    let own = PRAGMA_FK.is_match(text) || BEGIN.is_match(text);
    let body = if own {
        text.to_string()
    } else {
        format!("BEGIN;\n{text};\nCOMMIT")
    };
    if let Err(e) = c.execute_batch(&body) {
        let _ = c.execute_batch("ROLLBACK");
        if own {
            let _ = c.execute_batch("PRAGMA foreign_keys = ON");
        }
        return Err(sql_err(e));
    }
    Ok(())
}

pub struct SqlitePool(Arc<Inner>);

struct SqliteSession(Arc<Inner>);

impl Session for SqliteSession {
    fn execute(&mut self, sql: &str, limit: usize) -> EResult<Value> {
        self.0.execute(sql, limit, false)
    }
}

impl Pool for SqlitePool {
    fn close(&self) {
        self.0.conn.lock().expect("sqlite").take();
    }

    fn acquire(&self) -> EResult<Box<dyn Session>> {
        Ok(Box::new(SqliteSession(self.0.clone())))
    }

    fn query(&self, sql: &str, params: &[Value]) -> EResult<Rows> {
        self.0.query(sql, params)
    }

    fn execute(&self, sql: &str, limit: usize, read_only: bool) -> EResult<Value> {
        self.0.execute(sql, limit, read_only)
    }

    fn transaction(&self, statements: &[String]) -> EResult<f64> {
        self.0.with(|c| {
            c.execute_batch("BEGIN").map_err(sql_err)?;
            let r = (|| {
                let mut affected = 0u64;
                for s in statements {
                    let mut st = c.prepare(s).map_err(sql_err)?;
                    affected += run(c, &mut st)?;
                }
                c.execute_batch("COMMIT").map_err(sql_err)?;
                Ok(affected as f64)
            })();
            if r.is_err() {
                let _ = c.execute_batch("ROLLBACK");
            }
            r
        })
    }

    // una connessione a parte: le altre richieste non aspettano la fine dell'export
    fn stream(
        &self,
        sql: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()> {
        let c = open(&self.0.file, self.0.read_only)?;
        let mut st = c.prepare(sql).map_err(sql_err)?;
        if !sink(StreamItem::Fields(names(&st))) {
            return Ok(());
        }
        bind(&mut st, params)?;
        let n = st.column_count();
        let mut rows = st.raw_query();
        while let Some(r) = rows.next().map_err(sql_err)? {
            let mut cells = vec![];
            for i in 0..n {
                cells.push(read(r.get_ref(i).map_err(sql_err)?)?);
            }
            if !sink(StreamItem::Row(cells)) {
                break;
            }
        }
        Ok(())
    }

    fn list_databases(&self, _read_only: bool) -> EResult<Vec<Value>> {
        Ok(self
            .0
            .rows("PRAGMA database_list", &[])?
            .into_iter()
            .filter_map(|r| r.get("name").cloned())
            .filter(|n| n != "temp")
            .collect())
    }

    fn list_tables(&self, schema: &str) -> EResult<Vec<Value>> {
        let sql = format!(
            "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            ddl::quote_id(schema)
        );
        Ok(self
            .0
            .rows(&sql, &[])?
            .into_iter()
            .map(|t| {
                let view = t.get("type") == Some(&json!("view"));
                json!({
                    "name": t.get("name"), "type": if view { "VIEW" } else { "BASE TABLE" },
                    "engine": null, "rowsEstimate": null, "comment": "", "view": view,
                })
            })
            .collect())
    }

    fn columns(&self, schema: &str, table: &str) -> EResult<Vec<Value>> {
        let sql = format!(
            "PRAGMA {}.table_xinfo({})",
            ddl::quote_id(schema),
            ddl::literal(Some(&json!(table)))
        );
        Ok(self
            .0
            .rows(&sql, &[])?
            .into_iter()
            .filter(|c| !js::truthy(c.get("hidden")))
            .map(|c| {
                let ty = js::string_or_empty(c.get("type"));
                json!({
                    "name": c.get("name"), "type": ty,
                    "dataType": ddl::parse_type(&ty).ty.to_lowercase(),
                    "nullable": !js::truthy(c.get("notnull")),
                    "key": if js::truthy(c.get("pk")) { "PRI" } else { "" },
                    "default": c.get("dflt_value"), "extra": "",
                })
            })
            .collect())
    }

    fn table_info(&self, schema: &str, table: &str) -> EResult<Value> {
        let columns = self.columns(schema, table)?;
        if columns.is_empty() {
            return Ok(Value::Null);
        }
        let tables = [table.to_string()];
        let model = self.introspect(schema, Some(&tables))?;
        let def = &model["tables"][table];
        let list = |k: &str| def[k].as_array().cloned().unwrap_or_default();
        let columns: Vec<Value> = columns
            .into_iter()
            .map(|mut c| {
                let m = c.as_object_mut().expect("colonna");
                m.shift_remove("dataType");
                m.insert("comment".into(), json!(""));
                c
            })
            .collect();
        Ok(json!({
            "columns": columns,
            "indexes": list("indexes").iter().map(|i| json!({ "name": i["name"], "unique": i["unique"], "columns": i["columns"] })).collect::<Vec<_>>(),
            "foreignKeys": list("foreignKeys").iter().map(|f| json!({
                "name": f["name"], "columns": f["columns"], "refDatabase": schema,
                "refTable": f["refTable"], "refColumns": f["refColumns"],
            })).collect::<Vec<_>>(),
        }))
    }

    // il testo originale del CREATE TABLE, com'è nel file
    fn create_table_text(&self, schema: &str, table: &str) -> EResult<String> {
        let sql = format!(
            "SELECT sql FROM {}.sqlite_master WHERE type = 'table' AND name = ?",
            ddl::quote_id(schema)
        );
        let rows = self.0.rows(&sql, &[json!(table)])?;
        let text = rows.first().map(|r| js::string_or_empty(r.get("sql")));
        Ok(text
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("-- {table}")))
    }

    fn introspect(&self, schema: &str, tables: Option<&[String]>) -> EResult<Value> {
        self.0
            .with(|c| ddl::introspect(&mut |t| rows_of(c, t, &[]), schema, tables))
    }
}

/// Confronto e avvisi comuni ai motori, con i tipi di SQLite
static DIFF: LazyLock<SchemaDiff> = LazyLock::new(|| {
    SchemaDiff::new(Options {
        type_kinds: ddl::type_map(ddl::TYPES),
        positions: false,
        type_aliases: ddl::type_map(ddl::TYPE_ALIASES),
        fk_action: |a| {
            let v = js::string_or_empty(a).to_uppercase();
            if v.is_empty() { "NO ACTION".into() } else { v }
        },
    })
});

/// Modifiche che ALTER TABLE di SQLite non sa fare: una ricostruzione della tabella
const REBUILD: &[&str] = &[
    "modify_column",
    "add_primary_key",
    "drop_primary_key",
    "add_fk",
    "drop_fk",
];

/// Le operazioni dentro le ricostruzioni, come le vede schemaDiff
fn flat(ops: &Value) -> Vec<Value> {
    ops.as_array()
        .into_iter()
        .flatten()
        .flat_map(|op| {
            if op["op"] == "rebuild_table" {
                op["ops"].as_array().cloned().unwrap_or_default()
            } else {
                vec![op.clone()]
            }
        })
        .collect()
}

fn literal_of(v: Option<&Value>) -> String {
    ddl::literal(v)
}

/// Le chiavi nell'ordine di `Object.keys`
fn keys(m: &Map<String, Value>) -> Map<String, Value> {
    match js_key_order(Value::Object(m.clone())) {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

fn pairs(m: &Map<String, Value>, sep: &str) -> String {
    keys(m)
        .iter()
        .map(|(k, v)| format!("{} = {}", ddl::quote_id(k), literal_of(Some(v))))
        .collect::<Vec<_>>()
        .join(sep)
}

pub struct SqliteEngine;

impl Engine for SqliteEngine {
    fn driver(&self) -> Value {
        json!({ "name": "SQLite", "version": rusqlite::version() })
    }

    fn connection(&self) -> Value {
        json!({ "fields": ["file"], "tunnel": false })
    }

    fn dialect(&self) -> Value {
        let keywords: Vec<&str> = KEYWORDS.split_whitespace().collect();
        let types: Vec<&str> = ddl::TYPES.iter().map(|(t, _)| *t).collect();
        json!({
            "quote": "\"",
            "keywords": keywords,
            "schemas": true,
            "ddl": {
                "types": types, "fkActions": ddl::FK_ACTIONS, "engines": [],
                "features": { "unsigned": false, "onUpdate": false, "charset": false, "positions": false, "idType": "INTEGER",
                    "decimalTypes": ["NUMERIC"], "temporalTypes": [], "valueTypes": [] },
            },
            "snippets": {
                "firstRows": "SELECT * FROM {table} LIMIT 100;",
                "count": "SELECT COUNT(*) AS {alias} FROM {table};",
                "distinct": "SELECT DISTINCT {column} FROM {table} ORDER BY {column};",
            },
        })
    }

    fn default_schema(&self, _conn: &Value) -> EResult<Option<String>> {
        Ok(Some("main".into()))
    }

    fn create_pool(&self, o: &Value, read_only: bool) -> EResult<Arc<dyn Pool>> {
        Ok(Arc::new(SqlitePool(Arc::new(Inner {
            file: js::string(o.get("file")),
            read_only,
            conn: Mutex::new(None),
        }))))
    }

    fn test(&self, o: &Value) -> EResult<Value> {
        let file = js::string(o.get("file"));
        let c = open(&file, true)?;
        let version: String = c
            .query_row("SELECT sqlite_version() AS version", [], |r| r.get(0))
            .map_err(sql_err)?;
        Ok(json!({ "version": format!("SQLite {version}"), "user": "", "db": basename(&file) }))
    }

    fn classify(&self, s: Option<&Value>) -> EResult<Value> {
        Ok(sql::classify(s))
    }
    fn split_statements(&self, s: &str) -> EResult<Vec<Value>> {
        Ok(sql::TEXT
            .split_statements(s)
            .into_iter()
            .map(|x| json!({ "sql": x.sql, "start": x.start }))
            .collect())
    }
    fn schema_change(&self, s: &str) -> EResult<Value> {
        Ok(sql::schema_change(s))
    }
    fn describe_params(&self, s: &str) -> EResult<Vec<Value>> {
        Ok(sql::TEXT.describe_params(s))
    }
    fn bind_params(&self, s: &str, values: &Map<String, Value>) -> EResult<Value> {
        Ok(sql::TEXT.bind_params(s, Some(values), &literal_of))
    }
    fn count_query(&self, s: &str) -> EResult<Value> {
        Ok(sql::TEXT.count_query(s).unwrap_or(Value::Null))
    }
    fn quote_id(&self, name: &str) -> EResult<String> {
        Ok(ddl::quote_id(name))
    }
    fn qualify(&self, schema: &str, table: &str) -> EResult<String> {
        Ok(format!(
            "{}.{}",
            ddl::quote_id(schema),
            ddl::quote_id(table)
        ))
    }
    fn escape(&self, v: &Value) -> EResult<String> {
        Ok(ddl::literal(Some(v)))
    }
    fn literal(&self, v: &Raw) -> EResult<String> {
        Ok(ddl::literal_raw(v))
    }
    fn format(&self, template: &str, params: &[Value]) -> EResult<String> {
        let mut i = 0;
        let mut out = String::new();
        for ch in template.chars() {
            if ch == '?' {
                out.push_str(&ddl::literal(params.get(i)));
                i += 1;
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    }
    fn as_text(&self, column: &str) -> EResult<String> {
        Ok(format!("CAST({column} AS TEXT)"))
    }
    fn page(
        &self,
        text: &str,
        params: &[Value],
        limit: usize,
        offset: usize,
    ) -> EResult<(String, Vec<Value>)> {
        let mut p = params.to_vec();
        p.push(json!(limit));
        p.push(json!(offset));
        Ok((format!("{text} LIMIT ? OFFSET ?"), p))
    }

    fn dml_insert(&self, from: &str, values: &Map<String, Value>) -> EResult<String> {
        let v = keys(values);
        if v.is_empty() {
            return Ok(format!("INSERT INTO {from} DEFAULT VALUES"));
        }
        let cols: Vec<String> = v.keys().map(|c| ddl::quote_id(c)).collect();
        let vals: Vec<String> = v.values().map(|x| literal_of(Some(x))).collect();
        Ok(format!(
            "INSERT INTO {from} ({}) VALUES ({})",
            cols.join(", "),
            vals.join(", ")
        ))
    }
    fn dml_update(
        &self,
        from: &str,
        values: &Map<String, Value>,
        key: &Map<String, Value>,
    ) -> EResult<String> {
        Ok(format!(
            "UPDATE {from} SET {} WHERE {}",
            pairs(values, ", "),
            pairs(key, " AND ")
        ))
    }
    fn dml_delete(&self, from: &str, key: &Map<String, Value>) -> EResult<String> {
        Ok(format!("DELETE FROM {from} WHERE {}", pairs(key, " AND ")))
    }
    fn dml_delete_many(&self, from: &str, pk: &[String], list: &[Value]) -> EResult<String> {
        if pk.len() == 1 {
            let vals: Vec<String> = list.iter().map(|k| literal_of(k.get(&pk[0]))).collect();
            return Ok(format!(
                "DELETE FROM {from} WHERE {} IN ({})",
                ddl::quote_id(&pk[0]),
                vals.join(", ")
            ));
        }
        let cols: Vec<String> = pk.iter().map(|c| ddl::quote_id(c)).collect();
        let rows: Vec<String> = list
            .iter()
            .map(|k| {
                let v: Vec<String> = pk.iter().map(|c| literal_of(k.get(c))).collect();
                format!("({})", v.join(", "))
            })
            .collect();
        Ok(format!(
            "DELETE FROM {from} WHERE ({}) IN (VALUES {})",
            cols.join(", "),
            rows.join(", ")
        ))
    }

    fn create_table_sql(&self, schema: &str, definition: Option<&Value>) -> EResult<String> {
        ddl::create_table_sql(schema, definition).map_err(ddl_err)
    }
    fn schema_statements(&self, schema: &str, operations: Option<&Value>) -> EResult<Vec<String>> {
        ddl::statements(schema, operations).map_err(ddl_err)
    }
    fn schema_diff(&self, from: &Value, to: &Value, renames: &Value) -> EResult<Value> {
        let mut r = DIFF.diff(Some(from), Some(to), Some(renames));
        let ops = r["ops"].as_array().cloned().unwrap_or_default();
        let is_rebuild = |op: &Value| op["op"].as_str().is_some_and(|o| REBUILD.contains(&o));
        let rebuild: Vec<Value> = ops
            .iter()
            .filter(|op| is_rebuild(op))
            .map(|op| op["table"].clone())
            .collect();
        if rebuild.is_empty() {
            return Ok(r);
        }
        let mut out: Vec<Value> = vec![];
        for op in ops {
            let table = op["table"].clone();
            if !rebuild.contains(&table) {
                out.push(op);
                continue;
            }
            if let Some(r) = out
                .iter_mut()
                .find(|o| o["op"] == "rebuild_table" && o["table"] == table)
            {
                r["ops"].as_array_mut().expect("ops").push(op);
                continue;
            }
            let t = js::string(Some(&table));
            let before = &from["tables"][&t];
            let after = to["tables"][&t].clone();
            let old: Vec<Value> = before["columns"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| c["name"].clone())
                .collect();
            let mut columns = Map::new();
            for c in after["columns"].as_array().into_iter().flatten() {
                let name = js::string(c.get("name"));
                let key = format!("{t}.{name}");
                let was = match renames.get(&key) {
                    Some(w) if js::truthy(Some(w)) => w.clone(),
                    _ => c["name"].clone(),
                };
                if old.contains(&was) {
                    columns.insert(name, was);
                }
            }
            out.push(json!({ "op": "rebuild_table", "table": table, "definition": after, "columns": columns, "ops": [op] }));
        }
        r["ops"] = Value::Array(out);
        Ok(r)
    }
    fn schema_destructive(&self, operations: &Value, before: &Value) -> EResult<Value> {
        Ok(Value::Array(
            DIFF.destructive(&flat(operations), Some(before)),
        ))
    }
    fn schema_propose_name(&self, operations: &Value) -> EResult<Value> {
        Ok(DIFF.propose_name(&flat(operations)))
    }
}
