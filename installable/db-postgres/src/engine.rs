//! Motore PostgreSQL della sezione Database (`engine.js`). Il database è quello della
//! connessione; il livello sotto la connessione (database delle route e dell'albero) è lo
//! schema. Connessioni, valori, errori e transazioni come con `pg` e `pg-cursor` nella versione
//! JavaScript: al massimo 3 connessioni per pool, `statement_timeout` di 30 secondi, risultati
//! letti con un cursore fino al limite.

use crate::introspect::{self, text_array};
use crate::proto::{Conn, Field, Options as ConnOptions, Param, PgError, PgResult};
use crate::{ddl, sql, types};
use kelbo_ext::js;
use kelbo_ext_db_client::engine::{
    EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem,
};
use kelbo_ext_db_client::jsengine::raw as from_js;
use kelbo_ext_db_client::jsval::{js_key_order, js_stringify};
use kelbo_ext_db_client::schemadiff::{Options, SchemaDiff};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const QUERY_TIMEOUT_MS: u64 = 30000;
/// connessioni per pool (`max` di pg.Pool) e quanto resta aperta una connessione inattiva
const POOL_MAX: usize = 3;
const IDLE: Duration = Duration::from_secs(10);

const KEYWORDS: &str = "ALL ALTER AND ANY ARRAY AS ASC BETWEEN BIGINT BOOLEAN BY BYTEA CASCADE CASE CAST CHAR CHECK COLLATE COLUMN COMMENT CONSTRAINT
COPY CREATE CROSS CURRENT_DATE CURRENT_TIMESTAMP DATE DEFAULT DEFERRABLE DELETE DESC DISTINCT DO DOUBLE DROP ELSE END EXCEPT EXISTS EXPLAIN
FALSE FETCH FILTER FIRST FOR FOREIGN FROM FULL GENERATED GRANT GROUP HAVING IDENTITY ILIKE IN INDEX INNER INSERT INTEGER INTERSECT INTERVAL
INTO IS JOIN JSON JSONB KEY LATERAL LEFT LIKE LIMIT MATERIALIZED NOT NULL NUMERIC OFFSET ON ONLY OR ORDER OUTER OVER PARTITION PRECISION
PRIMARY REAL RECURSIVE REFERENCES RENAME RETURNING RIGHT ROWS SCHEMA SELECT SEQUENCE SET SHOW SIMILAR SMALLINT TABLE TEXT THEN TIME
TIMESTAMP TIMESTAMPTZ TO TRUE TRUNCATE TYPE UNION UNIQUE UPDATE USING UUID VALUES VARCHAR VIEW WHEN WHERE WINDOW WITH";

/// `errorInfo`: messaggio (con il dettaglio del server) e codice
fn pg_err(e: PgError) -> EngineError {
    let message = match e.detail.filter(|d| !d.is_empty()) {
        Some(d) if !e.message.is_empty() => format!("{} — {d}", e.message),
        Some(d) => d,
        None => e.message,
    };
    EngineError::Db {
        message,
        code: e.code,
    }
}

fn ddl_err(e: ddl::DdlError) -> EngineError {
    EngineError::Ddl {
        key: e.key,
        params: e.params,
    }
}

/// Un valore da legare come lo prepara pg (`prepareValue`)
fn param(v: &Value) -> Param {
    match v {
        Value::Null => Param::Null,
        Value::Bool(b) => Param::Text(b.to_string()),
        Value::Number(_) => Param::Text(js::string(Some(v))),
        Value::String(s) => Param::Text(s.clone()),
        Value::Array(a) => Param::Text(array_string(a)),
        o @ Value::Object(_) => match from_js(o.clone()) {
            Raw::Bytes(b) => Param::Bytes(b),
            Raw::Value(v) => Param::Text(js_stringify(&v)),
        },
    }
}

