//! Motore MySQL/MariaDB della sezione Database (`engine.js`): connessioni e pool, esecuzione
//! con limite di righe, classificazione, quoting, metadati, DML e DDL generati. Le risposte sono
//! quelle che dava mysql2 (`dateStrings`, numeri grandi come testo).

use crate::proto::{self, Cell, Conn, DbError, Event, Field, Options};
use crate::{ddl, escape, introspect, ops, sql};
use kelbo_ext::js;
use kelbo_ext_db_client::engine::{
    EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem,
};
use kelbo_ext_db_client::jsval::js_stringify;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECTION_LIMIT: usize = 3;

const KEYWORDS: &str = "ADD ALL ALTER AND AS ASC AUTO_INCREMENT BETWEEN BIGINT BINARY BLOB BY CASCADE CASE CHAR CHARACTER CHARSET CHECK
COLLATE COLUMN COMMENT CONSTRAINT CREATE CROSS CURRENT_TIMESTAMP DATABASE DATE DATETIME DECIMAL DEFAULT DELETE DESC DESCRIBE DISTINCT DOUBLE DROP
ELSE END ENGINE ENUM EXISTS EXPLAIN FALSE FLOAT FOR FOREIGN FROM FULL GROUP HAVING IF IGNORE IN INDEX INNER INSERT INT INTEGER INTERVAL INTO
IS JOIN JSON KEY KEYS LEFT LIKE LIMIT LONGTEXT MEDIUMTEXT MODIFY NOT NULL OFFSET ON OR ORDER OUTER PRIMARY REFERENCES RENAME REPLACE RIGHT
SELECT SET SHOW SMALLINT TABLE TABLES TEXT THEN TIME TIMESTAMP TINYINT TRUE TRUNCATE UNION UNIQUE UNSIGNED UPDATE USING VALUES VARCHAR VIEW
WHEN WHERE WITH";

impl From<DbError> for EngineError {
    fn from(e: DbError) -> Self {
        EngineError::Db {
            message: e.message,
            code: e.code,
        }
    }
}

fn ddl_err(e: ddl::DdlError) -> EngineError {
    EngineError::Ddl {
        key: e.key,
        params: e.params,
    }
}

/// Valore di una cella come lo dava mysql2 (Buffer → byte)
fn raw(c: Cell) -> Raw {
    match c {
        Cell::Null => Raw::Value(Value::Null),
        Cell::Num(n) => Raw::Value(js::num(n)),
        Cell::Str(s) => Raw::Value(Value::String(s)),
        Cell::Bytes(b) => Raw::Bytes(b),
        Cell::Json(v) => Raw::Value(v),
    }
}

fn options(o: &Value) -> Options {
    let s = |k: &str| match o.get(k) {
        None | Some(Value::Null) => String::new(),
        v => js::string(v),
    };
    let database = Some(s("database")).filter(|d| !d.is_empty());
    let ms = js::number(o.get("connectTimeout"))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(10000.0);
    Options {
        host: Some(s("host"))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "localhost".into()),
        port: js::number(o.get("port"))
            .filter(|p| *p > 0.0 && *p < 65536.0)
            .map_or(3306, |p| p as u16),
        user: s("user"),
        password: s("password"),
        database,
        connect_timeout: Duration::from_millis(ms as u64),
    }
}

/// insertId: numero, testo oltre 2^53 (bigNumberStrings)
fn insert_id(n: u64) -> Value {
    if n > 9_007_199_254_740_991 {
        Value::String(n.to_string())
    } else {
        Value::from(n)
    }
}

/// changedRows dal testo dell'info ("Rows matched: 1  Changed: 1  Warnings: 0")
fn changed_rows(info: &str) -> u64 {
    let low = info.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let mut i = 0;
    while let Some(p) = low[i..].find("changed:") {
        let at = i + p;
        if at > 0 && bytes[at - 1].is_ascii_whitespace() {
            let rest = low[at + 8..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return digits.parse().unwrap_or(0);
            }
        }
        i = at + 8;
    }
    0
}

fn column_of(f: &Field) -> Value {
    let has = !f.org_table.is_empty();
    let or_null = |s: &str| {
        if s.is_empty() {
            Value::Null
        } else {
            Value::String(s.to_string())
        }
    };
    json!({
        "name": f.name,
        "table": or_null(&f.org_table),
        "db": if has { or_null(&f.schema) } else { Value::Null },
        "column": if has { or_null(&f.org_name) } else { Value::Null },
        "type": proto::type_name(f.column_type),
    })
}

