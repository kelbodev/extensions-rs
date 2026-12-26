//! Il backend di db-client (`server.js`): connessioni (sezione `dbConnections`, cartelle in
//! `dbFolders`), password cifrate con il vault del core, query con conferma delle modifiche,
//! anteprima e modifica dei dati, export, designer e migration. Tutto ciò che dipende dal
//! database lo fa il motore della connessione (capacità `db-engine`, vedi engine.md).

use crate::engine::{EResult, Engine, EngineError, Pool, Raw, Rows, Session, StreamItem};
use crate::jsval::{js_key_order, js_stringify, num_to_string};
use crate::migrations as mig;
use kelbo_ext::validate::{KEY_RE, is_port, is_text};
use kelbo_ext::{Body, Ctx, Error, Extension, Request, Result, Section, Service, is_box, js};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

const CONNECTION_FIELDS: [&str; 16] = [
    "id",
    "label",
    "type",
    "host",
    "port",
    "database",
    "user",
    "password",
    "projectId",
    "tunnel",
    "readOnly",
    "migrations",
    "folder",
    "options",
    "file",
    "fkDisplay",
];
const FOLDER_FIELDS: [&str; 2] = ["id", "label"];
static OPTION_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]{0,40}$").unwrap());
static HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(\[[0-9a-f:.]+\]|[A-Za-z0-9._-]{1,253})$").unwrap());
static ENGINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,39}$").unwrap());
static FILENAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_.-]+").unwrap());
static TEXT_TYPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)char|text|string|clob").unwrap());
const FK_DISPLAY_MAX: usize = 500;
const FK_DISPLAY_COLUMNS: usize = 3;
const FK_OPTIONS_MAX: usize = 200;
const FK_LABELS_MAX: usize = 1000;
const CONNECT_TIMEOUT_MS: u64 = 8000;
const DEFAULT_ROW_LIMIT: f64 = 1000.0;
const MAX_ROW_LIMIT: f64 = 10000.0;
const PAGE_SIZES: [u64; 5] = [25, 50, 100, 250, 500];
const DEFAULT_ENGINE: &str = "mysql";
const MAX_STATEMENTS: usize = 100;
const MAX_SAVED_QUERIES: usize = 200;
const MAX_SAVED_NAMES: usize = 500;
const SCHEMA_VERBS: [&str; 4] = ["CREATE", "ALTER", "RENAME", "DROP"];

/// Nome di database, schema, tabella o colonna (niente backtick, slash, NUL; 1-64 caratteri)
pub fn db_name_ok(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => {
            let n = s.chars().count();
            (1..=64).contains(&n) && !s.contains(['`', '\\', '/', '\0'])
        }
        _ => false,
    }
}

/// `DB_NAME_RE.test(v || '')`: come sopra, con il valore convertito in testo
fn db_name_test(v: Option<&Value>) -> bool {
    if !js::truthy(v) {
        return false;
    }
    db_name_ok(Some(&Value::String(js::string(v))))
}

/// Operatore SQL, contorno del valore per LIKE (prefisso, suffisso), senza valore
type FilterOp = (&'static str, Option<(&'static str, &'static str)>, bool);

/// Operatori dei filtri dell'anteprima
fn filter_op(op: &str) -> Option<FilterOp> {
    Some(match op {
        "eq" => ("= ?", None, false),
        "ne" => ("<> ?", None, false),
        "contains" => ("LIKE ?", Some(("%", "%")), false),
        "starts" => ("LIKE ?", Some(("", "%")), false),
        "lt" => ("< ?", None, false),
        "gt" => ("> ?", None, false),
        "null" => ("IS NULL", None, true),
        "notnull" => ("IS NOT NULL", None, true),
        _ => return None,
    })
}

fn export_type(format: &str) -> Option<&'static str> {
    match format {
        "csv" => Some("text/csv; charset=utf-8"),
        "json" => Some("application/json; charset=utf-8"),
        "sql" => Some("application/sql; charset=utf-8"),
        _ => None,
    }
}

/// `String(v)` di un valore di una cella
fn text_of(v: &Value) -> String {
    match v {
        Value::Number(n) => num_to_string(n.as_f64().unwrap_or(0.0)),
        other => js::string_or_undefined(Some(other)),
    }
}

