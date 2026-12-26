//! Estensione `mock-server`: un listener HTTP su 127.0.0.1 per ogni mock (sezione
//! "mockServers"), risposte predefinite per rotta (la prima che corrisponde, in ordine), CORS,
//! registro delle chiamate in arrivo in memoria (ultime 500 per mock) con aggiornamenti in
//! streaming. Riscrittura in Rust di `server.js` (Kelbo 2): stesse rotte, risposte, errori,
//! eventi e strumenti MCP.

#![allow(clippy::result_large_err)]

mod http;
mod native;

use kelbo_ext::validate::{KEY_RE, is_port, is_text};
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Sse, Value, js, json};
use regex::Regex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

const METHODS: [&str; 8] = [
    "ANY", "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS",
];
const BODY_TYPES: [&str; 3] = ["none", "json", "text"];
const LOG_CAP: usize = 500;
const LOG_BODY_BYTES: usize = 64 * 1024; // body registrato (oltre: troncato)
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024; // oltre si smette di leggere
const MAX_DELAY_MS: f64 = 60000.0;
const MCP_LIMIT: f64 = 50.0;
static HEADER_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9!#$%&'*+.^_`|~-]{1,64}$").unwrap());
static PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/[^\s\x{feff}?#]{0,499}$").unwrap());
static TEXT_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(text/|application/([A-Za-z0-9_.+-]*\+)?(json|xml|javascript|x-www-form-urlencoded|graphql|yaml|x-ndjson))").unwrap()
});
// header con credenziali: oscurati negli strumenti MCP
static SECRET_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(authorization|proxy-authorization|cookie|set-cookie)$|token|secret|password|api[-_]?key|session").unwrap()
});

fn new_id() -> String {
    kelbo_ext::random_uuid()[..8].to_string()
}

/// Percorso con :parametri e * → espressione regolare (case sensitive come Express)
pub fn path_regex(p: &str) -> Regex {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":[A-Za-z_]\w*|\*").unwrap());
    let mut re = String::from("^");
    let mut last = 0;
    let lit = |s: &str| {
        s.chars()
            .map(|c| {
                if ".+?^${}()|[]\\".contains(c) {
                    format!("\\{c}")
                } else {
                    c.to_string()
                }
            })
            .collect::<String>()
    };
    for m in PART.find_iter(p) {
        // \w di JavaScript è ASCII
        let name = m.as_str();
        let ascii_end = if name == "*" {
            name.len()
        } else {
            1 + name[1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(name.len() - 1)
        };
        re.push_str(&lit(&p[last..m.start()]));
        if name == "*" {
            re.push_str("(.*)");
        } else {
            re.push_str("([^/]+)");
        }
        last = m.start() + ascii_end;
    }
    re.push_str(&lit(&p[last..]));
    re.push_str("/?$");
    Regex::new(&re).unwrap_or_else(|_| Regex::new("$^").unwrap())
}

pub fn match_route<'a>(routes: &'a [Value], method: &str, pathname: &str) -> Option<&'a Value> {
    routes.iter().find(|r| {
        let m = r["method"].as_str().unwrap_or("");
        (m == "ANY" || m == method || (m == "GET" && method == "HEAD"))
            && path_regex(&js::string(r.get("path"))).is_match(pathname)
    })
}

/// Body ricevuto, come viene registrato: JSON (testo formattabile), testo, binario (solo dimensione)
fn logged_body(buf: &[u8], size: usize, content_type: Option<&str>) -> Value {
    if size == 0 {
        return json!({ "kind": "empty", "size": 0 });
    }
    let ct = content_type.unwrap_or("");
    let ty = js::trim(ct.split(';').next().unwrap_or(""));
    let truncated = size > buf.len();
    let textual = TEXT_TYPE_RE.is_match(ty) || (ty.is_empty() && !buf.contains(&0));
    if !textual {
        return json!({ "kind": "binary", "size": size, "type": ty });
    }
    let text = String::from_utf8_lossy(buf).into_owned();
    if ty.to_ascii_lowercase().contains("json")
        && !truncated
        && serde_json::from_str::<serde::de::IgnoredAny>(&text).is_ok()
    {
        return json!({ "kind": "json", "size": size, "text": text });
    }
    json!({ "kind": "text", "size": size, "text": text, "truncated": truncated })
}

/// Oggetto JavaScript con chiavi esatte: un valore già presente resta al suo posto
fn set(list: &mut Vec<(String, String)>, k: &str, v: &str) {
    match list.iter_mut().find(|(x, _)| x == k) {
        Some(e) => e.1 = v.to_string(),
        None => list.push((k.to_string(), v.to_string())),
    }
}

