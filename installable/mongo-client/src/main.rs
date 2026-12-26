// Client MongoDB per Kelbo 3 (server.js): connessioni (sezione "mongoConnections", cartelle in
// "mongoFolders") con la password cifrata dal vault del core, database e collezioni, documenti in
// Extended JSON, editor in sintassi mongosh. Nessuna modifica parte da sola: il server
// restituisce l'operazione esatta e la esegue solo con il token di conferma legato a
// quell'operazione; le connessioni in sola lettura le rifiutano.
#![allow(clippy::result_large_err)]

mod ejson;
mod mongosh;
mod native;
mod runner;

use ejson::{EjsonError, canonical, doc_json, from_canonical, shell, to_json};
use hmac::{Hmac, Mac};
use kelbo_ext::validate::{KEY_RE, is_port, is_text};
use kelbo_ext::{
    Body, Ctx, Error, Extension, Map, Request, Result, Section, Value, is_box, js, json, now_ms,
};
use mongodb::bson::{Bson, Document, doc};
use mongodb::options::ClientOptions;
use mongodb::sync::{Client, Cursor};
use mongosh::{Kind, ShellError, Statement};
use regex::Regex;
use runner::{Conn, Fail, QUERY_TIMEOUT_MS};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const FIELDS: &[&str] = &[
    "id",
    "label",
    "uri",
    "host",
    "port",
    "user",
    "password",
    "authSource",
    "database",
    "tls",
    "tlsInsecure",
    "tunnel",
    "readOnly",
    "folder",
    "projectId",
];
const FOLDER_FIELDS: &[&str] = &["id", "label"];
static HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(\[[0-9a-f:.]+\]|[A-Za-z0-9._-]{1,253})$").unwrap());
// nome di database e di collezione
static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[^\x00$/\\. "]{1,64}$"#).unwrap());
static URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^mongodb(\+srv)?://[^\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]{1,1000}$").unwrap()
});
static URI_PASSWORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^mongodb(\+srv)?://[^@/]*:[^@/]*@").unwrap());
// campo di un documento: "a.b.c", senza "$" iniziale né segmenti vuoti
static PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^.\x00]+(\.[^.\x00]+)*$").unwrap());
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const PAGE_SIZES: [u32; 5] = [10, 25, 50, 100, 250];
const MAX_EXPORT: usize = 100_000;
const MAX_BATCH: usize = 1000;
const RESULT_LIMITS: [u32; 4] = [50, 100, 500, 1000];
const MAX_CODE: usize = 200_000;
const OPS: &[&str] = &[
    "insertOne",
    "insertMany",
    "replaceOne",
    "deleteMany",
    "dropCollection",
    "updateFields",
    "createCollection",
    "renameCollection",
    "createIndex",
    "dropIndex",
];

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

/// Nome di collezione: senza "system." iniziale, niente "$" né NUL
fn coll_ok(name: &str) -> bool {
    !name.starts_with("system.")
        && !name.contains(['\0', '$'])
        && (1..=120).contains(&js::length(name))
}

fn name_ok(name: &str) -> bool {
    NAME_RE.is_match(name) && js::length(name) <= 64
}

/// `String(v ?? '')` di un parametro
fn text(v: Option<&Value>) -> String {
    js::string(v)
}