/// Una connessione del pool, con il permesso di tornarci
struct Lease {
    conn: Option<Conn>,
    pool: Arc<Inner>,
}

impl Lease {
    fn conn(&mut self) -> &mut Conn {
        self.conn.as_mut().expect("connessione")
    }
    /// Chiude la connessione invece di rimetterla nel pool
    fn destroy(&mut self) {
        if let Some(mut c) = self.conn.take() {
            c.close();
        }
        self.pool.gone();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            self.pool.release(c);
        }
    }
}

struct State {
    idle: Vec<Conn>,
    open: usize,
    closed: bool,
}

struct Inner {
    opts: Options,
    read_only: bool,
    state: Mutex<State>,
    free: Condvar,
}

impl Inner {
    fn release(&self, c: Conn) {
        let mut s = self.state.lock().expect("pool");
        if c.broken || c.is_reading() || s.closed {
            s.open -= 1;
            drop(s);
            let mut c = c;
            c.close();
        } else {
            s.idle.push(c);
        }
        self.free.notify_one();
    }
    fn gone(&self) {
        let mut s = self.state.lock().expect("pool");
        s.open = s.open.saturating_sub(1);
        self.free.notify_one();
    }
}

/// Le connessioni di una connessione salvata e un database: fino a 3, create quando servono
pub struct MysqlPool {
    inner: Arc<Inner>,
}

impl MysqlPool {
    fn take(&self) -> EResult<Lease> {
        let inner = &self.inner;
        let mut s = inner.state.lock().expect("pool");
        loop {
            if s.closed {
                return Err(DbError::new("Pool is closed.", Some("POOL_CLOSED")).into());
            }
            while let Some(mut c) = s.idle.pop() {
                if c.alive() {
                    return Ok(Lease {
                        conn: Some(c),
                        pool: inner.clone(),
                    });
                }
                c.close();
                s.open -= 1;
            }
            if s.open < CONNECTION_LIMIT {
                s.open += 1;
                drop(s);
                let made = Conn::connect(&inner.opts).and_then(|mut c| {
                    // sola lettura anche lato server: una scrittura sfuggita al controllo fallisce
                    if inner.read_only {
                        c.query_all("SET SESSION TRANSACTION READ ONLY", None)?;
                    }
                    Ok(c)
                });
                return match made {
                    Ok(c) => Ok(Lease {
                        conn: Some(c),
                        pool: inner.clone(),
                    }),
                    Err(e) => {
                        inner.gone();
                        Err(e.into())
                    }
                };
            }
            s = inner.free.wait(s).expect("pool");
        }
    }
}

/// Un'istruzione dell'utente sulla connessione: `(risultato, la connessione va chiusa)`
fn run(c: &mut Conn, text: &str, limit: usize, session: bool) -> (EResult<Value>, bool) {
    let started = Instant::now();
    if let Err(e) = c.send_query(text, Some(QUERY_TIMEOUT)) {
        return (Err(e.into()), true);
    }
    let (mut fields, mut header, mut truncated) = (None::<Vec<Field>>, None, false);
    let mut rows: Vec<Value> = vec![];
    loop {
        match c.next_event() {
            Ok(None) => break,
            Ok(Some(Event::Fields(f))) => fields = Some(f),
            Ok(Some(Event::Ok(o))) => {
                if fields.is_none() {
                    header = Some(o);
                }
            }
            Ok(Some(Event::Row(r))) => {
                if rows.len() >= limit {
                    truncated = true;
                    if !session {
                        break; // il resto non serve: si chiude la connessione
                    }
                    continue;
                }
                rows.push(Value::Array(r.into_iter().map(|x| raw(x).cell()).collect()));
            }
            Err(e) => return (Err(e.into()), true),
        }
    }
    let ms = started.elapsed().as_millis() as u64;
    let out = match fields {
        Some(f) => json!({
            "kind": "rows", "ms": ms, "truncated": truncated, "rowCount": rows.len(),
            "columns": f.iter().map(column_of).collect::<Vec<_>>(),
            "rows": rows,
        }),
        None => {
            let h = header.unwrap_or_default();
            json!({
                "kind": "result", "ms": ms,
                "affectedRows": h.affected_rows, "changedRows": changed_rows(&h.info),
                "insertId": insert_id(h.insert_id), "warningStatus": h.warnings, "info": h.info,
            })
        }
    };
    (Ok(out), truncated && !session)
}