fn cors_headers(req: &http::Incoming) -> Vec<(String, String)> {
    let origin = req.header("origin").filter(|o| !o.is_empty());
    let mut h = vec![];
    set(
        &mut h,
        "Access-Control-Allow-Origin",
        origin.as_deref().unwrap_or("*"),
    );
    if origin.is_some() {
        set(&mut h, "Access-Control-Allow-Credentials", "true");
        set(&mut h, "Vary", "Origin");
    }
    set(
        &mut h,
        "Access-Control-Allow-Methods",
        "GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS",
    );
    let acrh = req
        .header("access-control-request-headers")
        .filter(|v| !v.is_empty());
    set(
        &mut h,
        "Access-Control-Allow-Headers",
        acrh.as_deref().unwrap_or("*"),
    );
    set(&mut h, "Access-Control-Expose-Headers", "*");
    set(&mut h, "Access-Control-Max-Age", "600");
    h
}

/// Valore che Node rifiuta in un header (`writeHead` lancia)
fn invalid_header_value(v: &str) -> bool {
    v.chars().any(|c| {
        !(c == '\t' || ('\x20'..='\x7e').contains(&c) || ('\u{80}'..='\u{ff}').contains(&c))
    })
}

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    let inner = Arc::new_cyclic(|me| Inner {
        me: me.clone(),
        ctx,
        st: Mutex::new(State::default()),
        pending: AtomicBool::new(false),
    });
    Box::new(MockServer(inner))
}

struct MockServer(Arc<Inner>);

struct Running {
    server: Option<http::Server>,
    port: Value,
    started_at: String,
}

#[derive(Default)]
struct Log {
    entries: Vec<Value>,
    seq: u64,
    listeners: Vec<Arc<dyn Sse>>,
}

#[derive(Default)]
struct State {
    running: Vec<(String, Running)>,
    // resta dopo lo stop, fino a "svuota" o al riavvio
    logs: HashMap<String, Log>,
}

impl State {
    fn running(&self, id: &str) -> Option<&Running> {
        self.running.iter().find(|(k, _)| k == id).map(|(_, r)| r)
    }
}

struct Inner {
    me: Weak<Inner>,
    ctx: Arc<dyn Ctx>,
    st: Mutex<State>,
    pending: AtomicBool,
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

impl Inner {
    fn mocks(&self) -> Vec<Value> {
        match self.ctx.config_get("mockServers") {
            Value::Array(a) => a,
            _ => vec![],
        }
    }

    fn mock_or_404(&self, id: Option<&Value>) -> Result<Value> {
        self.mocks()
            .into_iter()
            .find(|x| x.get("id") == id && id.is_some())
            .ok_or_else(|| {
                Error::new(
                    404,
                    "mock_not_found",
                    json!({ "id": js::string_or_undefined(id) }),
                )
            })
    }