// CSV RFC 4180: virgolette quando servono
fn csv_field(s: &str) -> String {
    if s.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn json_text(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// Un numero di JSON come `String(n)` di JavaScript
fn number_text(n: &serde_json::Number) -> String {
    match n.as_i64().or_else(|| n.as_u64().map(|u| u as i64)) {
        Some(i) if n.is_i64() || n.is_u64() => i.to_string(),
        _ => js::number_to_string(n.as_f64().unwrap_or(0.0)),
    }
}

// valore relaxed → testo di una cella CSV (tipi speciali come testo semplice)
fn csv_value(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_text(n),
        Some(Value::Object(o)) if o.len() == 1 => {
            let (k, x) = o.iter().next().unwrap();
            match k.as_str() {
                "$oid" | "$numberDecimal" | "$numberLong" | "$numberDouble" => js::string(Some(x)),
                "$date" => match x {
                    Value::String(s) => s.clone(),
                    other => json_text(other),
                },
                _ => json_text(&Value::Object(o.clone())),
            }
        }
        Some(other) => json_text(other),
    }
}

type HmacSha256 = Hmac<Sha256>;

struct Inner {
    ctx: Arc<dyn Ctx>,
    clients: Mutex<HashMap<String, (Conn, String)>>,
    secret: [u8; 32],
}

struct MongoClient(Arc<Inner>);

/// `v && typeof v === 'object' && !Array.isArray(v)` di un valore letto con EJSON.parse
/// (relaxed: false): i numeri sono oggetti Int32/Double, i tipi speciali classi di js-bson
fn js_object(v: &Bson) -> bool {
    !matches!(
        v,
        Bson::Null | Bson::Undefined | Bson::Boolean(_) | Bson::String(_) | Bson::Array(_)
    )
}

fn ejson_err(e: EjsonError) -> Error {
    err(400, e.key, e.params)
}

/// `ctx.error(...)` per gli errori della shell
fn shell_err(e: ShellError) -> Error {
    match e {
        ShellError::Key(k, p) => err(400, k, p),
        ShellError::Bson(m) => Error::internal(m),
    }
}

// errori del driver: messaggio originale (non tradotto) come parametro
fn driver(e: Fail) -> Error {
    match e {
        Fail::Driver(m) => err(502, "mongo", json!({ "error": m })),
        Fail::Shell(s) => shell_err(s),
        Fail::Api(e) => *e,
    }
}

fn run<T>(r: runner::R<T>) -> Result<T> {
    r.map_err(driver)
}

fn parse(v: Option<&Value>, what: &str) -> Result<Bson> {
    ejson::parse(v, what, true).map_err(ejson_err)
}

fn parse_any(v: Option<&Value>, what: &str) -> Result<Bson> {
    ejson::parse(v, what, false).map_err(ejson_err)
}

fn as_doc(b: Bson) -> Document {
    match b {
        Bson::Document(d) => d,
        _ => Document::new(),
    }
}

fn from_canon(v: &Value) -> Bson {
    from_canonical(v).unwrap_or(Bson::Null)
}

/// `searchParams.set(k, v)`
fn set_param(url: &mut url::Url, k: &str, v: &str) {
    let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    match pairs.iter().position(|(pk, _)| pk == k) {
        Some(i) => {
            pairs[i].1 = v.to_string();
            let mut seen = false;
            pairs.retain(|(pk, _)| {
                if pk != k {
                    return true;
                }
                let keep = !seen;
                seen = true;
                keep
            });
        }
        None => pairs.push((k.to_string(), v.to_string())),
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
}

impl Inner {
    fn connections(&self) -> Vec<Value> {
        self.ctx
            .config_get("mongoConnections")
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn folders(&self) -> Vec<Value> {
        self.ctx
            .config_get("mongoFolders")
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn save(&self, list: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("mongoConnections".into(), Value::Array(list));
        self.ctx.config_update(m)
    }

    fn find_conn(&self, id: Option<&Value>) -> Option<Value> {
        let id = id?;
        self.connections()
            .into_iter()
            .find(|c| c.get("id") == Some(id))
    }

    fn conn_or_404(&self, id: &str) -> Result<Value> {
        self.find_conn(Some(&json!(id)))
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

    fn vault_unlocked(&self) -> bool {
        self.ctx.vault_state().is_ok_and(|s| s == "unlocked")
    }

    /// 423 del core: vault bloccato o da creare
    fn require_vault(&self) -> Result<()> {
        if !self.vault_unlocked() {
            self.ctx.vault_encrypt("")?;
        }
        Ok(())
    }

    // ---- validazione ----

    fn validate_connection(c: &Value) -> Result<()> {
        let id = match c.get("id") {
            None | Some(Value::Null) => String::new(),
            v => text(v),
        };
        let bad = |field: &str| err(400, &format!("connection_{field}"), json!({ "id": id }));
        let Some(m) = c.as_object() else {
            return Err(bad("id"));
        };
        let set = |k: &str| m.get(k).is_some_and(|v| !v.is_null());
        let s = |k: &str| {
            if js::truthy(m.get(k)) {
                text(m.get(k))
            } else {
                String::new()
            }
        };
        if !KEY_RE.is_match(&s("id")) {
            return Err(bad("id"));
        }
        if !is_text(m.get("label"), 100) {
            return Err(bad("label"));
        }
        if set("uri") {
            let uri = text(m.get("uri"));
            if !URI_RE.is_match(&uri) || js::length(&uri) > 1000 + 12 {
                return Err(bad("uri"));
            }
            if URI_PASSWORD_RE.is_match(&uri) {
                return Err(bad("uri_password")); // la password va nel vault
            }
        } else if set("tunnel") {
            if !KEY_RE.is_match(&text(m.get("tunnel"))) {
                return Err(bad("tunnel"));
            }
        } else {
            if !HOST_RE.is_match(&s("host")) {
                return Err(bad("host"));
            }
            if !m.get("port").is_some_and(is_port) {
                return Err(bad("port"));
            }
        }
        if set("user") && m.get("user") != Some(&json!("")) && !is_text(m.get("user"), 200) {
            return Err(bad("user"));
        }
        if set("password") && !is_box(&m["password"]) {
            return Err(bad("password"));
        }
        for (k, field) in [("authSource", "auth_source"), ("database", "database")] {
            if set(k) && m.get(k) != Some(&json!("")) && !name_ok(&text(m.get(k))) {
                return Err(bad(field));
            }
        }
        for k in ["tls", "tlsInsecure", "readOnly"] {
            if set(k) && !m[k].is_boolean() {
                return Err(bad(if k == "readOnly" { "read_only" } else { "tls" }));
            }
        }
        if set("folder") && !KEY_RE.is_match(&text(m.get("folder"))) {
            return Err(bad("folder"));
        }
        if set("projectId") && !KEY_RE.is_match(&text(m.get("projectId"))) {
            return Err(bad("project"));
        }
        Ok(())
    }

    // ---- client del driver (uno per connessione, chiuso quando la connessione cambia) ----

    fn close_clients(&self, id: Option<&str>) {
        let mut clients = self.clients.lock().expect("client");
        match id {
            Some(id) => {
                clients.remove(id);
            }
            None => clients.clear(),
        }
    }

    fn connection_uri(&self, c: &Value) -> Result<String> {
        let password = if js::truthy(c.get("password")) {
            self.ctx.vault_decrypt(&c["password"])?
        } else {
            String::new()
        };
        let invalid = || Error::internal("Invalid URL");
        let mut base = if js::truthy(c.get("uri")) {
            url::Url::parse(&text(c.get("uri"))).map_err(|_| invalid())?
        } else {
            let mut host = text(c.get("host"));
            let mut port = c.get("port").cloned().unwrap_or(Value::Null);
            if js::truthy(c.get("tunnel")) {
                if !self.tunnels() {
                    return Err(err(400, "tunnels_unavailable", json!({})));
                }
                if !self.tunnel_server(&c["tunnel"]) {
                    return Err(err(400, "tunnel_deleted", json!({ "tunnel": c["tunnel"] })));
                }
                let t = self.ctx.service_call(
                    "tunnels",
                    "ensureTunnel",
                    std::slice::from_ref(&c["tunnel"]),
                )?;
                host = "127.0.0.1".into();
                port = t.get("port").cloned().unwrap_or(Value::Null);
            }
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host
            };
            let mut u = url::Url::parse(&format!("mongodb://{host}:{}/", js::string(Some(&port))))
                .map_err(|_| invalid())?;
            // un solo server (anche dietro un tunnel): niente scoperta degli altri membri
            set_param(&mut u, "directConnection", "true");
            u
        };
        if js::truthy(c.get("user")) {
            base.set_username(&text(c.get("user")))
                .map_err(|_| invalid())?;
            base.set_password((!password.is_empty()).then_some(password.as_str()))
                .map_err(|_| invalid())?;
        }
        if js::truthy(c.get("authSource")) {
            set_param(&mut base, "authSource", &text(c.get("authSource")));
        }
        if js::truthy(c.get("tls")) {
            set_param(&mut base, "tls", "true");
        }
        if js::truthy(c.get("tlsInsecure")) {
            set_param(&mut base, "tlsInsecure", "true");
        }
        Ok(base.to_string())
    }

    fn client_for(&self, c: &Value) -> Result<Conn> {
        let uri = self.connection_uri(c)?;
        let signature = hex::encode(Sha256::digest(uri.as_bytes()));
        let id = text(c.get("id"));
        {
            let mut clients = self.clients.lock().expect("client");
            if let Some((conn, sig)) = clients.get(&id) {
                if *sig == signature {
                    return Ok(conn.clone());
                }
                clients.remove(&id);
            }
        }
        let mut opts = ClientOptions::parse(&uri)
            .run()
            .map_err(|e| Error::internal(runner::message(&e)))?;
        let default_db = opts
            .default_database
            .clone()
            .unwrap_or_else(|| "test".into());
        opts.server_selection_timeout = Some(CONNECT_TIMEOUT);
        opts.connect_timeout = Some(CONNECT_TIMEOUT);
        opts.app_name = Some("Kelbo".into());
        let client =
            Client::with_options(opts).map_err(|e| Error::internal(runner::message(&e)))?;
        let conn = Conn {
            client,
            read_only: js::truthy(c.get("readOnly")),
            default_db,
        };
        // come client.connect(): il server deve rispondere (e l'autenticazione riuscire)
        run(conn.command("admin", doc! { "ping": 1 }, true))?;
        self.clients
            .lock()
            .expect("client")
            .insert(id, (conn.clone(), signature));
        Ok(conn)
    }

    fn db_name(name: Option<&Value>) -> Result<String> {
        let n = match name {
            Some(v) if js::truthy(Some(v)) => text(Some(v)),
            _ => String::new(),
        };
        if !name_ok(&n) {
            return Err(err(
                400,
                "database_invalid",
                json!({ "name": js::string(name) }),
            ));
        }
        Ok(n)
    }

    fn coll_name(name: Option<&Value>) -> Result<String> {
        let n = match name {
            Some(v) if js::truthy(Some(v)) => text(Some(v)),
            _ => String::new(),
        };
        if !coll_ok(&n) {
            return Err(err(
                400,
                "collection_invalid",
                json!({ "name": js::string(name) }),
            ));
        }
        Ok(n)
    }

    /// Il client, poi i nomi di database e collezione (l'ordine di server.js)
    fn collection(
        &self,
        c: &Value,
        db: Option<&Value>,
        coll: Option<&Value>,
    ) -> Result<(Conn, String, String)> {
        let conn = self.client_for(c)?;
        let db = Self::db_name(db)?;
        let coll = Self::coll_name(coll)?;
        Ok((conn, db, coll))
    }

    // ---- letture ----

    fn list_databases(&self, c: &Value) -> Result<Vec<Value>> {
        let conn = self.client_for(c)?;
        match conn.command("admin", doc! { "listDatabases": 1, "nameOnly": false }, true) {
            Ok(r) => Ok(r
                .get_array("databases")
                .map(|l| l.iter().filter_map(Bson::as_document).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|d| {
                    let size = d.get("sizeOnDisk").filter(|v| !matches!(v, Bson::Null));
                    json!({
                        "name": d.get_str("name").unwrap_or(""),
                        "sizeOnDisk": js::num(mongosh::to_number(size.or(Some(&Bson::Int32(0))))),
                        "empty": ejson::truthy(d.get("empty")) && d.get("empty") != Some(&Bson::Int32(0)),
                    })
                })
                .collect()),
            Err(Fail::Driver(m))
                if js::truthy(c.get("database"))
                    && Regex::new(r"(?i)not authorized|Unauthorized").unwrap().is_match(&m) =>
            {
                // utente senza permessi su listDatabases: almeno il database della connessione
                Ok(vec![
                    json!({ "name": c["database"], "sizeOnDisk": null, "empty": false, "restricted": true }),
                ])
            }
            Err(e) => Err(driver(e)),
        }
    }

    fn list_collections(&self, c: &Value, db: Option<&Value>) -> Result<Vec<Value>> {
        let conn = self.client_for(c)?;
        let db = Self::db_name(db)?;
        let list = run(runner::list_collections(&conn, &db, Document::new(), false))?;
        let list: Vec<Document> = list
            .into_iter()
            .filter(|x| !x.get_str("name").unwrap_or("").starts_with("system."))
            .collect();
        // conteggi in parallelo (Promise.all)
        let mut out: Vec<Value> = std::thread::scope(|s| {
            let handles: Vec<_> = list
                .iter()
                .map(|x| {
                    let (conn, db) = (&conn, &db);
                    s.spawn(move || {
                        let name = x.get_str("name").unwrap_or("").to_string();
                        let kind = x.get_str("type").ok().filter(|t| !t.is_empty());
                        let count = if kind == Some("view") {
                            Value::Null
                        } else {
                            runner::estimated_count(conn, db, &name, 5000.0)
                                .map_or(Value::Null, |n| to_json(&n))
                        };
                        json!({ "name": name, "type": kind.unwrap_or("collection"), "count": count })
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(Value::Null))
                .collect()
        });
        out.sort_by(|a, b| {
            js::locale_compare(
                a["name"].as_str().unwrap_or(""),
                b["name"].as_str().unwrap_or(""),
            )
        });
        Ok(out)
    }

    // { filter, sort, projection, skip, limit } → documenti, totale (fino a un tempo massimo)
    fn find_documents(
        &self,
        c: &Value,
        db: Option<&Value>,
        coll: Option<&Value>,
        body: &Value,
        max_limit: f64,
    ) -> Result<Value> {
        let filter = as_doc(parse(body.get("filter"), "filter")?);
        let sort = as_doc(parse(body.get("sort"), "sort")?);
        let projection = as_doc(parse(body.get("projection"), "projection")?);
        let limit = js::parse_int(body.get("limit"))
            .filter(|n| *n != 0.0)
            .unwrap_or(50.0)
            .max(1.0)
            .min(max_limit);
        let skip = js::parse_int(body.get("skip"))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0)
            .max(0.0);
        let (conn, db, coll) = self.collection(c, db, coll)?;
        let started = now_ms();
        let o = runner::FindOpts {
            sort: Some(sort),
            projection: Some(projection),
            skip: Some(skip),
            limit: Some(limit + 1.0),
            max_time: Some(QUERY_TIMEOUT_MS),
            ..Default::default()
        };
        let docs: Vec<Document> = run((|| {
            let mut out = vec![];
            for d in conn.cursor(&db, runner::find_cmd(&coll, filter.clone(), &o)?, true)? {
                out.push(d?);
            }
            Ok(out)
        })())?;
        let mut total = Value::Null;
        if body.get("count") != Some(&json!(false))
            && let Ok(n) =
                runner::count_documents(&conn, &db, &coll, filter, &doc! { "maxTimeMS": 5000 })
        {
            total = to_json(&n);
        }
        let has_more = docs.len() as f64 > limit;
        Ok(json!({
            "documents": docs.iter().take(limit as usize).map(doc_json).collect::<Vec<_>>(),
            "hasMore": has_more,
            "skip": js::num(skip),
            "limit": js::num(limit),
            "total": total,
            "ms": now_ms() - started,
        }))
    }

    // ---- modifiche: anteprima, token di conferma, esecuzione ----

    fn token_of(&self, conn_id: &str, op: &Value) -> String {
        let mut mac = HmacSha256::new_from_slice(&self.secret).expect("hmac");
        mac.update(format!("{conn_id}\0{}", json_text(op)).as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    fn check_token(given: &Value, expected: &str) -> Result<()> {
        let g = js::string(Some(given));
        let (a, b) = (g.as_bytes(), expected.as_bytes());
        let same =
            a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
        if !same {
            return Err(err(409, "confirmation_mismatch", json!({})));
        }
        Ok(())
    }

    // Operazione dal client → forma normalizzata (documenti come Extended JSON canonico) e anteprima
    fn plan(&self, c: &Value, raw: Option<&Value>) -> Result<Value> {
        let op = raw
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .unwrap_or(json!({}));
        let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
        if !OPS.contains(&kind) {
            return Err(err(400, "operation_invalid", json!({})));
        }
        let db = Self::db_name(op.get("database"))?;
        let coll = Self::coll_name(op.get("collection"))?;
        let mut norm = Map::new();
        norm.insert("op".into(), json!(kind));
        norm.insert("database".into(), json!(db));
        norm.insert("collection".into(), json!(coll));
        let q = json_text;
        let target = format!(
            "db.getSiblingDB({}).getCollection({})",
            q(&json!(db)),
            q(&json!(coll))
        );
        let mut count = json!(1);
        // anteprima come in mongosh; una data non valida la fa fallire (toISOString)
        let sh = |v: &Bson, indent: &str| -> Result<String> {
            if ejson::has_invalid_date(v) {
                return Err(Error::internal("Invalid time value"));
            }
            Ok(shell(v, indent, false))
        };
        let v_of = |v: &Bson| canonical(v);
        let preview = match kind {
            "insertOne" => {
                let d = parse(op.get("document"), "document")?;
                norm.insert("document".into(), canonical(&d));
                format!("{target}.insertOne({})", sh(&d, "")?)
            }
            "insertMany" => {
                let docs = parse_any(op.get("documents"), "documents")?;
                let bad = || err(400, "documents_invalid", json!({ "max": MAX_BATCH }));
                let Bson::Array(docs) = docs else {
                    return Err(bad());
                };
                if docs.is_empty() || docs.len() > MAX_BATCH || docs.iter().any(|d| !js_object(d)) {
                    return Err(bad());
                }
                norm.insert(
                    "documents".into(),
                    Value::Array(docs.iter().map(canonical).collect()),
                );
                count = json!(docs.len());
                let body = docs
                    .iter()
                    .map(|d| sh(d, "  ").map(|x| format!("  {x}")))
                    .collect::<Result<Vec<_>>>()?;
                format!("{target}.insertMany([\n{}\n])", body.join(",\n"))
            }
            "replaceOne" => {
                let id = parse_any(op.get("id"), "id")?;
                if matches!(id, Bson::Null | Bson::Undefined) {
                    return Err(err(400, "id_required", json!({})));
                }
                let mut d = as_doc(parse(op.get("document"), "document")?);
                if let Some(did) = d.get("_id")
                    && !matches!(did, Bson::Undefined)
                    && v_of(did) != v_of(&id)
                {
                    return Err(err(400, "id_changed", json!({})));
                }
                d.remove("_id");
                norm.insert("id".into(), v_of(&id));
                let d = Bson::Document(d);
                norm.insert("document".into(), canonical(&d));
                format!(
                    "{target}.replaceOne(\n  {{ _id: {} }},\n  {}\n)",
                    sh(&id, "")?,
                    sh(&d, "  ")?
                )
            }
            "deleteMany" => {
                let ids = parse_any(op.get("ids"), "ids")?;
                let bad = || err(400, "ids_invalid", json!({ "max": MAX_BATCH }));
                let Bson::Array(ids) = ids else {
                    return Err(bad());
                };
                if ids.is_empty() || ids.len() > MAX_BATCH {
                    return Err(bad());
                }
                norm.insert("ids".into(), Value::Array(ids.iter().map(v_of).collect()));
                count = json!(ids.len());
                if ids.len() == 1 {
                    format!("{target}.deleteOne({{ _id: {} }})", sh(&ids[0], "")?)
                } else {
                    format!(
                        "{target}.deleteMany({{ _id: {{ $in: {} }} }})",
                        sh(&Bson::Array(ids), "")?
                    )
                }
            }
            "dropCollection" => {
                count = Value::Null;
                format!("{target}.drop()")
            }
            "updateFields" => {
                // celle modificate nella tabella: per documento { id, set: { campo: valore }, unset: [campo] }
                let list = parse_any(op.get("updates"), "updates")?;
                let bad = || err(400, "updates_invalid", json!({ "max": MAX_BATCH }));
                let Bson::Array(list) = list else {
                    return Err(bad());
                };
                if list.is_empty() || list.len() > MAX_BATCH {
                    return Err(bad());
                }
                let mut normalized = vec![];
                let mut lines = vec![];
                for u in &list {
                    let Bson::Document(u) = u else {
                        return Err(bad());
                    };
                    let id = u
                        .get("id")
                        .filter(|v| !matches!(v, Bson::Null | Bson::Undefined))
                        .ok_or_else(bad)?;
                    let set = match u.get("set") {
                        None | Some(Bson::Null) | Some(Bson::Undefined) => Document::new(),
                        Some(Bson::Document(s)) => s.clone(),
                        Some(_) => return Err(bad()),
                    };
                    let unset = match u.get("unset") {
                        None | Some(Bson::Null) | Some(Bson::Undefined) => vec![],
                        Some(Bson::Array(a)) => a.clone(),
                        Some(_) => return Err(bad()),
                    };
                    let paths = set
                        .keys()
                        .map(|k| Bson::String(k.clone()))
                        .chain(unset.iter().cloned());
                    for p in paths {
                        let ok = match &p {
                            Bson::String(s) => {
                                !s.starts_with('$')
                                    && PATH_RE.is_match(s)
                                    && s != "_id"
                                    && !s.starts_with("_id.")
                            }
                            _ => false,
                        };
                        if !ok {
                            return Err(err(
                                400,
                                "field_invalid",
                                json!({ "field": ejson::bson_string(&p) }),
                            ));
                        }
                    }
                    if set.is_empty() && unset.is_empty() {
                        return Err(bad());
                    }
                    normalized.push(json!({
                        "id": v_of(id),
                        "set": canonical(&Bson::Document(set.clone())),
                        "unset": unset.iter().map(to_json).collect::<Vec<_>>(),
                    }));
                    let mut update = Document::new();
                    if !set.is_empty() {
                        update.insert("$set", set);
                    }
                    if !unset.is_empty() {
                        let m: Document = unset
                            .iter()
                            .map(|k| (ejson::bson_string(k), Bson::String(String::new())))
                            .collect();
                        update.insert("$unset", m);
                    }
                    lines.push(format!(
                        "  {{ updateOne: {{ filter: {{ _id: {} }}, update: {} }} }}",
                        sh(id, "")?,
                        sh(&Bson::Document(update), "    ")?
                    ));
                }
                norm.insert("updates".into(), Value::Array(normalized));
                count = json!(list.len());
                format!("{target}.bulkWrite([\n{}\n])", lines.join(",\n"))
            }
            "createCollection" => {
                let options = as_doc(parse(op.get("options"), "options")?);
                const ALLOWED: &[&str] = &[
                    "capped",
                    "size",
                    "max",
                    "validator",
                    "validationLevel",
                    "validationAction",
                    "collation",
                ];
                if let Some(k) = options.keys().find(|k| !ALLOWED.contains(&k.as_str())) {
                    return Err(err(400, "option_invalid", json!({ "option": k })));
                }
                let one_of = |k: &str, list: &[&str]| match options.get(k) {
                    None | Some(Bson::Undefined) => true,
                    Some(Bson::String(s)) => list.contains(&s.as_str()),
                    _ => false,
                };
                if !one_of("validationLevel", &["off", "strict", "moderate"]) {
                    return Err(err(
                        400,
                        "option_invalid",
                        json!({ "option": "validationLevel" }),
                    ));
                }
                if !one_of("validationAction", &["error", "warn"]) {
                    return Err(err(
                        400,
                        "option_invalid",
                        json!({ "option": "validationAction" }),
                    ));
                }
                if ejson::truthy(options.get("capped"))
                    && mongosh::to_number(Some(options.get("size").unwrap_or(&Bson::Undefined)))
                        .partial_cmp(&0.0)
                        != Some(std::cmp::Ordering::Greater)
                {
                    return Err(err(400, "capped_size", json!({})));
                }
                let preview = format!(
                    "db.getSiblingDB({}).createCollection({}{})",
                    q(&json!(db)),
                    q(&json!(coll)),
                    if options.is_empty() {
                        String::new()
                    } else {
                        format!(", {}", sh(&Bson::Document(options.clone()), "")?)
                    }
                );
                norm.insert("options".into(), canonical(&Bson::Document(options)));
                count = Value::Null;
                preview
            }
            "renameCollection" => {
                let to = Self::coll_name(op.get("to"))?;
                if to == coll {
                    return Err(err(400, "collection_same", json!({})));
                }
                norm.insert("to".into(), json!(to));
                count = Value::Null;
                format!("{target}.renameCollection({})", q(&json!(to)))
            }
            "createIndex" => {
                let keys = as_doc(parse(op.get("keys"), "keys")?);
                let type_ok = |v: &Bson| match v {
                    Bson::String(s) => ["text", "2dsphere", "2d", "hashed"].contains(&s.as_str()),
                    Bson::Boolean(_) | Bson::Array(_) => false,
                    other => {
                        let n = mongosh::to_number(Some(other));
                        n == 1.0 || n == -1.0
                    }
                };
                if keys.is_empty()
                    || keys.iter().any(|(k, v)| {
                        (!(PATH_RE.is_match(k) && !k.starts_with('$')) && k != "$**") || !type_ok(v)
                    })
                {
                    return Err(err(400, "index_keys", json!({})));
                }
                let options = as_doc(parse(op.get("options"), "options")?);
                const ALLOWED: &[&str] = &[
                    "name",
                    "unique",
                    "sparse",
                    "expireAfterSeconds",
                    "partialFilterExpression",
                    "hidden",
                    "collation",
                ];
                if let Some(k) = options.keys().find(|k| !ALLOWED.contains(&k.as_str())) {
                    return Err(err(400, "option_invalid", json!({ "option": k })));
                }
                let preview = format!(
                    "{target}.createIndex({}{})",
                    sh(&Bson::Document(keys.clone()), "")?,
                    if options.is_empty() {
                        String::new()
                    } else {
                        format!(", {}", sh(&Bson::Document(options.clone()), "")?)
                    }
                );
                norm.insert("keys".into(), canonical(&Bson::Document(keys)));
                norm.insert("options".into(), canonical(&Bson::Document(options)));
                count = Value::Null;
                preview
            }
            _ => {
                // dropIndex
                let name = match op.get("name") {
                    Some(Value::String(s)) if !s.is_empty() && js::length(s) <= 200 => s.clone(),
                    _ => return Err(err(400, "index_name", json!({}))),
                };
                if name == "_id_" {
                    return Err(err(400, "index_id", json!({})));
                }
                norm.insert("name".into(), json!(name));
                count = Value::Null;
                format!("{target}.dropIndex({})", q(&json!(name)))
            }
        };
        let dangerous = [
            "dropCollection",
            "deleteMany",
            "renameCollection",
            "dropIndex",
        ]
        .contains(&kind);
        let norm = Value::Object(norm);
        let token = self.token_of(&text(c.get("id")), &norm);
        Ok(
            json!({ "op": norm, "preview": preview, "count": count, "dangerous": dangerous, "token": token }),
        )
    }

    fn execute(&self, c: &Value, op: &Value) -> Result<Value> {
        let (conn, db, coll) = self.collection(c, op.get("database"), op.get("collection"))?;
        let kind = op["op"].as_str().unwrap_or("");
        let none = Document::new();
        Ok(match kind {
            "insertOne" => {
                let (_, ids) = run(runner::insert(
                    &conn,
                    &db,
                    &coll,
                    vec![from_canon(&op["document"])],
                    &none,
                ))?;
                json!({ "inserted": 1, "ids": ids.iter().map(to_json).collect::<Vec<_>>() })
            }
            "insertMany" => {
                let docs = op["documents"]
                    .as_array()
                    .map(|l| l.iter().map(from_canon).collect())
                    .unwrap_or_default();
                let (n, ids) = run(runner::insert(&conn, &db, &coll, docs, &none))?;
                json!({ "inserted": n, "ids": ids.iter().map(to_json).collect::<Vec<_>>() })
            }
            "replaceOne" => {
                let id = from_canon(&op["id"]);
                let r = run(runner::replace(
                    &conn,
                    &db,
                    &coll,
                    doc! { "_id": id },
                    as_doc(from_canon(&op["document"])),
                    &none,
                ))?;
                if r.get("matchedCount") == Some(&json!(0)) {
                    return Err(err(404, "document_not_found", json!({})));
                }
                json!({ "matched": r["matchedCount"], "modified": r["modifiedCount"] })
            }
            "deleteMany" => {
                let ids: Vec<Bson> = op["ids"]
                    .as_array()
                    .map(|l| l.iter().map(from_canon).collect())
                    .unwrap_or_default();
                let n = run(runner::delete(
                    &conn,
                    &db,
                    &coll,
                    doc! { "_id": { "$in": ids } },
                    &none,
                    true,
                ))?;
                json!({ "deleted": n })
            }
            "dropCollection" => {
                run(runner::drop(&conn, &db, &coll))?;
                json!({ "dropped": true })
            }
            "updateFields" => {
                let ops: Vec<runner::Op> = op["updates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|u| {
                        let set = as_doc(from_canon(&u["set"]));
                        let mut update = Document::new();
                        if !set.is_empty() {
                            update.insert("$set", set);
                        }
                        let unset: Vec<String> = u["unset"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|k| js::string(Some(k)))
                            .collect();
                        if !unset.is_empty() {
                            update.insert(
                                "$unset",
                                unset
                                    .into_iter()
                                    .map(|k| (k, Bson::String(String::new())))
                                    .collect::<Document>(),
                            );
                        }
                        runner::Op::Update(runner::update_statement(
                            doc! { "_id": from_canon(&u["id"]) },
                            Bson::Document(update),
                            &none,
                            false,
                        ))
                    })
                    .collect();
                let r = run(runner::bulk(&conn, &db, &coll, ops, true, &none))?;
                json!({ "matched": r.matched, "modified": r.modified })
            }
            "createCollection" => {
                run(runner::create_collection(
                    &conn,
                    &db,
                    &coll,
                    &as_doc(from_canon(&op["options"])),
                ))?;
                json!({ "created": true })
            }
            "renameCollection" => {
                let to = op["to"].as_str().unwrap_or("");
                run(runner::rename(&conn, &db, &coll, to, false))?;
                json!({ "renamed": to })
            }
            "createIndex" => {
                let o = as_doc(from_canon(&op["options"]));
                let name = run(runner::create_index(
                    &conn,
                    &db,
                    &coll,
                    as_doc(from_canon(&op["keys"])),
                    &o,
                ))?;
                json!({ "index": name })
            }
            "dropIndex" => {
                run(conn.command(
                    &db,
                    doc! { "dropIndexes": &coll, "index": op["name"].as_str().unwrap_or("") },
                    false,
                ))?;
                json!({ "dropped": true })
            }
            _ => return Err(err(400, "operation_invalid", json!({}))),
        })
    }

    // ---- struttura: statistiche e schema da un campione ----

    fn structure(&self, c: &Value, db: Option<&Value>, coll: Option<&Value>) -> Result<Value> {
        let conn = self.client_for(c)?;
        let db = Self::db_name(db)?;
        let coll = Self::coll_name(coll)?;
        let list = run(runner::list_collections(
            &conn,
            &db,
            doc! { "name": &coll },
            false,
        ))?;
        let Some(info) = list.into_iter().next() else {
            return Err(err(404, "collection_not_found", json!({ "name": coll })));
        };
        let kind = info
            .get_str("type")
            .ok()
            .filter(|t| !t.is_empty())
            .unwrap_or("collection")
            .to_string();
        let view = info.get_str("type") == Ok("view");
        let mut stats = Value::Null;
        if !view {
            let p = vec![Bson::Document(
                doc! { "$collStats": { "storageStats": {} } },
            )];
            if let Ok(l) = conn.all(&db, runner::aggregate_cmd(&coll, p, &Document::new()), true) {
                let st = l
                    .first()
                    .and_then(|d| d.get_document("storageStats").ok())
                    .cloned()
                    .unwrap_or_default();
                let n = |k: &str| {
                    js::num(mongosh::to_number(Some(
                        st.get(k)
                            .filter(|v| !matches!(v, Bson::Null))
                            .unwrap_or(&Bson::Int32(0)),
                    )))
                };
                let sizes: Map<String, Value> = st
                    .get_document("indexSizes")
                    .map(|d| {
                        d.iter()
                            .map(|(k, v)| (k.clone(), js::num(mongosh::to_number(Some(v)))))
                            .collect()
                    })
                    .unwrap_or_default();
                stats = json!({
                    "count": n("count"), "size": n("size"), "avgObjSize": n("avgObjSize"),
                    "storageSize": n("storageSize"), "totalIndexSize": n("totalIndexSize"), "nindexes": n("nindexes"),
                    "capped": runner::js_truthy(st.get("capped")), "indexSizes": sizes,
                });
            }
        }
        const SAMPLE: i32 = 500;
        let stage = if view {
            doc! { "$limit": SAMPLE }
        } else {
            doc! { "$sample": { "size": SAMPLE } }
        };
        let o = doc! { "maxTimeMS": QUERY_TIMEOUT_MS as i32 };
        let docs = run(conn.all(
            &db,
            runner::aggregate_cmd(&coll, vec![Bson::Document(stage)], &o),
            true,
        ))?;
        let indexes = if view {
            vec![]
        } else {
            run(runner::list_indexes(&conn, &db, &coll))?
        };
        let options = info.get_document("options").cloned().unwrap_or_default();
        Ok(json!({
            "type": kind, "options": doc_json(&options), "stats": stats, "sampled": docs.len(),
            "schema": schema_of(&docs), "indexes": indexes.iter().map(doc_json).collect::<Vec<_>>(),
        }))
    }

    // ---- editor: istruzioni mongosh ----

    fn parse_statement(code: Option<&Value>, database: Option<&Value>) -> Result<Statement> {
        let code = match code {
            Some(Value::String(s)) if !mongosh::js_trim(s).is_empty() => s,
            _ => return Err(err(400, "shell_empty", json!({}))),
        };
        if js::length(code) > MAX_CODE {
            return Err(err(400, "shell_too_long", json!({ "max": MAX_CODE })));
        }
        let db = if js::truthy(database) {
            Some(text(database))
        } else {
            None
        };
        let stmt = mongosh::parse(code, db.as_deref()).map_err(shell_err)?;
        if let Some(d) = stmt.database.as_ref().filter(|d| !d.is_empty()) {
            Self::db_name(Some(&json!(d)))?;
        }
        if let Some(c) = stmt.collection.as_ref().filter(|c| !c.is_empty()) {
            Self::coll_name(Some(&json!(c)))?;
        }
        Ok(stmt)
    }

    fn shell(&self, id: &str, body: &Value) -> Result<Value> {
        let c = self.conn_or_404(id)?;
        let stmt = Self::parse_statement(body.get("code"), body.get("database"))?;
        let limit = js::number(body.get("limit"))
            .filter(|n| RESULT_LIMITS.iter().any(|l| f64::from(*l) == *n))
            .unwrap_or(f64::from(RESULT_LIMITS[1])) as usize;
        if stmt.kind == Kind::Use {
            return Ok(json!({ "kind": "use", "database": stmt.database, "ms": 0 }));
        }
        let method = match stmt.kind {
            Kind::Show => "show".to_string(),
            _ => stmt.method.clone(),
        };
        let meta = json!({ "read": stmt.read, "database": stmt.database, "collection": stmt.collection, "method": method });
        let code = mongosh::js_trim(body["code"].as_str().unwrap_or("")).to_string();
        let mut token = Value::Null;
        let given = body.get("token").filter(|t| js::truthy(Some(t)));
        if !stmt.read {
            if js::truthy(c.get("readOnly")) {
                return Err(err(403, "read_only", json!({})));
            }
            let database = if js::truthy(body.get("database")) {
                body["database"].clone()
            } else {
                Value::Null
            };
            let t = self.token_of(
                &text(c.get("id")),
                &json!({ "code": code, "database": database }),
            );
            if let Some(g) = given {
                Self::check_token(g, &t)?;
            }
            token = json!(t);
        }
        let conn = self.client_for(&c)?;
        let mut out = Map::new();
        if !stmt.read && given.is_none() {
            let matches = runner::matches(&conn, &stmt).map_or(Value::Null, |n| to_json(&n));
            out.insert("needsConfirmation".into(), json!(true));
            out.insert("preview".into(), json!(code));
            out.insert("token".into(), token);
            out.insert("dangerous".into(), json!(stmt.dangerous));
            out.insert("matches".into(), matches);
            out.extend(meta.as_object().cloned().unwrap_or_default());
            return Err(Error::reply(428, Value::Object(out)));
        }
        let r = run(runner::run(&conn, &stmt, limit))?;
        out.extend(r);
        out.extend(meta.as_object().cloned().unwrap_or_default());
        Ok(Value::Object(out))
    }

    fn operation(&self, id: &str, body: &Value) -> Result<Value> {
        let c = self.conn_or_404(id)?;
        if js::truthy(c.get("readOnly")) {
            return Err(err(403, "read_only", json!({})));
        }
        let p = self.plan(&c, body.get("op"))?;
        let given = body.get("token").filter(|t| js::truthy(Some(t)));
        let Some(given) = given else {
            return Ok(
                json!({ "preview": p["preview"], "count": p["count"], "dangerous": p["dangerous"], "token": p["token"], "op": p["op"] }),
            );
        };
        Self::check_token(given, p["token"].as_str().unwrap_or(""))?;
        let r = self.execute(&c, &p["op"])?;
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.extend(r.as_object().cloned().unwrap_or_default());
        Ok(Value::Object(out))
    }

    // ---- export (JSON, CSV, script mongosh) in streaming ----

    fn export(&self, id: &str, b: &Value, res: &Arc<dyn Body>) -> Result<()> {
        let c = self.conn_or_404(id)?;
        let format = match b.get("format") {
            Some(f) if js::truthy(Some(f)) => text(Some(f)),
            _ => "json".to_string(),
        };
        let (ctype, ext) = match format.as_str() {
            "json" => ("application/json; charset=utf-8", "json"),
            "csv" => ("text/csv; charset=utf-8", "csv"),
            "js" => ("text/javascript; charset=utf-8", "js"),
            _ => return Err(err(400, "export_format", json!({}))),
        };
        let stmt = if js::truthy(b.get("code")) {
            let s = Self::parse_statement(b.get("code"), b.get("database"))?;
            if s.kind != Kind::Collection
                || !["find", "aggregate"].contains(&s.method.as_str())
                || !s.read
            {
                return Err(err(400, "export_not_cursor", json!({})));
            }
            Some(s)
        } else {
            None
        };
        let conn = self.client_for(&c)?;
        let (cursor, name): (runner::R<Cursor<Document>>, String) = match &stmt {
            Some(s) => (
                runner::export_cursor(&conn, s),
                s.collection.clone().unwrap_or_default(),
            ),
            None => {
                let db = Self::db_name(b.get("database"))?;
                let coll = Self::coll_name(b.get("collection"))?;
                let filter = as_doc(parse(b.get("filter"), "filter")?);
                let sort = as_doc(parse(b.get("sort"), "sort")?);
                let projection = as_doc(parse(b.get("projection"), "projection")?);
                let o = runner::FindOpts {
                    sort: Some(sort),
                    projection: Some(projection),
                    limit: Some(MAX_EXPORT as f64),
                    max_time: Some(300_000.0),
                    ..Default::default()
                };
                (
                    runner::find_cmd(&coll, filter, &o).and_then(|cmd| conn.cursor(&db, cmd, true)),
                    coll,
                )
            }
        };
        // primo lotto prima delle intestazioni: un filtro sbagliato diventa un errore normale
        let cursor = cursor.map_err(driver)?;
        let file: String = name
            .chars()
            .flat_map(|ch| {
                let keep = ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-';
                let n = if keep { 1 } else { ch.len_utf16() };
                std::iter::repeat_n(if keep { ch } else { '_' }, n)
            })
            .collect();
        res.head(
            200,
            vec![
                ("Content-Type".into(), ctype.into()),
                (
                    "Content-Disposition".into(),
                    format!("attachment; filename=\"{file}.{ext}\""),
                ),
            ],
        );
        let mut w = Writer {
            res: res.clone(),
            buf: String::new(),
            stopped: false,
        };
        if let Err(e) = write_export(&mut w, cursor, &format, &name) {
            eprintln!("export: {e}"); // a metà file: il download resta troncato
        }
        w.flush();
        Ok(())
    }

    // ---- connessioni dal form ----

    fn public_connection(&self, c: &Value) -> Value {
        let fields: Vec<&str> = FIELDS
            .iter()
            .copied()
            .filter(|f| *f != "password")
            .collect();
        let mut m = js::pick(c, &fields);
        m.insert("hasPassword".into(), json!(js::truthy(c.get("password"))));
        if js::truthy(c.get("tunnel")) && (!self.tunnels() || !self.tunnel_server(&c["tunnel"])) {
            m.insert("tunnelMissing".into(), json!(true));
        }
        Value::Object(m)
    }

    // password: stringa = nuova (cifrata subito), null = rimossa, assente o '' = invariata
    fn build_connection(&self, body: &Value, existing: Option<&Value>) -> Result<Value> {
        let mut c = existing
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let picked = js::pick(
            body,
            &[
                "label",
                "uri",
                "host",
                "port",
                "user",
                "authSource",
                "database",
                "tls",
                "tlsInsecure",
                "tunnel",
                "readOnly",
                "folder",
                "projectId",
            ],
        );
        c.extend(picked);
        if !existing.is_some_and(|e| js::truthy(e.get("id"))) {
            c.insert("id".into(), body.get("id").cloned().unwrap_or(Value::Null));
        }
        for k in [
            "uri",
            "host",
            "user",
            "authSource",
            "database",
            "tunnel",
            "folder",
            "projectId",
        ] {
            if matches!(c.get(k), None | Some(Value::String(_))) && c.get(k).is_none_or(|v| v == "")
            {
                c.insert(k.into(), Value::Null);
            }
        }
        if js::truthy(c.get("folder"))
            && !self
                .folders()
                .iter()
                .any(|f| f.get("id") == c.get("folder"))
        {
            return Err(err(
                400,
                "folder_unknown",
                json!({ "folder": text(c.get("folder")) }),
            ));
        }
        let port = match c.get("port") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(s)) if s.is_empty() => Value::Null,
            p => js::number(p).map_or(Value::Null, js::num),
        };
        c.insert("port".into(), port);
        for k in ["tls", "tlsInsecure", "readOnly"] {
            let v = js::truthy(c.get(k));
            c.insert(k.into(), json!(v));
        }
        if js::truthy(c.get("uri")) {
            for k in ["host", "port", "tunnel"] {
                c.insert(k.into(), Value::Null);
            }
        } else if js::truthy(c.get("tunnel")) {
            if !self.tunnels() {
                return Err(err(400, "tunnels_unavailable", json!({})));
            }
            if !self.tunnel_server(&c["tunnel"]) {
                return Err(err(
                    400,
                    "tunnel_unknown",
                    json!({ "tunnel": text(c.get("tunnel")) }),
                ));
            }
            c.insert("host".into(), Value::Null);
            c.insert("port".into(), Value::Null);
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
        let nulls: Vec<String> = c
            .iter()
            .filter(|(k, v)| v.is_null() && *k != "password")
            .map(|(k, _)| k.clone())
            .collect();
        for k in nulls {
            c.shift_remove(&k);
        }
        for k in ["tls", "tlsInsecure"] {
            if !js::truthy(c.get(k)) {
                c.shift_remove(k);
            }
        }
        Ok(Value::Object(c))
    }

    fn mcp_connection(&self, id: Option<&Value>) -> Result<Value> {
        if !self.vault_unlocked() {
            return Err(err(423, "mcp_vault_locked", json!({})));
        }
        self.conn_or_404(&js::string(id))
    }

    fn folder_label(body: &Value) -> Result<String> {
        let label = body
            .get("label")
            .and_then(Value::as_str)
            .map(|s| mongosh::js_trim(s).to_string())
            .unwrap_or_default();
        if !is_text(Some(&json!(label)), 100) {
            return Err(err(400, "folder_label_required", json!({})));
        }
        Ok(label)
    }

    fn import(&self, b: &Value) -> Result<Value> {
        let file = b.get("config").cloned().unwrap_or(Value::Null);
        let mode = b
            .get("mode")
            .and_then(Value::as_str)
            .filter(|m| *m == "merge" || *m == "replace");
        let Some(mode) = mode else {
            return Err(err(400, "mode_invalid", json!({})));
        };
        let Some(incoming) = file
            .get("mongoConnections")
            .and_then(Value::as_array)
            .cloned()
        else {
            return Err(err(400, "file_no_connections", json!({})));
        };
        let mut handle = None;
        if incoming.iter().any(|c| js::truthy(c.get("password"))) {
            let record = file.get("vault").cloned().unwrap_or(Value::Null);
            if !self.ctx.vault_is_record(&record) {
                return Err(err(400, "file_no_vault", json!({})));
            }
            handle = self.ctx.vault_open_foreign(&record, b.get("password"))?;
            if handle.is_none() {
                return Err(err(401, "wrong_file_password", json!({})));
            }
        }
        let mut converted: Vec<Value> = vec![];
        for c in &incoming {
            let mut conn = js::pick(c, FIELDS);
            let pw = if js::truthy(c.get("password")) {
                let plain = self
                    .ctx
                    .vault_foreign_decrypt(handle.unwrap_or(u64::MAX), &c["password"])
                    .map_err(|_| err(400, "file_passwords_unreadable", json!({})))?;
                self.ctx
                    .vault_encrypt(&plain)
                    .map_err(|_| err(400, "file_passwords_unreadable", json!({})))?
            } else {
                Value::Null
            };
            conn.insert("password".into(), pw);
            converted.push(Value::Object(conn));
        }
        let file_folders: Vec<Value> = file
            .get("mongoFolders")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .map(|f| Value::Object(js::pick(f, FOLDER_FIELDS)))
                    .collect()
            })
            .unwrap_or_default();
        let current_folders = self.folders();
        let next_folders: Vec<Value> = if mode == "replace" {
            file_folders
        } else {
            let ids: Vec<&Value> = current_folders.iter().filter_map(|f| f.get("id")).collect();
            let mut l = current_folders.clone();
            l.extend(
                file_folders
                    .into_iter()
                    .filter(|f| !f.get("id").is_some_and(|i| ids.contains(&i))),
            );
            l
        };
        let known: Vec<Value> = next_folders
            .iter()
            .map(|f| f.get("id").cloned().unwrap_or(Value::Null))
            .collect();
        let current = self.connections();
        let ids: Vec<Value> = current
            .iter()
            .map(|c| c.get("id").cloned().unwrap_or(Value::Null))
            .collect();
        let has = |c: &Value| ids.contains(&c.get("id").cloned().unwrap_or(Value::Null));
        let mut next: Vec<Value> = if mode == "replace" {
            converted.clone()
        } else {
            let mut l = current.clone();
            l.extend(converted.iter().filter(|c| !has(c)).cloned());
            l
        };
        for c in &mut next {
            if let Some(m) = c.as_object_mut()
                && m.get("folder")
                    .is_some_and(|f| !f.is_null() && !known.contains(f))
            {
                m.shift_remove("folder");
            }
        }
        let (imported, skipped) = if mode == "replace" {
            (converted.len(), 0)
        } else {
            (
                next.len() - current.len(),
                converted.iter().filter(|c| has(c)).count(),
            )
        };
        let mut m = Map::new();
        m.insert("mongoFolders".into(), Value::Array(next_folders));
        m.insert("mongoConnections".into(), Value::Array(next)); // valida tutte le connessioni
        self.ctx.config_update(m)?;
        self.close_clients(None);
        Ok(json!({ "ok": true, "imported": imported, "skipped": skipped }))
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        self.require_vault()?;
        let p = |k: &str| req.params.get(k).cloned().unwrap_or_default();
        let pv = |k: &str| req.params.get(k).map(|s| json!(s));
        let b = &req.body;
        match handler {
            "listConnections" => Ok(json!({
                "connections": self.connections().iter().map(|c| self.public_connection(c)).collect::<Vec<_>>(),
                "folders": self.folders(),
                "tunnelsAvailable": self.tunnels(),
                "pageSizes": PAGE_SIZES,
                "resultLimits": RESULT_LIMITS,
            })),
            "createFolder" => {
                let label = Self::folder_label(b)?;
                let mut bytes = [0u8; 4];
                rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
                let f = json!({ "id": format!("f{}", hex::encode(bytes)), "label": label });
                let mut list = self.folders();
                list.push(f.clone());
                let mut m = Map::new();
                m.insert("mongoFolders".into(), Value::Array(list));
                self.ctx.config_update(m)?;
                Ok(f)
            }
            "updateFolder" => {
                let id = p("id");
                let mut list = self.folders();
                let Some(i) = list.iter().position(|f| f.get("id") == Some(&json!(id))) else {
                    return Err(err(404, "folder_unknown", json!({ "folder": id })));
                };
                let label = Self::folder_label(b)?;
                list[i]["label"] = json!(label);
                let f = list[i].clone();
                let mut m = Map::new();
                m.insert("mongoFolders".into(), Value::Array(list));
                self.ctx.config_update(m)?;
                Ok(f)
            }
            "deleteFolder" => {
                let id = json!(p("id"));
                let folders: Vec<Value> = self
                    .folders()
                    .into_iter()
                    .filter(|f| f.get("id") != Some(&id))
                    .collect();
                let conns: Vec<Value> = self
                    .connections()
                    .into_iter()
                    .map(|mut c| {
                        if c.get("folder") == Some(&id)
                            && let Some(m) = c.as_object_mut()
                        {
                            m.shift_remove("folder");
                        }
                        c
                    })
                    .collect();
                let mut m = Map::new();
                m.insert("mongoFolders".into(), Value::Array(folders));
                m.insert("mongoConnections".into(), Value::Array(conns));
                self.ctx.config_update(m)?;
                Ok(json!({ "ok": true }))
            }
            "createConnection" => {
                if self.find_conn(b.get("id")).is_some() {
                    return Err(err(
                        409,
                        "connection_exists",
                        json!({ "id": text(b.get("id")) }),
                    ));
                }
                let c = self.build_connection(b, None)?;
                let mut list = self.connections();
                list.push(c.clone());
                self.save(list)?;
                Ok(self.public_connection(&c))
            }
            "updateConnection" => {
                let cur = self.conn_or_404(&p("id"))?;
                let c = self.build_connection(b, Some(&cur))?;
                let list = self
                    .connections()
                    .into_iter()
                    .map(|x| {
                        if x.get("id") == c.get("id") {
                            c.clone()
                        } else {
                            x
                        }
                    })
                    .collect();
                self.save(list)?;
                self.close_clients(Some(&text(c.get("id"))));
                Ok(self.public_connection(&c))
            }
            "deleteConnection" => {
                let c = self.conn_or_404(&p("id"))?;
                let list = self
                    .connections()
                    .into_iter()
                    .filter(|x| x.get("id") != c.get("id"))
                    .collect();
                self.save(list)?;
                self.close_clients(Some(&text(c.get("id"))));
                Ok(json!({ "ok": true }))
            }
            "testConnection" => {
                let c = self.conn_or_404(&p("id"))?;
                self.close_clients(Some(&text(c.get("id"))));
                let conn = self.client_for(&c)?;
                let info = run(conn.command("admin", doc! { "buildInfo": 1 }, true))?;
                Ok(
                    json!({ "ok": true, "version": to_json(info.get("version").unwrap_or(&Bson::Null)) }),
                )
            }
            "importConnections" => self.import(b),
            "databases" => {
                Ok(json!({ "databases": self.list_databases(&self.conn_or_404(&p("id"))?)? }))
            }
            "collections" => Ok(
                json!({ "collections": self.list_collections(&self.conn_or_404(&p("id"))?, pv("db").as_ref())? }),
            ),
            "find" => {
                let c = self.conn_or_404(&p("id"))?;
                self.find_documents(
                    &c,
                    pv("db").as_ref(),
                    pv("coll").as_ref(),
                    b,
                    f64::from(PAGE_SIZES[4]),
                )
            }
            "count" => {
                let c = self.conn_or_404(&p("id"))?;
                let (conn, db, coll) =
                    self.collection(&c, pv("db").as_ref(), pv("coll").as_ref())?;
                let filter = as_doc(parse(b.get("filter"), "filter")?);
                let n = run(runner::count_documents(
                    &conn,
                    &db,
                    &coll,
                    filter,
                    &doc! { "maxTimeMS": QUERY_TIMEOUT_MS as i32 },
                ))?;
                Ok(json!({ "count": to_json(&n) }))
            }
            "indexes" => {
                let c = self.conn_or_404(&p("id"))?;
                let (conn, db, coll) =
                    self.collection(&c, pv("db").as_ref(), pv("coll").as_ref())?;
                let list = run(runner::list_indexes(&conn, &db, &coll))?;
                Ok(json!({ "indexes": list.iter().map(doc_json).collect::<Vec<_>>() }))
            }
            "structure" => {
                let c = self.conn_or_404(&p("id"))?;
                self.structure(&c, pv("db").as_ref(), pv("coll").as_ref())
            }
            "shell" => self.shell(&p("id"), b),
            "operation" => self.operation(&p("id"), b),
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    // Strumenti MCP: solo letture e solo con il vault sbloccato dall'interfaccia
    fn tool(&self, handler: &str, a: &Value) -> Result<Value> {
        let (database, coll) = (a.get("database"), a.get("collection"));
        match handler {
            "connections" => {
                if !self.vault_unlocked() {
                    return Err(err(423, "mcp_vault_locked", json!({})));
                }
                let list = self
                    .connections()
                    .iter()
                    .map(|c| {
                        let uri = js::truthy(c.get("uri"));
                        let tunnel = js::truthy(c.get("tunnel"));
                        let host = if uri {
                            let u = url::Url::parse(&text(c.get("uri"))).map_err(|_| Error::internal("Invalid URL"))?;
                            let h = u.host_str().unwrap_or("").to_string();
                            json!(match u.port() {
                                Some(p) => format!("{h}:{p}"),
                                None => h,
                            })
                        } else if tunnel {
                            Value::Null
                        } else {
                            c.get("host").cloned().unwrap_or(Value::Null)
                        };
                        let opt = |k: &str| if js::truthy(c.get(k)) { c[k].clone() } else { Value::Null };
                        Ok(json!({
                            "id": c.get("id"), "label": c.get("label"), "host": host,
                            "port": if uri || tunnel { Value::Null } else { c.get("port").cloned().unwrap_or(Value::Null) },
                            "tunnel": opt("tunnel"), "database": opt("database"), "readOnly": js::truthy(c.get("readOnly")),
                        }))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!({ "connections": list }))
            }
            "databases" => {
                let list = self.list_databases(&self.mcp_connection(a.get("connection"))?)?;
                Ok(
                    json!({ "databases": list.iter().map(|d| d["name"].clone()).collect::<Vec<_>>() }),
                )
            }
            "collections" => {
                let c = self.mcp_connection(a.get("connection"))?;
                let list = self.list_collections(&c, database)?;
                let mut m = Map::new();
                if let Some(d) = database {
                    m.insert("database".into(), d.clone());
                }
                m.insert("collections".into(), json!(list));
                Ok(Value::Object(m))
            }
            "find" => {
                let c = self.mcp_connection(a.get("connection"))?;
                let body = json!({
                    "filter": a.get("filter"), "sort": a.get("sort"), "projection": a.get("projection"),
                    "limit": a.get("limit").cloned().unwrap_or(json!(20)), "count": false,
                });
                let r = self.find_documents(&c, database, coll, &body, 100.0)?;
                Ok(
                    json!({ "database": database, "collection": coll, "documents": r["documents"], "truncated": r["hasMore"] }),
                )
            }
            "count" => {
                let c = self.mcp_connection(a.get("connection"))?;
                let (conn, db, cn) = self.collection(&c, database, coll)?;
                let f = as_doc(parse(a.get("filter"), "filter")?);
                let n = run(runner::count_documents(
                    &conn,
                    &db,
                    &cn,
                    f,
                    &doc! { "maxTimeMS": QUERY_TIMEOUT_MS as i32 },
                ))?;
                Ok(json!({ "database": database, "collection": coll, "count": to_json(&n) }))
            }
            "aggregate" => {
                // pipeline di sola lettura: $out e $merge (che scrivono) rifiutati
                let c = self.mcp_connection(a.get("connection"))?;
                let stages = parse_any(a.get("pipeline"), "pipeline")?;
                let invalid = || err(400, "pipeline_invalid", json!({}));
                let Bson::Array(stages) = stages else {
                    return Err(invalid());
                };
                if stages.iter().any(|s| {
                    matches!(
                        s,
                        Bson::Null
                            | Bson::Undefined
                            | Bson::Boolean(_)
                            | Bson::String(_)
                            | Bson::Array(_)
                    )
                }) {
                    return Err(invalid());
                }
                if stages.iter().any(|s| matches!(s, Bson::Document(d) if d.keys().any(|k| k == "$out" || k == "$merge"))) {
                    return Err(err(400, "mcp_read_only", json!({})));
                }
                let (conn, db, cn) = self.collection(&c, database, coll)?;
                let max = js::parse_int(a.get("limit").or(Some(&json!(20))))
                    .filter(|n| *n != 0.0)
                    .unwrap_or(20.0)
                    .clamp(1.0, 100.0);
                let mut p = stages;
                p.push(Bson::Document(doc! { "$limit": mongosh::jsnum(max + 1.0) }));
                let docs = run(conn.all(
                    &db,
                    runner::aggregate_cmd(&cn, p, &doc! { "maxTimeMS": QUERY_TIMEOUT_MS as i32 }),
                    true,
                ))?;
                Ok(json!({
                    "database": database, "collection": coll,
                    "documents": docs.iter().take(max as usize).map(doc_json).collect::<Vec<_>>(),
                    "truncated": docs.len() as f64 > max,
                }))
            }
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }
}

/// Scrittura del download a blocchi (un `res.write` ogni 64 KB)
struct Writer {
    res: Arc<dyn Body>,
    buf: String,
    stopped: bool,
}

impl Writer {
    fn out(&mut self, s: &str) {
        self.buf.push_str(s);
        if self.buf.len() >= 64 * 1024 {
            self.flush();
        }
    }
    fn flush(&mut self) {
        if !self.buf.is_empty() && !self.stopped {
            self.stopped = !self.res.write(self.buf.as_bytes()) || self.res.closed();
        }
        self.buf.clear();
    }
    fn stopped(&self) -> bool {
        self.stopped || self.res.closed()
    }
}

fn write_export(
    w: &mut Writer,
    cursor: Cursor<Document>,
    format: &str,
    coll: &str,
) -> std::result::Result<(), String> {
    let mut n = 0usize;
    let mut cursor = cursor.map(|d| d.map_err(|e| runner::message(&e)));
    match format {
        "json" => {
            w.out("[\n");
            for doc in cursor.by_ref() {
                let doc = doc?;
                if w.stopped() || n >= MAX_EXPORT {
                    break;
                }
                w.out(&format!(
                    "{}{}",
                    if n > 0 { ",\n" } else { "" },
                    json_text(&doc_json(&doc))
                ));
                n += 1;
            }
            w.out("\n]\n");
        }
        "csv" => {
            // colonne: i campi di primo livello dei primi 1000 documenti, nell'ordine in cui compaiono
            let mut head: Vec<Value> = vec![];
            while head.len() < 1000 {
                match cursor.next() {
                    Some(d) => head.push(doc_json(&d?)),
                    None => break,
                }
            }
            let mut columns: Vec<String> = vec![];
            for d in &head {
                for k in d.as_object().into_iter().flat_map(|o| o.keys()) {
                    if !columns.contains(k) {
                        columns.push(k.clone());
                    }
                }
            }
            w.out(
                &(columns
                    .iter()
                    .map(|c| csv_field(c))
                    .collect::<Vec<_>>()
                    .join(",")
                    + "\r\n"),
            );
            let row = |d: &Value| {
                columns
                    .iter()
                    .map(|k| {
                        let v = csv_value(d.get(k));
                        if v.is_empty() { v } else { csv_field(&v) }
                    })
                    .collect::<Vec<_>>()
                    .join(",")
                    + "\r\n"
            };
            for d in &head {
                w.out(&row(d));
                n += 1;
            }
            for doc in cursor {
                let doc = doc?;
                if w.stopped() || n >= MAX_EXPORT {
                    break;
                }
                w.out(&row(&doc_json(&doc)));
                n += 1;
            }
        }
        _ => {
            // script per mongosh: insertMany a blocchi di 500 documenti
            let target = format!("db.getCollection({})", json_text(&json!(coll)));
            for doc in cursor {
                let doc = doc?;
                if w.stopped() || n >= MAX_EXPORT {
                    break;
                }
                if n % 500 == 0 {
                    w.out(&format!(
                        "{}{target}.insertMany([\n",
                        if n > 0 { "\n]);\n\n" } else { "" }
                    ));
                } else {
                    w.out(",\n");
                }
                w.out(&format!("  {}", shell(&Bson::Document(doc), "  ", true)));
                n += 1;
            }
            if n > 0 {
                w.out("\n]);\n");
            }
        }
    }
    Ok(())
}

// Tipo BSON di un valore come lo restituisce il driver di Node (i numeri interi sono "int")
fn bson_type(v: &Bson) -> String {
    match v {
        Bson::Null | Bson::Undefined => "null",
        Bson::Array(_) => "array",
        Bson::DateTime(_) => "date",
        Bson::RegularExpression(_) => "regex",
        Bson::Int32(_) => "int",
        Bson::Double(d) => {
            if d.is_finite() && d.fract() == 0.0 {
                "int"
            } else {
                "double"
            }
        }
        Bson::String(_) | Bson::Symbol(_) => "string",
        Bson::Boolean(_) => "bool",
        Bson::Binary(b) => {
            if u8::from(b.subtype) == 4 {
                "uuid"
            } else {
                "binData"
            }
        }
        Bson::ObjectId(_) => "objectId",
        Bson::Int64(_) => "long",
        Bson::Decimal128(_) => "decimal",
        Bson::Timestamp(_) => "timestamp",
        Bson::MinKey => "minKey",
        Bson::MaxKey => "maxKey",
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => "javascript",
        Bson::DbPointer(_) => "DBRef",
        Bson::Document(d) if ejson::is_dbref(d) => "DBRef",
        Bson::Document(_) => "object",
    }
    .to_string()
}

// Campi dei documenti (fino a 4 livelli; "campo[]" per gli oggetti negli array): tipi e presenza
fn schema_of(docs: &[Document]) -> Value {
    type Field = (String, u64, Vec<(String, u64)>);
    let mut fields: Vec<Field> = vec![];
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut add = |path: &str, v: &Bson| {
        let i = *index.entry(path.to_string()).or_insert_with(|| {
            fields.push((path.to_string(), 0, vec![]));
            fields.len() - 1
        });
        let f = &mut fields[i];
        f.1 += 1;
        let t = bson_type(v);
        match f.2.iter_mut().find(|(k, _)| *k == t) {
            Some(e) => e.1 += 1,
            None => f.2.push((t, 1)),
        }
    };
    fn walk(doc: &Document, prefix: &str, depth: u32, add: &mut dyn FnMut(&str, &Bson)) {
        for (k, v) in doc {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            add(&path, v);
            if depth >= 4 {
                continue;
            }
            match v {
                Bson::Document(d) if bson_type(v) == "object" => walk(d, &path, depth + 1, add),
                Bson::Array(a) => {
                    let mut seen: Vec<String> = vec![];
                    for x in a.iter().take(50) {
                        if let Bson::Document(xd) = x
                            && bson_type(x) == "object"
                        {
                            for (ek, ev) in xd {
                                let p = format!("{path}[].{ek}");
                                if !seen.contains(&p) {
                                    add(&p, ev);
                                    seen.push(p);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for d in docs {
        walk(d, "", 1, &mut add);
    }
    fields.sort_by(|a, b| js::locale_compare(&a.0, &b.0));
    Value::Array(
        fields
            .into_iter()
            .map(|(path, count, types)| {
                let t: Map<String, Value> = types.into_iter().map(|(k, n)| (k, json!(n))).collect();
                json!({ "path": path, "count": count, "types": t })
            })
            .collect(),
    )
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

fn validate_folders(v: &Value) -> Result<()> {
    let Some(list) = v.as_array() else {
        return Err(err(400, "not_a_list", json!({ "section": "mongoFolders" })));
    };
    let mut seen: Vec<&Value> = vec![];
    for f in list {
        let id = f.get("id");
        let idt = if js::truthy(id) {
            text(id)
        } else {
            String::new()
        };
        if !f.is_object() || !KEY_RE.is_match(&idt) {
            return Err(err(
                400,
                "folder_id",
                json!({ "id": if id.is_some_and(|i| !i.is_null()) { text(id) } else { String::new() } }),
            ));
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

fn validate_connections(v: &Value, cfg: &Map<String, Value>) -> Result<()> {
    let Some(list) = v.as_array() else {
        return Err(err(
            400,
            "not_a_list",
            json!({ "section": "mongoConnections" }),
        ));
    };
    let mut seen: Vec<&Value> = vec![];
    for c in list {
        Inner::validate_connection(c)?;
        if seen.contains(&&c["id"]) {
            return Err(err(400, "duplicate_connection", json!({ "id": c["id"] })));
        }
        seen.push(&c["id"]);
        if c.get("password").is_some_and(|p| !p.is_null()) && !js::truthy(cfg.get("vault")) {
            return Err(err(400, "password_without_vault", json!({ "id": c["id"] })));
        }
        if let Some(folder) = c.get("folder").filter(|f| !f.is_null()) {
            let known = cfg
                .get("mongoFolders")
                .and_then(Value::as_array)
                .is_some_and(|l| l.iter().any(|f| f.get("id") == Some(folder)));
            if !known {
                return Err(err(
                    400,
                    "connection_folder_missing",
                    json!({ "id": c["id"], "folder": folder }),
                ));
            }
        }
    }
    Ok(())
}

impl Extension for MongoClient {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listConnections",
            "createConnection",
            "importConnections",
            "updateConnection",
            "deleteConnection",
            "testConnection",
            "createFolder",
            "updateFolder",
            "deleteFolder",
            "databases",
            "collections",
            "find",
            "count",
            "indexes",
            "structure",
            "exportDocuments",
            "shell",
            "operation",
            "nativeConns",
            "nativeView",
            "nativeDocs",
            "nativeStructure",
            "nativeIndexes",
            "nativeResult",
            "nativeOptions",
            "nativeWidget",
            "nativeOp",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &[
            "connections",
            "databases",
            "collections",
            "find",
            "count",
            "aggregate",
        ]
    }

    fn sections(&self) -> Vec<Section> {
        vec![
            Section {
                key: "mongoFolders".into(),
                empty: Some(json!([])),
                id_field: Some("id".into()),
                normalize: Some(Arc::new(|v: Value| normalize_list(v, FOLDER_FIELDS))),
                validate: Some(Arc::new(|v: &Value, _: &Map<String, Value>| {
                    validate_folders(v)
                })),
                ..Default::default()
            },
            Section {
                key: "mongoConnections".into(),
                empty: Some(json!([])),
                id_field: Some("id".into()),
                normalize: Some(Arc::new(|v: Value| normalize_list(v, FIELDS))),
                validate: Some(Arc::new(validate_connections)),
                ..Default::default()
            },
        ]
    }

    fn has_project_links(&self) -> bool {
        true
    }

    // Dati collegati a un progetto (pannello Progetti, prima di rimuoverlo)
    fn project_links(&self, project: &Value) -> Vec<Value> {
        self.0
            .connections()
            .iter()
            .filter(|c| c.get("projectId").is_some() && c.get("projectId") == project.get("id"))
            .map(|c| json!({ "key": "links.connection", "params": { "name": c.get("label") } }))
            .collect()
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.0.route(handler, req)
    }

    fn download(&self, handler: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        match handler {
            "exportDocuments" => {
                self.0.require_vault()?;
                let id = req.params.get("id").cloned().unwrap_or_default();
                self.0.export(&id, &req.body, &body)
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        self.0.tool(handler, args)
    }

    fn vault_lock(&self) {
        self.0.close_clients(None);
    }

    fn vault_reset(&self, cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        let list: Vec<Value> = cfg
            .get("mongoConnections")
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
        out.insert("mongoConnections".into(), Value::Array(list));
        Ok(out)
    }

    fn shutdown(&self) {
        self.0.close_clients(None);
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        let mut secret = [0u8; 32]; // i token valgono fino al riavvio
        rand::Rng::fill(&mut rand::thread_rng(), &mut secret);
        Box::new(MongoClient(Arc::new(Inner {
            ctx,
            clients: Mutex::new(HashMap::new()),
            secret,
        })))
    });
}