/// `arrayString` di pg: array di PostgreSQL con gli elementi tra virgolette
fn array_string(a: &[Value]) -> String {
    let esc = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let items: Vec<String> = a
        .iter()
        .map(|v| match v {
            Value::Null => "NULL".to_string(),
            Value::Array(inner) => array_string(inner),
            other => match param(other) {
                Param::Bytes(b) => {
                    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
                    format!("\\\\x{h}")
                }
                Param::Text(t) => esc(&t),
                Param::Null => "NULL".into(),
            },
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// `?` dei testi generati dal db-client → $1, $2… (fuori da stringhe e identificatori)
fn to_positional(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let (mut n, mut last) = (0, 0);
    for p in sql::TEXT
        .placeholders(text)
        .into_iter()
        .filter(|p| !p.named)
    {
        n += 1;
        out.extend(&chars[last..p.start]);
        out.push_str(&format!("${n}"));
        last = p.end;
    }
    out.extend(&chars[last..]);
    out
}

/// Le righe di un risultato come oggetti (le colonne con lo stesso nome: vale l'ultima)
fn objects(r: &PgResult) -> Vec<Map<String, Value>> {
    r.rows
        .iter()
        .map(|row| {
            let mut m = Map::new();
            for (f, v) in r.fields.iter().zip(row) {
                let v = match types::parse(f.type_oid, v.as_deref()) {
                    Raw::Value(v) => v,
                    b => b.cell(),
                };
                m.insert(f.name.clone(), v);
            }
            m
        })
        .collect()
}

fn cells(fields: &[Field], row: &[Option<Vec<u8>>]) -> Vec<Raw> {
    fields
        .iter()
        .zip(row)
        .map(|(f, v)| types::parse(f.type_oid, v.as_deref()))
        .collect()
}

/// Le opzioni di connessione da quelle della connessione salvata (`clientConfig`)
fn conn_options(o: &Value) -> ConnOptions {
    let host = match o.get("host") {
        Some(v) if js::truthy(Some(v)) => js::string(Some(v)),
        _ => "localhost".into(),
    };
    let port = js::number(o.get("port"))
        .filter(|p| *p > 0.0 && *p < 65536.0)
        .map_or(5432, |p| p as u16);
    let user = match o.get("user") {
        Some(v) if js::truthy(Some(v)) => js::string(Some(v)),
        _ => std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default(),
    };
    // `val('password')` di pg: un valore falso (anche '') vale null
    let password = match o.get("password") {
        v if js::truthy(v) => Some(js::string(v)),
        _ => None,
    };
    let database = match o.get("database") {
        Some(v) if js::truthy(Some(v)) => js::string(Some(v)),
        _ => "postgres".into(),
    };
    let connect_timeout = js::number(o.get("connectTimeout"))
        .filter(|t| *t > 0.0)
        .map(|t| Duration::from_millis(t as u64));
    ConnOptions {
        host,
        port,
        user,
        password,
        database,
        connect_timeout,
        startup: vec![
            ("application_name".into(), "Kelbo".into()),
            ("statement_timeout".into(), QUERY_TIMEOUT_MS.to_string()),
            // come pg-protocol: sempre, dopo gli altri parametri
            ("client_encoding".into(), "UTF8".into()),
        ],
    }
}

struct State {
    idle: Vec<(Conn, Instant)>,
    total: usize,
    closed: bool,
}

struct Inner {
    options: Value,
    read_only: bool,
    state: Mutex<State>,
    cv: Condvar,
}

/// Una connessione presa dal pool: torna al pool quando la si lascia andare
struct Lease {
    conn: Option<Conn>,
    pool: Arc<Inner>,
}

impl std::ops::Deref for Lease {
    type Target = Conn;
    fn deref(&self) -> &Conn {
        self.conn.as_ref().expect("connessione")
    }
}
impl std::ops::DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut Conn {
        self.conn.as_mut().expect("connessione")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(c) = self.conn.take() else { return };
        let mut st = self.pool.state.lock().expect("pool");
        if c.broken || st.closed {
            st.total -= 1;
        } else {
            st.idle.push((c, Instant::now()));
        }
        drop(st);
        self.pool.cv.notify_one();
    }
}

impl Inner {
    fn get(self: &Arc<Self>) -> EResult<Lease> {
        let mut st = self.state.lock().expect("pool");
        loop {
            // le connessioni inattive da più di 10 secondi si chiudono (idleTimeoutMillis)
            let before = st.idle.len();
            st.idle.retain(|(_, t)| t.elapsed() < IDLE);
            st.total -= before - st.idle.len();
            if let Some((c, _)) = st.idle.pop() {
                return Ok(Lease {
                    conn: Some(c),
                    pool: self.clone(),
                });
            }
            if st.total < POOL_MAX {
                st.total += 1;
                drop(st);
                return match self.open() {
                    Ok(c) => Ok(Lease {
                        conn: Some(c),
                        pool: self.clone(),
                    }),
                    Err(e) => {
                        self.state.lock().expect("pool").total -= 1;
                        self.cv.notify_one();
                        Err(e)
                    }
                };
            }
            st = self.cv.wait(st).expect("pool");
        }
    }

    /// Una connessione nuova con lo schema di lavoro e la sola lettura (`pool.on('connect')`)
    fn open(&self) -> EResult<Conn> {
        let mut c = Conn::connect(&conn_options(&self.options)).map_err(pg_err)?;
        if let Some(schema) = self.options.get("schema").filter(|s| js::truthy(Some(s))) {
            let _ = c.simple(&format!(
                "SET search_path TO {}, public",
                ddl::quote_id(&js::string(Some(schema)))
            ));
        }
        if self.read_only {
            let _ = c.simple("SET default_transaction_read_only = on");
        }
        Ok(c)
    }

    /// `pool.query(text, params)`: senza parametri una query semplice
    fn query(&self, c: &mut Conn, text: &str, params: &[Value]) -> EResult<PgResult> {
        if params.is_empty() {
            let mut all = c.simple(text).map_err(pg_err)?;
            return Ok(all.pop().unwrap_or_default());
        }
        let ps: Vec<Param> = params.iter().map(param).collect();
        c.extended(text, &ps).map_err(pg_err)
    }
}

/// Lettura interna con parametri (metadati): righe come oggetti
fn read(c: &mut Conn, text: &str, params: &[Param]) -> EResult<Vec<Map<String, Value>>> {
    let r = if params.is_empty() {
        c.simple(text).map_err(pg_err)?.pop().unwrap_or_default()
    } else {
        c.extended(text, params).map_err(pg_err)?
    };
    Ok(objects(&r))
}

/// Origine delle colonne di un risultato (tabella e colonna reali) per renderlo modificabile
fn origins(c: &mut Conn, fields: &[Field]) -> EResult<HashMap<(u32, i16), Map<String, Value>>> {
    let mut ids: Vec<u32> = vec![];
    for f in fields {
        if f.table != 0 && !ids.contains(&f.table) {
            ids.push(f.table);
        }
    }
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let list: Vec<String> = ids.iter().map(u32::to_string).collect();
    let rows = read(
        c,
        "SELECT c.oid::int AS oid, n.nspname AS schema, c.relname AS table, a.attnum AS num, a.attname AS name
         FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.oid = ANY($1::oid[]) AND a.attnum > 0",
        &[text_array(&list)],
    )?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let oid = js::number(r.get("oid")).unwrap_or(0.0) as u32;
            let num = js::number(r.get("num")).unwrap_or(0.0) as i16;
            ((oid, num), r)
        })
        .collect())
}