    // avviso alle pagine: "mocks" quando l'elenco o lo stato di un mock cambia
    fn changed(&self) {
        if self.pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            me.pending.store(false, Ordering::SeqCst);
            me.ctx.emit("mocks", Value::Null);
        });
    }

    fn save(&self, list: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("mockServers".into(), Value::Array(list));
        self.ctx.config_update(m)?;
        self.changed();
        Ok(())
    }

    fn replace(&self, m: &Value) -> Result<()> {
        let list = self
            .mocks()
            .into_iter()
            .map(|x| {
                if x.get("id") == m.get("id") {
                    m.clone()
                } else {
                    x
                }
            })
            .collect();
        self.save(list)
    }

    fn emit(&self, st: &mut State, id: &str, kind: &str, data: Value) {
        let log = st.logs.entry(id.to_string()).or_default();
        log.listeners.retain(|s| s.send(kind, data.clone()));
    }

    fn state_of(&self, m: &Value) -> Value {
        let id = js::string(m.get("id"));
        let st = self.st.lock().expect("mock");
        let r = st.running(&id);
        let calls = st.logs.get(&id).map(|l| l.entries.len()).unwrap_or(0);
        json!({
            "running": r.is_some(),
            "startedAt": r.map(|r| json!(r.started_at)).unwrap_or(Value::Null),
            "listeningPort": r.map(|r| r.port.clone()).filter(|p| js::truthy(Some(p))).unwrap_or(Value::Null),
            "calls": calls,
        })
    }

    fn public_mock(&self, m: &Value) -> Value {
        let mut out = obj(m.clone());
        let routes = m
            .get("routes")
            .filter(|r| js::truthy(Some(r)))
            .cloned()
            .unwrap_or(json!([]));
        out.insert("routes".into(), routes);
        out.insert("cors".into(), json!(m.get("cors") != Some(&json!(false))));
        out.extend(obj(self.state_of(m)));
        Value::Object(out)
    }

    // ---- server ----

    fn handle(&self, id: &str, req: &http::Incoming) -> Option<http::Outgoing> {
        let started = Instant::now();
        let time = kelbo_ext::iso_now();
        let m = self.mocks().into_iter().find(|x| x["id"] == id);
        let Ok(u) = url::Url::parse("http://mock/").and_then(|b| b.join(&req.target)) else {
            // new URL() non riuscito: errore del gestore, 500 senza corpo
            return Some(http::Outgoing {
                status: 500,
                reason_of: 500,
                headers: vec![],
                body: String::new(),
            });
        };
        let cors = m
            .as_ref()
            .is_none_or(|m| m.get("cors") != Some(&json!(false)));
        let query: Vec<Value> = u.query_pairs().map(|(k, v)| json!([k, v])).collect();
        let mut entry = Map::new();
        entry.insert("id".into(), json!(0));
        entry.insert("time".into(), json!(time));
        entry.insert("method".into(), json!(req.method));
        entry.insert("path".into(), json!(u.path()));
        entry.insert("query".into(), Value::Array(query));
        entry.insert(
            "headers".into(),
            Value::Array(req.headers.iter().map(|(k, v)| json!([k, v])).collect()),
        );
        entry.insert(
            "body".into(),
            logged_body(&req.body, req.size, req.header("content-type").as_deref()),
        );
        entry.insert("route".into(), Value::Null);
        entry.insert("routeLabel".into(), Value::Null);
        entry.insert("status".into(), json!(0));
        entry.insert("preflight".into(), json!(false));
        entry.insert("ms".into(), json!(0));

        let routes = m
            .as_ref()
            .and_then(|m| m["routes"].as_array().cloned())
            .unwrap_or_default();
        let route = m
            .as_ref()
            .and_then(|_| match_route(&routes, &req.method, u.path()));
        let mut headers: Vec<(String, String)> = vec![];
        let mut body = String::new();
        let status: u16;
        let preflight_wanted = req
            .header("access-control-request-method")
            .is_some_and(|v| !v.is_empty());
        if cors
            && req.method == "OPTIONS"
            && preflight_wanted
            && !route.is_some_and(|r| r["method"] == "OPTIONS")
        {
            status = 204; // risposta automatica al preflight
            entry.insert("preflight".into(), json!(true));
        } else if let Some(r) = route {
            status = r["status"].as_f64().unwrap_or(200.0) as u16;
            for h in r["headers"].as_array().into_iter().flatten() {
                set(
                    &mut headers,
                    &js::string(h.get("name")),
                    &js::string(h.get("value")),
                );
            }
            let rbody = js::string(r.get("body"));
            if r.get("bodyType") != Some(&json!("none")) && js::truthy(r.get("body")) {
                body = rbody;
                if !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    let ct = if r["bodyType"] == "json" {
                        "application/json; charset=utf-8"
                    } else {
                        "text/plain; charset=utf-8"
                    };
                    set(&mut headers, "Content-Type", ct);
                }
            }
            entry.insert("route".into(), r.get("id").cloned().unwrap_or(Value::Null));
            entry.insert(
                "routeLabel".into(),
                json!(format!(
                    "{} {}",
                    js::string(r.get("method")),
                    js::string(r.get("path"))
                )),
            );
            if let Some(d) = r["delayMs"].as_f64().filter(|d| *d > 0.0) {
                std::thread::sleep(Duration::from_millis(d as u64));
            }
        } else {
            status = 404;
            set(
                &mut headers,
                "Content-Type",
                "application/json; charset=utf-8",
            );
            body = json!({ "error": "no_mock_route", "message": "No route of this mock matches the request", "method": req.method, "path": u.path() }).to_string();
        }
        if cors {
            let mut all = cors_headers(req);
            for (k, v) in &headers {
                set(&mut all, k, v);
            }
            headers = all;
        }
        entry.insert("status".into(), json!(status));
        entry.insert("ms".into(), json!(started.elapsed().as_millis() as u64));
        {
            let mut st = self.st.lock().expect("mock");
            let log = st.logs.entry(id.to_string()).or_default();
            log.seq += 1;
            entry.insert("id".into(), json!(log.seq));
            let entry = Value::Object(entry);
            log.entries.push(entry.clone());
            let n = log.entries.len();
            if n > LOG_CAP {
                log.entries.drain(..n - LOG_CAP);
            }
            self.emit(&mut st, id, "call", entry);
        }
        if req.too_big {
            return None;
        }
        // header non accettato da Node: risposta di errore senza gli header della rotta, con il
        // testo dello stato della rotta (il primo writeHead l'ha già impostato)
        if headers.iter().any(|(_, v)| invalid_header_value(v)) {
            return Some(http::Outgoing {
                status: 500,
                reason_of: status,
                headers: vec![("Content-Type".into(), "text/plain".into())],
                body: "invalid mock headers".into(),
            });
        }
        Some(http::Outgoing {
            status,
            reason_of: status,
            headers,
            body,
        })
    }

    /// Avvia il listener; porta occupata → 409 con il processo che la tiene
    fn start_mock(&self, m: &Value) -> Result<Value> {
        let id = js::string(m.get("id"));
        {
            let mut st = self.st.lock().expect("mock");
            if st.running(&id).is_none() {
                let port = m["port"].as_f64().unwrap_or(0.0) as u16;
                let me = self.me.clone();
                let hid = id.clone();
                let handler: http::Handler = Arc::new(move |req| me.upgrade()?.handle(&hid, req));
                let server = match http::listen(port, LOG_BODY_BYTES, MAX_BODY_BYTES, handler) {
                    Ok(s) => s,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                        ) =>
                    {
                        drop(st);
                        let owner = kelbo_ext::ports::owner(port).unwrap_or_default();
                        let name = if owner.is_empty() {
                            "port_busy"
                        } else {
                            "port_busy_owner"
                        };
                        return Err(Error::new(
                            409,
                            name,
                            json!({ "port": m["port"], "owner": owner }),
                        ));
                    }
                    Err(e) => return Err(Error::internal(e.to_string())),
                };
                st.running.push((
                    id.clone(),
                    Running {
                        server: Some(server),
                        port: m["port"].clone(),
                        started_at: kelbo_ext::iso_now(),
                    },
                ));
                self.emit(&mut st, &id, "state", json!({ "running": true }));
                drop(st);
                self.changed();
            }
        }
        Ok(self.state_of(m))
    }

    fn stop_mock(&self, id: &str) {
        let server = {
            let mut st = self.st.lock().expect("mock");
            let Some(i) = st.running.iter().position(|(k, _)| k == id) else {
                return;
            };
            let mut r = st.running.remove(i).1;
            self.emit(&mut st, id, "state", json!({ "running": false }));
            r.server.take()
        };
        if let Some(s) = server {
            s.close();
        }
        self.changed();
    }

    // ---- dati dal form ----

    fn parse_headers(list: &Value) -> Value {
        Value::Array(
            list.as_array()
                .into_iter()
                .flatten()
                .filter(|h| {
                    js::truthy(Some(h)) && (js::truthy(h.get("name")) || js::truthy(h.get("value")))
                })
                .map(|h| {
                    let name = match h.get("name") {
                        None | Some(Value::Null) => String::new(),
                        n => js::string(n),
                    };
                    let value = match h.get("value") {
                        None | Some(Value::Null) => String::new(),
                        v => js::string(v),
                    };
                    json!({ "name": js::trim(&name), "value": value })
                })
                .collect(),
        )
    }

    fn build_route(body: &Value, existing: Map<String, Value>) -> Value {
        // `a ?? b ?? c` di JavaScript (null e undefined)
        let pick = |k: &str| -> Option<Value> {
            [body.get(k), existing.get(k)]
                .into_iter()
                .flatten()
                .find(|v| !v.is_null())
                .cloned()
        };
        let s = |v: Option<Value>, d: &str| match v {
            Some(v) => js::string(Some(&v)),
            None => d.to_string(),
        };
        let mut r = existing.clone();
        r.insert(
            "method".into(),
            json!(s(pick("method"), "GET").to_uppercase()),
        );
        r.insert("path".into(), json!(js::trim(&s(pick("path"), "/"))));
        r.insert(
            "status".into(),
            js::num(js::number(Some(&pick("status").unwrap_or(json!(200)))).unwrap_or(f64::NAN)),
        );
        r.insert(
            "headers".into(),
            if body.get("headers").is_some() {
                Self::parse_headers(&body["headers"])
            } else {
                existing
                    .get("headers")
                    .filter(|h| js::truthy(Some(h)))
                    .cloned()
                    .unwrap_or(json!([]))
            },
        );
        r.insert("bodyType".into(), pick("bodyType").unwrap_or(json!("json")));
        r.insert("body".into(), json!(s(pick("body"), "")));
        let delay = js::number(Some(&pick("delayMs").unwrap_or(json!(0)))).unwrap_or(f64::NAN);
        r.insert("delayMs".into(), js::num(delay));
        let label = s(pick("label"), "");
        let label = js::trim(&label);
        if label.is_empty() {
            r.shift_remove("label");
        } else {
            r.insert("label".into(), json!(label));
        }
        if delay == 0.0 || delay.is_nan() {
            r.shift_remove("delayMs");
        }
        let path = js::string(r.get("path"));
        if !path.is_empty() && !path.starts_with('/') {
            r.insert("path".into(), json!(format!("/{path}")));
        }
        Value::Object(r)
    }
}

