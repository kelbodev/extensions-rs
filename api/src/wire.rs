//! Il canale fra Kelbo e un'estensione che gira come processo a parte (M7): JSON-RPC 2.0 su una
//! connessione TCP locale, un messaggio per riga, richieste in tutte e due le direzioni, e la forma
//! JSON dei tipi di questo crate. Lo usano tutti e due i lati: il core (`src/process.rs`) e
//! `kelbo-ext-process`, così il formato è uno solo.
use crate::{Error, Project, Provider, ProviderEvent, Request};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};

/// Versione del protocollo: il core rifiuta un eseguibile che ne parla un'altra
pub const PROTOCOL: u32 = 1;

/// Codice JSON-RPC degli errori dell'estensione (il dettaglio è in `data`)
const EXT_ERROR: i64 = -32000;

/// Un messaggio in arrivo che non è una risposta
pub enum Incoming {
    /// Va risposto con `Rpc::reply` (gestito su un thread suo, dopo le notifiche arrivate prima)
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// In ordine, su un thread unico per connessione
    Notification { method: String, params: Value },
}

type Handler = Arc<dyn Fn(&Arc<Rpc>, Incoming) + Send + Sync>;
type Pending = HashMap<u64, mpsc::Sender<std::result::Result<Value, Value>>>;

/// Un capo della connessione
pub struct Rpc {
    writer: Mutex<TcpStream>,
    pending: Mutex<Pending>,
    next: AtomicU64,
    closed: AtomicBool,
}

impl Rpc {
    /// Avvia la lettura della connessione: le richieste vanno a `handler` ciascuna su un thread
    /// suo (una può richiamare l'altro capo e aspettare), le notifiche in ordine su un thread
    /// dedicato. Una richiesta parte quando sono state gestite le notifiche arrivate prima di lei:
    /// `sse.end` dopo l'ultimo `sse.send` mandato come notifica, che altrimenti poteva perdersi.
    /// `on_close` quando la connessione finisce.
    pub fn start(
        stream: TcpStream,
        handler: Handler,
        on_close: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<Arc<Rpc>> {
        let _ = stream.set_nodelay(true);
        let reader = stream.try_clone()?;
        let rpc = Arc::new(Rpc {
            writer: Mutex::new(stream),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });
        let (ntx, nrx) = mpsc::channel::<(String, Value)>();
        // notifiche gestite (u64::MAX quando il thread delle notifiche è finito)
        let handled = Arc::new((Mutex::new(0u64), Condvar::new()));
        {
            let rpc = rpc.clone();
            let handler = handler.clone();
            let handled = handled.clone();
            std::thread::Builder::new()
                .name("kelbo-rpc-notify".into())
                .spawn(move || {
                    let bump = |n: Option<u64>| {
                        let (m, cv) = &*handled;
                        let mut done = m.lock().expect("rpc");
                        *done = n.unwrap_or(*done + 1);
                        cv.notify_all();
                    };
                    for (method, params) in nrx {
                        handler(&rpc, Incoming::Notification { method, params });
                        bump(None);
                    }
                    bump(Some(u64::MAX));
                })?;
        }
        let me = rpc.clone();
        std::thread::Builder::new()
            .name("kelbo-rpc-read".into())
            .spawn(move || {
                let mut lines = BufReader::new(reader);
                let mut line = String::new();
                let mut received = 0u64; // notifiche lette finora
                loop {
                    line.clear();
                    match lines.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim_end()) else {
                        continue;
                    };
                    let method = msg.get("method").and_then(Value::as_str);
                    match (method, msg.get("id")) {
                        (Some(m), Some(id)) if !id.is_null() => {
                            let (rpc, handler, id) = (me.clone(), handler.clone(), id.clone());
                            let (m, params) = (m.to_string(), msg["params"].clone());
                            let (handled, before) = (handled.clone(), received);
                            let _ = std::thread::Builder::new()
                                .name("kelbo-rpc-call".into())
                                .spawn(move || {
                                    let (lock, cv) = &*handled;
                                    let done = lock.lock().expect("rpc");
                                    drop(cv.wait_while(done, |d| *d < before).expect("rpc"));
                                    handler(
                                        &rpc,
                                        Incoming::Request {
                                            id,
                                            method: m,
                                            params,
                                        },
                                    )
                                });
                        }
                        (Some(m), _) => {
                            received += 1;
                            let _ = ntx.send((m.to_string(), msg["params"].clone()));
                        }
                        (None, Some(id)) => {
                            let Some(id) = id.as_u64() else { continue };
                            let tx = me.pending.lock().expect("rpc").remove(&id);
                            if let Some(tx) = tx {
                                let out = match msg.get("error") {
                                    Some(e) if !e.is_null() => Err(e.clone()),
                                    _ => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                                };
                                let _ = tx.send(out);
                            }
                        }
                        _ => {}
                    }
                }
                me.close();
                on_close();
            })?;
        Ok(rpc)
    }