fn ms(s: Instant) -> u64 {
    s.elapsed().as_millis() as u64
}

/// Un'istruzione con le righe lette fino al limite (cursore); read_only: transazione READ ONLY
/// annullata alla fine. Più istruzioni (DDL generato dal designer): in una transazione.
fn execute(c: &mut Conn, text: &str, limit: usize, read_only: bool) -> EResult<Value> {
    let started = Instant::now();
    if sql::TEXT.split_statements(text).len() > 1 {
        c.simple("BEGIN").map_err(pg_err)?;
        if let Err(e) = c.simple(text) {
            let _ = c.simple("ROLLBACK");
            return Err(pg_err(e));
        }
        c.simple("COMMIT").map_err(pg_err)?;
        return Ok(
            json!({ "kind": "result", "ms": ms(started), "affectedRows": 0, "changedRows": null, "insertId": null, "warningStatus": 0, "info": "" }),
        );
    }
    let r = (|| -> EResult<Value> {
        if read_only {
            c.simple("BEGIN READ ONLY").map_err(pg_err)?;
        }
        let max = i32::try_from(limit + 1).unwrap_or(i32::MAX);
        let result = c.first_rows(text, max).map_err(pg_err)?;
        let took = ms(started);
        if !result.fields.is_empty() {
            let truncated = result.rows.len() > limit;
            let from = origins(c, &result.fields).unwrap_or_default();
            let columns: Vec<Value> = result
                .fields
                .iter()
                .map(|f| {
                    let o = (f.table != 0)
                        .then(|| from.get(&(f.table, f.column)))
                        .flatten();
                    let pick = |k: &str| {
                        o.and_then(|o| o.get(k))
                            .filter(|v| js::truthy(Some(v)))
                            .cloned()
                            .unwrap_or(Value::Null)
                    };
                    json!({
                        "name": f.name, "table": pick("table"), "db": pick("schema"),
                        "column": pick("name"), "type": types::type_name(f.type_oid),
                    })
                })
                .collect();
            let rows: Vec<Value> = result
                .rows
                .iter()
                .take(limit)
                .map(|r| Value::Array(cells(&result.fields, r).iter().map(Raw::cell).collect()))
                .collect();
            return Ok(json!({
                "kind": "rows", "ms": took, "truncated": truncated, "rowCount": rows.len(),
                "columns": columns, "rows": rows,
            }));
        }
        Ok(json!({
            "kind": "result", "ms": took, "affectedRows": result.row_count.unwrap_or(0),
            "changedRows": null, "insertId": null, "warningStatus": 0,
            "info": result.command.unwrap_or_default(),
        }))
    })();
    if read_only {
        let _ = c.simple("ROLLBACK");
    }
    r
}