/// Lettura con parametri (`pool.query`): colonne e righe grezze
fn read(c: &mut Conn, text: &str, params: &[Value]) -> Result<Rows, DbError> {
    let (fields, rows, _) = c.query_all(&escape::format(text, params), None)?;
    Ok(Rows {
        fields: fields.into_iter().map(|f| f.name).collect(),
        rows: rows
            .into_iter()
            .map(|r| r.into_iter().map(raw).collect())
            .collect(),
    })
}

impl Pool for MysqlPool {
    fn close(&self) {
        let mut s = self.inner.state.lock().expect("pool");
        s.closed = true;
        for mut c in s.idle.drain(..) {
            c.quit();
        }
        self.inner.free.notify_all();
    }

    fn acquire(&self) -> EResult<Box<dyn Session>> {
        Ok(Box::new(MysqlSession {
            lease: self.take()?,
        }))
    }

    fn query(&self, text: &str, params: &[Value]) -> EResult<Rows> {
        let mut l = self.take()?;
        let out = read(l.conn(), text, params);
        if out.as_ref().is_err_and(|e| e.fatal) {
            l.destroy();
        }
        Ok(out?)
    }

    fn execute(&self, text: &str, limit: usize, read_only: bool) -> EResult<Value> {
        let mut l = self.take()?;
        if read_only && let Err(e) = l.conn().query_all("START TRANSACTION READ ONLY", None) {
            if e.fatal {
                l.destroy();
            }
            return Err(e.into());
        }
        let (out, destroy) = run(l.conn(), text, limit, false);
        if destroy || out.is_err() {
            l.destroy();
        } else if read_only {
            let _ = l.conn().query_all("ROLLBACK", None);
        }
        out
    }

    fn transaction(&self, statements: &[String]) -> EResult<f64> {
        let mut l = self.take()?;
        let c = l.conn();
        let mut run_all = || -> Result<f64, DbError> {
            c.query_all("START TRANSACTION", None)?;
            let mut affected = 0f64;
            for s in statements {
                let (_, _, ok) = c.query_all(s, Some(QUERY_TIMEOUT))?;
                affected += ok.map_or(0.0, |o| o.affected_rows as f64);
            }
            c.query_all("COMMIT", None)?;
            Ok(affected)
        };
        match run_all() {
            Ok(n) => Ok(n),
            Err(e) => {
                if l.conn().broken {
                    l.destroy();
                } else {
                    let _ = l.conn().query_all("ROLLBACK", None);
                }
                Err(e.into())
            }
        }
    }