/// CSV RFC 4180: virgolette se servono; la stringa vuota è "" (il campo vuoto è NULL)
fn csv_field(v: &Value) -> String {
    let s = text_of(v);
    if s.is_empty() || s.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

fn escape_like(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

/// `{ ...a, ...b }`
fn merge(mut a: Map<String, Value>, b: Map<String, Value>) -> Map<String, Value> {
    for (k, v) in b {
        a.insert(k, v);
    }
    a
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn is_scalar(v: &Value) -> bool {
    matches!(
        v,
        Value::Null | Value::String(_) | Value::Number(_) | Value::Bool(_)
    )
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("numeri casuali");
    b
}

/// HMAC-SHA256 (RFC 2104)
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// `crypto.timingSafeEqual` con le lunghezze controllate prima
fn same_token(given: Option<&Value>, token: &str) -> bool {
    let Some(Value::String(g)) = given else {
        return false;
    };
    let (a, b) = (g.as_bytes(), token.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---- percorsi come il modulo path di Node ----

/// `path.normalize` / risoluzione lessicale di `..` e `.`
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Un motore con la sua identità (`cached.engine === engine`)
#[derive(Clone)]
pub struct Eng {
    pub engine: Arc<dyn Engine>,
    id: usize,
}

impl Eng {
    fn same(&self, other: &Eng) -> bool {
        self.id == other.id
    }
    fn connection(&self) -> Value {
        self.engine.connection()
    }
    fn dialect(&self) -> Value {
        self.engine.dialect()
    }
    fn has_schemas(&self) -> bool {
        js::truthy(self.dialect().get("schemas"))
    }
    fn quote(&self, name: &str) -> String {
        self.engine.quote_id(name).unwrap_or_default()
    }
}

struct PoolEntry {
    pool: Arc<dyn Pool>,
    signature: String,
    engine: Eng,
}

struct Job {
    conn_id: String,
    format: String,
    spec: Map<String, Value>,
    filename: String,
    expires: i64,
}

/// Mappa con ordine di inserimento e taglio dei più vecchi (`remember`)
#[derive(Default)]
struct Recent {
    order: Vec<String>,
    values: HashMap<String, Value>,
}

impl Recent {
    fn remember(&mut self, key: String, value: Value, max: usize) {
        self.order.retain(|k| k != &key);
        self.order.push(key.clone());
        self.values.insert(key, value);
        while self.order.len() > max {
            let old = self.order.remove(0);
            self.values.remove(&old);
        }
    }
    fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }
}

/// Dove va una connessione del pool: senza database, quello predefinito, o uno scelto
#[derive(Clone, Debug, PartialEq)]
enum Target {
    NoDatabase,
    Db(Option<String>),
}

impl Target {
    fn of(v: Option<&Value>) -> Target {
        Target::Db(
            v.filter(|v| js::truthy(Some(v)))
                .map(|v| js::string(Some(v))),
        )
    }
}

pub struct Inner {
    pub(crate) ctx: Arc<dyn Ctx>,
    /// motori JavaScript già visti (estensione, id): la stessa identità per i pool
    js_engines: Mutex<HashMap<(String, String), Arc<dyn Engine>>>,
    pools: Mutex<HashMap<String, PoolEntry>>,
    secret: [u8; 32],
    exports: Mutex<HashMap<String, Job>>,
    query_params: Mutex<Recent>,
    param_names: Mutex<Recent>,
}

pub struct DbClient(pub Arc<Inner>);

/// `module.exports = function createDbClient(ctx)`
pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    Box::new(DbClient(Arc::new(Inner {
        ctx,
        js_engines: Mutex::new(HashMap::new()),
        pools: Mutex::new(HashMap::new()),
        secret: random_bytes::<32>(),
        exports: Mutex::new(HashMap::new()),
        query_params: Mutex::new(Recent::default()),
        param_names: Mutex::new(Recent::default()),
    })))
}

/// Risposta di errore (`sendFailure`): gli errori con codice passano com'erano; quelli del
/// database diventano `database` con il messaggio originale e il codice in `params.dbCode`
fn failure(e: EngineError, status: u16, extra: Map<String, Value>) -> Error {
    match e {
        // le risposte scelte da un gestore (428, 422) passano come sono
        EngineError::Api(a) if a.raw => a,
        EngineError::Api(mut a) => {
            if let Some(body) = a.body.take() {
                return Error::with_body(a.status, merge(body, extra));
            }
            for (k, v) in extra {
                a.extra.insert(k, v);
            }
            a
        }
        EngineError::Keyed { key, params } => {
            Error::new(400, &key, params).with_extra(Value::Object(extra))
        }
        EngineError::Ddl { key, params } => {
            Error::new(400, &format!("ddl_{key}"), params).with_extra(Value::Object(extra))
        }
        EngineError::Db { message, code } => Error::new(
            status,
            "database",
            Value::Object(db_error(&message, code.as_deref())),
        )
        .with_extra(Value::Object(extra)),
    }
}

/// `dbError`: `{ error, dbCode? }`
fn db_error(message: &str, code: Option<&str>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("error".into(), json!(message));
    if let Some(c) = code.filter(|c| !c.is_empty()) {
        m.insert("dbCode".into(), json!(c));
    }
    m
}

/// Un errore fuori dai try del JavaScript: quelli del database diventano 500 `internal`
fn thrown(e: EngineError) -> Error {
    match e {
        EngineError::Db { message, .. } => Error::internal(message),
        other => failure(other, 400, Map::new()),
    }
}

/// `ddlCall`: errori del modello di schema → `ddl_<key>`, gli altri come sono
fn ddl(e: EngineError) -> Error {
    match e {
        EngineError::Ddl { key, params } => Error::new(400, &format!("ddl_{key}"), params),
        other => thrown(other),
    }
}

fn mig_err(e: mig::MigrationError) -> Error {
    Error::new(
        if e.key == "dir_not_found" { 404 } else { 400 },
        &e.key,
        e.params,
    )
}

type R<T> = std::result::Result<T, Error>;

impl Inner {
    // ---- motori (estensioni con la capacità "db-engine"), letti a ogni uso ----

    fn engine_type(c: &Value) -> String {
        if js::truthy(c.get("type")) {
            js::string(c.get("type"))
        } else {
            DEFAULT_ENGINE.into()
        }
    }

    fn engine_entries(&self) -> Vec<(kelbo_ext::Provider, Eng)> {
        let mut out = vec![];
        for p in self.ctx.providers("db-engine") {
            let found = if p.native {
                self.ctx.provider_object("db-engine", &p.id).and_then(|o| {
                    let id = Arc::as_ptr(&o) as *const () as usize;
                    o.downcast_ref::<Arc<dyn Engine>>().map(|e| Eng {
                        engine: e.clone(),
                        id,
                    })
                })
            } else {
                let mut cache = self.js_engines.lock().expect("motori");
                let e = cache
                    .entry((p.extension.clone(), p.id.clone()))
                    .or_insert_with(|| {
                        Arc::new(crate::jsengine::Shared::new(self.ctx.clone(), &p.id))
                    })
                    .clone();
                let id = Arc::as_ptr(&e) as *const () as usize;
                Some(Eng { engine: e, id })
            };
            if let Some(e) = found {
                out.push((p, e));
            }
        }
        out
    }

    fn engine_entry(&self, ty: &str) -> Option<(kelbo_ext::Provider, Eng)> {
        self.engine_entries().into_iter().find(|(p, _)| p.id == ty)
    }

    fn engine_of(&self, c: &Value) -> Option<Eng> {
        self.engine_entry(&Self::engine_type(c)).map(|(_, e)| e)
    }

    fn engine_for(&self, c: &Value) -> R<Eng> {
        self.engine_of(c).ok_or_else(|| {
            err(
                400,
                "engine_missing",
                json!({ "type": Self::engine_type(c) }),
            )
        })
    }

    /// Livello sotto la connessione: il database (motori senza schemi) o lo schema
    fn default_scope(&self, conn: &Value, engine: Option<&Eng>) -> Value {
        let owned;
        let engine = match engine {
            Some(e) => Some(e),
            None => {
                owned = self.engine_of(conn);
                owned.as_ref()
            }
        };
        match engine {
            Some(e) if e.has_schemas() => match e.engine.default_schema(conn) {
                Ok(Some(s)) if !s.is_empty() => json!(s),
                _ => Value::Null,
            },
            _ => {
                if js::truthy(conn.get("database")) {
                    conn["database"].clone()
                } else {
                    Value::Null
                }
            }
        }
    }

    fn connections(&self) -> Vec<Value> {
        self.ctx
            .config_get("dbConnections")
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn folders(&self) -> Vec<Value> {
        self.ctx
            .config_get("dbFolders")
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn set(&self, key: &str, v: Value) -> R<()> {
        let mut m = Map::new();
        m.insert(key.into(), v);
        self.ctx.config_update(m)
    }

    fn decrypt_password(&self, conn: &Value) -> R<String> {
        if !js::truthy(conn.get("password")) {
            return Ok(String::new());
        }
        self.ctx.vault_decrypt(&conn["password"])
    }

    fn find_connection(&self, id: Option<&Value>) -> Option<Value> {
        let id = id?;
        self.connections()
            .into_iter()
            .find(|c| c.get("id") == Some(id))
    }

    fn connection_or_404(&self, id: &str) -> R<Value> {
        self.find_connection(Some(&json!(id)))
            .ok_or_else(|| err(404, "connection_not_found", json!({ "id": id })))
    }

    fn tunnels(&self) -> bool {
        self.ctx.require("tunnels")
    }

    fn tunnel_server(&self, id: &Value) -> bool {
        self.ctx
            .service_call("tunnels", "getServer", std::slice::from_ref(id))
            .is_ok_and(|v| js::truthy(Some(&v)))
    }

    fn tunnel_missing(&self, c: &Value) -> bool {
        js::truthy(c.get("tunnel")) && (!self.tunnels() || !self.tunnel_server(&c["tunnel"]))
    }

    fn public_connection(&self, c: &Value) -> Value {
        let fields: Vec<&str> = CONNECTION_FIELDS
            .iter()
            .copied()
            .filter(|f| *f != "password")
            .collect();
        let mut out = js::pick(c, &fields);
        out.insert("type".into(), json!(Self::engine_type(c)));
        out.insert("hasPassword".into(), json!(js::truthy(c.get("password"))));
        if self.tunnel_missing(c) {
            out.insert("tunnelMissing".into(), json!(true));
        }
        match self.engine_of(c) {
            Some(e) => {
                out.insert("defaultDb".into(), self.default_scope(c, Some(&e)));
            }
            None => {
                out.insert("engineMissing".into(), json!(true));
            }
        }
        Value::Object(out)
    }

    // ---- migration: repository, cartelle, numerazione ----

    /// Repository selezionabili: quelli dell'estensione Git, altrimenti le cartelle dei progetti
    fn migration_repos(&self) -> (&'static str, Vec<Value>) {
        if self.ctx.require("git") {
            let list = self
                .ctx
                .service_call("git", "repos", &[])
                .unwrap_or(Value::Null);
            return ("git", list.as_array().cloned().unwrap_or_default());
        }
        let list = self
            .ctx
            .projects(&[])
            .into_iter()
            .map(|p| json!({ "id": p.id, "label": p.label, "path": p.path.to_string_lossy() }))
            .collect();
        ("projects", list)
    }

    fn repo_or_404(&self, id: Option<&Value>) -> R<Value> {
        let (_, repos) = self.migration_repos();
        repos
            .into_iter()
            .find(|r| id.is_some_and(|id| r.get("id") == Some(id)))
            .ok_or_else(|| {
                err(
                    404,
                    "repo_not_found",
                    json!({ "id": js::string_or_undefined(id) }),
                )
            })
    }

    fn numbering(repo: &Value, dir: &str) -> R<Value> {
        let root = PathBuf::from(js::string(repo.get("path")));
        let abs = mig::resolve_inside(&root, dir);
        let files = mig::folder_files(&root, dir).map_err(mig_err)?;
        let local = mig::scan(&files);
        let current = local["current"].as_f64().unwrap_or(0.0);
        let width = local["width"].as_u64().unwrap_or(mig::MIN_WIDTH as u64) as usize;
        let mut out = Map::new();
        out.insert("exists".into(), json!(abs.is_some_and(|a| a.exists())));
        out.extend(obj(local));
        out.insert("next".into(), js::num(current + 1.0));
        out.insert("nextPrefix".into(), json!(mig::pad(current + 1.0, width)));
        Ok(Value::Object(out))
    }

    /// Repository e cartella collegati alla connessione (None se non collegata o repository sparito)
    fn linked_folder(&self, conn: &Value) -> Option<(Value, String, PathBuf)> {
        let m = conn.get("migrations").filter(|m| js::truthy(Some(m)))?;
        let (_, repos) = self.migration_repos();
        let repo = repos.into_iter().find(|r| r.get("id") == m.get("repo"))?;
        let dir = js::string(m.get("dir"));
        let abs = mig::resolve_inside(Path::new(&js::string(repo.get("path"))), &dir)?;
        Some((repo, dir, abs))
    }

    /// Le istruzioni scritte a mano (raw) devono essere una sola istruzione di schema
    fn check_raw(engine: &Eng, operations: &Value) -> R<()> {
        for op in operations.as_array().into_iter().flatten() {
            if op.get("op") != Some(&json!("raw")) {
                continue;
            }
            let c = engine.engine.classify(op.get("sql")).map_err(thrown)?;
            let verb = js::string(c.get("verb"));
            if c["kind"] != "write"
                || !SCHEMA_VERBS.contains(&verb.as_str())
                || !c.get("verb").is_some_and(Value::is_string)
            {
                return Err(err(400, "raw_not_schema", Value::Null));
            }
            if js::truthy(op.get("table")) && !db_name_ok(op.get("table")) {
                return Err(err(400, "name_invalid", Value::Null));
            }
        }
        Ok(())
    }

    // ---- MCP ----

    fn mcp_unlocked(&self) -> R<()> {
        if self.ctx.vault_state()? != "unlocked" {
            return Err(err(423, "mcp_vault_locked", Value::Null));
        }
        Ok(())
    }

    fn mcp_connection(&self, id: Option<&Value>) -> R<Value> {
        self.mcp_unlocked()?;
        self.find_connection(id).ok_or_else(|| {
            err(
                404,
                "connection_not_found",
                json!({ "id": js::string_or_undefined(id) }),
            )
        })
    }

    fn mcp_database(&self, conn: &Value, database: Option<&Value>) -> R<String> {
        let db = if js::truthy(database) {
            database.cloned().unwrap_or_default()
        } else {
            self.default_scope(conn, None)
        };
        if !js::truthy(Some(&db)) {
            return Err(err(400, "mcp_database_required", Value::Null));
        }
        if !db_name_ok(Some(&db)) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        Ok(js::string(Some(&db)))
    }

    // ---- connessioni ----

    fn validate_connection(&self, c: &Value) -> R<()> {
        let Some(m) = c.as_object() else {
            return Err(err(400, "connection_invalid", Value::Null));
        };
        let id = match m.get("id") {
            None | Some(Value::Null) => String::new(),
            v => js::string(v),
        };
        let bad = |field: &str| err(400, &format!("connection_{field}"), json!({ "id": id }));
        let key_ok = |v: Option<&Value>| {
            KEY_RE.is_match(&if js::truthy(v) {
                js::string(v)
            } else {
                String::new()
            })
        };
        let set = |k: &str| m.get(k).is_some_and(|v| !v.is_null());
        if !key_ok(m.get("id")) {
            return Err(bad("id"));
        }
        if !is_text(m.get("label"), 200) {
            return Err(bad("label"));
        }
        if set("type") && !ENGINE_RE.is_match(&js::string(m.get("type"))) {
            return Err(bad("type"));
        }
        if set("file") {
            let ok = match &m["file"] {
                Value::String(f) => {
                    !js::trim(f).is_empty() && js::length(f) <= 1024 && !f.contains('\0')
                }
                _ => false,
            };
            if !ok {
                return Err(bad("file"));
            }
        } else if set("tunnel") {
            if !key_ok(m.get("tunnel")) {
                return Err(bad("tunnel"));
            }
        } else {
            let host = if js::truthy(m.get("host")) {
                js::string(m.get("host"))
            } else {
                String::new()
            };
            if !HOST_RE.is_match(&host) {
                return Err(bad("host"));
            }
            if !m.get("port").is_some_and(is_port) {
                return Err(bad("port"));
            }
        }
        if set("database") && m["database"] != "" && !db_name_ok(m.get("database")) {
            return Err(bad("database"));
        }
        let user_bad = if !set("file") {
            !is_text(m.get("user"), 80)
        } else {
            set("user") && m["user"] != "" && !is_text(m.get("user"), 80)
        };
        if user_bad {
            return Err(bad("user"));
        }
        if set("password") && !is_box(&m["password"]) {
            return Err(bad("password"));
        }
        if set("projectId") && !key_ok(m.get("projectId")) {
            return Err(bad("project"));
        }
        if set("readOnly") && !m["readOnly"].is_boolean() {
            return Err(bad("read_only"));
        }
        if set("folder") && !key_ok(m.get("folder")) {
            return Err(bad("folder"));
        }
        if set("options") {
            let ok = match &m["options"] {
                Value::Object(o) => {
                    o.len() <= 20
                        && o.iter().all(|(k, v)| {
                            OPTION_KEY_RE.is_match(k)
                                && match v {
                                    Value::Bool(_) => true,
                                    Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
                                    Value::String(s) => js::length(s) <= 200,
                                    _ => false,
                                }
                        })
                }
                _ => false,
            };
            if !ok {
                return Err(bad("options"));
            }
        }
        if set("fkDisplay") {
            let ok = match &m["fkDisplay"] {
                Value::Object(o) => {
                    o.len() <= FK_DISPLAY_MAX
                        && o.iter().all(|(k, v)| {
                            js::length(k) <= 200
                                && v.as_array().is_some_and(|l| {
                                    l.len() <= FK_DISPLAY_COLUMNS
                                        && l.iter().all(|x| x.is_string() && db_name_ok(Some(x)))
                                })
                        })
                }
                _ => false,
            };
            if !ok {
                return Err(bad("fk_display"));
            }
        }
        if set("migrations") {
            let ok = match &m["migrations"] {
                Value::Object(o) => {
                    o.keys()
                        .all(|k| matches!(k.as_str(), "repo" | "dir" | "applied"))
                        && key_ok(o.get("repo"))
                        && match o.get("dir") {
                            Some(Value::String(d)) => mig::is_valid_dir(d),
                            _ => false,
                        }
                }
                _ => false,
            };
            if !ok {
                return Err(bad("migrations"));
            }
        }
        Ok(())
    }

    /// File di un motore su file: assoluto, o relativo alla cartella del progetto collegato
    fn connection_file(&self, conn: &Value) -> R<Option<String>> {
        if !js::truthy(conn.get("file")) {
            return Ok(None);
        }
        let file = js::string(conn.get("file"));
        let p = Path::new(&file);
        if p.is_absolute() {
            return Ok(Some(normalize(p).to_string_lossy().into_owned()));
        }
        let project = if js::truthy(conn.get("projectId")) {
            self.ctx.project(&js::string(conn.get("projectId")))
        } else {
            None
        };
        let Some(project) = project else {
            return Err(err(400, "file_relative_project", json!({ "file": file })));
        };
        let abs = normalize(&project.path.join(&file));
        let base = normalize(&project.path);
        if abs != base && !abs.starts_with(&base) {
            return Err(err(400, "file_outside_project", json!({ "file": file })));
        }
        Ok(Some(abs.to_string_lossy().into_owned()))
    }

    /// Dati dal form → connessione da salvare. password: stringa = nuova (cifrata subito),
    /// '' o assente = invariata, null = rimossa
    fn build_connection(&self, body: &Value, existing: Option<&Value>) -> R<Map<String, Value>> {
        let existing_m = existing
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let picked = js::pick(
            body,
            &[
                "label",
                "host",
                "port",
                "database",
                "user",
                "projectId",
                "tunnel",
                "readOnly",
                "folder",
                "file",
            ],
        );
        let mut c = merge(existing_m.clone(), picked);
        if !js::truthy(existing_m.get("id"))
            && let Some(id) = body.get("id")
        {
            c.insert("id".into(), id.clone());
        }
        let ty = match body.get("type").filter(|v| !v.is_null()) {
            Some(t) => t.clone(),
            None => existing_m
                .get("type")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or(json!(DEFAULT_ENGINE)),
        };
        let entry = match &ty {
            Value::String(t) => self.engine_entry(t),
            _ => None,
        };
        let Some((_, engine)) = entry else {
            return Err(err(
                400,
                "engine_missing",
                json!({ "type": js::string_or_undefined(Some(&ty)) }),
            ));
        };
        c.insert("type".into(), ty.clone());
        let connection = engine.connection();
        if js::truthy(c.get("tunnel")) && connection.get("tunnel") == Some(&json!(false)) {
            return Err(err(400, "engine_no_tunnel", Value::Null));
        }
        let fields: Vec<String> = match connection.get("fields").and_then(Value::as_array) {
            Some(l) => l.iter().map(|x| js::string(Some(x))).collect(),
            None => ["host", "port", "user", "password", "database"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        };
        if fields.iter().any(|f| f == "file") {
            match c.get("file") {
                Some(Value::String(f)) if !js::trim(f).is_empty() => {
                    let t = js::trim(f).to_string();
                    c.insert("file".into(), json!(t));
                }
                _ => return Err(err(400, "file_required", Value::Null)),
            }
            for k in ["host", "port", "tunnel", "user", "database"] {
                c.shift_remove(k);
            }
            self.connection_file(&Value::Object(c.clone()))?;
        } else {
            c.shift_remove("file");
        }
        let declared = connection
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(opts_in) = body
            .get("options")
            .filter(|v| v.is_object() || v.is_array())
        {
            let mut opts = Map::new();
            for o in &declared {
                let key = js::string(o.get("key"));
                let v = match opts_in {
                    Value::Object(m) => m.get(&key),
                    _ => None,
                };
                let Some(v) = v.filter(|v| !v.is_null() && *v != "") else {
                    continue;
                };
                match o.get("type").and_then(Value::as_str) {
                    Some("boolean") => {
                        opts.insert(key, json!(*v == json!(true) || *v == json!("true")));
                    }
                    Some("select") => {
                        let ok = o["choices"]
                            .as_array()
                            .is_some_and(|l| l.iter().any(|ch| ch.get("value") == Some(v)));
                        if !ok {
                            return Err(err(400, "option_invalid", json!({ "option": key })));
                        }
                        opts.insert(key, v.clone());
                    }
                    _ => {
                        let s = match v {
                            Value::Number(n) => num_to_string(n.as_f64().unwrap_or(0.0)),
                            other => js::string(Some(other)),
                        };
                        let cut: String = String::from_utf16_lossy(
                            &s.encode_utf16().take(200).collect::<Vec<_>>(),
                        );
                        opts.insert(key, json!(cut));
                    }
                }
            }
            if opts.is_empty() {
                c.shift_remove("options");
            } else {
                c.insert("options".into(), Value::Object(opts));
            }
        }
        if let Some(p) = c.get("port").cloned()
            && !p.is_null()
            && p != ""
        {
            c.insert(
                "port".into(),
                js::number(Some(&p)).map_or(Value::Null, js::num),
            );
        }
        for k in ["database", "projectId", "tunnel"] {
            if c.get(k) == Some(&json!("")) {
                c.insert(k.into(), Value::Null);
            }
        }
        if !js::truthy(c.get("folder")) {
            c.shift_remove("folder");
        } else if !self
            .folders()
            .iter()
            .any(|f| f.get("id") == c.get("folder"))
        {
            return Err(err(
                400,
                "folder_unknown",
                json!({ "folder": js::string(c.get("folder")) }),
            ));
        }
        let ro = js::truthy(c.get("readOnly"));
        c.insert("readOnly".into(), json!(ro));
        if js::truthy(c.get("tunnel")) {
            if !self.tunnels() {
                return Err(err(400, "tunnels_unavailable", Value::Null));
            }
            if !self.tunnel_server(&c["tunnel"]) {
                return Err(err(
                    400,
                    "tunnel_unknown",
                    json!({ "tunnel": js::string(c.get("tunnel")) }),
                ));
            }
            c.shift_remove("host");
            c.shift_remove("port");
        }
        match body.get("password") {
            Some(Value::String(p)) if !p.is_empty() => {
                let bx = self.ctx.vault_encrypt(p)?;
                c.insert("password".into(), bx);
            }
            Some(Value::Null) => {
                c.insert("password".into(), Value::Null);
            }
            _ => {
                if !c.contains_key("password") {
                    c.insert("password".into(), Value::Null);
                }
            }
        }
        Ok(c)
    }

    /// Parametri di connessione per il motore (avvia il tunnel se la connessione lo usa)
    fn connection_target(&self, conn: &Value) -> EResult<(Map<String, Value>, Value)> {
        let mut host = conn.get("host").cloned();
        let mut port = conn.get("port").cloned();
        let mut via = Value::Null;
        if js::truthy(conn.get("tunnel")) {
            if !self.tunnels() {
                return Err(err(400, "tunnels_unavailable", Value::Null).into());
            }
            if !self.tunnel_server(&conn["tunnel"]) {
                return Err(err(400, "tunnel_deleted", json!({ "tunnel": conn["tunnel"] })).into());
            }
            let t = self.ctx.service_call(
                "tunnels",
                "ensureTunnel",
                std::slice::from_ref(&conn["tunnel"]),
            )?;
            host = Some(json!("127.0.0.1"));
            port = t.get("port").cloned();
            via = t.get("label").cloned().unwrap_or(Value::Null);
        }
        let mut o = Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                o.insert(k.into(), v);
            }
        };
        put("host", host);
        put("port", port);
        put("user", conn.get("user").cloned());
        put("password", Some(json!(self.decrypt_password(conn)?)));
        put(
            "database",
            conn.get("database")
                .filter(|d| js::truthy(Some(d)))
                .cloned(),
        );
        put("connectTimeout", Some(json!(CONNECT_TIMEOUT_MS)));
        put(
            "options",
            Some(
                conn.get("options")
                    .filter(|d| js::truthy(Some(d)))
                    .cloned()
                    .unwrap_or(json!({})),
            ),
        );
        put("file", self.connection_file(conn)?.map(Value::String));
        Ok((o, via))
    }

    // ---- pool e query ----

    fn close_pools(&self, id: Option<&str>) {
        let mut pools = self.pools.lock().expect("pool");
        let keys: Vec<String> = pools
            .keys()
            .filter(|k| id.is_none_or(|id| k.starts_with(&format!("{id}\0"))))
            .cloned()
            .collect();
        for k in keys {
            if let Some(p) = pools.remove(&k) {
                p.pool.close();
            }
        }
    }

    fn pool_for(&self, conn: &Value, target: &Target) -> EResult<Arc<dyn Pool>> {
        let engine = self.engine_for(conn)?;
        let db_key = match target {
            Target::NoDatabase => "\0none".to_string(),
            Target::Db(d) => d.clone().unwrap_or_default(),
        };
        let k = format!("{}\0{db_key}", js::string(conn.get("id")));
        let signature = serde_json::to_string(conn).unwrap_or_default();
        {
            let mut pools = self.pools.lock().expect("pool");
            if let Some(c) = pools.get(&k) {
                if c.signature == signature && c.engine.same(&engine) {
                    return Ok(c.pool.clone());
                }
                if let Some(old) = pools.remove(&k) {
                    old.pool.close();
                }
            }
        }
        let (mut options, _) = self.connection_target(conn)?;
        if engine.has_schemas() {
            let schema = match target {
                Target::NoDatabase => None,
                Target::Db(Some(d)) => Some(json!(d)),
                Target::Db(None) => Some(self.default_scope(conn, Some(&engine))),
            };
            match schema {
                Some(s) => {
                    options.insert("schema".into(), s);
                }
                None => {
                    options.shift_remove("schema");
                }
            }
        } else {
            let db = match target {
                Target::NoDatabase => None,
                Target::Db(Some(d)) => Some(json!(d)),
                Target::Db(None) => options.get("database").cloned(),
            };
            match db {
                Some(d) => {
                    options.insert("database".into(), d);
                }
                None => {
                    options.shift_remove("database");
                }
            }
        }
        let pool = engine
            .engine
            .create_pool(&Value::Object(options), js::truthy(conn.get("readOnly")))?;
        self.pools.lock().expect("pool").insert(
            k,
            PoolEntry {
                pool: pool.clone(),
                signature,
                engine,
            },
        );
        Ok(pool)
    }

    fn confirm_token(&self, conn: &Value, database: &Value, sql: &str) -> String {
        let db = if js::truthy(Some(database)) {
            js::string(Some(database))
        } else {
            String::new()
        };
        let msg = format!("{}\0{db}\0{sql}", js::string(conn.get("id")));
        hex(&hmac_sha256(&self.secret, msg.as_bytes()))
    }

    // ---- chiavi esterne ----

    fn table_fks(
        &self,
        conn: &Value,
        pool: &Arc<dyn Pool>,
        db: &Value,
        table: &Value,
    ) -> EResult<Vec<Value>> {
        if !db_name_test(Some(db)) || !db_name_test(Some(table)) {
            return Err(err(400, "name_invalid", Value::Null).into());
        }
        let (db, table) = (js::string(Some(db)), js::string(Some(table)));
        let info = pool.table_info(&db, &table)?;
        if !js::truthy(Some(&info)) {
            return Err(err(404, "table_not_found", json!({ "table": table })).into());
        }
        let mut out = vec![];
        for fk in info["foreignKeys"].as_array().into_iter().flatten() {
            let (cols, refs) = (fk["columns"].as_array(), fk["refColumns"].as_array());
            if cols.is_none_or(|c| c.len() != 1) || refs.is_none_or(|c| c.len() != 1) {
                continue;
            }
            let ref_db = if js::truthy(fk.get("refDatabase")) {
                js::string(fk.get("refDatabase"))
            } else {
                db.clone()
            };
            let ref_table = js::string(fk.get("refTable"));
            let Ok(columns) = pool.columns(&ref_db, &ref_table) else {
                continue;
            };
            if columns.is_empty() {
                continue;
            }
            let names: Vec<Value> = columns.iter().map(|c| c["name"].clone()).collect();
            let ref_col = refs.expect("refColumns")[0].clone();
            let saved = conn
                .get("fkDisplay")
                .and_then(|d| d.get(format!("{ref_db}.{ref_table}")));
            let is_text = |c: &Value| {
                let t = if js::truthy(c.get("dataType")) {
                    c.get("dataType")
                } else {
                    c.get("type")
                };
                TEXT_TYPE_RE.is_match(&js::string_or_undefined(t))
            };
            let others: Vec<&Value> = columns.iter().filter(|c| c["name"] != ref_col).collect();
            let auto: Vec<Value> = others
                .iter()
                .filter(|c| is_text(c))
                .chain(others.iter().filter(|c| !is_text(c)))
                .take(2)
                .map(|c| c["name"].clone())
                .collect();
            let display: Vec<Value> = match saved.and_then(Value::as_array) {
                Some(l) => l
                    .iter()
                    .filter(|n| names.contains(n) && **n != ref_col)
                    .cloned()
                    .collect(),
                None => auto.clone(),
            };
            out.push(json!({
                "column": cols.expect("columns")[0], "refDatabase": ref_db, "refTable": ref_table, "refColumn": ref_col,
                "display": display, "auto": auto, "chosen": saved.is_some_and(Value::is_array), "columns": names,
            }));
        }
        Ok(out)
    }

    fn fk_of(
        &self,
        conn: &Value,
        pool: &Arc<dyn Pool>,
        db: &Value,
        table: &Value,
        column: &str,
    ) -> EResult<Value> {
        self.table_fks(conn, pool, db, table)?
            .into_iter()
            .find(|x| x["column"] == column)
            .ok_or_else(|| err(404, "fk_not_found", json!({ "column": column })).into())
    }

    fn fk_select(engine: &Eng, fk: &Value) -> String {
        std::iter::once(&fk["refColumn"])
            .chain(fk["display"].as_array().into_iter().flatten())
            .map(|n| engine.quote(&js::string(Some(n))))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Espressione di ricerca su una colonna, con un `?`
    fn search_expr(engine: &Eng, quoted: &str) -> EResult<String> {
        if let Some(s) = engine.engine.search(quoted)? {
            return Ok(s);
        }
        let like = engine
            .engine
            .like_operator()?
            .unwrap_or_else(|| "LIKE".into());
        Ok(format!("{} {like} ?", engine.engine.as_text(quoted)?))
    }

    /// Parti comuni di anteprima ed export di una tabella
    fn table_query(
        &self,
        engine: &Eng,
        pool: &Arc<dyn Pool>,
        db: Option<&Value>,
        table: Option<&Value>,
        o: &Value,
    ) -> EResult<Map<String, Value>> {
        if !db_name_test(db) || !db_name_test(table) {
            return Err(err(400, "name_invalid", Value::Null).into());
        }
        let (db, table) = (js::string(db), js::string(table));
        let columns = pool.columns(&db, &table)?;
        if columns.is_empty() {
            return Err(err(404, "table_not_found", json!({ "table": table })).into());
        }
        let names: Vec<&Value> = columns.iter().map(|c| &c["name"]).collect();
        let mut wh: Vec<String> = vec![];
        let mut params: Vec<Value> = vec![];
        let text = match o.get("search") {
            Some(Value::String(s)) => js::trim(s).to_string(),
            _ => String::new(),
        };
        if !text.is_empty() {
            let mut parts = vec![];
            for c in &columns {
                parts.push(Self::search_expr(
                    engine,
                    &engine.quote(&js::string(c.get("name"))),
                )?);
            }
            wh.push(format!("({})", parts.join(" OR ")));
            for _ in &columns {
                params.push(json!(format!("%{}%", escape_like(&text))));
            }
        }
        for f in o
            .get("filters")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let op = f.get("op").and_then(Value::as_str).and_then(filter_op);
            let col = f.get("column");
            let Some((sql, like, no_value)) =
                op.filter(|_| col.is_some_and(|c| names.contains(&c)))
            else {
                return Err(err(
                    400,
                    "filter_invalid",
                    json!({ "column": js::string_or_undefined(col), "op": js::string_or_undefined(f.get("op")) }),
                )
                .into());
            };
            let like_op = engine.engine.like_operator()?;
            let sql = match (&like, like_op) {
                (Some(_), Some(l)) => sql.replace("LIKE", &l),
                _ => sql.to_string(),
            };
            wh.push(format!("{} {sql}", engine.quote(&js::string(col))));
            if !no_value {
                let v = f
                    .get("value")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or(json!(""));
                params.push(match like {
                    Some((pre, post)) => json!(format!("{pre}{}{post}", escape_like(&text_of(&v)))),
                    None => v,
                });
            }
        }
        let mut order_sql = String::new();
        if let Some(sort) = o.get("sort").filter(|s| js::truthy(s.get("column"))) {
            if !names.contains(&&sort["column"]) {
                return Err(err(
                    400,
                    "column_unknown",
                    json!({ "columns": js::string(sort.get("column")) }),
                )
                .into());
            }
            let dir = if sort.get("dir") == Some(&json!("desc")) {
                "DESC"
            } else {
                "ASC"
            };
            order_sql = format!(
                " ORDER BY {} {dir}",
                engine.quote(&js::string(sort.get("column")))
            );
        }
        let mut out = Map::new();
        out.insert("columns".into(), Value::Array(columns));
        out.insert("from".into(), json!(engine.engine.qualify(&db, &table)?));
        out.insert(
            "whereSql".into(),
            json!(if wh.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", wh.join(" AND "))
            }),
        );
        out.insert("params".into(), Value::Array(params));
        out.insert("orderSql".into(), json!(order_sql));
        Ok(out)
    }

    /// Righe totali senza limiti: quelle restituite, o un COUNT(*) della stessa SELECT
    fn totals_of(
        engine: &Eng,
        pool: &Arc<dyn Pool>,
        sql: &str,
        result: &Value,
        session: Option<&mut Box<dyn Session>>,
    ) -> (Value, Value) {
        if result["kind"] != "rows" {
            return (Value::Null, Value::Null);
        }
        let counting = engine.engine.count_query(sql).unwrap_or(Value::Null);
        if !js::truthy(Some(&counting)) {
            return (Value::Null, Value::Null);
        }
        let query_limit = counting.get("limit").cloned().unwrap_or(Value::Null);
        if result["truncated"] != true && !js::truthy(Some(&query_limit)) {
            return (result["rowCount"].clone(), query_limit);
        }
        let count_sql = js::string(counting.get("sql"));
        let r = match session {
            Some(s) => s.execute(&count_sql, 1),
            None => pool.execute(&count_sql, 1, false),
        };
        let total = r
            .ok()
            .and_then(|r| r["rows"].get(0).map(|row| js::number(row.get(0))))
            .flatten()
            .filter(|n| n.is_finite());
        (total.map_or(Value::Null, js::num), query_limit)
    }
}

// ---- gestori ----

fn param<'a>(req: &'a Request, k: &str) -> &'a str {
    req.params.get(k).map_or("", String::as_str)
}

fn now_ms() -> i64 {
    kelbo_ext::now_ms()
}

impl Inner {
    fn info(&self) -> Value {
        let engines: Vec<Value> = self
            .engine_entries()
            .into_iter()
            .map(|(p, e)| {
                json!({
                    "id": p.id, "title": p.title, "extension": p.extension,
                    "connection": e.connection(), "dialect": e.dialect(), "driver": e.engine.driver(),
                })
            })
            .collect();
        let mysql = engines.iter().find(|e| e["id"] == DEFAULT_ENGINE).cloned();
        let default = if mysql.is_some() {
            json!(DEFAULT_ENGINE)
        } else {
            engines.first().map_or(Value::Null, |e| e["id"].clone())
        };
        let mut out = Map::new();
        out.insert("engines".into(), Value::Array(engines));
        out.insert("defaultEngine".into(), default);
        match mysql {
            Some(m) => {
                let put = |o: &mut Map<String, Value>, k: &str, v: Option<&Value>| {
                    if let Some(v) = v {
                        o.insert(k.into(), v.clone());
                    }
                };
                put(&mut out, "driver", m["driver"].get("name"));
                put(&mut out, "version", m["driver"].get("version"));
                out.insert("ready".into(), json!(true));
                put(&mut out, "ddl", m["dialect"].get("ddl"));
            }
            None => {
                out.insert("ready".into(), json!(false));
            }
        }
        Value::Object(out)
    }

    fn param_values(&self, b: &Value) -> R<Value> {
        let (Some(Value::String(connection)), Some(Value::String(sql))) =
            (b.get("connection"), b.get("sql"))
        else {
            return Err(err(400, "params_invalid", Value::Null));
        };
        let names = self.param_names.lock().expect("parametri");
        let mut by_name = Map::new();
        for n in b
            .get("names")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(s) = n.as_str()
                && let Some(v) = names.get(s)
            {
                by_name.insert(s.into(), v.clone());
            }
        }
        let by_name = js_key_order(Value::Object(by_name));
        let q = self
            .query_params
            .lock()
            .expect("parametri")
            .get(&format!("{connection}\0{}", js::trim(sql)))
            .cloned();
        Ok(json!({ "query": q.unwrap_or(Value::Null), "byName": by_name }))
    }

    fn save_param_values(&self, b: &Value) -> R<Value> {
        let saved_ok = |v: Option<&Value>| {
            v.is_some_and(|v| {
                matches!(v.get("value"), Some(Value::String(s)) if js::length(s) <= 10000)
                    && matches!(
                        v.get("type").and_then(Value::as_str),
                        Some("auto" | "text" | "number" | "null")
                    )
            })
        };
        let ok = match (
            b.get("connection"),
            b.get("sql"),
            b.get("params"),
            b.get("values"),
        ) {
            (
                Some(Value::String(_)),
                Some(Value::String(_)),
                Some(Value::Array(ps)),
                Some(vals @ (Value::Object(_) | Value::Array(_))),
            ) => ps.iter().all(|p| {
                p.get("key").is_some_and(Value::is_string)
                    && p.get("name").is_some_and(Value::is_string)
                    && saved_ok(vals.get(js::string(p.get("key"))))
            }),
            _ => false,
        };
        if !ok {
            return Err(err(400, "params_invalid", Value::Null));
        }
        let (connection, sql) = (js::string(b.get("connection")), js::string(b.get("sql")));
        let mut clean = Map::new();
        for p in b["params"].as_array().into_iter().flatten() {
            let k = js::string(p.get("key"));
            let v = &b["values"][&k];
            clean.insert(k, json!({ "value": v["value"], "type": v["type"] }));
        }
        let clean = js_key_order(Value::Object(clean));
        self.query_params.lock().expect("parametri").remember(
            format!("{connection}\0{}", js::trim(&sql)),
            clean.clone(),
            MAX_SAVED_QUERIES,
        );
        let mut names = self.param_names.lock().expect("parametri");
        for p in b["params"].as_array().into_iter().flatten() {
            names.remember(
                js::string(p.get("name")),
                clean[js::string(p.get("key"))].clone(),
                MAX_SAVED_NAMES,
            );
        }
        Ok(json!({ "ok": true }))
    }

    fn list_connections(&self) -> Value {
        let engines: Vec<Value> = self
            .engine_entries()
            .into_iter()
            .map(|(p, _)| json!({ "id": p.id, "title": p.title }))
            .collect();
        json!({
            "connections": self.connections().iter().map(|c| self.public_connection(c)).collect::<Vec<_>>(),
            "folders": self.folders(), "tunnelsAvailable": self.tunnels(), "engines": engines,
        })
    }

    fn folder_label(b: &Value) -> R<String> {
        let label = match b.get("label") {
            Some(Value::String(s)) => js::trim(s).to_string(),
            _ => String::new(),
        };
        if !is_text(Some(&json!(label)), 100) {
            return Err(err(400, "folder_label_required", Value::Null));
        }
        Ok(label)
    }

    fn create_folder(&self, b: &Value) -> R<Value> {
        let label = Self::folder_label(b)?;
        let f = json!({ "id": format!("f{}", hex(&random_bytes::<4>())), "label": label });
        let mut list = self.folders();
        list.push(f.clone());
        self.set("dbFolders", Value::Array(list))?;
        Ok(f)
    }

    fn update_folder(&self, id: &str, b: &Value) -> R<Value> {
        let mut list = self.folders();
        let Some(i) = list.iter().position(|x| x["id"] == id) else {
            return Err(err(404, "folder_unknown", json!({ "folder": id })));
        };
        let label = Self::folder_label(b)?;
        list[i]["label"] = json!(label);
        let f = list[i].clone();
        self.set("dbFolders", Value::Array(list))?;
        Ok(f)
    }

    fn delete_folder(&self, id: &str) -> R<Value> {
        let folders: Vec<Value> = self
            .folders()
            .into_iter()
            .filter(|f| f["id"] != id)
            .collect();
        let conns: Vec<Value> = self
            .connections()
            .into_iter()
            .map(|mut c| {
                if c.get("folder").is_some_and(|f| f == id)
                    && let Some(m) = c.as_object_mut()
                {
                    m.shift_remove("folder");
                }
                c
            })
            .collect();
        let mut m = Map::new();
        m.insert("dbFolders".into(), Value::Array(folders));
        m.insert("dbConnections".into(), Value::Array(conns));
        self.ctx.config_update(m)?;
        Ok(json!({ "ok": true }))
    }

    fn create_connection(&self, b: &Value) -> R<Value> {
        if self.find_connection(b.get("id")).is_some() {
            return Err(err(
                409,
                "id_exists",
                json!({ "id": js::string_or_undefined(b.get("id")) }),
            ));
        }
        let c = Value::Object(self.build_connection(b, None)?);
        let mut list = self.connections();
        list.push(c.clone());
        self.set("dbConnections", Value::Array(list))?;
        Ok(json!({ "ok": true, "connection": self.public_connection(&c) }))
    }

    fn update_connection(&self, id: &str, b: &Value) -> R<Value> {
        let mut list = self.connections();
        let Some(i) = list.iter().position(|c| c["id"] == id) else {
            return Err(err(404, "connection_not_found", json!({ "id": id })));
        };
        list[i] = Value::Object(self.build_connection(b, Some(&list[i]))?);
        let c = list[i].clone();
        self.set("dbConnections", Value::Array(list))?;
        self.close_pools(Some(id));
        Ok(json!({ "ok": true, "connection": self.public_connection(&c) }))
    }

    fn delete_connection(&self, id: &str) -> R<Value> {
        let list: Vec<Value> = self
            .connections()
            .into_iter()
            .filter(|c| c["id"] != id)
            .collect();
        self.set("dbConnections", Value::Array(list))?;
        self.close_pools(Some(id));
        Ok(json!({ "ok": true }))
    }

    fn test_connection(&self, id: &str) -> R<Value> {
        let conn = self.connection_or_404(id)?;
        let engine = self.engine_for(&conn)?;
        let run = || -> EResult<Value> {
            let (options, via) = self.connection_target(&conn)?;
            let started = now_ms();
            let row = engine.engine.test(&Value::Object(options))?;
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            out.extend(obj(row));
            out.insert("via".into(), via);
            out.insert("ms".into(), json!(now_ms() - started));
            Ok(Value::Object(out))
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }

    fn databases(&self, id: &str) -> R<Value> {
        let conn = self.connection_or_404(id)?;
        let engine = self.engine_for(&conn)?;
        let run = || -> EResult<Value> {
            let databases = self
                .pool_for(&conn, &Target::NoDatabase)?
                .list_databases(false)?;
            let def = self.default_scope(&conn, Some(&engine));
            let missing = js::truthy(Some(&def)) && !databases.contains(&def);
            Ok(
                json!({ "databases": databases, "default": def, "defaultMissing": missing, "schemas": engine.has_schemas() }),
            )
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }

    fn tables(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        self.engine_for(&conn)?;
        let db = param(req, "db");
        if !db_name_ok(Some(&json!(db))) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        let run = || -> EResult<Value> {
            Ok(json!({ "tables": self.pool_for(&conn, &Target::Db(None))?.list_tables(db)? }))
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }

    fn table_info(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        self.engine_for(&conn)?;
        let (db, table) = (param(req, "db"), param(req, "table"));
        if !db_name_ok(Some(&json!(db))) || !db_name_ok(Some(&json!(table))) {
            return Err(err(400, "name_invalid", Value::Null));
        }
        let run = || -> EResult<Value> {
            let info = self
                .pool_for(&conn, &Target::Db(None))?
                .table_info(db, table)?;
            if !js::truthy(Some(&info)) {
                return Err(err(404, "table_not_found", json!({ "table": table })).into());
            }
            Ok(info)
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }

    /// Schema di un database per gli add-on (diagrammi, documentazione)
    fn schema(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        self.engine_for(&conn)?;
        let db = param(req, "db");
        if !db_name_ok(Some(&json!(db))) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(None))?;
            let list = pool.list_tables(db)?;
            let model = pool.introspect(db, None)?;
            let type_text = |c: &Value| -> String {
                let mut s = js::string_or_undefined(c.get("type"));
                if c.get("length").is_some_and(|v| !v.is_null()) {
                    s.push_str(&format!("({}", text_of(&c["length"])));
                    if c.get("scale").is_some_and(|v| !v.is_null()) {
                        s.push_str(&format!(",{}", text_of(&c["scale"])));
                    }
                    s.push(')');
                } else if js::truthy(c.get("values")) {
                    let vals: Vec<String> = c["values"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| format!("'{}'", js::string_or_undefined(Some(v))))
                        .collect();
                    s.push_str(&format!("({})", vals.join(",")));
                }
                if js::truthy(c.get("unsigned")) {
                    s.push_str(" UNSIGNED");
                }
                s
            };
            let or = |v: Option<&Value>, d: Value| {
                if js::truthy(v) {
                    v.cloned().unwrap_or(d)
                } else {
                    d
                }
            };
            let mut tables = vec![];
            for t in &list {
                let name = js::string(t.get("name"));
                let def = model
                    .get("tables")
                    .and_then(|m| m.get(&name))
                    .filter(|d| js::truthy(Some(d)));
                if let Some(def) = def {
                    let comment = if js::truthy(def.get("comment")) {
                        def["comment"].clone()
                    } else {
                        or(t.get("comment"), json!(""))
                    };
                    let columns: Vec<Value> = def["columns"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|c| {
                            let ty = if js::truthy(c.get("unsupported")) { c["unsupported"].clone() } else { json!(type_text(c)) };
                            json!({
                                "name": c["name"], "type": ty, "nullable": js::truthy(c.get("nullable")),
                                "autoIncrement": js::truthy(c.get("autoIncrement")), "comment": or(c.get("comment"), json!("")),
                            })
                        })
                        .collect();
                    let fks: Vec<Value> = def["foreignKeys"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|f| {
                            json!({
                                "name": f.get("name").cloned().unwrap_or(Value::Null), "columns": f.get("columns").cloned().unwrap_or(Value::Null),
                                "refTable": f.get("refTable").cloned().unwrap_or(Value::Null), "refColumns": f.get("refColumns").cloned().unwrap_or(Value::Null),
                                "refDatabase": or(f.get("refDatabase"), Value::Null), "onDelete": or(f.get("onDelete"), Value::Null),
                                "onUpdate": or(f.get("onUpdate"), Value::Null),
                            })
                        })
                        .collect();
                    tables.push(json!({
                        "name": t["name"], "view": false, "comment": comment,
                        "rowsEstimate": t.get("rowsEstimate").cloned().unwrap_or(Value::Null),
                        "columns": columns, "primaryKey": or(def.get("primaryKey"), json!([])), "indexes": or(def.get("indexes"), json!([])),
                        "foreignKeys": fks,
                    }));
                } else if js::truthy(t.get("view")) {
                    let cols = pool.columns(db, &name).unwrap_or_default();
                    let cols: Vec<Value> = cols
                        .iter()
                        .map(|c| json!({ "name": c["name"], "type": c["type"], "nullable": js::truthy(c.get("nullable")), "autoIncrement": false, "comment": "" }))
                        .collect();
                    tables.push(json!({
                        "name": t["name"], "view": true, "comment": or(t.get("comment"), json!("")), "rowsEstimate": null,
                        "columns": cols, "primaryKey": [], "indexes": [], "foreignKeys": [],
                    }));
                }
            }
            let engine = if js::truthy(conn.get("type")) {
                conn["type"].clone()
            } else {
                json!("mysql")
            };
            Ok(
                json!({ "connection": conn["id"], "database": db, "engine": engine, "tables": tables }),
            )
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }

    fn foreign_keys(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        self.engine_for(&conn)?;
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(None))?;
            let fks = self.table_fks(
                &conn,
                &pool,
                &json!(param(req, "db")),
                &json!(param(req, "table")),
            )?;
            Ok(json!({ "foreignKeys": fks }))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn fk_options(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let b = &req.body;
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(None))?;
            let column = match b.get("column") {
                None | Some(Value::Null) => String::new(),
                v => js::string(v),
            };
            let fk = self.fk_of(
                &conn,
                &pool,
                &json!(param(req, "db")),
                &json!(param(req, "table")),
                &column,
            )?;
            let q = match b.get("q") {
                Some(Value::String(s)) => String::from_utf16_lossy(
                    &js::trim(s).encode_utf16().take(200).collect::<Vec<_>>(),
                ),
                _ => String::new(),
            };
            let display: Vec<Value> = fk["display"].as_array().cloned().unwrap_or_default();
            let cols: Vec<String> = std::iter::once(&fk["refColumn"])
                .chain(display.iter())
                .map(|v| js::string(Some(v)))
                .collect();
            let mut params = vec![];
            let mut wh = String::new();
            if !q.is_empty() {
                let mut parts = vec![];
                for n in &cols {
                    parts.push(Self::search_expr(&engine, &engine.quote(n))?);
                }
                wh = format!(" WHERE ({})", parts.join(" OR "));
                for _ in &cols {
                    params.push(json!(format!("%{}%", escape_like(&q))));
                }
            }
            let ref_col = js::string(fk.get("refColumn"));
            let order = match display.first() {
                Some(d) => format!(
                    " ORDER BY {}, {}",
                    engine.quote(&js::string(Some(d))),
                    engine.quote(&ref_col)
                ),
                None => format!(" ORDER BY {}", engine.quote(&ref_col)),
            };
            let from = engine.engine.qualify(
                &js::string(fk.get("refDatabase")),
                &js::string(fk.get("refTable")),
            )?;
            let (sql, ps) = engine.engine.page(
                &format!(
                    "SELECT {} FROM {from}{wh}{order}",
                    Self::fk_select(&engine, &fk)
                ),
                &params,
                FK_OPTIONS_MAX + 1,
                0,
            )?;
            let Rows { rows, .. } = pool.query(&sql, &ps)?;
            let more = rows.len() > FK_OPTIONS_MAX;
            let out: Vec<Value> = rows
                .iter()
                .take(FK_OPTIONS_MAX)
                .map(|r| {
                    json!({
                        "value": r.first().map_or(Value::Null, Raw::cell),
                        "labels": r.iter().skip(1).map(Raw::cell).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(
                json!({ "rows": out, "more": more, "display": fk["display"], "refTable": fk["refTable"], "refColumn": fk["refColumn"] }),
            )
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn fk_labels(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let b = &req.body;
        let mut values: Vec<String> = vec![];
        for v in b
            .get("values")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if v.is_null() {
                continue;
            }
            let s = text_of(v);
            if js::length(&s) <= 500 && !values.contains(&s) {
                values.push(s);
            }
        }
        values.truncate(FK_LABELS_MAX);
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(None))?;
            let column = match b.get("column") {
                None | Some(Value::Null) => String::new(),
                v => js::string(v),
            };
            let fk = self.fk_of(
                &conn,
                &pool,
                &json!(param(req, "db")),
                &json!(param(req, "table")),
                &column,
            )?;
            if values.is_empty() || fk["display"].as_array().is_none_or(Vec::is_empty) {
                return Ok(json!({ "labels": {}, "display": fk["display"] }));
            }
            let mut labels = Map::new();
            let from = engine.engine.qualify(
                &js::string(fk.get("refDatabase")),
                &js::string(fk.get("refTable")),
            )?;
            for chunk in values.chunks(200) {
                let marks = vec!["?"; chunk.len()].join(", ");
                let sql = format!(
                    "SELECT {} FROM {from} WHERE {} IN ({marks})",
                    Self::fk_select(&engine, &fk),
                    engine.quote(&js::string(fk.get("refColumn")))
                );
                let params: Vec<Value> = chunk.iter().map(|s| json!(s)).collect();
                for r in pool.query(&sql, &params)?.rows {
                    let key = text_of(&r.first().map_or(Value::Null, Raw::cell));
                    labels.insert(key, Value::Array(r.iter().skip(1).map(Raw::cell).collect()));
                }
            }
            Ok(json!({ "labels": js_key_order(Value::Object(labels)), "display": fk["display"] }))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn set_fk_display(&self, id: &str, b: &Value) -> R<Value> {
        let mut list = self.connections();
        let Some(i) = list.iter().position(|c| c["id"] == id) else {
            return Err(err(404, "connection_not_found", json!({ "id": id })));
        };
        let (db, table) = (b.get("db"), b.get("table"));
        if !db_name_test(db) || !db_name_test(table) {
            return Err(err(400, "name_invalid", Value::Null));
        }
        let columns = b.get("columns").filter(|v| !v.is_null());
        let bad = || {
            err(
                400,
                "fk_display_invalid",
                json!({ "max": FK_DISPLAY_COLUMNS }),
            )
        };
        if let Some(c) = columns {
            let ok = c.as_array().is_some_and(|l| {
                l.len() <= FK_DISPLAY_COLUMNS
                    && l.iter().all(|x| x.is_string() && db_name_ok(Some(x)))
            });
            if !ok {
                return Err(bad());
            }
        }
        let mut display = list[i]
            .get("fkDisplay")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let key = format!("{}.{}", js::string(db), js::string(table));
        match columns.and_then(Value::as_array).filter(|l| !l.is_empty()) {
            Some(l) => {
                let mut uniq: Vec<Value> = vec![];
                for x in l {
                    if !uniq.contains(x) {
                        uniq.push(x.clone());
                    }
                }
                display.insert(key, Value::Array(uniq));
            }
            None => {
                display.shift_remove(&key);
            }
        }
        let display = obj(js_key_order(Value::Object(display)));
        if display.len() > FK_DISPLAY_MAX {
            return Err(bad());
        }
        let mut next = list[i].as_object().cloned().unwrap_or_default();
        if display.is_empty() {
            next.shift_remove("fkDisplay");
        } else {
            next.insert("fkDisplay".into(), Value::Object(display.clone()));
        }
        list[i] = Value::Object(next);
        self.set("dbConnections", Value::Array(list))?;
        Ok(json!({ "ok": true, "fkDisplay": display }))
    }

    fn rows(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let b = &req.body;
        let page_size = js::number(b.get("pageSize"))
            .filter(|n| PAGE_SIZES.iter().any(|p| *p as f64 == *n))
            .unwrap_or(50.0) as usize;
        let page = js::parse_int(b.get("page"))
            .filter(|n| *n != 0.0)
            .unwrap_or(1.0)
            .max(1.0);
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(None))?;
            let t = self.table_query(
                &engine,
                &pool,
                Some(&json!(param(req, "db"))),
                Some(&json!(param(req, "table"))),
                b,
            )?;
            let (from, where_sql, order_sql) = (
                js::string(t.get("from")),
                js::string(t.get("whereSql")),
                js::string(t.get("orderSql")),
            );
            let params = t["params"].as_array().cloned().unwrap_or_default();
            let counted = pool.query(
                &format!("SELECT COUNT(*) AS total FROM {from}{where_sql}"),
                &params,
            )?;
            let first = counted.objects().into_iter().next().unwrap_or_default();
            let total = match first.get("total").filter(|v| !v.is_null()) {
                Some(v) => v.clone(),
                None => first.values().next().cloned().unwrap_or(Value::Null),
            };
            let offset = ((page - 1.0) * page_size as f64) as usize;
            let (sql, ps) = engine.engine.page(
                &format!("SELECT * FROM {from}{where_sql}{order_sql}"),
                &params,
                page_size,
                offset,
            )?;
            let rows = pool.query(&sql, &ps)?;
            let columns = t["columns"].as_array().cloned().unwrap_or_default();
            let pk: Vec<Value> = columns
                .iter()
                .filter(|c| c["key"] == "PRI")
                .map(|c| c["name"].clone())
                .collect();
            Ok(json!({
                "columns": columns, "primaryKey": pk,
                "rows": rows.rows.iter().map(|r| r.iter().map(Raw::cell).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "total": js::number(Some(&total)).map_or(Value::Null, js::num), "page": js::num(page), "pageSize": page_size,
                "pageSizes": PAGE_SIZES,
            }))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }
}

impl Inner {
    fn create_export(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let b = &req.body;
        let format = b
            .get("format")
            .and_then(Value::as_str)
            .filter(|f| export_type(f).is_some());
        let Some(format) = format else {
            return Err(err(400, "format_invalid", Value::Null));
        };
        let source = b.get("source").cloned().unwrap_or(Value::Null);
        let run = || -> EResult<Value> {
            let (spec, name) = match source.get("type").and_then(Value::as_str) {
                Some("table") => {
                    let pool = self.pool_for(&conn, &Target::Db(None))?;
                    let t = self.table_query(
                        &engine,
                        &pool,
                        source.get("db"),
                        source.get("table"),
                        &source,
                    )?;
                    let sql = format!(
                        "SELECT * FROM {}{}{}",
                        js::string(t.get("from")),
                        js::string(t.get("whereSql")),
                        js::string(t.get("orderSql"))
                    );
                    let spec = json!({
                        "sql": sql, "params": t["params"], "database": null, "table": source["table"], "db": source["db"],
                        "withCreate": format == "sql" && source.get("withCreate") != Some(&json!(false)),
                    });
                    (spec, js::string(source.get("table")))
                }
                Some("query") => {
                    let c = engine.engine.classify(source.get("sql"))?;
                    if c["kind"] != "read" {
                        return Err(err(400, "export_read_only", Value::Null).into());
                    }
                    let database = if js::truthy(source.get("database")) {
                        source["database"].clone()
                    } else {
                        self.default_scope(&conn, Some(&engine))
                    };
                    if js::truthy(Some(&database)) && !db_name_ok(Some(&database)) {
                        return Err(err(400, "database_invalid", Value::Null).into());
                    }
                    let spec = json!({
                        "sql": source.get("sql").cloned().unwrap_or(Value::Null), "params": [], "database": database,
                        "table": "result", "db": null, "withCreate": false,
                    });
                    (spec, "query".to_string())
                }
                _ => return Err(err(400, "source_invalid", Value::Null).into()),
            };
            let id = kelbo_ext::random_uuid();
            let stamp: String = kelbo_ext::iso_now()
                .chars()
                .take(19)
                .map(|c| if c == ':' || c == 'T' { '-' } else { c })
                .collect();
            let filename = format!("{}-{stamp}.{format}", FILENAME_RE.replace_all(&name, "_"));
            self.exports.lock().expect("export").insert(
                id.clone(),
                Job {
                    conn_id: js::string(conn.get("id")),
                    format: format.into(),
                    spec: obj(spec),
                    filename: filename.clone(),
                    expires: now_ms() + 60000,
                },
            );
            Ok(json!({ "id": id, "filename": filename }))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn download_export(&self, req: &Request, res: Arc<dyn Body>) -> R<()> {
        let id = param(req, "exportId");
        let job = self.exports.lock().expect("export").remove(id);
        let Some(job) = job.filter(|j| j.expires >= now_ms()) else {
            return Err(err(404, "export_expired", Value::Null));
        };
        let conn = self.connection_or_404(&job.conn_id)?;
        let engine = self.engine_for(&conn)?;
        let started = std::cell::Cell::new(false);
        let run = || -> EResult<()> {
            let pool = self.pool_for(&conn, &Target::of(job.spec.get("database")))?;
            stream_export(&engine, &pool, &job, &res, &started)
        };
        match run() {
            Ok(()) => Ok(()),
            Err(e) if !started.get() => Err(failure(e, 400, Map::new())),
            // dopo le intestazioni: la risposta si interrompe (`res.destroy(e)`)
            Err(e) => Err(thrown(e)),
        }
    }

    fn row(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let (db, table) = (param(req, "db"), param(req, "table"));
        if !db_name_ok(Some(&json!(db))) || !db_name_ok(Some(&json!(table))) {
            return Err(err(400, "name_invalid", Value::Null));
        }
        let b = &req.body;
        let op = b.get("op").and_then(Value::as_str).unwrap_or("");
        if !["insert", "update", "update-many", "delete", "delete-many"].contains(&op) {
            return Err(err(400, "operation_invalid", Value::Null));
        }
        if js::truthy(conn.get("readOnly")) {
            return Err(err(403, "read_only", Value::Null));
        }
        let dbv = json!(db);
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(Some(db.into())))?;
            let columns = pool.columns(db, table)?;
            if columns.is_empty() {
                return Err(err(404, "table_not_found", json!({ "table": table })).into());
            }
            let names: Vec<&Value> = columns.iter().map(|c| &c["name"]).collect();
            let pk: Vec<String> = columns
                .iter()
                .filter(|c| c["key"] == "PRI")
                .map(|c| js::string(c.get("name")))
                .collect();
            let from = engine.engine.qualify(db, table)?;
            let key_of = |k: &Value| -> Map<String, Value> {
                pk.iter()
                    .map(|c| (c.clone(), k.get(c).cloned().unwrap_or(Value::Null)))
                    .collect()
            };
            let check_values = |v: Option<&Value>| -> EResult<Map<String, Value>> {
                let vals = v.and_then(Value::as_object).cloned().unwrap_or_default();
                let unknown: Vec<&String> = vals
                    .keys()
                    .filter(|k| !names.contains(&&json!(k)))
                    .collect();
                if !unknown.is_empty() {
                    let list: Vec<&str> = unknown.iter().map(|s| s.as_str()).collect();
                    return Err(
                        err(400, "column_unknown", json!({ "columns": list.join(", ") })).into(),
                    );
                }
                if !vals.values().all(is_scalar) {
                    return Err(err(400, "values_invalid", Value::Null).into());
                }
                Ok(obj(js_key_order(Value::Object(vals))))
            };
            let key_ok = |k: Option<&Value>| {
                k.and_then(Value::as_object).is_some_and(|k| {
                    pk.iter()
                        .all(|c| k.get(c).is_some_and(|v| is_scalar(v) && !v.is_null()))
                })
            };
            let check_key = |k: Option<&Value>| -> EResult<()> {
                if pk.is_empty() {
                    return Err(err(400, "no_primary_key", Value::Null).into());
                }
                if !key_ok(k) {
                    return Err(err(
                        400,
                        "primary_key_missing",
                        json!({ "columns": pk.join(", ") }),
                    )
                    .into());
                }
                Ok(())
            };
            let ask = |sql: &str, verb: &str| -> Option<Error> {
                let token = self.confirm_token(&conn, &dbv, sql);
                if same_token(b.get("confirm"), &token) {
                    return None;
                }
                Some(Error::reply(
                    428,
                    json!({ "needsConfirmation": true, "token": token, "verb": verb, "database": db, "sql": sql }),
                ))
            };

            if op == "update-many" {
                let changes = b
                    .get("changes")
                    .and_then(Value::as_array)
                    .filter(|l| !l.is_empty() && l.len() <= 1000);
                let Some(changes) = changes else {
                    return Err(err(400, "rows_range", Value::Null).into());
                };
                let mut statements = vec![];
                for ch in changes {
                    check_key(ch.get("key"))?;
                    let vals = check_values(ch.get("values"))?;
                    if vals.is_empty() {
                        return Err(err(400, "nothing_to_update", Value::Null).into());
                    }
                    statements.push(
                        engine
                            .engine
                            .dml_update(&from, &vals, &key_of(&ch["key"]))?,
                    );
                }
                let sql = statements.join(";\n");
                if let Some(e) = ask(&sql, "UPDATE") {
                    return Err(e.into());
                }
                let affected = pool.transaction(&statements)?;
                return Ok(
                    json!({ "kind": "write", "affectedRows": js::num(affected), "statements": statements.len(), "sql": sql }),
                );
            }

            let vals = check_values(b.get("values"))?;
            let sql = match op {
                "delete-many" => {
                    if pk.is_empty() {
                        return Err(err(400, "no_primary_key", Value::Null).into());
                    }
                    let keys = b
                        .get("keys")
                        .and_then(Value::as_array)
                        .filter(|l| !l.is_empty() && l.len() <= 1000);
                    let Some(keys) = keys else {
                        return Err(err(400, "rows_range", Value::Null).into());
                    };
                    if !keys.iter().all(|k| key_ok(Some(k))) {
                        return Err(err(
                            400,
                            "primary_key_missing",
                            json!({ "columns": pk.join(", ") }),
                        )
                        .into());
                    }
                    engine.engine.dml_delete_many(&from, &pk, keys)?
                }
                "insert" => engine.engine.dml_insert(&from, &vals)?,
                _ => {
                    check_key(b.get("key"))?;
                    if op == "update" {
                        if vals.is_empty() {
                            return Err(err(400, "nothing_to_update", Value::Null).into());
                        }
                        engine.engine.dml_update(&from, &vals, &key_of(&b["key"]))?
                    } else {
                        engine.engine.dml_delete(&from, &key_of(&b["key"]))?
                    }
                }
            };
            let verb = if op == "delete-many" {
                "DELETE".to_string()
            } else {
                op.to_uppercase()
            };
            if let Some(e) = ask(&sql, &verb) {
                return Err(e.into());
            }
            let mut out = obj(pool.execute(&sql, 1, false)?);
            out.insert("sql".into(), json!(sql));
            Ok(Value::Object(out))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn create_table(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let db = param(req, "db");
        if !db_name_ok(Some(&json!(db))) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        if js::truthy(conn.get("readOnly")) {
            return Err(err(403, "read_only", Value::Null));
        }
        let sql = engine
            .engine
            .create_table_sql(db, req.body.get("definition"))
            .map_err(ddl)?;
        let token = self.confirm_token(&conn, &json!(db), &sql);
        if !same_token(req.body.get("confirm"), &token) {
            return Err(Error::reply(
                428,
                json!({ "needsConfirmation": true, "token": token, "verb": "CREATE", "database": db, "sql": sql }),
            ));
        }
        let run = || -> EResult<Value> {
            let mut out = obj(self
                .pool_for(&conn, &Target::Db(Some(db.into())))?
                .execute(&sql, 1, false)?);
            out.insert("sql".into(), json!(sql));
            Ok(Value::Object(out))
        };
        run().map_err(|e| {
            let mut extra = Map::new();
            extra.insert("sql".into(), json!(sql));
            failure(e, 400, extra)
        })
    }

    fn query(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let b = &req.body;
        let mut sql = b.get("sql").cloned().unwrap_or(Value::Null);
        let wanted = match &sql {
            Value::String(s) => engine.engine.describe_params(s).map_err(thrown)?,
            _ => vec![],
        };
        if !wanted.is_empty() {
            let Some(params) = b.get("params").and_then(Value::as_object) else {
                return Err(Error::reply(
                    422,
                    json!({ "needsParams": true, "params": wanted }),
                ));
            };
            if !params.values().all(is_scalar) {
                return Err(err(400, "params_invalid", Value::Null));
            }
            let bound = engine
                .engine
                .bind_params(&js::string(Some(&sql)), params)
                .map_err(thrown)?;
            if let Some(missing) = bound
                .get("missing")
                .filter(|m| js::truthy(Some(m)))
                .and_then(Value::as_array)
            {
                let names: Vec<String> = missing
                    .iter()
                    .map(|k| {
                        let w = wanted.iter().find(|w| w.get("key") == Some(k));
                        match w
                            .and_then(|w| w.get("name"))
                            .filter(|n| js::truthy(Some(n)))
                        {
                            Some(n) => js::string(Some(n)),
                            None => js::string(Some(k)),
                        }
                    })
                    .collect();
                return Err(err(
                    400,
                    "params_missing",
                    json!({ "params": names.join(", ") }),
                ));
            }
            sql = bound.get("sql").cloned().unwrap_or(Value::Null);
        }
        let database = if js::truthy(b.get("database")) {
            b["database"].clone()
        } else {
            self.default_scope(&conn, Some(&engine))
        };
        if js::truthy(Some(&database)) && !db_name_ok(Some(&database)) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        let limit = js::parse_int(b.get("limit"))
            .filter(|n| *n != 0.0)
            .unwrap_or(DEFAULT_ROW_LIMIT)
            .clamp(1.0, MAX_ROW_LIMIT) as usize;
        let statements = match &sql {
            Value::String(s) => engine.engine.split_statements(s).map_err(thrown)?,
            _ => vec![],
        };
        if statements.len() > 1 {
            return self.run_batch(
                &engine,
                &conn,
                &statements,
                &sql,
                &database,
                limit,
                b.get("confirm"),
                !wanted.is_empty(),
            );
        }
        let text = js::string(Some(&sql));
        let c = engine.engine.classify(Some(&sql)).map_err(thrown)?;
        if c["kind"] == "invalid" || c["kind"] == "empty" {
            return Err(err(
                400,
                &format!("sql_{}", js::string_or_undefined(c.get("reason"))),
                Value::Null,
            ));
        }
        if c["kind"] == "write" {
            if js::truthy(conn.get("readOnly")) {
                let verb = if js::truthy(c.get("verb")) {
                    js::string(c.get("verb"))
                } else {
                    "?".into()
                };
                return Err(err(403, "read_only_statement", json!({ "verb": verb })));
            }
            let token = self.confirm_token(&conn, &database, &text);
            if !same_token(b.get("confirm"), &token) {
                let schema_verb = c
                    .get("verb")
                    .and_then(Value::as_str)
                    .is_some_and(|v| SCHEMA_VERBS.contains(&v));
                let migration = if schema_verb
                    && self.linked_folder(&conn).is_some()
                    && js::truthy(Some(&database))
                {
                    let p = engine.engine.schema_change(&text).map_err(thrown)?;
                    let p = if js::truthy(Some(&p)) {
                        p
                    } else {
                        json!({ "table": "", "operation": "alter" })
                    };
                    json!({ "proposal": p })
                } else {
                    Value::Null
                };
                let mut out = Map::new();
                out.insert("needsConfirmation".into(), json!(true));
                out.insert("token".into(), json!(token));
                if let Some(v) = c.get("verb") {
                    out.insert("verb".into(), v.clone());
                }
                out.insert(
                    "reason".into(),
                    if js::truthy(c.get("reason")) {
                        c["reason"].clone()
                    } else {
                        Value::Null
                    },
                );
                out.insert(
                    "word".into(),
                    if js::truthy(c.get("word")) {
                        c["word"].clone()
                    } else {
                        Value::Null
                    },
                );
                out.insert("database".into(), database.clone());
                out.insert("sql".into(), sql.clone());
                out.insert("migration".into(), migration);
                return Err(Error::reply(428, Value::Object(out)));
            }
        }
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::of(Some(&database)))?;
            let result = pool.execute(&text, limit, false)?;
            let (total, query_limit) = if c["kind"] == "read" {
                Self::totals_of(&engine, &pool, &text, &result, None)
            } else {
                (Value::Null, Value::Null)
            };
            let mut out = obj(result);
            out.insert("total".into(), total);
            out.insert("queryLimit".into(), query_limit);
            out.insert("statement".into(), c["kind"].clone());
            out.insert("database".into(), database.clone());
            out.insert("limit".into(), json!(limit));
            if !wanted.is_empty() {
                out.insert("sql".into(), sql.clone());
            }
            Ok(Value::Object(out))
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    /// Più istruzioni in un testo: una conferma per tutto il gruppo, poi in ordine sulla stessa
    /// connessione, fermandosi al primo errore
    #[allow(clippy::too_many_arguments)]
    fn run_batch(
        &self,
        engine: &Eng,
        conn: &Value,
        statements: &[Value],
        sql: &Value,
        database: &Value,
        limit: usize,
        confirm: Option<&Value>,
        bound: bool,
    ) -> R<Value> {
        if statements.len() > MAX_STATEMENTS {
            return Err(err(400, "batch_too_many", json!({ "max": MAX_STATEMENTS })));
        }
        let mut kinds = vec![];
        for s in statements {
            kinds.push(engine.engine.classify(s.get("sql")).map_err(thrown)?);
        }
        if let Some(bad) = kinds
            .iter()
            .position(|k| k["kind"] == "invalid" || k["kind"] == "empty")
        {
            let reason = js::string_or_undefined(kinds[bad].get("reason"));
            let message = self
                .ctx
                .message(&err(400, &format!("sql_{reason}"), Value::Null));
            return Err(err(
                400,
                "batch_statement",
                json!({ "n": bad + 1, "error": message }),
            ));
        }
        let writes: Vec<&Value> = kinds.iter().filter(|k| k["kind"] == "write").collect();
        let text = js::string(Some(sql));
        if !writes.is_empty() {
            if js::truthy(conn.get("readOnly")) {
                let verb = if js::truthy(writes[0].get("verb")) {
                    js::string(writes[0].get("verb"))
                } else {
                    "?".into()
                };
                return Err(err(403, "read_only_statement", json!({ "verb": verb })));
            }
            let token = self.confirm_token(conn, database, &text);
            if !same_token(confirm, &token) {
                let mut verbs: Vec<String> = vec![];
                for k in &writes {
                    let v = if js::truthy(k.get("verb")) {
                        js::string(k.get("verb"))
                    } else {
                        "?".into()
                    };
                    if !verbs.contains(&v) {
                        verbs.push(v);
                    }
                }
                return Err(Error::reply(
                    428,
                    json!({
                        "needsConfirmation": true, "token": token, "verb": verbs.join(", "), "reason": null, "word": null,
                        "database": database, "sql": sql, "statements": statements.len(), "writes": writes.len(), "migration": null,
                    }),
                ));
            }
        }
        let pool = self
            .pool_for(conn, &Target::of(Some(database)))
            .map_err(thrown)?;
        let mut session = pool.acquire().map_err(thrown)?;
        let started = now_ms();
        let mut results = vec![];
        let mut failed = Value::Null;
        for (i, s) in statements.iter().enumerate() {
            let s_sql = js::string(s.get("sql"));
            let mut head = Map::new();
            head.insert("n".into(), json!(i + 1));
            head.insert("sql".into(), s["sql"].clone());
            head.insert(
                "start".into(),
                s.get("start").cloned().unwrap_or(Value::Null),
            );
            head.insert("statement".into(), kinds[i]["kind"].clone());
            if let Some(v) = kinds[i].get("verb") {
                head.insert("verb".into(), v.clone());
            }
            match session.execute(&s_sql, limit) {
                Ok(result) => {
                    let (total, query_limit) = if kinds[i]["kind"] == "read" {
                        Self::totals_of(engine, &pool, &s_sql, &result, Some(&mut session))
                    } else {
                        (Value::Null, Value::Null)
                    };
                    let mut r = merge(head, obj(result));
                    r.insert("total".into(), total);
                    r.insert("queryLimit".into(), query_limit);
                    r.insert("limit".into(), json!(limit));
                    results.push(Value::Object(r));
                }
                Err(e) => {
                    failed = json!(i + 1);
                    head.insert("kind".into(), json!("error"));
                    let info = match e {
                        EngineError::Db { message, code } => db_error(&message, code.as_deref()),
                        EngineError::Api(a) => db_error(
                            &a.foreign_message().unwrap_or_else(|| self.ctx.message(&a)),
                            None,
                        ),
                        EngineError::Ddl { key, .. } | EngineError::Keyed { key, .. } => {
                            db_error(&key, None)
                        }
                    };
                    results.push(Value::Object(merge(head, info)));
                    break;
                }
            }
        }
        drop(session);
        let skipped = failed.as_u64().map_or(0, |f| statements.len() as u64 - f);
        let mut out = Map::new();
        out.insert("kind".into(), json!("batch"));
        out.insert("ms".into(), json!(now_ms() - started));
        out.insert("database".into(), database.clone());
        out.insert("limit".into(), json!(limit));
        out.insert("statements".into(), json!(statements.len()));
        out.insert("failed".into(), failed);
        out.insert("skipped".into(), json!(skipped));
        out.insert("results".into(), Value::Array(results));
        if bound {
            out.insert("sql".into(), sql.clone());
        }
        Ok(Value::Object(out))
    }

    fn table_definition(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        self.engine_for(&conn)?;
        let (db, table) = (param(req, "db"), param(req, "table"));
        if !db_name_ok(Some(&json!(db))) || !db_name_ok(Some(&json!(table))) {
            return Err(err(400, "name_invalid", Value::Null));
        }
        let run = || -> EResult<Value> {
            let schema = self
                .pool_for(&conn, &Target::Db(None))?
                .introspect(db, Some(&[table.to_string()]))?;
            let def = schema
                .get("tables")
                .and_then(|t| t.get(table))
                .filter(|d| js::truthy(Some(d)));
            let Some(def) = def else {
                return Err(err(404, "table_not_found", json!({ "table": table })).into());
            };
            Ok(json!({ "table": table, "definition": def }))
        };
        run().map_err(|e| failure(e, 502, Map::new()))
    }
}

/// Export riga per riga dal flusso del motore; `started`: intestazioni già mandate
fn stream_export(
    engine: &Eng,
    pool: &Arc<dyn Pool>,
    job: &Job,
    res: &Arc<dyn Body>,
    started: &std::cell::Cell<bool>,
) -> EResult<()> {
    let spec = &job.spec;
    let format = job.format.as_str();
    let table = js::string(spec.get("table"));
    let mut header = String::new();
    if spec.get("withCreate") == Some(&json!(true)) {
        let text = pool.create_table_text(&js::string(spec.get("db")), &table)?;
        header = format!(
            "-- Structure\nDROP TABLE IF EXISTS {};\n{text};\n\n",
            engine.quote(&table)
        );
    }
    res.head(
        200,
        vec![
            (
                "Content-Type".into(),
                export_type(format).unwrap_or("text/plain").into(),
            ),
            (
                "Content-Disposition".into(),
                format!("attachment; filename=\"{}\"", job.filename),
            ),
        ],
    );
    started.set(true);
    if format == "sql" {
        res.write(format!("-- Export Kelbo {}\n{header}", kelbo_ext::iso_now()).as_bytes());
    }
    let mut fields: Vec<String> = vec![];
    let mut count = 0usize;
    let mut batch: Vec<String> = vec![];
    let mut aborted = false;
    let mut failed: Option<EngineError> = None;
    let flush = |batch: &mut Vec<String>, fields: &[String]| -> bool {
        if batch.is_empty() {
            return true;
        }
        let cols: Vec<String> = fields.iter().map(|f| engine.quote(f)).collect();
        let text = format!(
            "INSERT INTO {} ({}) VALUES\n{};\n",
            engine.quote(&table),
            cols.join(", "),
            batch.join(",\n")
        );
        batch.clear();
        res.write(text.as_bytes())
    };
    let params = spec
        .get("params")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    pool.stream(&js::string(spec.get("sql")), &params, &mut |item| {
        if res.closed() {
            aborted = true;
            return false;
        }
        match item {
            StreamItem::Fields(f) => {
                fields = f;
                if format == "csv" {
                    let line: Vec<String> = fields.iter().map(|f| csv_field(&json!(f))).collect();
                    res.write(format!("{}\r\n", line.join(",")).as_bytes());
                }
                if format == "json" {
                    res.write(b"[");
                }
                true
            }
            StreamItem::Row(row) => {
                let ok = match format {
                    "csv" => {
                        let line: Vec<String> = row
                            .iter()
                            .map(|v| match v.export() {
                                Value::Null => String::new(),
                                x => csv_field(&x),
                            })
                            .collect();
                        res.write(format!("{}\r\n", line.join(",")).as_bytes())
                    }
                    "json" => {
                        let mut o = Map::new();
                        for (i, f) in fields.iter().enumerate() {
                            o.insert(f.clone(), row.get(i).map_or(Value::Null, Raw::export));
                        }
                        let text = js_stringify(&js_key_order(Value::Object(o)));
                        res.write(
                            format!("{}{text}", if count > 0 { ",\n" } else { "\n" }).as_bytes(),
                        )
                    }
                    _ => {
                        let mut lits = vec![];
                        for v in &row {
                            match engine.engine.literal(v) {
                                Ok(l) => lits.push(l),
                                Err(e) => {
                                    failed = Some(e);
                                    return false;
                                }
                            }
                        }
                        batch.push(format!("({})", lits.join(", ")));
                        if batch.len() >= 100 {
                            flush(&mut batch, &fields)
                        } else {
                            true
                        }
                    }
                };
                count += 1;
                if !ok {
                    aborted = true;
                }
                ok
            }
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    if aborted {
        return Ok(());
    }
    if format == "json" {
        res.write(if count > 0 { b"\n]\n" as &[u8] } else { b"]\n" });
    }
    if format == "sql" {
        flush(&mut batch, &fields);
        res.write(format!("-- {count} rows\n").as_bytes());
    }
    Ok(())
}

impl Inner {
    /// Modifica di schema da un elenco di operazioni (designer, editor, confronto)
    fn migrate(&self, req: &Request) -> R<Value> {
        let conn = self.connection_or_404(param(req, "id"))?;
        let engine = self.engine_for(&conn)?;
        let db = param(req, "db");
        if !db_name_ok(Some(&json!(db))) {
            return Err(err(400, "database_invalid", Value::Null));
        }
        if js::truthy(conn.get("readOnly")) {
            return Err(err(403, "read_only", Value::Null));
        }
        let b = &req.body;
        let migration = b
            .get("migration")
            .filter(|m| !m.is_null())
            .cloned()
            .unwrap_or(json!({}));
        let folder = self.linked_folder(&conn);
        let save = folder.is_some() && migration.get("save") != Some(&json!(false));
        let run_db = migration.get("run") != Some(&json!(false));
        let mut replace: Option<String> = None;
        if let Some(rf) = b.get("replaceFile").filter(|v| !v.is_null()) {
            let name = js::string(Some(rf));
            let Some((_, _, abs)) = &folder else {
                return Err(err(
                    400,
                    "migration_replace_invalid",
                    json!({ "file": name }),
                ));
            };
            if !mig::FILE_RE.is_match(&name) || !abs.join(&name).exists() {
                return Err(err(
                    404,
                    "migration_replace_invalid",
                    json!({ "file": name }),
                ));
            }
            replace = Some(name);
        }
        let qualifier = engine.quote(db);
        let label = js::string(conn.get("label"));
        let run = || -> EResult<Value> {
            let pool = self.pool_for(&conn, &Target::Db(Some(db.into())))?;
            let mut operations = b.get("operations").cloned().unwrap_or(Value::Null);
            if let Some(design) = b.get("design").filter(|d| js::truthy(Some(d))) {
                let t = design.get("table");
                if !db_name_test(t) {
                    return Err(err(400, "name_invalid", Value::Null).into());
                }
                let t = js::string(t);
                let current = pool.introspect(db, Some(std::slice::from_ref(&t)))?;
                let Some(current) = current
                    .get("tables")
                    .and_then(|x| x.get(&t))
                    .filter(|d| js::truthy(Some(d)))
                    .cloned()
                else {
                    return Err(err(404, "table_not_found", json!({ "table": t })).into());
                };
                let mut renames = Map::new();
                if let Some(r) = design.get("renames").and_then(Value::as_object) {
                    for (to, from) in r {
                        renames.insert(
                            format!("{t}.{to}"),
                            json!(js::string_or_undefined(Some(from))),
                        );
                    }
                }
                let definition = design
                    .get("definition")
                    .filter(|d| js::truthy(Some(d)))
                    .cloned()
                    .unwrap_or(json!({}));
                let mut from_t = Map::new();
                from_t.insert(t.clone(), current);
                let mut to_t = Map::new();
                to_t.insert(t.clone(), definition);
                let diff = engine.engine.schema_diff(
                    &json!({ "tables": from_t }),
                    &json!({ "tables": to_t }),
                    &js_key_order(Value::Object(renames)),
                )?;
                operations = diff.get("ops").cloned().unwrap_or(json!([]));
                if let Some(n) = design.get("newName").filter(|n| js::truthy(Some(n)))
                    && js::string(Some(n)) != t
                    && let Some(l) = operations.as_array_mut()
                {
                    l.push(json!({ "op": "rename_table", "table": t, "to": js::string(Some(n)) }));
                }
            }
            Self::check_raw(&engine, &operations).map_err(EngineError::Api)?;
            let statements = engine
                .engine
                .schema_statements(db, Some(&operations))
                .map_err(|e| EngineError::Api(ddl(e)))?;
            let sql = statements.join(";\n\n");
            let mut tables: Vec<String> = vec![];
            for o in operations.as_array().into_iter().flatten() {
                if js::truthy(o.get("table")) {
                    let t = js::string(o.get("table"));
                    if !tables.contains(&t) {
                        tables.push(t);
                    }
                }
            }
            let before = pool.introspect(db, Some(&tables))?;
            let warnings = engine.engine.schema_destructive(&operations, &before)?;
            let proposal = engine.engine.schema_propose_name(&operations)?;
            let table = if js::truthy(migration.get("table")) {
                migration["table"].clone()
            } else {
                proposal["table"].clone()
            };
            let operation = if js::truthy(migration.get("operation")) {
                migration["operation"].clone()
            } else {
                proposal["operation"].clone()
            };
            let file_for = || -> EResult<(String, bool)> {
                if let Some(r) = &replace {
                    return Ok((r.clone(), true));
                }
                let (repo, dir, _) = folder.as_ref().expect("cartella");
                let n = Self::numbering(repo, dir)?;
                let name = mig::file_name(
                    n["next"].as_f64().unwrap_or(1.0),
                    n["width"].as_u64().unwrap_or(mig::MIN_WIDTH as u64) as usize,
                    Some(&table),
                    Some(&operation),
                )
                .map_err(mig_err)?;
                Ok((name, false))
            };
            let content = |name: &str, list: &[String]| {
                mig::migration_content(name, &label, Some(&qualifier), &kelbo_ext::iso_now(), list)
            };

            let token = self.confirm_token(&conn, &json!(db), &sql);
            if !same_token(b.get("confirm"), &token) {
                let preview = if save { Some(file_for()?) } else { None };
                let migration_v = match (&preview, &folder) {
                    (Some((name, replaces)), Some((repo, dir, _))) => {
                        let mut m = Map::new();
                        m.insert("file".into(), json!(name));
                        m.insert("dir".into(), json!(dir));
                        m.insert(
                            "repo".into(),
                            repo.get("label").cloned().unwrap_or(Value::Null),
                        );
                        m.insert("content".into(), json!(content(name, &statements)));
                        if *replaces {
                            m.insert("replaces".into(), json!(true));
                        }
                        Value::Object(m)
                    }
                    _ => Value::Null,
                };
                return Err(Error::reply(
                    428,
                    json!({
                        "needsConfirmation": true, "token": token, "verb": "DDL", "database": db, "sql": sql, "statements": statements,
                        "warnings": warnings, "operations": operations, "linked": folder.is_some(),
                        "proposal": { "table": table, "operation": operation }, "migration": migration_v,
                    }),
                )
                .into());
            }
            if !run_db && !save {
                return Err(err(400, "migration_nothing_to_do", Value::Null).into());
            }
            let n_warnings = warnings.as_array().map_or(0, Vec::len);
            if run_db && n_warnings > 0 && b.get("acknowledgeWarnings") != Some(&json!(true)) {
                return Err(err(
                    409,
                    "warnings_not_acknowledged",
                    json!({ "count": n_warnings }),
                )
                .into());
            }
            // 1. file nel repository (numero ricalcolato ora, mai sovrascritto)
            let mut file = Value::Null;
            let mut abs: Option<PathBuf> = None;
            if save {
                let (_, dir, fabs) = folder.as_ref().expect("cartella");
                if !fabs.exists() {
                    return Err(err(404, "dir_not_found", json!({ "dir": dir })).into());
                }
                let (name, _) = file_for()?;
                let text = content(&name, &statements);
                let path = if replace.is_some() {
                    let p = fabs.join(&name);
                    mig::write_atomic(&p, &text)
                        .map_err(|e| EngineError::Api(Error::internal(e)))?;
                    p
                } else {
                    mig::write_exclusive(fabs, &name, &text).map_err(|e| match e {
                        mig::WriteError::Migration(m) => EngineError::Api(mig_err(m)),
                        mig::WriteError::Io(e) => EngineError::Api(Error::internal(e)),
                    })?
                };
                file = json!(name);
                abs = Some(path);
            }
            let dir = folder
                .as_ref()
                .map(|(_, d, _)| json!(d))
                .unwrap_or(Value::Null);
            if !run_db {
                return Ok(
                    json!({ "ok": true, "ran": false, "executed": [], "file": file, "dir": dir, "sql": sql }),
                );
            }
            // 2. istruzioni sul DB, una alla volta
            let mut executed: Vec<String> = vec![];
            for statement in &statements {
                if let Err(e) = pool.execute(statement, 1, false) {
                    if let Some(a) = &abs {
                        if executed.is_empty() {
                            let _ = std::fs::remove_file(a);
                        } else {
                            let _ =
                                mig::write_atomic(a, &content(&js::string(Some(&file)), &executed));
                        }
                    }
                    let mut extra = Map::new();
                    extra.insert("executed".into(), json!(executed));
                    extra.insert("failed".into(), json!(statement));
                    extra.insert(
                        "file".into(),
                        if executed.is_empty() {
                            Value::Null
                        } else {
                            file.clone()
                        },
                    );
                    return Err(EngineError::Api(failure(e, 400, extra)));
                }
                executed.push(statement.clone());
            }
            Ok(
                json!({ "ok": true, "ran": true, "executed": executed, "file": file, "dir": if save { dir } else { Value::Null }, "sql": sql }),
            )
        };
        run().map_err(|e| failure(e, 400, Map::new()))
    }

    fn migration_repos_route(&self) -> Value {
        let (source, repos) = self.migration_repos();
        let list: Vec<Value> = repos
            .iter()
            .map(|r| json!({ "id": r["id"], "label": r["label"] }))
            .collect();
        json!({ "source": source, "repos": list })
    }

    fn dir_query(v: Option<&String>) -> String {
        v.cloned().unwrap_or_default()
    }

    fn migration_status(&self, id: &str) -> R<Value> {
        let conn = self.connection_or_404(id)?;
        let Some(m) = conn.get("migrations").filter(|m| js::truthy(Some(m))) else {
            return Ok(json!({ "linked": false }));
        };
        let (_, repos) = self.migration_repos();
        let Some(repo) = repos.into_iter().find(|r| r.get("id") == m.get("repo")) else {
            return Ok(
                json!({ "linked": true, "repo": { "id": m["repo"], "missing": true }, "dir": m["dir"] }),
            );
        };
        let mut out = Map::new();
        out.insert("linked".into(), json!(true));
        out.insert(
            "repo".into(),
            json!({ "id": repo["id"], "label": repo["label"] }),
        );
        out.insert("dir".into(), m["dir"].clone());
        out.extend(obj(Self::numbering(&repo, &js::string(m.get("dir")))?));
        Ok(Value::Object(out))
    }

    fn link_migrations(&self, id: &str, b: &Value) -> R<Value> {
        let conn = self.connection_or_404(id)?;
        let repo = self.repo_or_404(b.get("repo"))?;
        let dir = match b.get("dir") {
            None | Some(Value::Null) => String::new(),
            v => js::string(v),
        };
        mig::list_folders(Path::new(&js::string(repo.get("path"))), &dir).map_err(mig_err)?;
        let migrations = json!({ "repo": repo["id"], "dir": dir });
        let list: Vec<Value> = self
            .connections()
            .into_iter()
            .map(|mut c| {
                if c["id"] == conn["id"]
                    && let Some(m) = c.as_object_mut()
                {
                    m.insert("migrations".into(), migrations.clone());
                }
                c
            })
            .collect();
        self.set("dbConnections", Value::Array(list))?;
        Ok(json!({ "ok": true, "migrations": migrations }))
    }

    fn unlink_migrations(&self, id: &str) -> R<Value> {
        let conn = self.connection_or_404(id)?;
        let list: Vec<Value> = self
            .connections()
            .into_iter()
            .map(|mut c| {
                if c["id"] == conn["id"]
                    && let Some(m) = c.as_object_mut()
                {
                    m.insert("migrations".into(), Value::Null);
                }
                c
            })
            .collect();
        self.set("dbConnections", Value::Array(list))?;
        Ok(json!({ "ok": true }))
    }

    /// Connessioni da un file esportato altrove: password ri-cifrate con la chiave attuale
    fn import_connections(&self, b: &Value) -> R<Value> {
        if self.ctx.vault_state()? != "unlocked" {
            self.ctx.vault_encrypt("")?; // 423 del core: vault bloccato o da creare
        }
        let file = b.get("config").cloned().unwrap_or(Value::Null);
        let mode = b
            .get("mode")
            .and_then(Value::as_str)
            .filter(|m| *m == "merge" || *m == "replace");
        let Some(mode) = mode else {
            return Err(err(400, "mode_invalid", Value::Null));
        };
        let Some(incoming) = file.get("dbConnections").and_then(Value::as_array) else {
            return Err(err(400, "file_no_connections", Value::Null));
        };
        let with_password = incoming.iter().any(|c| js::truthy(c.get("password")));
        let mut handle = None;
        if with_password {
            let record = file.get("vault").cloned().unwrap_or(Value::Null);
            if !self.ctx.vault_is_record(&record) {
                return Err(err(400, "file_no_vault", Value::Null));
            }
            handle = self.ctx.vault_open_foreign(&record, b.get("password"))?;
            if handle.is_none() {
                return Err(err(401, "wrong_file_password", Value::Null));
            }
        }
        let mut converted: Vec<Map<String, Value>> = vec![];
        for c in incoming {
            let mut conn = js::pick(c, &CONNECTION_FIELDS);
            let pw = if js::truthy(c.get("password")) {
                let plain = self
                    .ctx
                    .vault_foreign_decrypt(handle.unwrap_or(u64::MAX), &c["password"])
                    .map_err(|_| err(400, "file_passwords_unreadable", Value::Null))?;
                self.ctx
                    .vault_encrypt(&plain)
                    .map_err(|_| err(400, "file_passwords_unreadable", Value::Null))?
            } else {
                Value::Null
            };
            conn.insert("password".into(), pw);
            converted.push(conn);
        }
        let file_folders: Vec<Value> = file
            .get("dbFolders")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .map(|f| Value::Object(js::pick(f, &FOLDER_FIELDS)))
                    .collect()
            })
            .unwrap_or_default();
        let current_folders = self.folders();
        let next_folders: Vec<Value> = if mode == "replace" {
            file_folders
        } else {
            let mut l = current_folders.clone();
            l.extend(
                file_folders
                    .into_iter()
                    .filter(|f| !current_folders.iter().any(|c| c.get("id") == f.get("id"))),
            );
            l
        };
        let known = |id: Option<&Value>| next_folders.iter().any(|f| f.get("id") == id);
        for c in &mut converted {
            if c.get("folder").is_some_and(|f| !f.is_null()) && !known(c.get("folder")) {
                c.shift_remove("folder");
            }
        }
        let current = self.connections();
        let has = |id: Option<&Value>| current.iter().any(|c| c.get("id") == id);
        let mut next: Vec<Value> = if mode == "replace" {
            converted.iter().cloned().map(Value::Object).collect()
        } else {
            let mut l = current.clone();
            l.extend(
                converted
                    .iter()
                    .filter(|c| !has(c.get("id")))
                    .cloned()
                    .map(Value::Object),
            );
            l
        };
        for c in &mut next {
            if c.get("folder").is_some_and(|f| !f.is_null())
                && !known(c.get("folder"))
                && let Some(m) = c.as_object_mut()
            {
                m.shift_remove("folder");
            }
        }
        let imported = if mode == "replace" {
            converted.len()
        } else {
            next.len() - current.len()
        };
        let skipped = if mode == "replace" {
            0
        } else {
            converted.iter().filter(|c| has(c.get("id"))).count()
        };
        let mut m = Map::new();
        m.insert("dbFolders".into(), Value::Array(next_folders.clone()));
        m.insert("dbConnections".into(), Value::Array(next));
        self.ctx.config_update(m)?;
        self.close_pools(None);
        Ok(json!({ "ok": true, "imported": imported, "skipped": skipped }))
    }

    // ---- strumenti MCP: solo letture, con il vault sbloccato ----

    fn mcp(&self, handler: &str, a: &Value) -> R<Value> {
        match handler {
            "connections" => {
                self.mcp_unlocked()?;
                let list: Vec<Value> = self
                    .connections()
                    .iter()
                    .map(|c| {
                        let tunnel = js::truthy(c.get("tunnel"));
                        let or_null = |k: &str| {
                            if js::truthy(c.get(k)) {
                                c[k].clone()
                            } else {
                                Value::Null
                            }
                        };
                        let mut m = Map::new();
                        m.insert("id".into(), c.get("id").cloned().unwrap_or(Value::Null));
                        m.insert(
                            "label".into(),
                            c.get("label").cloned().unwrap_or(Value::Null),
                        );
                        m.insert("type".into(), json!(Self::engine_type(c)));
                        if tunnel {
                            m.insert("host".into(), Value::Null);
                            m.insert("port".into(), Value::Null);
                        } else {
                            if let Some(h) = c.get("host") {
                                m.insert("host".into(), h.clone());
                            }
                            if let Some(p) = c.get("port") {
                                m.insert("port".into(), p.clone());
                            }
                        }
                        m.insert("tunnel".into(), or_null("tunnel"));
                        m.insert("database".into(), or_null("database"));
                        m.insert("readOnly".into(), json!(js::truthy(c.get("readOnly"))));
                        Value::Object(m)
                    })
                    .collect();
                Ok(json!({ "connections": list }))
            }
            "databases" => {
                let conn = self.mcp_connection(a.get("connection"))?;
                self.engine_for(&conn)?;
                let pool = self.pool_for(&conn, &Target::Db(None)).map_err(thrown)?;
                Ok(json!({ "databases": pool.list_databases(true).map_err(thrown)? }))
            }
            "tables" => {
                let conn = self.mcp_connection(a.get("connection"))?;
                let db = self.mcp_database(&conn, a.get("database"))?;
                self.engine_for(&conn)?;
                let pool = self.pool_for(&conn, &Target::Db(None)).map_err(thrown)?;
                let tables: Vec<Value> = pool
                    .list_tables(&db)
                    .map_err(thrown)?
                    .into_iter()
                    .map(|mut t| {
                        if let Some(m) = t.as_object_mut() {
                            m.shift_remove("type");
                        }
                        t
                    })
                    .collect();
                Ok(json!({ "database": db, "tables": tables }))
            }
            "describe" => {
                let conn = self.mcp_connection(a.get("connection"))?;
                let db = self.mcp_database(&conn, a.get("database"))?;
                if !db_name_test(a.get("table")) {
                    return Err(err(400, "name_invalid", Value::Null));
                }
                let table = js::string(a.get("table"));
                self.engine_for(&conn)?;
                let pool = self.pool_for(&conn, &Target::Db(None)).map_err(thrown)?;
                let schema = pool
                    .introspect(&db, Some(std::slice::from_ref(&table)))
                    .map_err(thrown)?;
                let Some(def) = schema
                    .get("tables")
                    .and_then(|t| t.get(&table))
                    .filter(|d| js::truthy(Some(d)))
                else {
                    return Err(err(404, "table_not_found", json!({ "table": table })));
                };
                let mut out = Map::new();
                out.insert("database".into(), json!(db));
                out.insert("table".into(), json!(table));
                out.extend(obj(def.clone()));
                Ok(Value::Object(out))
            }
            "query" => {
                let conn = self.mcp_connection(a.get("connection"))?;
                let db = if js::truthy(a.get("database")) {
                    json!(self.mcp_database(&conn, a.get("database"))?)
                } else {
                    self.default_scope(&conn, None)
                };
                let engine = self.engine_for(&conn)?;
                let c = engine.engine.classify(a.get("sql")).map_err(thrown)?;
                if c["kind"] != "read" {
                    let verb = if js::truthy(c.get("verb")) {
                        js::string(c.get("verb"))
                    } else {
                        "?".into()
                    };
                    return Err(err(400, "mcp_read_only", json!({ "verb": verb })));
                }
                let limit = match a.get("limit") {
                    None => 100.0,
                    v => js::parse_int(v).filter(|n| *n != 0.0).unwrap_or(100.0),
                }
                .clamp(1.0, 1000.0) as usize;
                let pool = self
                    .pool_for(&conn, &Target::of(Some(&db)))
                    .map_err(thrown)?;
                let r = pool
                    .execute(&js::string(a.get("sql")), limit, true)
                    .map_err(thrown)?;
                let columns: Vec<Value> = r["columns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| c["name"].clone())
                    .collect();
                Ok(
                    json!({ "database": db, "columns": columns, "rows": r["rows"], "rowCount": r["rowCount"], "truncated": r["truncated"], "ms": r["ms"] }),
                )
            }
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }
}

// ---- regole delle sezioni di config ----

fn validate_folders(list: &Value) -> R<()> {
    let Some(list) = list.as_array() else {
        return Err(err(400, "not_a_list", json!({ "section": "dbFolders" })));
    };
    let mut seen: Vec<&Value> = vec![];
    for f in list {
        let id = f.get("id");
        let ok = f.is_object()
            && KEY_RE.is_match(&if js::truthy(id) {
                js::string(id)
            } else {
                String::new()
            });
        if !ok {
            let shown = match id {
                None | Some(Value::Null) => String::new(),
                v => js::string(v),
            };
            return Err(err(400, "folder_id", json!({ "id": shown })));
        }
        if !is_text(f.get("label"), 100) {
            return Err(err(400, "folder_label", json!({ "id": f["id"] })));
        }
        if seen.contains(&&f["id"]) {
            return Err(err(400, "duplicate_folder", json!({ "id": f["id"] })));
        }
        seen.push(&f["id"]);
    }
    Ok(())
}

fn normalize_list(v: Value, fields: &[&str]) -> Value {
    match v {
        Value::Array(l) => Value::Array(
            l.iter()
                .map(|x| Value::Object(js::pick(x, fields)))
                .collect(),
        ),
        other => other,
    }
}

impl Extension for DbClient {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "info",
            "listConnections",
            "projectTunnels",
            "nativeConns",
            "nativeView",
            "nativeData",
            "nativeResult",
            "nativeOptions",
            "nativeDbs",
            "nativeWidget",
            "nativeOp",
            "createConnection",
            "updateConnection",
            "deleteConnection",
            "createFolder",
            "updateFolder",
            "deleteFolder",
            "importConnections",
            "testConnection",
            "databases",
            "tables",
            "schema",
            "tableInfo",
            "foreignKeys",
            "fkOptions",
            "fkLabels",
            "setFkDisplay",
            "rows",
            "row",
            "createTable",
            "tableDefinition",
            "migrate",
            "createExport",
            "downloadExport",
            "query",
            "paramValues",
            "saveParamValues",
            "migrationRepos",
            "migrationFolders",
            "createMigrationFolder",
            "migrationScan",
            "migrationStatus",
            "linkMigrations",
            "unlinkMigrations",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["connections", "databases", "tables", "describe", "query"]
    }

    fn sections(&self) -> Vec<Section> {
        let me = self.0.clone();
        vec![
            Section {
                key: "dbFolders".into(),
                empty: Some(json!([])),
                id_field: Some("id".into()),
                normalize: Some(Arc::new(|v: Value| normalize_list(v, &FOLDER_FIELDS))),
                validate: Some(Arc::new(|v: &Value, _: &Map<String, Value>| {
                    validate_folders(v)
                })),
                ..Default::default()
            },
            Section {
                key: "dbConnections".into(),
                empty: Some(json!([])),
                id_field: Some("id".into()),
                normalize: Some(Arc::new(|v: Value| normalize_list(v, &CONNECTION_FIELDS))),
                validate: Some(Arc::new(move |v: &Value, cfg: &Map<String, Value>| {
                    let Some(list) = v.as_array() else {
                        return Err(err(
                            400,
                            "not_a_list",
                            json!({ "section": "dbConnections" }),
                        ));
                    };
                    let mut seen: Vec<&Value> = vec![];
                    for c in list {
                        me.validate_connection(c)?;
                        if seen.contains(&&c["id"]) {
                            return Err(err(400, "duplicate_connection", json!({ "id": c["id"] })));
                        }
                        seen.push(&c["id"]);
                        if c.get("password").is_some_and(|p| !p.is_null())
                            && !js::truthy(cfg.get("vault"))
                        {
                            return Err(err(
                                400,
                                "password_without_vault",
                                json!({ "id": c["id"] }),
                            ));
                        }
                        if c.get("folder").is_some_and(|f| !f.is_null())
                            && !cfg
                                .get("dbFolders")
                                .and_then(Value::as_array)
                                .is_some_and(|l| l.iter().any(|f| f.get("id") == c.get("folder")))
                        {
                            return Err(err(
                                400,
                                "connection_folder_missing",
                                json!({ "id": c["id"], "folder": c["folder"] }),
                            ));
                        }
                    }
                    Ok(())
                })),
                ..Default::default()
            },
        ]
    }

    fn services(&self) -> &'static [Service] {
        &[Service {
            name: "decryptPassword",
            is_async: false,
        }]
    }

    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        match name {
            "decryptPassword" => Ok(json!(
                self.0
                    .decrypt_password(args.first().unwrap_or(&Value::Null))?
            )),
            other => Err(Error::internal(format!("servizio sconosciuto: {other}"))),
        }
    }

    fn project_links(&self, project: &Value) -> Vec<Value> {
        self.0
            .connections()
            .iter()
            .filter(|c| c.get("projectId").is_some() && c.get("projectId") == project.get("id"))
            .map(|c| json!({ "key": "links.connection", "params": { "name": c["label"] } }))
            .collect()
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let me = &self.0;
        let b = &req.body;
        let id = param(req, "id");
        match handler {
            "info" => Ok(me.info()),
            "paramValues" => me.param_values(b),
            "saveParamValues" => me.save_param_values(b),
            "listConnections" => Ok(me.list_connections()),
            // per il widget dei tunnel: i tunnel usati dalle connessioni di un progetto, con il
            // loro stato (on, off, wait: in riconnessione, missing: server che non c'è più)
            "projectTunnels" => {
                let project = json!(req.param("id"));
                let servers = me
                    .ctx
                    .service_call("tunnels", "listServers", &[])
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                let mut used: Vec<(Value, Vec<String>)> = vec![];
                for c in me.connections() {
                    if c.get("projectId") != Some(&project) {
                        continue;
                    }
                    let Some(t) = c["tunnel"].as_str().filter(|t| !t.is_empty()) else {
                        continue;
                    };
                    let label = js::string_or_empty(c.get("label"));
                    match used.iter_mut().find(|(k, _)| *k == t) {
                        Some((_, l)) => l.push(label),
                        None => used.push((json!(t), vec![label])),
                    }
                }
                let rows: Vec<Value> = used
                    .into_iter()
                    .map(|(k, by)| {
                        let s = servers.iter().find(|s| s["key"] == k);
                        let tn = s.map(|s| s["tunnel"].clone()).unwrap_or(Value::Null);
                        let state = match (&tn, s) {
                            (_, None) => "missing",
                            (Value::Null, _) => "off",
                            (t, _) if t["reconnecting"] == true => "wait",
                            _ => "on",
                        };
                        json!({
                            "key": k, "label": s.map_or(k.clone(), |s| s["label"].clone()),
                            "tunnel": tn, "state": state, "usedBy": by.join(", "),
                        })
                    })
                    .collect();
                Ok(json!({ "rows": rows }))
            }
            "createFolder" => me.create_folder(b),
            "updateFolder" => me.update_folder(id, b),
            "deleteFolder" => me.delete_folder(id),
            "createConnection" => me.create_connection(b),
            "updateConnection" => me.update_connection(id, b),
            "deleteConnection" => me.delete_connection(id),
            "testConnection" => me.test_connection(id),
            "databases" => me.databases(id),
            "tables" => me.tables(req),
            "tableInfo" => me.table_info(req),
            "schema" => me.schema(req),
            "foreignKeys" => me.foreign_keys(req),
            "fkOptions" => me.fk_options(req),
            "fkLabels" => me.fk_labels(req),
            "setFkDisplay" => me.set_fk_display(id, b),
            "rows" => me.rows(req),
            "createExport" => me.create_export(req),
            "row" => me.row(req),
            "createTable" => me.create_table(req),
            "query" => me.query(req),
            "tableDefinition" => me.table_definition(req),
            "migrate" => me.migrate(req),
            "migrationRepos" => Ok(me.migration_repos_route()),
            "migrationFolders" => {
                let repo = me.repo_or_404(Some(&json!(param(req, "repo"))))?;
                let dir = Inner::dir_query(req.query.get("dir"));
                mig::list_folders(Path::new(&js::string(repo.get("path"))), &dir).map_err(mig_err)
            }
            "createMigrationFolder" => {
                let repo = me.repo_or_404(Some(&json!(param(req, "repo"))))?;
                let parent = match b.get("parent") {
                    None | Some(Value::Null) => String::new(),
                    v => js::string(v),
                };
                let dir = mig::create_folder(
                    Path::new(&js::string(repo.get("path"))),
                    &parent,
                    b.get("name"),
                )
                .map_err(mig_err)?;
                Ok(json!({ "ok": true, "dir": dir }))
            }
            "migrationScan" => {
                let repo = me.repo_or_404(Some(&json!(param(req, "repo"))))?;
                Inner::numbering(&repo, &Inner::dir_query(req.query.get("dir")))
            }
            "migrationStatus" => me.migration_status(id),
            "linkMigrations" => me.link_migrations(id, b),
            "unlinkMigrations" => me.unlink_migrations(id),
            "importConnections" => me.import_connections(b),
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    fn download(&self, handler: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        match handler {
            "downloadExport" => self.0.download_export(req, body),
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        self.0.mcp(handler, args)
    }

    fn vault_lock(&self) {
        self.0.close_pools(None);
    }

    fn vault_reset(&self, cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        let list: Vec<Value> = cfg
            .get("dbConnections")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|c| {
                let mut m = c.as_object().cloned().unwrap_or_default();
                m.insert("password".into(), Value::Null);
                Value::Object(m)
            })
            .collect();
        let mut out = Map::new();
        out.insert("dbConnections".into(), Value::Array(list));
        Ok(out)
    }

    fn shutdown(&self) {
        self.0.close_pools(None);
    }
}