// ---- validazione ----

fn is_integer(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.fract() == 0.0)
}

fn validate_route(r: &Value, mock_id: &Value) -> Result<()> {
    let route = match r.get("id") {
        None | Some(Value::Null) => String::new(),
        v => js::string(v),
    };
    let bad = |f: &str| {
        Error::new(
            400,
            &format!("route_{f}"),
            json!({ "id": mock_id, "route": route }),
        )
    };
    if !r.is_object() || !KEY_RE.is_match(&js::string_or_empty(r.get("id"))) {
        return Err(bad("id"));
    }
    if !r["method"].as_str().is_some_and(|m| METHODS.contains(&m)) {
        return Err(bad("method"));
    }
    let path = js::string_or_empty(r.get("path"));
    if !PATH_RE.is_match(&path) || js::length(&path) > 500 {
        return Err(bad("path"));
    }
    if !is_integer(r.get("status")).is_some_and(|s| (100.0..=599.0).contains(&s)) {
        return Err(bad("status"));
    }
    if !r["delayMs"].is_null()
        && !is_integer(r.get("delayMs")).is_some_and(|d| (0.0..=MAX_DELAY_MS).contains(&d))
    {
        return Err(bad("delay"));
    }
    let bt = match r.get("bodyType") {
        None | Some(Value::Null) => Some("none"),
        Some(v) => v.as_str(),
    };
    let body_ok = match r.get("body") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => js::length(s) <= 1024 * 1024,
        _ => false,
    };
    if !bt.is_some_and(|b| BODY_TYPES.contains(&b)) || !body_ok {
        return Err(bad("body"));
    }
    let headers = match r.get("headers") {
        None | Some(Value::Null) => Some(vec![]),
        Some(Value::Array(a)) => Some(a.clone()),
        _ => None,
    };
    let headers_ok = headers.is_some_and(|h| {
        h.len() <= 50
            && h.iter().all(|h| {
                js::truthy(Some(h))
                    && HEADER_NAME_RE.is_match(&js::string_or_empty(h.get("name")))
                    && h["value"]
                        .as_str()
                        .is_some_and(|v| !v.contains(['\r', '\n', '\0']) && js::length(v) <= 4000)
            })
    });
    if !headers_ok {
        return Err(bad("headers"));
    }
    if !r["label"].is_null() && !r["label"].as_str().is_some_and(|l| js::length(l) <= 100) {
        return Err(bad("label"));
    }
    Ok(())
}

