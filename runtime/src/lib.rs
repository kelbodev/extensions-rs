//! Un'estensione di Kelbo scritta in Rust che gira come eseguibile a parte (le estensioni
//! installate, M7 di core-rs): lo stesso `Extension` di quelle compilate nel core, con un `Ctx`
//! che parla con Kelbo sul canale di `kelbo_ext::wire`.
//!
//! ```ignore
//! fn main() {
//!     kelbo_ext_process::run(my_extension::create)
//! }
//! ```
#![allow(clippy::result_large_err)]
use kelbo_ext::wire::{self, Incoming, Rpc};
use kelbo_ext::{
    Body, Ctx, Error, Extension, Project, Provider, Result, Section, Sse, Value, json,
};
use serde_json::Map;
use std::collections::HashMap;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Quello che serve per rispondere al core, pronto dopo `create`
struct State {
    ext: Box<dyn Extension>,
    /// nell'ordine in cui l'estensione le dichiara
    sections: Vec<Section>,
    /// stream e download aperti: id → il client se n'è andato
    streams: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    /// il core accetta le righe SSE come notifiche (senza aspettare la risposta)
    sse_notify: bool,
}

/// Avvia l'estensione: si collega a Kelbo (variabili `KELBO_EXT_*`), crea l'istanza con `create`
/// e risponde alle chiamate del core finché la connessione resta aperta.
pub fn run<F>(create: F) -> !
where
    F: FnOnce(Arc<dyn Ctx>) -> Box<dyn Extension>,
{
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let (Some(port), Some(secret)) = (var("KELBO_EXT_RPC"), var("KELBO_EXT_SECRET")) else {
        eprintln!(
            "{}: estensione di Kelbo, la avvia Kelbo (KELBO_EXT_RPC, KELBO_EXT_SECRET)",
            std::env::args().next().unwrap_or_default()
        );
        std::process::exit(2);
    };
    let port: u16 = port.parse().unwrap_or(0);
    let stream = match TcpStream::connect(("127.0.0.1", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("connessione a Kelbo (porta {port}): {e}");
            std::process::exit(1);
        }
    };
    let state: Arc<OnceLock<State>> = Arc::new(OnceLock::new());
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let rpc = {
        let state = state.clone();
        Rpc::start(
            stream,
            Arc::new(move |rpc, m| serve(rpc, state.wait(), m)),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
    };
    let rpc = match rpc {
        Ok(r) => r,
        Err(e) => {
            eprintln!("connessione a Kelbo: {e}");
            std::process::exit(1);
        }
    };
    let hello = match rpc.call(
        "ext.hello",
        json!({ "secret": secret, "pid": std::process::id(), "protocol": wire::PROTOCOL }),
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Kelbo ha rifiutato l'estensione: {e}");
            std::process::exit(1);
        }
    };
    let s = |k: &str| hello[k].as_str().unwrap_or("").to_string();
    let ctx = Arc::new(RemoteCtx {
        rpc: rpc.clone(),
        code: s("code"),
        dir: s("dir").into(),
        data_dir: s("dataDir").into(),
    });
    let ext = create(ctx);
    let sections = ext.sections();
    let _ = state.set(State {
        ext,
        sections,
        streams: Mutex::new(HashMap::new()),
        sse_notify: hello["sseNotify"] == true,
    });
    // fine: Kelbo ha chiuso la connessione (dopo `ext.shutdown`, o se n'è andato)
    let _ = done_rx.recv();
    std::process::exit(0);
}

fn s<'a>(p: &'a Value, k: &str) -> &'a str {
    p[k].as_str().unwrap_or("")
}

fn args(p: &Value) -> Vec<Value> {
    p["args"].as_array().cloned().unwrap_or_default()
}

/// Una chiamata del core
fn serve(rpc: &Arc<Rpc>, st: &State, m: Incoming) {
    match m {
        Incoming::Notification { method, params } => match method.as_str() {
            "stream.closed" => {
                let sid = params["sid"].as_u64().unwrap_or(0);
                if let Some(f) = st.streams.lock().expect("streams").remove(&sid) {
                    f.store(true, Ordering::SeqCst);
                }
            }
            "ext.providerEvent" => {
                if let Some(ev) = wire::provider_event_from_json(&params["event"]) {
                    st.ext
                        .provider_event(params["handle"].as_u64().unwrap_or(0), ev);
                }
            }
            _ => {}
        },
        Incoming::Request { id, method, params } => {
            let out = request(rpc, st, &method, &params);
            rpc.reply(id, out);
        }
    }
}