    fn stream(
        &self,
        text: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()> {
        let mut l = self.take()?;
        let c = l.conn();
        let mut go = || -> Result<bool, DbError> {
            c.send_query(&escape::format(text, params), None)?;
            let mut announced = false;
            let mut names: Option<Vec<String>> = None;
            while let Some(ev) = c.next_event()? {
                match ev {
                    Event::Fields(f) => names = Some(f.into_iter().map(|f| f.name).collect()),
                    Event::Row(r) => {
                        if !announced {
                            announced = true;
                            if !sink(StreamItem::Fields(names.clone().unwrap_or_default())) {
                                return Ok(false);
                            }
                        }
                        if !sink(StreamItem::Row(r.into_iter().map(raw).collect())) {
                            return Ok(false);
                        }
                    }
                    Event::Ok(_) => {}
                }
            }
            Ok(announced || sink(StreamItem::Fields(names.unwrap_or_default())))
        };
        match go() {
            Ok(true) => Ok(()),
            Ok(false) => {
                l.destroy();
                Ok(())
            }
            Err(e) => {
                l.destroy();
                Err(e.into())
            }
        }
    }

    fn list_databases(&self, read_only: bool) -> EResult<Vec<Value>> {
        let r = self.execute("SHOW DATABASES", 10000, read_only)?;
        Ok(r["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| x[0].clone())
            .collect())
    }

    fn list_tables(&self, db: &str) -> EResult<Vec<Value>> {
        let rows = self.query(
            "SELECT TABLE_NAME AS name, TABLE_TYPE AS type, ENGINE AS engine, TABLE_ROWS AS rowsEstimate, TABLE_COMMENT AS comment
           FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
            &[json!(db)],
        )?;
        Ok(rows
            .objects()
            .into_iter()
            .map(|mut t| {
                let view = t.get("type").and_then(Value::as_str) == Some("VIEW");
                t.insert("view".into(), json!(view));
                Value::Object(t)
            })
            .collect())
    }

    fn columns(&self, db: &str, table: &str) -> EResult<Vec<Value>> {
        let rows = self.query(
            "SELECT COLUMN_NAME AS name, COLUMN_TYPE AS type, DATA_TYPE AS dataType, IS_NULLABLE = 'YES' AS nullable,
                COLUMN_KEY AS `key`, COLUMN_DEFAULT AS `default`, EXTRA AS extra
           FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
            &[json!(db), json!(table)],
        )?;
        Ok(rows
            .objects()
            .into_iter()
            .map(|c| Value::Object(nullable(c)))
            .collect())
    }

    fn table_info(&self, db: &str, table: &str) -> EResult<Value> {
        let p = [json!(db), json!(table)];
        let columns = self.query(
            "SELECT COLUMN_NAME AS name, COLUMN_TYPE AS type, IS_NULLABLE = 'YES' AS nullable, COLUMN_KEY AS `key`,
                                 COLUMN_DEFAULT AS `default`, EXTRA AS extra, COLUMN_COMMENT AS comment
                            FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
            &p,
        )?;
        let indexes = self.query(
            "SELECT INDEX_NAME AS name, NON_UNIQUE = 0 AS `unique`, GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX) AS columns
                            FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? GROUP BY INDEX_NAME, NON_UNIQUE",
            &p,
        )?;
        let fks = self.query(
            "SELECT CONSTRAINT_NAME AS name, GROUP_CONCAT(COLUMN_NAME ORDER BY ORDINAL_POSITION) AS columns,
                                 REFERENCED_TABLE_SCHEMA AS refDatabase, REFERENCED_TABLE_NAME AS refTable,
                                 GROUP_CONCAT(REFERENCED_COLUMN_NAME ORDER BY ORDINAL_POSITION) AS refColumns
                            FROM information_schema.KEY_COLUMN_USAGE
                           WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND REFERENCED_TABLE_NAME IS NOT NULL
                           GROUP BY CONSTRAINT_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME",
            &p,
        )?;
        let columns = columns.objects();
        if columns.is_empty() {
            return Ok(Value::Null);
        }
        let split = |v: Option<&Value>| -> Value {
            let s = js::string_or_undefined(v);
            json!(s.split(',').collect::<Vec<_>>())
        };
        let split_list = |list: Vec<Map<String, Value>>| -> Vec<Map<String, Value>> {
            list.into_iter()
                .map(|mut x| {
                    let cols = split(x.get("columns"));
                    x.insert("columns".into(), cols);
                    if js::truthy(x.get("refColumns")) {
                        let r = split(x.get("refColumns"));
                        x.insert("refColumns".into(), r);
                    }
                    x
                })
                .collect()
        };
        let indexes: Vec<Value> = split_list(indexes.objects())
            .into_iter()
            .map(|mut i| {
                let u = number_truthy(i.get("unique"));
                i.insert("unique".into(), json!(u));
                Value::Object(i)
            })
            .collect();
        Ok(json!({
            "columns": columns.into_iter().map(|c| Value::Object(nullable(c))).collect::<Vec<_>>(),
            "indexes": indexes,
            "foreignKeys": split_list(fks.objects()).into_iter().map(Value::Object).collect::<Vec<_>>(),
        }))
    }

    fn create_table_text(&self, db: &str, table: &str) -> EResult<String> {
        let rows = self.query(
            &format!(
                "SHOW CREATE TABLE {}.{}",
                ddl::quote_id(db),
                ddl::quote_id(table)
            ),
            &[],
        )?;
        let row = rows.objects().into_iter().next().unwrap_or_default();
        Ok(js::string_or_undefined(row.get("Create Table")))
    }

    fn introspect(&self, db: &str, tables: Option<&[String]>) -> EResult<Value> {
        let list: Option<Vec<Value>> = tables.map(|t| t.iter().map(|x| json!(x)).collect());
        let mut q = |text: &str| -> Result<Vec<Map<String, Value>>, EngineError> {
            Ok(self.query(text, &[])?.objects())
        };
        introspect::introspect(&mut q, &json!(db), list.as_deref())
    }
}

/// `!!Number(v)`
fn number_truthy(v: Option<&Value>) -> bool {
    let n = match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        v => js::number(v).unwrap_or(f64::NAN),
    };
    n != 0.0 && !n.is_nan()
}

fn nullable(mut c: Map<String, Value>) -> Map<String, Value> {
    let n = number_truthy(c.get("nullable"));
    c.insert("nullable".into(), json!(n));
    c
}

struct MysqlSession {
    lease: Lease,
}

impl Session for MysqlSession {
    fn execute(&mut self, text: &str, limit: usize) -> EResult<Value> {
        let (out, _) = run(self.lease.conn(), text, limit, true);
        out
    }
}

/// Il motore (`createMysqlEngine()`)
pub struct MysqlEngine;

fn keys(m: &Map<String, Value>) -> Vec<&String> {
    // Object.keys: prima gli indici numerici, in ordine
    let ordered = kelbo_ext_db_client::jsval::js_key_order(Value::Object(m.clone()));
    let names: Vec<String> = ordered
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    names
        .iter()
        .filter_map(|n| m.get_key_value(n).map(|(k, _)| k))
        .collect()
}

impl Engine for MysqlEngine {
    fn driver(&self) -> Value {
        json!({ "name": "kelbo-mysql", "version": env!("CARGO_PKG_VERSION") })
    }