fn validate_mock(m: &Value) -> Result<()> {
    let id = match m.get("id") {
        None | Some(Value::Null) => String::new(),
        v => js::string(v),
    };
    let bad = |f: &str| Error::new(400, &format!("mock_{f}"), json!({ "id": id }));
    if !m.is_object() || !KEY_RE.is_match(&js::string_or_empty(m.get("id"))) {
        return Err(bad("id"));
    }
    if !is_text(m.get("label"), 100) {
        return Err(bad("label"));
    }
    if !m.get("port").is_some_and(is_port) {
        return Err(bad("port"));
    }
    if !m["cors"].is_null() && !m["cors"].is_boolean() {
        return Err(bad("cors"));
    }
    let routes = match m.get("routes") {
        None | Some(Value::Null) => Some(vec![]),
        Some(Value::Array(a)) => Some(a.clone()),
        _ => None,
    };
    let Some(routes) = routes.filter(|r| r.len() <= 500) else {
        return Err(bad("routes"));
    };
    let mut ids: Vec<&Value> = vec![];
    for r in &routes {
        validate_route(r, &m["id"])?;
        if ids.contains(&&r["id"]) {
            return Err(Error::new(
                400,
                "route_duplicate",
                json!({ "id": m["id"], "route": r["id"] }),
            ));
        }
        ids.push(&r["id"]);
    }
    Ok(())
}

fn validate(list: &Value) -> Result<()> {
    let Some(list) = list.as_array() else {
        return Err(Error::new(
            400,
            "not_a_list",
            json!({ "section": "mockServers" }),
        ));
    };
    let (mut ids, mut ports): (Vec<&Value>, Vec<&Value>) = (vec![], vec![]);
    for m in list {
        validate_mock(m)?;
        if ids.contains(&&m["id"]) {
            return Err(Error::new(400, "mock_duplicate", json!({ "id": m["id"] })));
        }
        if ports.contains(&&m["port"]) {
            return Err(Error::new(
                400,
                "port_duplicate",
                json!({ "port": m["port"] }),
            ));
        }
        ids.push(&m["id"]);
        ports.push(&m["port"]);
    }
    Ok(())
}