fn request(rpc: &Arc<Rpc>, st: &State, method: &str, p: &Value) -> Result<Value> {
    let ext = &st.ext;
    let req = || wire::request_from_json(&p["req"]);
    let section = || {
        st.sections
            .iter()
            .find(|x| x.key == s(p, "key"))
            .ok_or_else(|| Error::internal(format!("sezione {} sconosciuta", s(p, "key"))))
    };
    match method {
        "ext.start" => Ok(json!({
            "protocol": wire::PROTOCOL,
            "handlers": ext.handlers(),
            "tools": ext.tools(),
            "services": ext.services().iter()
                .map(|s| json!({ "name": s.name, "async": s.is_async })).collect::<Vec<_>>(),
            "sections": st.sections.iter().map(|s| json!({
                "key": s.key, "empty": s.empty, "idField": s.id_field, "local": s.local,
                "validate": s.validate.is_some(), "normalize": s.normalize.is_some(),
                "merge": s.merge.is_some(),
            })).collect::<Vec<_>>(),
            "running": ext.has_running(),
            "projectLinks": ext.has_project_links(),
            "servesProviders": ext.serves_providers(),
        })),
        // provider dell'estensione chiamati attraverso il core (served_*)
        "ext.providerCall" => {
            let v = ext.served_call(s(p, "handler"), s(p, "method"), &args(p))?;
            Ok(json!({ "has": v.is_some(), "value": v.unwrap_or(Value::Null) }))
        }
        "ext.providerInvoke" => ext.served_invoke(s(p, "handler"), &p["request"]),
        "ext.providerHandle" => ext.served_handle(
            s(p, "handler"),
            s(p, "op"),
            p["handle"].as_u64().unwrap_or(0),
        ),
        "ext.providerStart" => {
            let handle = p["handle"].as_u64().unwrap_or(0);
            let rpc = rpc.clone();
            let events: kelbo_ext::ProviderEvents = Arc::new(move |ev| {
                rpc.notify(
                    "provided.event",
                    json!({ "handle": handle, "event": wire::provider_event_to_json(&ev) }),
                );
            });
            ext.served_start(s(p, "handler"), handle, &args(p), events)
        }
        "ext.providerStop" => {
            ext.served_stop(p["handle"].as_u64().unwrap_or(0), p["force"] == true);
            Ok(Value::Null)
        }
        "ext.route" => ext.route(s(p, "handler"), &req()),
        "ext.stream" | "ext.download" => {
            let sid = p["sid"].as_u64().unwrap_or(0);
            let closed = Arc::new(AtomicBool::new(false));
            st.streams
                .lock()
                .expect("streams")
                .insert(sid, closed.clone());
            let out = if method == "ext.stream" {
                let sse = Arc::new(RemoteSse {
                    rpc: rpc.clone(),
                    sid,
                    closed,
                    notify: st.sse_notify,
                });
                ext.stream(s(p, "handler"), &req(), sse)
            } else {
                let body = Arc::new(RemoteBody {
                    rpc: rpc.clone(),
                    sid,
                    closed,
                });
                ext.download(s(p, "handler"), &req(), body)
            };
            // uno stream SSE tornato senza errori resta aperto (come `ctx.sse(res)` di Kelbo 2):
            // il gestore può tenerlo e scriverci dopo, finché lo chiude (`end`) o arriva
            // `stream.closed`
            if method != "ext.stream" || out.is_err() {
                st.streams.lock().expect("streams").remove(&sid);
            }
            out.map(|_| Value::Null)
        }
        "ext.tool" => ext.tool(s(p, "handler"), &p["args"]),
        "ext.service" => ext.service(s(p, "name"), &args(p)),
        "ext.running" => Ok(json!(ext.running())),
        "ext.detectTrait" => Ok(json!(
            ext.detect_trait(s(p, "id"), std::path::Path::new(s(p, "dir")))
        )),
        "ext.projectLinks" => Ok(json!(ext.project_links(&p["project"]))),
        "ext.shutdown" => {
            ext.shutdown();
            Ok(Value::Null)
        }
        "vault.lock" => {
            ext.vault_lock();
            Ok(Value::Null)
        }
        "vault.reset" => ext.vault_reset(&wire::map(p.get("cfg"))).map(Value::Object),
        "section.validate" => match &section()?.validate {
            Some(v) => v(&p["value"], &wire::map(p.get("cfg"))).map(|_| Value::Null),
            None => Ok(Value::Null),
        },
        "section.normalize" => Ok(match &section()?.normalize {
            Some(n) => n(p["value"].clone()),
            None => p["value"].clone(),
        }),
        "section.merge" => match &section()?.merge {
            Some(m) => {
                let current = p.get("current").filter(|v| !v.is_null());
                m(current, p["incoming"].clone())
            }
            None => Ok(p["incoming"].clone()),
        },
        _ => Err(Error::internal(format!("metodo sconosciuto: {method}"))),
    }
}