    fn write(&self, msg: &Value) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let mut line = msg.to_string();
        line.push('\n');
        let mut w = self.writer.lock().expect("rpc");
        if w.write_all(line.as_bytes())
            .and_then(|_| w.flush())
            .is_err()
        {
            drop(w);
            self.close();
            return false;
        }
        true
    }

    /// La connessione è finita (o chiusa da questo lato)
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Chiude la connessione: le chiamate in attesa falliscono
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(w) = self.writer.lock() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
        self.pending.lock().expect("rpc").clear();
    }

    /// Richiesta all'altro capo, aspettando la risposta: `Err` con l'oggetto `error` di JSON-RPC
    /// (o `{ code: -32001 }` se la connessione è finita)
    pub fn call(&self, method: &str, params: Value) -> std::result::Result<Value, Value> {
        self.call_timeout(method, params, None)
    }

    /// `call` con un'attesa massima (`{ code: -32002 }` allo scadere)
    pub fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Option<std::time::Duration>,
    ) -> std::result::Result<Value, Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().expect("rpc").insert(id, tx);
        let gone = || json!({ "code": -32001, "message": "connessione chiusa" });
        if !self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.pending.lock().expect("rpc").remove(&id);
            return Err(gone());
        }
        match timeout {
            None => rx.recv().unwrap_or_else(|_| Err(gone())),
            Some(t) => match rx.recv_timeout(t) {
                Ok(out) => out,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.pending.lock().expect("rpc").remove(&id);
                    Err(json!({ "code": -32002, "message": "nessuna risposta" }))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(gone()),
            },
        }
    }

    /// Come `call`, con l'errore dell'altro capo come `Error` di questo crate
    pub fn call_ext(&self, method: &str, params: Value) -> crate::Result<Value> {
        self.call(method, params).map_err(|e| error_from_rpc(&e))
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Risposta a una richiesta: un `Error` viaggia intero in `data`
    pub fn reply(&self, id: Value, out: crate::Result<Value>) {
        let msg = match out {
            Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": error_to_rpc(&e) }),
        };
        self.write(&msg);
    }
}

/// `Error` → oggetto `error` di JSON-RPC
pub fn error_to_rpc(e: &Error) -> Value {
    json!({ "code": EXT_ERROR, "message": e.name, "data": error_to_json(e) })
}

/// Oggetto `error` di JSON-RPC → `Error` (uno senza `data` è un errore interno col messaggio)
pub fn error_from_rpc(e: &Value) -> Error {
    match e.get("data") {
        Some(d) if d.is_object() => error_from_json(d),
        _ => Error::internal(
            e.get("message")
                .and_then(Value::as_str)
                .unwrap_or("errore del canale"),
        ),
    }
}

pub fn error_to_json(e: &Error) -> Value {
    json!({
        "status": e.status, "name": e.name, "params": e.params, "internal": e.internal,
        "body": e.body, "extra": e.extra, "raw": e.raw,
    })
}

pub fn error_from_json(v: &Value) -> Error {
    let obj = |k: &str| v.get(k).and_then(Value::as_object).cloned();
    Error {
        status: v.get("status").and_then(Value::as_u64).unwrap_or(500) as u16,
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("internal")
            .to_string(),
        params: obj("params").unwrap_or_default(),
        internal: v.get("internal") == Some(&Value::Bool(true)),
        body: obj("body"),
        extra: obj("extra").unwrap_or_default(),
        raw: v.get("raw") == Some(&Value::Bool(true)),
    }
}

fn string_map(m: &HashMap<String, String>) -> Value {
    // in ordine, così il messaggio è lo stesso a ogni volta
    let mut keys: Vec<&String> = m.keys().collect();
    keys.sort();
    Value::Object(
        keys.into_iter()
            .map(|k| (k.clone(), Value::String(m[k].clone())))
            .collect(),
    )
}

fn string_map_from(v: Option<&Value>) -> HashMap<String, String> {
    v.and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

pub fn request_to_json(r: &Request) -> Value {
    json!({
        "params": string_map(&r.params), "query": string_map(&r.query),
        "body": r.body, "headers": string_map(&r.headers),
    })
}

pub fn request_from_json(v: &Value) -> Request {
    Request {
        params: string_map_from(v.get("params")),
        query: string_map_from(v.get("query")),
        body: v.get("body").cloned().unwrap_or_else(|| json!({})),
        headers: string_map_from(v.get("headers")),
    }
}

/// Un progetto viaggia com'è in `config.json`; da lì si ricavano i campi
pub fn project_from_json(v: &Value) -> Option<Project> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    Some(Project {
        id: s("id")?,
        label: s("label").unwrap_or_default(),
        path: s("path")?.into(),
        folder: s("folder").filter(|f| !f.is_empty()),
        raw: v.clone(),
    })
}

pub fn provider_to_json(p: &Provider) -> Value {
    json!({ "id": p.id, "title": p.title, "extension": p.extension, "native": p.native })
}

pub fn provider_from_json(v: &Value) -> Provider {
    Provider {
        id: v.get("id").and_then(Value::as_str).unwrap_or("").into(),
        title: v.get("title").cloned().unwrap_or(Value::Null),
        extension: v
            .get("extension")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        native: v.get("native") == Some(&Value::Bool(true)),
    }
}

