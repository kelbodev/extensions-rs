//! Motore Microsoft SQL Server della sezione Database (`engine.js`). Il database è quello della
//! connessione; il livello sotto la connessione è lo schema (dbo per primo). Connessioni,
//! valori, errori e transazioni come con `mssql` (tedious) nella versione JavaScript: al massimo
//! 3 connessioni per pool chiuse dopo 60 secondi di inattività, richieste di 30 secondi al
//! massimo, risultati letti fino al limite e poi annullati.

use crate::introspect::{self, columns_sql, type_label};
use crate::tds::{Conn, Event, Options as ConnOptions, TdsError};
use crate::types::{self, Column, Param, Val};
use crate::{ddl, sql};
use kelbo_ext::js;
use kelbo_ext_db_client::engine::{
    EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem,
};
use kelbo_ext_db_client::jsval::js_key_order;
use kelbo_ext_db_client::schemadiff::{Options, SchemaDiff};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const QUERY_TIMEOUT_MS: u64 = 30000;
/// connessioni per pool (`pool.max`) e quanto resta aperta una connessione inattiva
const POOL_MAX: usize = 3;
const IDLE: Duration = Duration::from_secs(60);

const KEYWORDS: &str = "ADD ALL ALTER AND ANY AS ASC BEGIN BETWEEN BIGINT BINARY BIT BY CASCADE CASE CAST CHAR CHECK COLUMN COMMIT CONSTRAINT CONVERT
CREATE CROSS CURRENT_TIMESTAMP DATE DATETIME DATETIME2 DECIMAL DECLARE DEFAULT DELETE DESC DISTINCT DROP ELSE END EXEC EXECUTE EXISTS FETCH
FOREIGN FROM FULL GO GROUP HAVING IDENTITY IF IN INDEX INNER INSERT INT INTO IS JOIN KEY LEFT LIKE MERGE NCHAR NEXT NOT NULL NUMERIC
NVARCHAR OFFSET ON ONLY OR ORDER OUTER OUTPUT OVER PARTITION PRIMARY REFERENCES ROLLBACK ROWS SELECT SET SMALLINT TABLE THEN TOP
TRANSACTION TRUNCATE UNION UNIQUE UNIQUEIDENTIFIER UPDATE USING VALUES VARCHAR VIEW WHEN WHERE WITH";

/// colonna dei risultati FOR JSON / FOR XML, spezzati dal server in più righe
const JSON_COLUMN_ID: &str = "JSON_F52E2B61-18A1-11d1-B105-00805F49916B";
const XML_COLUMN_ID: &str = "XML_F52E2B61-18A1-11d1-B105-00805F49916B";

/// `errorInfo`: il messaggio e il numero del server (o il codice di tedious)
fn db_err(e: TdsError) -> EngineError {
    EngineError::Db {
        message: e.message,
        code: Some(e.code),
    }
}

fn ddl_err(e: ddl::DdlError) -> EngineError {
    EngineError::Ddl {
        key: e.key,
        params: e.params,
    }
}

/// I parametri `@p1…` con il tipo scelto da `mssql` dal valore
fn params_of(values: &[Value]) -> Result<Vec<Param>, TdsError> {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Param::from_value(v).map_err(|m| TdsError {
                message: format!("Validation failed for parameter 'p{}'. {m}", i + 1),
                code: "EPARAM".into(),
            })
        })
        .collect()
}

/// `?` dei testi generati dal db-client → @p1, @p2… (fuori da stringhe e identificatori)
fn to_named(text: &str) -> String {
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
        out.push_str(&format!("@p{n}"));
        last = p.end;
    }
    out.extend(&chars[last..]);
    out
}

/// `cell` di engine.js: date come testo, binari in esadecimale, bit come 1/0, oggetti in JSON
fn cell(v: &Val, type_name: &str) -> Value {
    match v {
        Val::Date(ms) => json!(types::date_text(*ms, type_name)),
        Val::Bool(b) => json!(i32::from(*b)),
        Val::Bytes(b) => Raw::Bytes(b.clone()).cell(),
        Val::Json(j) => Raw::Value(j.clone()).cell(),
        other => types::plain(other),
    }
}