/// Il `ctx` dell'estensione: ogni metodo è una richiesta a Kelbo
struct RemoteCtx {
    rpc: Arc<Rpc>,
    code: String,
    dir: PathBuf,
    data_dir: PathBuf,
}

impl RemoteCtx {
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.rpc.call_ext(method, params)
    }
}

impl Ctx for RemoteCtx {
    fn code(&self) -> &str {
        &self.code
    }
    fn projects(&self, traits: &[&str]) -> Vec<Project> {
        self.call("projects.list", json!({ "traits": traits }))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(wire::project_from_json)
            .collect()
    }
    fn project(&self, id: &str) -> Option<Project> {
        let v = self.call("projects.get", json!({ "id": id })).ok()?;
        wire::project_from_json(&v)
    }
    fn message(&self, error: &Error) -> String {
        self.call(
            "ctx.message",
            json!({ "error": wire::error_to_json(error) }),
        )
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| error.name.clone())
    }
    fn config_get(&self, key: &str) -> Value {
        self.call("config.get", json!({ "key": key }))
            .unwrap_or(Value::Null)
    }
    fn config_update(&self, values: Map<String, Value>) -> Result<()> {
        self.call("config.update", json!({ "values": values }))
            .map(|_| ())
    }
    fn emit(&self, kind: &str, data: Value) {
        self.rpc
            .notify("events.emit", json!({ "type": kind, "data": data }));
    }
    fn providers(&self, capability: &str) -> Vec<Provider> {
        self.call("provider.list", json!({ "capability": capability }))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(wire::provider_from_json)
            .collect()
    }
    fn provider_call(
        &self,
        capability: &str,
        id: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Option<Value>> {
        let v = self.call(
            "provider.call",
            json!({ "capability": capability, "id": id, "method": method, "args": args }),
        )?;
        Ok((v["has"] == true).then(|| v["value"].clone()))
    }
    fn provider_start(
        &self,
        capability: &str,
        id: &str,
        handle: u64,
        args: Vec<Value>,
    ) -> Result<Value> {
        self.call(
            "provider.start",
            json!({ "capability": capability, "id": id, "handle": handle, "args": args }),
        )
    }
    fn provider_stop(&self, handle: u64, force: bool) {
        let _ = self.call("provider.stop", json!({ "handle": handle, "force": force }));
    }
    fn data_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }
    fn require(&self, code: &str) -> bool {
        self.call("ctx.require", json!({ "code": code }))
            .map(|v| v == true)
            .unwrap_or(false)
    }
    fn service_call(&self, code: &str, name: &str, args: &[Value]) -> Result<Value> {
        self.call(
            "service.call",
            json!({ "code": code, "name": name, "args": args }),
        )
    }
    fn dir(&self) -> PathBuf {
        self.dir.clone()
    }
    fn mcp_bridge(&self) -> Result<Value> {
        self.call("mcp.bridge", json!({}))
    }
    fn vault_state(&self) -> Result<String> {
        self.call("vault.state", json!({}))
            .map(|v| v.as_str().unwrap_or("none").to_string())
    }
    fn vault_encrypt(&self, plaintext: &str) -> Result<Value> {
        self.call("vault.encrypt", json!({ "plaintext": plaintext }))
    }
    fn vault_decrypt(&self, bx: &Value) -> Result<String> {
        self.call("vault.decrypt", json!({ "box": bx }))
            .map(|v| v.as_str().unwrap_or("").to_string())
    }
    fn vault_is_record(&self, v: &Value) -> bool {
        self.call("vault.isRecord", json!({ "value": v }))
            .map(|v| v == true)
            .unwrap_or(false)
    }
    fn vault_open_foreign(&self, record: &Value, password: Option<&Value>) -> Result<Option<u64>> {
        self.call(
            "vault.openForeign",
            json!({ "record": record, "password": password }),
        )
        .map(|v| v.as_u64())
    }
    fn vault_foreign_decrypt(&self, handle: u64, bx: &Value) -> Result<String> {
        self.call(
            "vault.foreignDecrypt",
            json!({ "handle": handle, "box": bx }),
        )
        .map(|v| v.as_str().unwrap_or("").to_string())
    }
    fn provider_invoke(&self, capability: &str, id: &str, request: Value) -> Result<Value> {
        self.call(
            "provider.invoke",
            json!({ "capability": capability, "id": id, "request": request }),
        )
    }
    fn provider_handle(&self, capability: &str, id: &str, op: &str, handle: u64) -> Result<Value> {
        self.call(
            "provider.handle",
            json!({ "capability": capability, "id": id, "op": op, "handle": handle }),
        )
    }
}