impl Extension for MockServer {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "list",
            "create",
            "update",
            "remove",
            "start",
            "stop",
            "createRoute",
            "updateRoute",
            "deleteRoute",
            "reorder",
            "calls",
            "clearCalls",
            "events",
            "nativeView",
            "nativeOp",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["list", "requests"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "mockServers".into(),
            empty: Some(json!([])),
            id_field: Some("id".into()),
            validate: Some(Arc::new(|v, _| validate(v))),
            ..Default::default()
        }]
    }

    fn has_running(&self) -> bool {
        true
    }

    // si fermano al riavvio di Kelbo (conferma dell'aggiornamento)
    fn running(&self) -> Vec<Value> {
        let n = self.0.st.lock().expect("mock").running.len();
        if n == 0 {
            vec![]
        } else {
            vec![json!({ "key": "running.mocks", "params": { "count": n } })]
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let me = &self.0;
        let b = if js::truthy(Some(&req.body)) {
            req.body.clone()
        } else {
            json!({})
        };
        let id = json!(req.param("id"));
        match handler {
            "list" => Ok(Value::Array(
                me.mocks().iter().map(|m| me.public_mock(m)).collect(),
            )),
            "create" => {
                let label = match b.get("label") {
                    None | Some(Value::Null) => String::new(),
                    v => js::string(v),
                };
                let m = json!({
                    "id": new_id(),
                    "label": js::trim(&label),
                    "port": js::num(js::number(b.get("port")).unwrap_or(f64::NAN)),
                    "cors": b.get("cors") != Some(&json!(false)),
                    "routes": [],
                });
                let mut list = me.mocks();
                list.push(m.clone());
                me.save(list)?;
                Ok(me.public_mock(&m))
            }
            // nome, porta, CORS; con il mock avviato e la porta cambiata si riavvia sulla nuova
            "update" => {
                let cur = me.mock_or_404(Some(&id))?;
                let mut m = obj(cur.clone());
                let label = match b.get("label") {
                    None | Some(Value::Null) => js::string(cur.get("label")),
                    v => js::string(v),
                };
                m.insert("label".into(), json!(js::trim(&label)));
                m.insert(
                    "port".into(),
                    match b.get("port") {
                        Some(p) => js::num(js::number(Some(p)).unwrap_or(f64::NAN)),
                        None => cur.get("port").cloned().unwrap_or(Value::Null),
                    },
                );
                m.insert(
                    "cors".into(),
                    json!(match b.get("cors") {
                        Some(c) => c != &json!(false),
                        None => cur.get("cors") != Some(&json!(false)),
                    }),
                );
                let m = Value::Object(m);
                me.replace(&m)?;
                let restart = {
                    let st = me.st.lock().expect("mock");
                    st.running(req.param("id"))
                        .is_some_and(|r| r.port != m["port"])
                };
                if restart {
                    me.stop_mock(req.param("id"));
                    me.start_mock(&m)?;
                }
                Ok(me.public_mock(&m))
            }
            "remove" => {
                let m = me.mock_or_404(Some(&id))?;
                let mid = js::string(m.get("id"));
                me.stop_mock(&mid);
                me.save(
                    me.mocks()
                        .into_iter()
                        .filter(|x| x["id"] != m["id"])
                        .collect(),
                )?;
                let mut st = me.st.lock().expect("mock");
                me.emit(&mut st, &mid, "removed", json!({}));
                st.logs.remove(&mid);
                Ok(json!({ "ok": true }))
            }
            "start" => {
                let m = me.mock_or_404(Some(&id))?;
                me.start_mock(&m)
            }
            "stop" => {
                let m = me.mock_or_404(Some(&id))?;
                me.stop_mock(&js::string(m.get("id")));
                Ok(me.state_of(&m))
            }
            // ---- rotte (attive subito, anche a mock avviato) ----
            "createRoute" => {
                let m = me.mock_or_404(Some(&id))?;
                let mut ex = Map::new();
                ex.insert("id".into(), json!(new_id()));
                let r = Inner::build_route(&b, ex);
                let mut mm = obj(m.clone());
                let mut routes = m["routes"].as_array().cloned().unwrap_or_default();
                routes.push(r.clone());
                mm.insert("routes".into(), Value::Array(routes));
                me.replace(&Value::Object(mm))?;
                Ok(r)
            }
            "updateRoute" => {
                let m = me.mock_or_404(Some(&id))?;
                let rid = req.param("rid");
                let routes = m["routes"].as_array().cloned().unwrap_or_default();
                let Some(cur) = routes.iter().find(|x| x["id"] == rid) else {
                    return Err(Error::new(404, "route_not_found", json!({ "id": rid })));
                };
                let r = Inner::build_route(&b, obj(cur.clone()));
                let mut mm = obj(m.clone());
                mm.insert(
                    "routes".into(),
                    Value::Array(
                        routes
                            .iter()
                            .map(|x| {
                                if x.get("id") == r.get("id") {
                                    r.clone()
                                } else {
                                    x.clone()
                                }
                            })
                            .collect(),
                    ),
                );
                me.replace(&Value::Object(mm))?;
                Ok(r)
            }
            "deleteRoute" => {
                let m = me.mock_or_404(Some(&id))?;
                let rid = req.param("rid");
                let mut mm = obj(m.clone());
                let routes: Vec<Value> = m["routes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|x| x["id"] != rid)
                    .cloned()
                    .collect();
                mm.insert("routes".into(), Value::Array(routes));
                me.replace(&Value::Object(mm))?;
                Ok(json!({ "ok": true }))
            }
            // { ids: [...] }: nuovo ordine delle rotte (la prima che corrisponde risponde)
            "reorder" => {
                let m = me.mock_or_404(Some(&id))?;
                let ids = req.body["ids"].as_array().cloned().unwrap_or_default();
                let routes = m["routes"].as_array().cloned().unwrap_or_default();
                if ids.len() != routes.len() || !routes.iter().all(|r| ids.contains(&r["id"])) {
                    return Err(Error::new(400, "order_invalid", json!({})));
                }
                let mut mm = obj(m.clone());
                mm.insert(
                    "routes".into(),
                    Value::Array(
                        ids.iter()
                            .map(|i| {
                                routes
                                    .iter()
                                    .find(|r| &r["id"] == i)
                                    .cloned()
                                    .unwrap_or(Value::Null)
                            })
                            .collect(),
                    ),
                );
                me.replace(&Value::Object(mm))?;
                Ok(json!({ "ok": true }))
            }
            // ---- registro delle chiamate ----
            "calls" => {
                let m = me.mock_or_404(Some(&id))?;
                let mut st = me.st.lock().expect("mock");
                let log = st.logs.entry(js::string(m.get("id"))).or_default();
                Ok(json!({ "calls": log.entries, "cap": LOG_CAP }))
            }
            "clearCalls" => {
                let m = me.mock_or_404(Some(&id))?;
                let mid = js::string(m.get("id"));
                let mut st = me.st.lock().expect("mock");
                st.logs.entry(mid.clone()).or_default().entries.clear();
                me.emit(&mut st, &mid, "clear", json!({}));
                Ok(json!({ "ok": true }))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    // Streaming: stato e ogni nuova chiamata
    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        if handler != "events" {
            return Err(Error::internal(format!("gestore sconosciuto: {handler}")));
        }
        let me = &self.0;
        let m = me.mock_or_404(Some(&json!(req.param("id"))))?;
        let mid = js::string(m.get("id"));
        {
            let mut st = me.st.lock().expect("mock");
            let running = st.running(&mid).is_some();
            st.logs
                .entry(mid.clone())
                .or_default()
                .listeners
                .push(sse.clone());
            sse.send("state", json!({ "running": running }));
        }
        let weak = Arc::downgrade(me);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(25));
                if sse.closed() || !sse.comment("ping") {
                    break;
                }
            }
            if let Some(me) = weak.upgrade()
                && let Some(log) = me.st.lock().expect("mock").logs.get_mut(&mid)
            {
                log.listeners.retain(|s| !Arc::ptr_eq(s, &sse));
            }
        });
        Ok(())
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        let me = &self.0;
        match handler {
            "list" => {
                let st = me.st.lock().expect("mock");
                let mocks: Vec<Value> = me
                    .mocks()
                    .iter()
                    .map(|m| {
                        let id = js::string(m.get("id"));
                        let mut o = Map::new();
                        for k in ["id", "label", "port"] {
                            if let Some(v) = m.get(k) {
                                o.insert(k.into(), v.clone());
                            }
                        }
                        o.insert("running".into(), json!(st.running(&id).is_some()));
                        o.insert(
                            "routes".into(),
                            json!(m["routes"].as_array().map(Vec::len).unwrap_or(0)),
                        );
                        o.insert(
                            "calls".into(),
                            json!(st.logs.get(&id).map(|l| l.entries.len()).unwrap_or(0)),
                        );
                        Value::Object(o)
                    })
                    .collect();
                Ok(json!({ "mocks": mocks }))
            }
            "requests" => {
                let m = me.mock_or_404(args.get("mock"))?;
                let n = match js::parse_int(args.get("limit")) {
                    Some(n) if n != 0.0 => n,
                    _ => MCP_LIMIT,
                }
                .clamp(1.0, LOG_CAP as f64) as usize;
                let mid = js::string(m.get("id"));
                let st = me.st.lock().expect("mock");
                let mut list: Vec<Value> = st
                    .logs
                    .get(&mid)
                    .map(|l| l.entries.clone())
                    .unwrap_or_default();
                drop(st);
                list.reverse();
                if js::truthy(args.get("method")) {
                    let want = js::string(args.get("method")).to_uppercase();
                    list.retain(|e| e["method"] == want.as_str());
                }
                if js::truthy(args.get("path")) {
                    let want = js::string(args.get("path"));
                    list.retain(|e| js::string(e.get("path")).contains(&want));
                }
                if js::truthy(args.get("unmatched")) {
                    list.retain(|e| !js::truthy(e.get("route")) && !js::truthy(e.get("preflight")));
                }
                let total = list.len();
                let calls: Vec<Value> = list
                    .into_iter()
                    .take(n)
                    .map(|e| {
                        let mut o = obj(e.clone());
                        let headers: Vec<Value> = e["headers"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|h| {
                                let k = js::string(h.get(0));
                                if SECRET_HEADER_RE.is_match(&k) {
                                    json!([k, "[redacted]"])
                                } else {
                                    h.clone()
                                }
                            })
                            .collect();
                        o.insert("headers".into(), Value::Array(headers));
                        Value::Object(o)
                    })
                    .collect();
                Ok(
                    json!({ "mock": m["id"], "total": total, "truncated": total > n, "calls": calls }),
                )
            }
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }

    fn shutdown(&self) {
        let ids: Vec<String> = self
            .0
            .st
            .lock()
            .expect("mock")
            .running
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            self.0.stop_mock(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percorsi_parametri_e_ordine() {
        assert!(path_regex("/users/:id").is_match("/users/42"));
        assert!(!path_regex("/users/:id").is_match("/users/42/orders"));
        assert!(path_regex("/api/*").is_match("/api/a/b/c"));
        assert!(path_regex("/files/*.json").is_match("/files/x/y.json"));
        assert!(path_regex("/a.b").is_match("/a.b") && !path_regex("/a.b").is_match("/aXb"));
        assert!(!path_regex("/x/").is_match("/x") && path_regex("/x").is_match("/x/"));
        assert!(path_regex("/:àb").is_match("/:àb"));
        let routes = vec![
            json!({ "id": "1", "method": "GET", "path": "/users/me" }),
            json!({ "id": "2", "method": "ANY", "path": "/users/:id" }),
            json!({ "id": "3", "method": "GET", "path": "*" }),
        ];
        assert_eq!(match_route(&routes, "GET", "/users/me").unwrap()["id"], "1");
        assert_eq!(
            match_route(&routes, "DELETE", "/users/7").unwrap()["id"],
            "2"
        );
        assert_eq!(match_route(&routes, "HEAD", "/x").unwrap()["id"], "3");
        assert!(match_route(&routes, "POST", "/x").is_none());
    }

    #[test]
    fn corpo_registrato() {
        assert_eq!(
            logged_body(b"", 0, None),
            json!({ "kind": "empty", "size": 0 })
        );
        assert_eq!(
            logged_body(b"{\"a\":1}", 7, Some("application/json; charset=utf-8"))["kind"],
            "json"
        );
        assert_eq!(
            logged_body(b"{x", 2, Some("application/json"))["kind"],
            "text"
        );
        assert_eq!(
            logged_body(b"a\0b", 3, None),
            json!({ "kind": "binary", "size": 3, "type": "" })
        );
        assert_eq!(logged_body(b"ab", 5, Some("TEXT/plain"))["truncated"], true);
        assert_eq!(
            logged_body(b"1e999", 5, Some("application/json"))["kind"],
            "json"
        );
    }

    #[test]
    fn rotte_dal_form() {
        let r = Inner::build_route(
            &json!({ "path": " users ", "status": "201", "headers": [{ "name": " X ", "value": 1 }, {}, null], "delayMs": "0", "label": "  " }),
            obj(json!({ "id": "r1" })),
        );
        assert_eq!(
            r,
            json!({ "id": "r1", "method": "GET", "path": "/users", "status": 201, "headers": [{ "name": "X", "value": "1" }], "bodyType": "json", "body": "" })
        );
        assert!(validate_route(&r, &json!("m")).is_ok());
        let mut bad = r.clone();
        bad["headers"] = json!([{ "name": "X Y", "value": "1" }]);
        let e = validate_route(&bad, &json!("m")).unwrap_err();
        assert_eq!(
            (e.name.as_str(), &e.params["route"]),
            ("route_headers", &json!("r1"))
        );
    }
}