/// Valori dello stream dell'export: le date in ISO, il resto com'è
fn raw(v: &Val) -> Raw {
    match v {
        Val::Bytes(b) => Raw::Bytes(b.clone()),
        other => Raw::Value(types::plain(other)),
    }
}

fn chunked(cols: &[Column]) -> bool {
    cols.len() == 1 && (cols[0].name == JSON_COLUMN_ID || cols[0].name == XML_COLUMN_ID)
}

/// Le opzioni di connessione da quelle della connessione salvata (`config`)
fn conn_options(o: &Value) -> ConnOptions {
    let host = js::string_or_empty(o.get("host"));
    let port = js::number(o.get("port"))
        .filter(|p| *p > 0.0 && *p < 65536.0 && p.fract() == 0.0)
        .map_or(1433, |p| p as u16);
    let database = match o.get("database") {
        Some(v) if js::truthy(Some(v)) => js::string(Some(v)),
        _ => "master".into(),
    };
    let connect_timeout = js::number(o.get("connectTimeout"))
        .filter(|t| *t > 0.0)
        .map_or(Duration::from_millis(15000), |t| {
            Duration::from_millis(t as u64)
        });
    let opts = o.get("options");
    ConnOptions {
        host,
        port,
        user: js::string_or_empty(o.get("user")),
        password: js::string_or_empty(o.get("password")),
        database,
        encrypt: opts.and_then(|x| x.get("encrypt")) != Some(&json!(false)),
        trust_server_certificate: js::truthy(opts.and_then(|x| x.get("trustServerCertificate"))),
        connect_timeout,
        request_timeout: Duration::from_millis(QUERY_TIMEOUT_MS),
    }
}

fn connect(o: &Value) -> EResult<Conn> {
    let opts = conn_options(o);
    if opts.host.is_empty() {
        return Err(EngineError::Db {
            message: "The \"config.server\" property is required and must be of type string."
                .into(),
            code: None,
        });
    }
    Conn::connect(&opts).map_err(db_err)
}

/// Il primo insieme di righe di una richiesta letta per intero (query di `mssql` senza
/// stream): colonne, righe, righe toccate; con errori, l'ultimo
struct Collected {
    columns: Vec<Column>,
    rows: Vec<Vec<Val>>,
    affected: u64,
}