/// Stream SSE aperto dal core (`ext.stream`)
struct RemoteSse {
    rpc: Arc<Rpc>,
    sid: u64,
    closed: Arc<AtomicBool>,
    notify: bool,
}

impl RemoteSse {
    fn send_line(&self, params: Value) -> bool {
        if self.closed() {
            return false;
        }
        // Con un core che le accetta, le righe partono come notifiche: chi scrive (per esempio il
        // terminale, a ogni pezzo di output e per ogni pagina collegata) non aspetta il giro fino
        // al core. Che il client se ne sia andato lo dice il core con "stream.closed".
        if self.notify {
            self.rpc.notify("sse.send", params);
            return !self.rpc.is_closed();
        }
        let ok = self
            .rpc
            .call("sse.send", params)
            .map(|v| v == true)
            .unwrap_or(false);
        if !ok {
            self.closed.store(true, Ordering::SeqCst);
        }
        ok
    }
}

impl Sse for RemoteSse {
    fn send(&self, kind: &str, data: Value) -> bool {
        self.send_line(json!({ "sid": self.sid, "type": kind, "data": data }))
    }
    fn send_id(&self, kind: &str, data: Value, id: &str) -> bool {
        self.send_line(json!({ "sid": self.sid, "type": kind, "data": data, "id": id }))
    }
    fn comment(&self, text: &str) -> bool {
        self.send_line(json!({ "sid": self.sid, "comment": text }))
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.rpc.is_closed()
    }
    fn end(&self) {
        let _ = self.rpc.call("sse.end", json!({ "sid": self.sid }));
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// Corpo di un download aperto dal core (`ext.download`)
struct RemoteBody {
    rpc: Arc<Rpc>,
    sid: u64,
    closed: Arc<AtomicBool>,
}

impl Body for RemoteBody {
    fn head(&self, status: u16, headers: Vec<(String, String)>) {
        let _ = self.rpc.call(
            "body.head",
            json!({ "sid": self.sid, "status": status, "headers": headers }),
        );
    }
    fn write(&self, chunk: &[u8]) -> bool {
        if self.closed() {
            return false;
        }
        let ok = self
            .rpc
            .call(
                "body.write",
                json!({ "sid": self.sid, "data": wire::base64(chunk) }),
            )
            .map(|v| v == true)
            .unwrap_or(false);
        if !ok {
            self.closed.store(true, Ordering::SeqCst);
        }
        ok
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.rpc.is_closed()
    }
}