    fn connection(&self) -> Value {
        json!({ "fields": ["host", "port", "user", "password", "database"], "defaultPort": 3306, "tunnel": true })
    }

    fn dialect(&self) -> Value {
        let keywords: Vec<&str> = KEYWORDS.split_whitespace().collect();
        json!({
            "quote": "`",
            "keywords": keywords,
            "schemas": false,
            "ddl": { "types": ddl::type_names(), "fkActions": ddl::FK_ACTIONS, "engines": ddl::ENGINES },
            "snippets": {
                "firstRows": "SELECT * FROM {table} LIMIT 100;",
                "count": "SELECT COUNT(*) AS {alias} FROM {table};",
                "showCreate": "SHOW CREATE TABLE {table};",
                "showCreateView": "SHOW CREATE VIEW {table};",
                "distinct": "SELECT DISTINCT {column} FROM {table} ORDER BY {column};",
            },
        })
    }

    fn create_pool(&self, o: &Value, read_only: bool) -> EResult<Arc<dyn Pool>> {
        Ok(Arc::new(MysqlPool {
            inner: Arc::new(Inner {
                opts: options(o),
                read_only,
                state: Mutex::new(State {
                    idle: vec![],
                    open: 0,
                    closed: false,
                }),
                free: Condvar::new(),
            }),
        }))
    }

    fn test(&self, o: &Value) -> EResult<Value> {
        let mut c = Conn::connect(&options(o))?;
        let rows = read(
            &mut c,
            "SELECT VERSION() AS version, CURRENT_USER() AS user, DATABASE() AS db",
            &[],
        );
        c.quit();
        Ok(Value::Object(
            rows?.objects().into_iter().next().unwrap_or_default(),
        ))
    }