pub struct PgPool(Arc<Inner>);

struct PgSession(Lease);

impl Session for PgSession {
    fn execute(&mut self, sql: &str, limit: usize) -> EResult<Value> {
        execute(&mut self.0, sql, limit, false)
    }
}

impl PgPool {
    fn rows(&self, text: &str, params: &[Param]) -> EResult<Vec<Map<String, Value>>> {
        let mut c = self.0.get()?;
        discard_on_error(&mut c, |c| read(c, text, params))
    }
}

/// Come `pool.query` di pg-pool: la connessione di una query fallita non torna nel pool
/// (con lei se ne va anche un `SET` fatto dall'utente)
fn discard_on_error<T>(c: &mut Lease, f: impl FnOnce(&mut Conn) -> EResult<T>) -> EResult<T> {
    let r = f(c);
    if r.is_err() {
        c.broken = true;
    }
    r
}

impl Pool for PgPool {
    fn close(&self) {
        let mut st = self.0.state.lock().expect("pool");
        st.closed = true;
        let n = st.idle.len();
        st.idle.clear();
        st.total -= n;
    }

    fn acquire(&self) -> EResult<Box<dyn Session>> {
        Ok(Box::new(PgSession(self.0.get()?)))
    }

    fn query(&self, text: &str, params: &[Value]) -> EResult<Rows> {
        let mut c = self.0.get()?;
        let r = discard_on_error(&mut c, |c| self.0.query(c, &to_positional(text), params))?;
        Ok(Rows {
            fields: r.fields.iter().map(|f| f.name.clone()).collect(),
            rows: r.rows.iter().map(|row| cells(&r.fields, row)).collect(),
        })
    }

    fn execute(&self, text: &str, limit: usize, read_only: bool) -> EResult<Value> {
        let mut c = self.0.get()?;
        execute(&mut c, text, limit, read_only)
    }

    fn transaction(&self, statements: &[String]) -> EResult<f64> {
        let mut c = self.0.get()?;
        c.simple("BEGIN").map_err(pg_err)?;
        let mut affected = 0u64;
        for s in statements {
            match c.simple(s) {
                Ok(r) => {
                    if let [one] = r.as_slice() {
                        affected += one.row_count.unwrap_or(0);
                    }
                }
                Err(e) => {
                    let _ = c.simple("ROLLBACK");
                    return Err(pg_err(e));
                }
            }
        }
        if let Err(e) = c.simple("COMMIT") {
            let _ = c.simple("ROLLBACK");
            return Err(pg_err(e));
        }
        Ok(affected as f64)
    }