fn collect(c: &mut Conn, text: &str, values: &[Value]) -> Result<Collected, TdsError> {
    let params = params_of(values)?;
    c.execute_sql(text, &params)?;
    let mut out = Collected {
        columns: vec![],
        rows: vec![],
        affected: 0,
    };
    // insieme in corso: 0 nessuno, 1 il primo, 2 uno dei successivi
    let (mut state, mut chunks): (u8, Option<String>) = (0, None);
    let mut last_error = None;
    while let Some(ev) = c.next()? {
        match ev {
            Event::Columns(cols) => {
                if cols.is_empty() {
                    continue;
                }
                chunks = chunked(&cols).then(String::new);
                if state == 0 {
                    out.columns = cols;
                    state = 1;
                } else {
                    state = 2;
                }
            }
            Event::Row(r) => {
                if let Some(ch) = chunks.as_mut() {
                    if let Some(Val::Str(s)) = r.first() {
                        ch.push_str(s);
                    }
                } else if state == 1 {
                    out.rows.push(r);
                }
            }
            Event::Done(n) => {
                out.affected += n.unwrap_or(0);
                if let Some(ch) = chunks.take()
                    && state == 1
                {
                    out.rows.push(vec![Val::Str(ch)]);
                }
                if state == 1 {
                    state = 3;
                }
            }
            Event::Error(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(e) => Err((&e).into()),
        None => Ok(out),
    }
}

/// Le righe come oggetti (le colonne con lo stesso nome: vale l'ultima)
fn objects(r: &Collected) -> Vec<Map<String, Value>> {
    r.rows
        .iter()
        .map(|row| {
            let mut m = Map::new();
            for (col, v) in r.columns.iter().zip(row) {
                m.insert(col.name.clone(), types::plain(v));
            }
            m
        })
        .collect()
}

fn read(c: &mut Conn, text: &str, params: &[Value]) -> EResult<Vec<Map<String, Value>>> {
    Ok(objects(
        &collect(c, &to_named(text), params).map_err(db_err)?,
    ))
}

fn ms(s: Instant) -> u64 {
    s.elapsed().as_millis() as u64
}

/// Un'istruzione dell'utente con le righe del primo insieme fino al limite: poi la richiesta si
/// annulla (`run` di engine.js). Errore: il primo.
fn run(c: &mut Conn, text: &str, limit: usize) -> EResult<Value> {
    let started = Instant::now();
    c.execute_sql(text, &[]).map_err(db_err)?;
    let mut columns: Option<Vec<Column>> = None;
    let mut names: Vec<&'static str> = vec![];
    let (mut extra_sets, mut affected, mut truncated) = (0, 0u64, false);
    let mut rows: Vec<Value> = vec![];
    let mut chunks: Option<String> = None;
    let mut first_error = None;
    loop {
        let ev = match c.next() {
            Ok(Some(ev)) => ev,
            Ok(None) => break,
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(e);
                }
                break;
            }
        };
        match ev {
            Event::Columns(cols) => {
                if cols.is_empty() {
                    continue;
                }
                chunks = chunked(&cols).then(String::new);
                if columns.is_none() {
                    names = cols.iter().map(types::type_name).collect();
                    columns = Some(cols);
                } else {
                    extra_sets += 1;
                }
            }
            Event::Row(r) => {
                if let Some(ch) = chunks.as_mut() {
                    if let Some(Val::Str(s)) = r.first() {
                        ch.push_str(s);
                    }
                    continue;
                }
                if extra_sets > 0 {
                    continue; // solo il primo insieme di righe
                }
                if rows.len() >= limit {
                    truncated = true;
                    if let Err(e) = c.cancel() {
                        first_error.get_or_insert(e);
                    }
                    break;
                }
                let cells: Vec<Value> = r
                    .iter()
                    .enumerate()
                    .map(|(i, v)| cell(v, names.get(i).copied().unwrap_or("")))
                    .collect();
                rows.push(Value::Array(cells));
            }
            Event::Done(n) => {
                affected += n.unwrap_or(0);
                if let Some(ch) = chunks.take()
                    && extra_sets == 0
                    && rows.len() < limit
                {
                    rows.push(json!([ch]));
                }
            }
            Event::Error(e) => {
                if first_error.is_none() {
                    first_error = Some((&e).into());
                }
            }
        }
    }
    if let Some(e) = first_error {
        return Err(db_err(e));
    }
    let took = ms(started);
    match columns {
        Some(cols) => {
            let columns: Vec<Value> = cols
                .iter()
                .zip(&names)
                .map(|(c, t)| json!({ "name": c.name, "table": null, "db": null, "column": null, "type": t }))
                .collect();
            Ok(json!({
                "kind": "rows", "ms": took, "truncated": truncated, "rowCount": rows.len(),
                "columns": columns, "rows": rows,
            }))
        }
        None => Ok(json!({
            "kind": "result", "ms": took, "affectedRows": affected, "changedRows": null,
            "insertId": null, "warningStatus": 0, "info": "",
        })),
    }
}

/// Sola lettura: l'istruzione in una transazione sempre annullata
fn run_read_only(c: &mut Conn, text: &str, limit: usize) -> EResult<Value> {
    c.begin().map_err(db_err)?;
    let r = run(c, text, limit);
    let _ = c.rollback();
    r
}

struct State {
    idle: Vec<(Conn, Instant)>,
    total: usize,
    closed: bool,
}