pub fn provider_event_to_json(e: &ProviderEvent) -> Value {
    match e {
        ProviderEvent::Output(s) => json!({ "kind": "output", "data": s }),
        ProviderEvent::Ready => json!({ "kind": "ready" }),
        ProviderEvent::Exit(c) => json!({ "kind": "exit", "data": c }),
    }
}

pub fn provider_event_from_json(v: &Value) -> Option<ProviderEvent> {
    match v.get("kind").and_then(Value::as_str)? {
        "output" => Some(ProviderEvent::Output(
            v.get("data").and_then(Value::as_str).unwrap_or("").into(),
        )),
        "ready" => Some(ProviderEvent::Ready),
        "exit" => Some(ProviderEvent::Exit(
            v.get("data").cloned().filter(|d| !d.is_null()),
        )),
        _ => None,
    }
}

/// `Map` da un `Value` (vuota se non è un oggetto)
pub fn map(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// Byte in base64 (per i pezzi di un download)
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let b = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for c in b.chunks(4) {
        let mut n = 0u32;
        for (i, x) in c.iter().enumerate() {
            n |= val(*x)? << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if c.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if c.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_andata_e_ritorno() {
        for s in ["", "a", "ab", "abc", "abcd", "\u{0}\u{ff}x"] {
            let enc = base64(s.as_bytes());
            assert_eq!(base64_decode(&enc).unwrap(), s.as_bytes(), "{enc}");
        }
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
    }

    #[test]
    fn errori_andata_e_ritorno() {
        let e = Error::new(404, "not_found", json!({ "id": "x" })).with_extra(json!({ "a": 1 }));
        assert_eq!(error_from_rpc(&error_to_rpc(&e)), e);
        let r = Error::reply(428, json!({ "needsConfirmation": true }));
        assert_eq!(error_from_json(&error_to_json(&r)), r);
        assert!(error_from_rpc(&json!({ "code": -1, "message": "boh" })).internal);
    }

    #[test]
    fn chiamate_nei_due_sensi() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let a = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (b, _) = l.accept().unwrap();
        let (ntx, nrx) = mpsc::channel();
        let ntx = Mutex::new(ntx);
        // B risponde a "somma" chiamando A per sapere il secondo addendo
        let rb = Rpc::start(
            b,
            Arc::new(move |rpc, m| match m {
                Incoming::Request { id, method, params } => {
                    let out = match method.as_str() {
                        "somma" => rpc
                            .call_ext("secondo", json!({}))
                            .map(|v| json!(params["a"].as_i64().unwrap() + v.as_i64().unwrap())),
                        _ => Err(Error::new(404, "metodo", json!({ "m": method }))),
                    };
                    rpc.reply(id, out);
                }
                Incoming::Notification { method, .. } => {
                    let _ = ntx.lock().unwrap().send(method);
                }
            }),
            Box::new(|| {}),
        )
        .unwrap();
        let ra = Rpc::start(
            a,
            Arc::new(|rpc, m| {
                if let Incoming::Request { id, .. } = m {
                    rpc.reply(id, Ok(json!(40)));
                }
            }),
            Box::new(|| {}),
        )
        .unwrap();
        assert_eq!(ra.call_ext("somma", json!({ "a": 2 })).unwrap(), json!(42));
        let e = ra.call_ext("altro", json!({})).unwrap_err();
        assert_eq!((e.status, e.name.as_str()), (404, "metodo"));
        for i in 0..5 {
            ra.notify(&format!("n{i}"), json!({}));
        }
        let got: Vec<String> = (0..5).map(|_| nrx.recv().unwrap()).collect();
        assert_eq!(got, ["n0", "n1", "n2", "n3", "n4"]);
        rb.close();
        assert!(ra.call("somma", json!({ "a": 1 })).is_err());
    }

    // le notifiche arrivate prima di una richiesta sono gestite prima di lei (l'ultimo
    // "sse.send" mandato come notifica prima di "sse.end")
    #[test]
    fn richiesta_dopo_le_notifiche_precedenti() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let a = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (b, _) = l.accept().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let _rb = Rpc::start(
            b,
            Arc::new(move |rpc, m| match m {
                Incoming::Notification { method, .. } => {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    log.lock().unwrap().push(method);
                }
                Incoming::Request { id, method, .. } => {
                    log.lock().unwrap().push(method);
                    rpc.reply(id, Ok(Value::Null));
                }
            }),
            Box::new(|| {}),
        )
        .unwrap();
        let ra = Rpc::start(a, Arc::new(|_, _| {}), Box::new(|| {})).unwrap();
        for round in 0..3 {
            ra.notify("send1", json!({}));
            ra.notify("send2", json!({}));
            ra.call_ext("end", json!({})).unwrap();
            let got = seen.lock().unwrap().clone();
            assert_eq!(got[round * 3..], ["send1", "send2", "end"], "giro {round}");
        }
    }
}