    // cursore a blocchi di 200: prima le colonne, poi una riga per volta
    fn stream(
        &self,
        text: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()> {
        let mut c = self.0.get()?;
        let ps: Vec<Param> = params.iter().map(param).collect();
        let mut fields: Vec<Field> = vec![];
        c.stream(&to_positional(text), &ps, 200, &mut |f, row| {
            if let Some(f) = f {
                fields = f.to_vec();
                return sink(StreamItem::Fields(
                    fields.iter().map(|x| x.name.clone()).collect(),
                ));
            }
            match row {
                Some(r) => sink(StreamItem::Row(cells(&fields, &r))),
                None => true,
            }
        })
        .map_err(pg_err)
    }

    fn list_databases(&self, _read_only: bool) -> EResult<Vec<Value>> {
        Ok(self
            .rows(
                r"SELECT nspname FROM pg_namespace
        WHERE nspname NOT LIKE 'pg\_toast%' AND nspname NOT LIKE 'pg\_temp%' ORDER BY nspname = 'public' DESC, nspname",
                &[],
            )?
            .into_iter()
            .map(|r| r.get("nspname").cloned().unwrap_or(Value::Null))
            .collect())
    }

    fn list_tables(&self, schema: &str) -> EResult<Vec<Value>> {
        let rows = self.rows(
            r#"SELECT c.relname AS name, CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'BASE TABLE' END AS type,
                NULL AS engine, CASE WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END AS "rowsEstimate", obj_description(c.oid, 'pg_class') AS comment
           FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') ORDER BY c.relname"#,
            &[Param::Text(schema.into())],
        )?;
        Ok(rows
            .into_iter()
            .map(|mut t| {
                let est = match t.get("rowsEstimate") {
                    None | Some(Value::Null) => Value::Null,
                    v => js::num(js::number(v).unwrap_or(f64::NAN)),
                };
                t.insert("rowsEstimate".into(), est);
                let view = js::string(t.get("type")).contains("VIEW");
                t.insert("view".into(), json!(view));
                Value::Object(t)
            })
            .collect())
    }

    fn columns(&self, schema: &str, table: &str) -> EResult<Vec<Value>> {
        Ok(self
            .rows(
                r#"SELECT c.column_name AS name, format_type(a.atttypid, a.atttypmod) AS type, c.data_type AS "dataType", c.is_nullable = 'YES' AS nullable,
                CASE WHEN EXISTS (SELECT 1 FROM pg_index ix WHERE ix.indrelid = a.attrelid AND ix.indisprimary AND a.attnum = ANY(ix.indkey)) THEN 'PRI' ELSE '' END AS key,
                c.column_default AS default, CASE WHEN c.is_identity = 'YES' THEN 'identity' ELSE '' END AS extra
           FROM information_schema.columns c
           JOIN pg_attribute a ON a.attrelid = format('%I.%I', c.table_schema, c.table_name)::regclass AND a.attname = c.column_name
          WHERE c.table_schema = $1 AND c.table_name = $2 ORDER BY c.ordinal_position"#,
                &[Param::Text(schema.into()), Param::Text(table.into())],
            )?
            .into_iter()
            .map(Value::Object)
            .collect())
    }

    fn table_info(&self, schema: &str, table: &str) -> EResult<Value> {
        let columns = match self.columns(schema, table) {
            Ok(c) => c,
            Err(EngineError::Db { code: Some(c), .. }) if c == "42P01" => vec![],
            Err(e) => return Err(e),
        };
        if columns.is_empty() {
            return Ok(Value::Null);
        }
        let tables = [table.to_string()];
        let model = self.introspect(schema, Some(&tables))?;
        let def = &model["tables"][table];
        let comments: HashMap<String, Value> = def["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let comment = c
                    .get("comment")
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!(""));
                (js::string(c.get("name")), comment)
            })
            .collect();
        let list = |k: &str| def[k].as_array().cloned().unwrap_or_default();
        let columns: Vec<Value> = columns
            .iter()
            .map(|c| {
                let name = js::string(c.get("name"));
                json!({
                    "name": c["name"], "type": c["type"], "nullable": c["nullable"], "key": c["key"],
                    "default": c["default"], "extra": c["extra"],
                    "comment": comments.get(&name).filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")),
                })
            })
            .collect();
        let mut indexes = vec![];
        if def["primaryKey"].as_array().is_some_and(|p| !p.is_empty()) {
            let name = if js::truthy(def.get("primaryKeyName")) {
                def["primaryKeyName"].clone()
            } else {
                json!(format!("{table}_pkey"))
            };
            indexes.push(json!({ "name": name, "unique": true, "columns": def["primaryKey"] }));
        }
        for i in list("indexes") {
            indexes
                .push(json!({ "name": i["name"], "unique": i["unique"], "columns": i["columns"] }));
        }
        let fks: Vec<Value> = list("foreignKeys")
            .iter()
            .map(|f| {
                let db = if js::truthy(f.get("refDatabase")) {
                    f["refDatabase"].clone()
                } else {
                    json!(schema)
                };
                json!({ "name": f["name"], "columns": f["columns"], "refDatabase": db, "refTable": f["refTable"], "refColumns": f["refColumns"] })
            })
            .collect();
        Ok(json!({ "columns": columns, "indexes": indexes, "foreignKeys": fks }))
    }

    // PostgreSQL non ha SHOW CREATE TABLE: lo si ricostruisce dalla struttura
    fn create_table_text(&self, schema: &str, table: &str) -> EResult<String> {
        let tables = [table.to_string()];
        let model = self.introspect(schema, Some(&tables))?;
        let Some(def) = model["tables"].get(table).and_then(Value::as_object) else {
            return Ok(format!("-- {table}: structure not available"));
        };
        let mut def = def.clone();
        let columns: Vec<Value> = def
            .get("columns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|mut c| {
                if js::truthy(c.get("unsupported")) {
                    c["type"] = json!("TEXT");
                    c.as_object_mut()
                        .expect("colonna")
                        .shift_remove("unsupported");
                }
                c
            })
            .collect();
        def.insert("name".into(), json!(table));
        def.insert("columns".into(), Value::Array(columns));
        ddl::create_table_sql(schema, Some(&Value::Object(def))).map_err(ddl_err)
    }

    fn introspect(&self, schema: &str, tables: Option<&[String]>) -> EResult<Value> {
        let mut c = self.0.get()?;
        introspect::introspect(
            &mut |t, p| discard_on_error(&mut c, |c| read(c, t, p)),
            schema,
            tables,
        )
    }
}