struct Inner {
    options: Value,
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
            // le connessioni inattive da più di 60 secondi si chiudono (idleTimeoutMillis)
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
                return match connect(&self.options) {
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
}

pub struct MssqlPool(Arc<Inner>);

/// Sessione: una connessione sua (tabelle temporanee e variabili restano tra le istruzioni)
struct MssqlSession(Conn);

impl Session for MssqlSession {
    fn execute(&mut self, sql: &str, limit: usize) -> EResult<Value> {
        run(&mut self.0, sql, limit)
    }
}

impl MssqlPool {
    fn rows(&self, text: &str, params: &[Value]) -> EResult<Vec<Map<String, Value>>> {
        let mut c = self.0.get()?;
        read(&mut c, text, params)
    }
}

impl Pool for MssqlPool {
    fn close(&self) {
        let mut st = self.0.state.lock().expect("pool");
        st.closed = true;
        let n = st.idle.len();
        st.idle.clear();
        st.total -= n;
    }

    fn acquire(&self) -> EResult<Box<dyn Session>> {
        Ok(Box::new(MssqlSession(connect(&self.0.options)?)))
    }

    fn query(&self, text: &str, params: &[Value]) -> EResult<Rows> {
        let mut c = self.0.get()?;
        let r = collect(&mut c, &to_named(text), params).map_err(db_err)?;
        let names: Vec<&str> = r.columns.iter().map(types::type_name).collect();
        Ok(Rows {
            fields: r.columns.iter().map(|f| f.name.clone()).collect(),
            rows: r
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .enumerate()
                        .map(|(i, v)| Raw::Value(cell(v, names.get(i).copied().unwrap_or(""))))
                        .collect()
                })
                .collect(),
        })
    }

    fn execute(&self, text: &str, limit: usize, read_only: bool) -> EResult<Value> {
        let mut c = self.0.get()?;
        if read_only {
            run_read_only(&mut c, text, limit)
        } else {
            run(&mut c, text, limit)
        }
    }

    fn transaction(&self, statements: &[String]) -> EResult<f64> {
        let mut c = self.0.get()?;
        c.begin().map_err(db_err)?;
        let mut affected = 0u64;
        for s in statements {
            match collect(&mut c, s, &[]) {
                Ok(r) => affected += r.affected,
                Err(e) => {
                    let _ = c.rollback();
                    return Err(db_err(e));
                }
            }
        }
        if let Err(e) = c.commit() {
            let _ = c.rollback();
            return Err(db_err(e));
        }
        Ok(affected as f64)
    }

    // tutte le righe di tutti gli insiemi: prima le colonne (del primo), poi una riga per volta
    fn stream(
        &self,
        text: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()> {
        let mut c = self.0.get()?;
        let ps = params_of(params).map_err(db_err)?;
        c.execute_sql(&to_named(text), &ps).map_err(db_err)?;
        let mut fields: Option<Vec<String>> = None;
        let mut announced = false;
        let mut chunks: Option<String> = None;
        let announce = |fields: &Option<Vec<String>>, sink: &mut dyn FnMut(StreamItem) -> bool| {
            sink(StreamItem::Fields(fields.clone().unwrap_or_default()))
        };
        let mut error = None;
        loop {
            let ev = match c.next() {
                Ok(Some(ev)) => ev,
                Ok(None) => break,
                Err(e) => return Err(db_err(e)),
            };
            let row = match ev {
                Event::Columns(cols) => {
                    if !cols.is_empty() {
                        chunks = chunked(&cols).then(String::new);
                        if fields.is_none() {
                            fields = Some(cols.iter().map(|x| x.name.clone()).collect());
                        }
                    }
                    continue;
                }
                Event::Row(r) => {
                    if let Some(ch) = chunks.as_mut() {
                        if let Some(Val::Str(s)) = r.first() {
                            ch.push_str(s);
                        }
                        continue;
                    }
                    r.iter().map(raw).collect::<Vec<Raw>>()
                }
                Event::Done(_) => match chunks.take() {
                    Some(ch) => vec![Raw::Value(json!(ch))],
                    None => continue,
                },
                Event::Error(e) => {
                    error = Some(e);
                    break;
                }
            };
            if !announced {
                announced = true;
                if !announce(&fields, sink) {
                    let _ = c.cancel();
                    return Ok(());
                }
            }
            if !sink(StreamItem::Row(row)) {
                let _ = c.cancel();
                return Ok(());
            }
        }
        if let Some(e) = error {
            let _ = c.cancel();
            return Err(db_err((&e).into()));
        }
        if !announced {
            announce(&fields, sink);
        }
        Ok(())
    }

    fn list_databases(&self, _read_only: bool) -> EResult<Vec<Value>> {
        Ok(self
            .rows(
                "SELECT name FROM sys.schemas WHERE name NOT IN ('guest', 'INFORMATION_SCHEMA', 'sys') AND name NOT LIKE 'db[_]%'
        ORDER BY CASE WHEN name = 'dbo' THEN 0 ELSE 1 END, name",
                &[],
            )?
            .into_iter()
            .map(|r| r.get("name").cloned().unwrap_or(Value::Null))
            .collect())
    }

    fn list_tables(&self, schema: &str) -> EResult<Vec<Value>> {
        let rows = self.rows(
            "SELECT o.name, CASE o.type WHEN 'V' THEN 'VIEW' ELSE 'BASE TABLE' END AS type, NULL AS engine,
                (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) AS rowsEstimate,
                CAST(ep.value AS nvarchar(4000)) AS comment
           FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
           LEFT JOIN sys.extended_properties ep ON ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.name = 'MS_Description'
          WHERE s.name = ? AND o.type IN ('U', 'V') ORDER BY o.name",
            &[json!(schema)],
        )?;
        Ok(rows
            .into_iter()
            .map(|mut t| {
                let est = match t.get("rowsEstimate") {
                    None | Some(Value::Null) => Value::Null,
                    v => js::num(js::number(v).unwrap_or(f64::NAN)),
                };
                t.insert("rowsEstimate".into(), est);
                let view = t.get("type") == Some(&json!("VIEW"));
                t.insert("view".into(), json!(view));
                Value::Object(t)
            })
            .collect())
    }

    fn columns(&self, schema: &str, table: &str) -> EResult<Vec<Value>> {
        let cols = self.rows(
            &columns_sql(" AND t.name = @p2"),
            &[json!(schema), json!(table)],
        )?;
        let pk = self.rows(
            "SELECT c.name FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
                        JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
                       WHERE i.is_primary_key = 1 AND i.object_id = OBJECT_ID(?)",
            &[json!(format!("{}.{}", ddl::quote_id(schema), ddl::quote_id(table)))],
        )?;
        let pks: HashSet<Value> = pk
            .iter()
            .map(|r| r.get("name").cloned().unwrap_or(Value::Null))
            .collect();
        Ok(cols
            .iter()
            .map(|c| {
                let name = c.get("column_name").cloned().unwrap_or(Value::Null);
                let comment = if js::truthy(c.get("comment")) {
                    c["comment"].clone()
                } else {
                    json!("")
                };
                json!({
                    "name": name, "type": type_label(c), "dataType": c.get("type_name").cloned().unwrap_or(Value::Null),
                    "nullable": js::truthy(c.get("is_nullable")),
                    "key": if pks.contains(&name) { "PRI" } else { "" },
                    "default": c.get("default_definition").cloned().unwrap_or(Value::Null),
                    "extra": if js::truthy(c.get("is_identity")) { "identity" } else { "" },
                    "comment": comment,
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
        let def = model["tables"].get(table).cloned().unwrap_or(Value::Null);
        let columns: Vec<Value> = columns
            .into_iter()
            .map(|mut c| {
                c.as_object_mut().expect("colonna").shift_remove("dataType");
                c
            })
            .collect();
        let list = |k: &str| {
            def.get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let mut indexes = vec![];
        if !list("primaryKey").is_empty() {
            let mut pk = Map::new();
            if let Some(n) = def.get("primaryKeyName") {
                pk.insert("name".into(), n.clone());
            }
            pk.insert("unique".into(), json!(true));
            pk.insert("columns".into(), def["primaryKey"].clone());
            indexes.push(Value::Object(pk));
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
                    c["type"] = json!("NVARCHAR");
                    c["length"] = json!("MAX");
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
        introspect::introspect(&mut |t, p| read(&mut c, t, p), schema, tables)
    }
}

/// Confronto e avvisi comuni ai motori, con i tipi di SQL Server
static DIFF: LazyLock<SchemaDiff> = LazyLock::new(|| {
    SchemaDiff::new(Options {
        type_kinds: ddl::type_map(ddl::TYPES),
        positions: false,
        type_aliases: ddl::type_map(ddl::TYPE_ALIASES),
        fk_action: |a| {
            let v = js::string_or_empty(a).to_uppercase();
            if v.is_empty() || v == "RESTRICT" {
                "NO ACTION".into()
            } else {
                v
            }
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

pub struct MssqlEngine;

impl Engine for MssqlEngine {
    fn driver(&self) -> Value {
        json!({ "name": "kelbo-mssql", "version": env!("CARGO_PKG_VERSION") })
    }

    fn connection(&self) -> Value {
        json!({
            "fields": ["host", "port", "user", "password", "database"], "defaultPort": 1433, "tunnel": true,
            "options": [
                { "key": "encrypt", "type": "boolean", "default": true, "label": { "it": "Connessione cifrata (encrypt)", "en": "Encrypted connection (encrypt)" } },
                { "key": "trustServerCertificate", "type": "boolean", "default": false, "label": { "it": "Accetta il certificato del server senza verificarlo (Docker, server locali)", "en": "Trust the server's certificate without checking it (Docker, local servers)" } },
            ],
        })
    }

    fn dialect(&self) -> Value {
        let keywords: Vec<&str> = KEYWORDS.split_whitespace().collect();
        let types: Vec<&str> = ddl::TYPES.iter().map(|(t, _)| *t).collect();
        json!({
            "quote": "[",
            "keywords": keywords,
            "schemas": true,
            "ddl": {
                "types": types, "fkActions": ddl::FK_ACTIONS, "engines": [],
                "features": { "unsigned": false, "onUpdate": false, "charset": false, "positions": false, "idType": "INT",
                    "decimalTypes": ["DECIMAL", "NUMERIC"], "temporalTypes": ["TIME", "DATETIME2", "DATETIMEOFFSET"], "valueTypes": [] },
            },
            "snippets": {
                "firstRows": "SELECT TOP (100) * FROM {table};",
                "count": "SELECT COUNT(*) AS {alias} FROM {table};",
                "distinct": "SELECT DISTINCT {column} FROM {table} ORDER BY {column};",
            },
        })
    }

    fn default_schema(&self, _conn: &Value) -> EResult<Option<String>> {
        Ok(Some("dbo".into()))
    }

    fn create_pool(&self, o: &Value, _read_only: bool) -> EResult<Arc<dyn Pool>> {
        Ok(Arc::new(MssqlPool(Arc::new(Inner {
            options: o.clone(),
            state: Mutex::new(State {
                idle: vec![],
                total: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        }))))
    }

    fn test(&self, o: &Value) -> EResult<Value> {
        let mut c = connect(o)?;
        let rows = read(
            &mut c,
            "SELECT @@VERSION AS version, SUSER_SNAME() AS [user], DB_NAME() AS db",
            &[],
        )?;
        let Some(mut row) = rows.into_iter().next() else {
            return Ok(Value::Null);
        };
        let version = js::string_or_undefined(row.get("version"));
        let first = version.split('\n').next().unwrap_or("");
        row.insert("version".into(), json!(js::trim(first)));
        Ok(Value::Object(row))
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
        Ok(sql::schema_change(Some(&json!(s))))
    }
    fn describe_params(&self, s: &str) -> EResult<Vec<Value>> {
        Ok(sql::TEXT.describe_params(s))
    }
    fn bind_params(&self, s: &str, values: &Map<String, Value>) -> EResult<Value> {
        Ok(sql::TEXT.bind_params(s, Some(values), &literal_of))
    }
    fn count_query(&self, s: &str) -> EResult<Value> {
        Ok(sql::count_query(s).unwrap_or(Value::Null))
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
        Ok(format!("CAST({column} AS NVARCHAR(MAX))"))
    }
    // OFFSET … FETCH vuole un ORDER BY
    fn page(
        &self,
        text: &str,
        params: &[Value],
        limit: usize,
        offset: usize,
    ) -> EResult<(String, Vec<Value>)> {
        static ORDER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)ORDER\s+BY(?-u:\b)").expect("regex"));
        let mut p = params.to_vec();
        p.push(json!(offset));
        p.push(json!(limit));
        let order = if ORDER.is_match(text) {
            ""
        } else {
            " ORDER BY (SELECT NULL)"
        };
        Ok((
            format!("{text}{order} OFFSET ? ROWS FETCH NEXT ? ROWS ONLY"),
            p,
        ))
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
            "UPDATE TOP (1) {from} SET {} WHERE {}",
            pairs(values, ", "),
            pairs(key, " AND ")
        ))
    }
    fn dml_delete(&self, from: &str, key: &Map<String, Value>) -> EResult<String> {
        Ok(format!(
            "DELETE TOP (1) FROM {from} WHERE {}",
            pairs(key, " AND ")
        ))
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
        let ors: Vec<String> = list
            .iter()
            .map(|k| {
                let ands: Vec<String> = pk
                    .iter()
                    .map(|c| format!("{} = {}", ddl::quote_id(c), literal_of(k.get(c))))
                    .collect();
                format!("({})", ands.join(" AND "))
            })
            .collect();
        Ok(format!("DELETE FROM {from} WHERE {}", ors.join(" OR ")))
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
                match name {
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

    // tests/unit.test.js della versione JavaScript
    #[test]
    fn paginazione_segnaposto_conteggio() {
        let e = MssqlEngine;
        assert_eq!(
            e.page("SELECT * FROM t", &[], 25, 50).unwrap(),
            (
                "SELECT * FROM t ORDER BY (SELECT NULL) OFFSET ? ROWS FETCH NEXT ? ROWS ONLY"
                    .to_string(),
                vec![json!(50), json!(25)]
            )
        );
        let mut v = Map::new();
        v.insert("#1".into(), json!("o'k"));
        v.insert("b".into(), json!(3));
        assert_eq!(
            e.bind_params("SELECT * FROM t WHERE a = ? AND b = :b", &v)
                .unwrap()["sql"],
            "SELECT * FROM t WHERE a = N'o''k' AND b = 3"
        );
        let s = e.split_statements("SELECT [a;b] FROM t; SELECT 2").unwrap();
        assert_eq!(s[0]["sql"], "SELECT [a;b] FROM t");
        assert_eq!(s[1]["sql"], "SELECT 2");
        assert_eq!(
            e.count_query("SELECT * FROM t ORDER BY a OFFSET 10 ROWS FETCH NEXT 5 ROWS ONLY")
                .unwrap()["limit"],
            json!({ "count": 5, "offset": 10 })
        );
        assert_eq!(
            to_named("SELECT ? AS a, '?' AS b, [?] AS c, ?"),
            "SELECT @p1 AS a, '?' AS b, [?] AS c, @p2"
        );
        assert_eq!(
            e.format("SELECT ?, ?, ?", &[json!("o'k"), json!(null), json!(true)])
                .unwrap(),
            "SELECT N'o''k', NULL, 1"
        );
    }
}