    fn classify(&self, text: Option<&Value>) -> EResult<Value> {
        Ok(sql::classify(text))
    }
    fn split_statements(&self, text: &str) -> EResult<Vec<Value>> {
        Ok(sql::TEXT
            .split_statements(text)
            .iter()
            .map(|s| s.to_json())
            .collect())
    }
    fn schema_change(&self, text: &str) -> EResult<Value> {
        Ok(sql::schema_change(Some(&json!(text))))
    }
    fn describe_params(&self, text: &str) -> EResult<Vec<Value>> {
        Ok(sql::TEXT.describe_params(text))
    }
    fn bind_params(&self, text: &str, values: &Map<String, Value>) -> EResult<Value> {
        Ok(sql::TEXT.bind_params(text, Some(values), &|v| escape::escape(v)))
    }
    fn count_query(&self, text: &str) -> EResult<Value> {
        Ok(sql::TEXT.count_query(text).unwrap_or(Value::Null))
    }
    fn quote_id(&self, name: &str) -> EResult<String> {
        Ok(ddl::quote_id(name))
    }
    fn qualify(&self, db: &str, table: &str) -> EResult<String> {
        Ok(format!("{}.{}", ddl::quote_id(db), ddl::quote_id(table)))
    }
    fn escape(&self, v: &Value) -> EResult<String> {
        Ok(escape::escape(Some(v)))
    }
    fn literal(&self, v: &Raw) -> EResult<String> {
        Ok(match v {
            Raw::Bytes(b) => format!(
                "X'{}'",
                b.iter().map(|x| format!("{x:02x}")).collect::<String>()
            ),
            Raw::Value(j @ (Value::Object(_) | Value::Array(_))) => {
                escape::escape_string(&js_stringify(j))
            }
            Raw::Value(v) => escape::escape(Some(v)),
        })
    }
    fn format(&self, template: &str, params: &[Value]) -> EResult<String> {
        Ok(escape::format(template, params))
    }
    fn as_text(&self, column: &str) -> EResult<String> {
        Ok(format!("CAST({column} AS CHAR)"))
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
        let cols = keys(values);
        if cols.is_empty() {
            return Ok(format!("INSERT INTO {from} () VALUES ()"));
        }
        let names: Vec<String> = cols.iter().map(|c| ddl::quote_id(c)).collect();
        let marks = vec!["?"; cols.len()].join(", ");
        let vals: Vec<Value> = cols.iter().map(|c| values[*c].clone()).collect();
        Ok(escape::format(
            &format!("INSERT INTO {from} ({}) VALUES ({marks})", names.join(", ")),
            &vals,
        ))
    }
    fn dml_update(
        &self,
        from: &str,
        values: &Map<String, Value>,
        key: &Map<String, Value>,
    ) -> EResult<String> {
        let (cols, pk) = (keys(values), keys(key));
        let set: Vec<String> = cols
            .iter()
            .map(|c| format!("{} = ?", ddl::quote_id(c)))
            .collect();
        let cond: Vec<String> = pk
            .iter()
            .map(|c| format!("{} = ?", ddl::quote_id(c)))
            .collect();
        let mut vals: Vec<Value> = cols.iter().map(|c| values[*c].clone()).collect();
        vals.extend(pk.iter().map(|c| key[*c].clone()));
        Ok(escape::format(
            &format!(
                "UPDATE {from} SET {} WHERE {} LIMIT 1",
                set.join(", "),
                cond.join(" AND ")
            ),
            &vals,
        ))
    }
    fn dml_delete(&self, from: &str, key: &Map<String, Value>) -> EResult<String> {
        let pk = keys(key);
        let cond: Vec<String> = pk
            .iter()
            .map(|c| format!("{} = ?", ddl::quote_id(c)))
            .collect();
        let vals: Vec<Value> = pk.iter().map(|c| key[*c].clone()).collect();
        Ok(escape::format(
            &format!("DELETE FROM {from} WHERE {} LIMIT 1", cond.join(" AND ")),
            &vals,
        ))
    }
    fn dml_delete_many(&self, from: &str, pk: &[String], key_list: &[Value]) -> EResult<String> {
        let tuple = if pk.len() > 1 {
            format!(
                "({})",
                pk.iter()
                    .map(|c| ddl::quote_id(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            ddl::quote_id(pk.first().map_or("", String::as_str))
        };
        let one = if pk.len() > 1 {
            format!("({})", vec!["?"; pk.len()].join(", "))
        } else {
            "?".into()
        };
        let all = vec![one; key_list.len()].join(", ");
        let vals: Vec<Value> = key_list
            .iter()
            .flat_map(|k| pk.iter().map(|c| k.get(c).cloned().unwrap_or(Value::Null)))
            .collect();
        Ok(escape::format(
            &format!(
                "DELETE FROM {from} WHERE {tuple} IN ({all}) LIMIT {}",
                key_list.len()
            ),
            &vals,
        ))
    }

    fn create_table_sql(&self, db: &str, definition: Option<&Value>) -> EResult<String> {
        ddl::create_table_sql(Some(&json!(db)), definition.unwrap_or(&Value::Null)).map_err(ddl_err)
    }
    fn schema_statements(&self, db: &str, operations: Option<&Value>) -> EResult<Vec<String>> {
        ops::statements(Some(&json!(db)), operations).map_err(ddl_err)
    }
    fn schema_diff(&self, from: &Value, to: &Value, renames: &Value) -> EResult<Value> {
        Ok(ops::DIFF.diff(Some(from), Some(to), Some(renames)))
    }
    fn schema_destructive(&self, operations: &Value, before: &Value) -> EResult<Value> {
        let list = operations.as_array().cloned().unwrap_or_default();
        Ok(Value::Array(ops::DIFF.destructive(&list, Some(before))))
    }
    fn schema_propose_name(&self, operations: &Value) -> EResult<Value> {
        let list = operations.as_array().cloned().unwrap_or_default();
        Ok(ops::DIFF.propose_name(&list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn righe_cambiate_dall_info() {
        assert_eq!(changed_rows("Rows matched: 3  Changed: 2  Warnings: 0"), 2);
        assert_eq!(changed_rows("Records: 2  Duplicates: 0"), 0);
        assert_eq!(changed_rows(""), 0);
    }
}