/// Confronto e avvisi comuni ai motori, con i tipi di PostgreSQL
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

pub struct PgEngine;

impl Engine for PgEngine {
    fn driver(&self) -> Value {
        json!({ "name": "kelbo-postgres", "version": env!("CARGO_PKG_VERSION") })
    }

    fn connection(&self) -> Value {
        json!({ "fields": ["host", "port", "user", "password", "database"], "defaultPort": 5432, "tunnel": true })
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
                    "decimalTypes": ["NUMERIC"], "temporalTypes": ["TIME", "TIMESTAMP", "TIMESTAMPTZ"], "valueTypes": [] },
            },
            "snippets": {
                "firstRows": "SELECT * FROM {table} LIMIT 100;",
                "count": "SELECT COUNT(*) AS {alias} FROM {table};",
                "distinct": "SELECT DISTINCT {column} FROM {table} ORDER BY {column};",
            },
        })
    }

    fn default_schema(&self, _conn: &Value) -> EResult<Option<String>> {
        Ok(Some("public".into()))
    }

    fn create_pool(&self, o: &Value, read_only: bool) -> EResult<Arc<dyn Pool>> {
        Ok(Arc::new(PgPool(Arc::new(Inner {
            options: o.clone(),
            read_only,
            state: Mutex::new(State {
                idle: vec![],
                total: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        }))))
    }

    fn test(&self, o: &Value) -> EResult<Value> {
        let mut c = Conn::connect(&conn_options(o)).map_err(pg_err)?;
        let rows = read(
            &mut c,
            "SELECT split_part(version(), ' on ', 1) AS version, current_user AS user, current_database() AS db",
            &[],
        )?;
        Ok(rows.into_iter().next().map_or(Value::Null, Value::Object))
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
        let chars: Vec<char> = template.chars().collect();
        let mut out = String::new();
        let (mut i, mut last) = (0, 0);
        for p in sql::TEXT
            .placeholders(template)
            .into_iter()
            .filter(|p| !p.named)
        {
            out.extend(&chars[last..p.start]);
            out.push_str(&ddl::literal(params.get(i)));
            i += 1;
            last = p.end;
        }
        out.extend(&chars[last..]);
        Ok(out)
    }
    fn as_text(&self, column: &str) -> EResult<String> {
        Ok(format!("{column}::text"))
    }
    // la ricerca non distingue maiuscole e minuscole, come in MySQL
    fn like_operator(&self) -> EResult<Option<String>> {
        Ok(Some("ILIKE".into()))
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
        let multi = pk.len() > 1;
        let cols: Vec<String> = pk.iter().map(|c| ddl::quote_id(c)).collect();
        let tuple = if multi {
            format!("({})", cols.join(", "))
        } else {
            cols.first()
                .cloned()
                .unwrap_or_else(|| ddl::quote_id("undefined"))
        };
        let one = |k: &Value| {
            if multi {
                let v: Vec<String> = pk.iter().map(|c| literal_of(k.get(c))).collect();
                format!("({})", v.join(", "))
            } else {
                literal_of(pk.first().and_then(|c| k.get(c)))
            }
        };
        let vals: Vec<String> = list.iter().map(one).collect();
        Ok(format!(
            "DELETE FROM {from} WHERE {tuple} IN ({})",
            vals.join(", ")
        ))
    }

    fn create_table_sql(&self, schema: &str, definition: Option<&Value>) -> EResult<String> {
        ddl::create_table_sql(schema, definition).map_err(ddl_err)
    }
    fn schema_statements(&self, schema: &str, operations: Option<&Value>) -> EResult<Vec<String>> {
        ddl::statements(schema, operations).map_err(ddl_err)
    }
    // la chiave primaria da togliere ha il nome letto dal database
    fn schema_diff(&self, from: &Value, to: &Value, renames: &Value) -> EResult<Value> {
        let mut r = DIFF.diff(Some(from), Some(to), Some(renames));
        if let Some(ops) = r["ops"].as_array_mut() {
            for op in ops.iter_mut() {
                if op["op"] != "drop_primary_key" {
                    continue;
                }
                let table = js::string(op.get("table"));
                let name = from["tables"][&table].get("primaryKeyName").cloned();
                let m = op.as_object_mut().expect("operazione");
                match name.filter(|n| !n.is_null()) {
                    Some(n) => {
                        m.insert("name".into(), n);
                    }
                    None => {
                        m.shift_remove("name");
                    }
                }
            }
        }
        Ok(r)
    }
    fn schema_destructive(&self, operations: &Value, before: &Value) -> EResult<Value> {
        let ops = operations.as_array().cloned().unwrap_or_default();
        Ok(Value::Array(DIFF.destructive(&ops, Some(before))))
    }
    fn schema_propose_name(&self, operations: &Value) -> EResult<Value> {
        let ops = operations.as_array().cloned().unwrap_or_default();
        Ok(DIFF.propose_name(&ops))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segnaposto_e_parametri() {
        assert_eq!(
            to_positional("SELECT * FROM t WHERE a = ? AND b = '?' AND c = ?"),
            "SELECT * FROM t WHERE a = $1 AND b = '?' AND c = $2"
        );
        assert_eq!(
            PgEngine
                .format(
                    "SELECT ? AS a, ? AS b, ? AS c",
                    &[json!("o'k"), json!(null), json!(true)]
                )
                .unwrap(),
            "SELECT 'o''k' AS a, NULL AS b, TRUE AS c"
        );
        assert_eq!(
            array_string(&[json!("a\"b"), json!(null), json!(1), json!([json!("x")])]),
            "{\"a\\\"b\",NULL,\"1\",{\"x\"}}"
        );
        assert!(matches!(param(&json!(false)), Param::Text(t) if t == "false"));
    }

    // l'ordine diverso non è una modifica (PostgreSQL non sposta le colonne); INT e INTEGER sono
    // lo stesso tipo
    #[test]
    fn confronto_senza_spostamenti() {
        let col = |name: &str, ty: &str| json!({ "name": name, "type": ty, "nullable": false, "default": { "kind": "none" } });
        let from =
            json!({ "tables": { "t": { "columns": [col("a", "INTEGER"), col("b", "INTEGER")] } } });
        let to =
            json!({ "tables": { "t": { "columns": [col("b", "INTEGER"), col("a", "INT")] } } });
        assert_eq!(
            PgEngine.schema_diff(&from, &to, &json!({})).unwrap()["ops"],
            json!([])
        );
    }
}
