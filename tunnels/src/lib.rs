//! Estensione `tunnels`: port forwarding -L con ssh o autossh, oppure con un "trasporto" offerto
//! da un'altra estensione (capacità tunnel-transport, es. kubectl port-forward); riconnessione
//! con backoff uguale per tutti; gruppi e server nelle sezioni "groups" e "servers" di
//! config.json. Riscrittura in Rust di `server.js` (Kelbo 2): stesse rotte, risposte, errori,
//! log ed eventi.

#![allow(clippy::result_large_err)]

pub mod config;
use kelbo_ext::process;

/// La porta locale accetta connessioni? (tunnel pronto)
fn port_open(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).is_ok()
}

use config::{is_params, normalize_server};
use kelbo_ext::validate::is_port;
use kelbo_ext::{
    Ctx, Error, Extension, Map, Provider, ProviderEvent, Request, Result, Section, Service, Value,
    js, json,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const RECONNECT_INITIAL_DELAY: f64 = 5000.0; // 5s primo tentativo
const RECONNECT_MAX_DELAY: f64 = 60000.0; // max 60s tra un tentativo e l'altro
const RECONNECT_BACKOFF: f64 = 1.5; // moltiplicatore backoff
const CAPABILITY: &str = "tunnel-transport";

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    let inner = Arc::new_cyclic(|me| Inner {
        me: me.clone(),
        ctx,
        st: Mutex::new(State::default()),
        next: AtomicU64::new(1),
        tunnels_pending: AtomicBool::new(false),
        logs_pending: Mutex::new(HashSet::new()),
    });
    Box::new(Tunnels(inner))
}

struct Tunnels(Arc<Inner>);

/// Come si ferma il processo di un tunnel
enum Handle {
    Ssh(process::Proc),
    /// processo di un provider: l'handle scelto per `provider_start`
    Provider(u64),
}

struct Tunnel {
    server_key: Value,
    label: Value,
    port: Value,
    remote: Option<Value>,
    alias: Option<Value>,
    kind: Option<Value>,
    /// `srv.transport || null`
    transport: Value,
    transport_from: Value,
    params: Value,
    ssh_args: Option<Vec<String>>,
    /// None: `undefined` (processo non avviato)
    pid: Option<Value>,
    handle: Option<Handle>,
    started_at: String,
    logs: Arc<Mutex<Vec<Value>>>,
    stopping: bool,
    reconnect_delay: f64,
    /// il timer di riconnessione in corso (il suo numero)
    reconnect_timer: Option<u64>,
    /// avvio in corso: i suoi eventi contano finché il processo non esce (`current` in server.js)
    launch: u64,
    current: bool,
}

/// Processo di un provider: a quale avvio appartiene; gli eventi arrivati prima che
/// `provider_start` torni aspettano in coda
struct ProviderRun {
    id: String,
    launch: u64,
    started: bool,
    queued: Vec<ProviderEvent>,
}

#[derive(Default)]
struct State {
    active: Vec<(String, Tunnel)>,
    /// serverKey → { code, params, at }: perché un tunnel si è fermato da solo
    last_errors: Vec<(String, Value)>,
    runs: HashMap<u64, ProviderRun>,
}

impl State {
    fn get(&self, id: &str) -> Option<&Tunnel> {
        self.active.iter().find(|(k, _)| k == id).map(|(_, t)| t)
    }
    fn get_mut(&mut self, id: &str) -> Option<&mut Tunnel> {
        self.active
            .iter_mut()
            .find(|(k, _)| k == id)
            .map(|(_, t)| t)
    }
    fn remove(&mut self, id: &str) -> Option<Tunnel> {
        let i = self.active.iter().position(|(k, _)| k == id)?;
        Some(self.active.remove(i).1)
    }
}

struct Inner {
    me: Weak<Inner>,
    ctx: Arc<dyn Ctx>,
    st: Mutex<State>,
    next: AtomicU64,
    tunnels_pending: AtomicBool,
    logs_pending: Mutex<HashSet<String>>,
}

fn params(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn opt_insert(m: &mut Map<String, Value>, k: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v.clone());
    }
}

/// `String(x || '?')`
fn or_question(v: &Value) -> Value {
    if js::truthy(Some(v)) {
        v.clone()
    } else {
        json!("?")
    }
}

fn title_of(p: &Provider) -> String {
    match &p.title {
        Value::String(s) => s.clone(),
        t => [t.get("it"), t.get("en")]
            .into_iter()
            .flatten()
            .find(|x| js::truthy(Some(x)))
            .map(|x| js::string(Some(x)))
            .unwrap_or_else(|| p.id.clone()),
    }
}

impl Inner {
    fn arc(&self) -> Arc<Inner> {
        self.me.upgrade().expect("estensione attiva")
    }

    // ---- avvisi alle pagine, raggruppati come i timer di server.js ----

    /// "tunnels": un tunnel si apre, si chiude, cade o torna su
    fn changed(&self) {
        if self.tunnels_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.arc();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            me.tunnels_pending.store(false, Ordering::SeqCst);
            me.ctx.emit("tunnels", Value::Null);
        });
    }

    /// "logs" { id }: il log di un tunnel ha righe nuove
    fn logged(&self, id: &str) {
        if !self
            .logs_pending
            .lock()
            .expect("log")
            .insert(id.to_string())
        {
            return;
        }
        let (me, id) = (self.arc(), id.to_string());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            me.logs_pending.lock().expect("log").remove(&id);
            me.ctx.emit("logs", json!({ "id": id }));
        });
    }

    fn set_error(&self, st: &mut State, key: String, v: Value) {
        match st.last_errors.iter_mut().find(|(k, _)| *k == key) {
            Some(e) => e.1 = v,
            None => st.last_errors.push((key, v)),
        }
        self.changed();
    }

    fn delete_error(&self, st: &mut State, key: &Value) {
        let key = js::string(Some(key));
        st.last_errors.retain(|(k, _)| *k != key);
        self.changed();
    }

    // ---- config ----

    fn list(&self, key: &str) -> Vec<Value> {
        match self.ctx.config_get(key) {
            Value::Array(a) => a,
            _ => vec![],
        }
    }

    /// Gruppi e server insieme in un'unica scrittura (i gruppi citano i server: validati insieme)
    fn save(&self, groups: Option<Vec<Value>>, servers: Option<Vec<Value>>) -> Result<()> {
        let mut m = Map::new();
        if let Some(g) = groups {
            m.insert("groups".into(), Value::Array(g));
        }
        if let Some(s) = servers {
            m.insert("servers".into(), Value::Array(s));
        }
        self.ctx.config_update(m)
    }

    fn get_server(&self, key: Option<&Value>) -> Option<Value> {
        self.list("servers")
            .into_iter()
            .find(|s| s.get("key") == key)
    }

    // ---- trasporti ----

    fn transports(&self) -> Vec<Provider> {
        self.ctx.providers(CAPABILITY)
    }

    fn transport_of(list: &[Provider], id: &Value) -> Option<Provider> {
        list.iter()
            .find(|p| Some(p.id.as_str()) == id.as_str())
            .cloned()
    }

    /// Parametri controllati e normalizzati dal provider (errori del provider così come sono)
    fn check_params(&self, p: &Provider, params: &Value) -> Result<Value> {
        if !is_params(Some(params)) {
            return Err(Error::new(400, "params_invalid", json!({})));
        }
        let out = self
            .ctx
            .provider_call(CAPABILITY, &p.id, "validate", vec![params.clone()])?
            .unwrap_or_else(|| params.clone());
        if !is_params(Some(&out)) {
            return Err(Error::new(400, "params_invalid", json!({})));
        }
        Ok(out)
    }

    /// Testo breve dei parametri per le schede (es. "svc/api:80 · prod/backend")
    fn describe(&self, list: &[Provider], srv: &Value) -> Value {
        if !js::truthy(srv.get("transport")) {
            return Value::Null;
        }
        let Some(p) = Self::transport_of(list, &srv["transport"]) else {
            return Value::Null;
        };
        let args = vec![if srv["params"].is_object() {
            srv["params"].clone()
        } else {
            json!({})
        }];
        match self.ctx.provider_call(CAPABILITY, &p.id, "describe", args) {
            Ok(Some(v)) => json!(js::string_or_empty(Some(&v))),
            _ => Value::Null,
        }
    }

    // ---- tunnel ----

    fn public_tunnel(id: &str, t: &Tunnel) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("serverKey".into(), t.server_key.clone());
        m.insert("label".into(), t.label.clone());
        m.insert("port".into(), t.port.clone());
        opt_insert(&mut m, "remote", t.remote.as_ref());
        opt_insert(&mut m, "alias", t.alias.as_ref());
        opt_insert(&mut m, "type", t.kind.as_ref());
        m.insert("transport".into(), t.transport.clone());
        opt_insert(&mut m, "pid", t.pid.as_ref());
        m.insert("startedAt".into(), json!(t.started_at));
        m.insert("reconnecting".into(), json!(t.reconnect_timer.is_some()));
        Value::Object(m)
    }

    /// Una riga nel log del tunnel; i messaggi di Kelbo hanno anche code/params (il frontend li
    /// traduce, text resta nella lingua sorgente)
    fn log(&self, id: &str, logs: &Mutex<Vec<Value>>, text: String, sys: Option<(&str, &Value)>) {
        let mut entry = Map::new();
        entry.insert("ts".into(), json!(kelbo_ext::now_ms()));
        entry.insert("text".into(), json!(text));
        if let Some((name, p)) = sys {
            entry.insert("code".into(), json!(format!("{}.{name}", self.ctx.code())));
            entry.insert("params".into(), p.clone());
        }
        let mut l = logs.lock().expect("log");
        l.push(Value::Object(entry));
        let n = l.len();
        if n > 200 {
            l.drain(..n - 200);
        }
        drop(l);
        self.logged(id);
    }

    fn sys_log(&self, id: &str, logs: &Mutex<Vec<Value>>, name: &str, p: Value) {
        let text = self.ctx.text(name, &params(p.clone()));
        self.log(id, logs, text, Some((name, &p)));
    }

    /// Il processo di un avvio è uscito: nuovo tentativo con backoff, finché il tunnel non viene
    /// fermato
    fn on_exit(&self, id: &str, launch: u64, code: Option<Value>) {
        let mut st = self.st.lock().expect("tunnel");
        let Some(t) = st.get_mut(id).filter(|t| t.launch == launch && t.current) else {
            return;
        };
        t.current = false;
        if t.stopping {
            st.remove(id);
            drop(st);
            self.changed();
            return;
        }
        let delay = t.reconnect_delay.min(RECONNECT_MAX_DELAY);
        let logs = t.logs.clone();
        t.reconnect_delay = (delay * RECONNECT_BACKOFF).round();
        let timer = self.next.fetch_add(1, Ordering::SeqCst);
        t.reconnect_timer = Some(timer);
        drop(st);
        self.sys_log(
            id,
            &logs,
            "log_closed",
            json!({ "code": code.unwrap_or(json!("?")), "seconds": js::num((delay / 1000.0).round()) }),
        );
        let (me, id) = (self.arc(), id.to_string());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay as u64));
            {
                let mut st = me.st.lock().expect("tunnel");
                let Some(cur) = st.get_mut(&id) else { return };
                if cur.stopping || cur.reconnect_timer != Some(timer) {
                    return;
                }
                cur.reconnect_timer = None;
            }
            me.launch(&id);
            me.changed();
        });
        self.changed(); // in riconnessione
    }

    /// Avvia (o riavvia) il processo del tunnel: ssh/autossh oppure start() del trasporto; output
    /// nei log, uscita → nuovo tentativo con backoff
    fn launch(&self, id: &str) {
        let (launch, transport, transport_from, prm, port, logs, ssh_args, alias, remote) = {
            let mut st = self.st.lock().expect("tunnel");
            let Some(t) = st.get_mut(id).filter(|t| !t.stopping) else {
                return;
            };
            t.launch = self.next.fetch_add(1, Ordering::SeqCst);
            t.current = true;
            (
                t.launch,
                t.transport.clone(),
                t.transport_from.clone(),
                t.params.clone(),
                t.port.clone(),
                t.logs.clone(),
                t.ssh_args.clone(),
                t.alias.clone(),
                t.remote.clone(),
            )
        };

        if js::truthy(Some(&transport)) {
            // il trasporto può sparire (estensione spenta o rimossa): il tunnel si ferma
            let Some(p) = Self::transport_of(&self.transports(), &transport) else {
                let mut st = self.st.lock().expect("tunnel");
                let p =
                    json!({ "transport": transport, "extension": or_question(&transport_from) });
                let key = st
                    .get(id)
                    .map(|t| js::string(Some(&t.server_key)))
                    .unwrap_or_default();
                self.set_error(
                    &mut st,
                    key,
                    json!({ "code": format!("{}.transport_missing", self.ctx.code()), "params": p, "at": kelbo_ext::iso_now() }),
                );
                st.remove(id);
                drop(st);
                self.changed();
                return;
            };
            let handle = self.next.fetch_add(1, Ordering::SeqCst);
            self.st.lock().expect("tunnel").runs.insert(
                handle,
                ProviderRun {
                    id: id.to_string(),
                    launch,
                    started: false,
                    queued: vec![],
                },
            );
            let args = vec![if prm.is_object() { prm } else { json!({}) }, port.clone()];
            match self.ctx.provider_start(CAPABILITY, &p.id, handle, args) {
                Ok(pid) => {
                    let queued = {
                        let mut st = self.st.lock().expect("tunnel");
                        if let Some(t) = st.get_mut(id).filter(|t| t.launch == launch) {
                            t.handle = Some(Handle::Provider(handle));
                            t.pid = Some(pid.clone());
                        }
                        match st.runs.get_mut(&handle) {
                            Some(r) => {
                                r.started = true;
                                std::mem::take(&mut r.queued)
                            }
                            None => vec![],
                        }
                    };
                    let shown = if pid.is_null() { json!("—") } else { pid };
                    self.sys_log(
                        id,
                        &logs,
                        "log_starting",
                        json!({ "transport": title_of(&p), "port": port, "pid": shown }),
                    );
                    for ev in queued {
                        self.apply_event(handle, ev);
                    }
                }
                Err(e) => {
                    self.st.lock().expect("tunnel").runs.remove(&handle);
                    let error = e.foreign_message().unwrap_or_else(|| self.ctx.message(&e));
                    self.sys_log(id, &logs, "log_spawn_error", json!({ "error": error }));
                    self.on_exit(id, launch, None);
                }
            }
            return;
        }

        let args = ssh_args.unwrap_or_default();
        let auto = kelbo_ext::has_command("autossh"); // ricontrollato a ogni avvio
        let command = if auto { "autossh" } else { "ssh" };
        let mut full: Vec<String> = vec![];
        if auto {
            full.extend(["-M".into(), "0".into()]);
        }
        full.extend(args);
        let (me, out_id) = (self.arc(), id.to_string());
        let out_logs = logs.clone();
        let (me2, exit_id) = (self.arc(), id.to_string());
        let spawned = process::spawn(
            command,
            &full,
            move |text| me.log(&out_id, &out_logs, text, None),
            move |code| me2.on_exit(&exit_id, launch, code),
        );
        let pid = spawned.as_ref().ok().map(|p| json!(p.pid()));
        {
            let mut st = self.st.lock().expect("tunnel");
            if let Some(t) = st.get_mut(id).filter(|t| t.launch == launch) {
                t.pid = pid.clone();
                if let Ok(p) = &spawned {
                    t.handle = Some(Handle::Ssh(p.clone()));
                }
            }
        }
        let mut p = Map::new();
        opt_insert(&mut p, "alias", alias.as_ref());
        p.insert("port".into(), port);
        opt_insert(&mut p, "remote", remote.as_ref());
        p.insert("command".into(), json!(command));
        opt_insert(&mut p, "pid", pid.as_ref());
        self.sys_log(id, &logs, "log_connecting", Value::Object(p));
        if let Err(err) = spawned {
            // come Node: "error" e poi "close" con il codice dell'errore
            self.sys_log(
                id,
                &logs,
                "log_spawn_error",
                json!({ "error": format!("spawn {command} {}", err.code) }),
            );
            self.on_exit(id, launch, Some(json!(err.errno)));
        }
    }

    fn apply_event(&self, handle: u64, ev: ProviderEvent) {
        let (id, launch, logs, port) = {
            let mut st = self.st.lock().expect("tunnel");
            let Some(r) = st.runs.get_mut(&handle) else {
                return;
            };
            if !r.started {
                r.queued.push(ev);
                return;
            }
            let (id, launch) = (r.id.clone(), r.launch);
            if matches!(ev, ProviderEvent::Exit(_)) {
                st.runs.remove(&handle);
            }
            let Some(t) = st.get(&id) else {
                drop(st);
                if let ProviderEvent::Exit(code) = ev {
                    self.on_exit(&id, launch, code);
                }
                return;
            };
            (id, launch, t.logs.clone(), t.port.clone())
        };
        let current = || {
            self.st
                .lock()
                .expect("tunnel")
                .get(&id)
                .is_some_and(|t| t.launch == launch && t.current)
        };
        match ev {
            ProviderEvent::Output(text) => {
                if current() {
                    self.log(&id, &logs, text, None);
                }
            }
            ProviderEvent::Ready => {
                if current() {
                    self.sys_log(&id, &logs, "log_ready", json!({ "port": port }));
                }
            }
            ProviderEvent::Exit(code) => self.on_exit(&id, launch, code),
        }
    }

    /// Ferma un tunnel (già tolto dall'elenco o no): processo di ssh subito, quello di un
    /// provider dopo (node-host si chiama senza tenere lo stato)
    fn stop(&self, t: &mut Tunnel, force: bool) -> Option<u64> {
        t.stopping = true;
        t.reconnect_timer = None;
        match &t.handle {
            Some(Handle::Ssh(p)) => {
                p.kill(force);
                None
            }
            Some(Handle::Provider(h)) => Some(*h),
            None => None,
        }
    }

    fn stop_providers(&self, handles: Vec<u64>, force: bool) {
        for h in handles {
            self.ctx.provider_stop(h, force);
        }
    }

    fn stop_all(&self) {
        let handles: Vec<u64> = {
            let mut st = self.st.lock().expect("tunnel");
            let mut all = std::mem::take(&mut st.active);
            all.iter_mut()
                .filter_map(|(_, t)| self.stop(t, false))
                .collect()
        };
        self.changed();
        self.stop_providers(handles, false);
    }

    /// Chiude i tunnel attivi di un server (prima di eliminarlo)
    fn stop_tunnels_of(&self, key: &Value) {
        let handles: Vec<u64> = {
            let mut st = self.st.lock().expect("tunnel");
            let ids: Vec<String> = st
                .active
                .iter()
                .filter(|(_, t)| t.server_key == *key)
                .map(|(id, _)| id.clone())
                .collect();
            let mut hs = vec![];
            for id in ids {
                if let Some(mut t) = st.remove(&id) {
                    hs.extend(self.stop(&mut t, false));
                    self.changed();
                }
            }
            hs
        };
        self.stop_providers(handles, false);
    }

    /// Avvia il tunnel di un server (porta locale del server o customPort)
    fn open(
        &self,
        server_key: Option<&Value>,
        custom_port: Option<&Value>,
    ) -> Result<(String, Option<Value>, Value, Value)> {
        let Some(srv) = self.get_server(server_key) else {
            return Err(Error::new(
                400,
                "server_not_found",
                json!({ "key": js::string_or_undefined(server_key) }),
            ));
        };
        let local_port = match custom_port {
            None | Some(Value::Null) => srv.get("port").cloned().unwrap_or(Value::Null),
            Some(Value::String(s)) if s.is_empty() => {
                srv.get("port").cloned().unwrap_or(Value::Null)
            }
            other => js::num(js::number(other).unwrap_or(f64::NAN)),
        };
        if !is_port(&local_port) {
            return Err(Error::new(400, "port_invalid", json!({})));
        }
        let in_use = |st: &State| {
            st.active
                .iter()
                .find(|(_, t)| t.port == local_port && !t.stopping)
                .map(|(_, t)| {
                    Error::new(
                        409,
                        "port_in_use",
                        json!({ "port": local_port, "label": t.label }),
                    )
                })
        };
        if let Some(e) = in_use(&self.st.lock().expect("tunnel")) {
            return Err(e);
        }
        if js::truthy(srv.get("transport"))
            && Self::transport_of(&self.transports(), &srv["transport"]).is_none()
        {
            return Err(Error::new(
                409,
                "transport_missing",
                json!({ "transport": srv["transport"], "extension": or_question(&srv["transportFrom"]) }),
            ));
        }
        let id = kelbo_ext::random_uuid();
        {
            let mut st = self.st.lock().expect("tunnel");
            if let Some(e) = in_use(&st) {
                return Err(e);
            }
            let key = srv.get("key").cloned().unwrap_or(Value::Null);
            self.delete_error(&mut st, &key);
            let truthy_or_null = |k: &str| {
                srv.get(k)
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            let transport = truthy_or_null("transport");
            let ssh_args = (!js::truthy(Some(&transport))).then(|| {
                vec![
                    "-o".into(),
                    "ServerAliveInterval=15".into(),
                    "-o".into(),
                    "ServerAliveCountMax=3".into(),
                    "-o".into(),
                    "ExitOnForwardFailure=yes".into(),
                    "-o".into(),
                    "TCPKeepAlive=yes".into(),
                    "-L".into(),
                    format!(
                        "127.0.0.1:{}:{}",
                        js::string(Some(&local_port)),
                        js::string_or_undefined(srv.get("remote"))
                    ),
                    "-N".into(),
                    js::string_or_undefined(srv.get("alias")),
                ]
            });
            st.active.push((
                id.clone(),
                Tunnel {
                    server_key: key,
                    label: srv.get("label").cloned().unwrap_or(Value::Null),
                    port: local_port.clone(),
                    remote: srv.get("remote").cloned(),
                    alias: srv.get("alias").cloned(),
                    kind: srv.get("type").cloned(),
                    transport,
                    transport_from: truthy_or_null("transportFrom"),
                    params: truthy_or_null("params"),
                    ssh_args,
                    pid: Some(Value::Null),
                    handle: None,
                    started_at: kelbo_ext::iso_now(),
                    logs: Arc::new(Mutex::new(vec![])),
                    stopping: false,
                    reconnect_delay: RECONNECT_INITIAL_DELAY,
                    reconnect_timer: None,
                    launch: 0,
                    current: false,
                },
            ));
        }
        self.changed();
        self.launch(&id);
        let st = self.st.lock().expect("tunnel");
        let (pid, label) = st
            .get(&id)
            .map(|t| (t.pid.clone(), t.label.clone()))
            .unwrap_or((
                Some(Value::Null),
                srv.get("label").cloned().unwrap_or(Value::Null),
            ));
        Ok((id, pid, local_port, label))
    }

    /// Per le altre estensioni: porta locale di un tunnel attivo, avviandolo se serve e
    /// aspettando che risponda (al massimo timeout_ms)
    fn ensure(&self, server_key: Option<&Value>, timeout_ms: f64) -> Result<Value> {
        let found = {
            let st = self.st.lock().expect("tunnel");
            st.active
                .iter()
                .find(|(_, t)| Some(&t.server_key) == server_key && !t.stopping)
                .map(|(id, t)| (id.clone(), t.port.clone(), t.label.clone(), t.logs.clone()))
        };
        let (id, port, label, logs) = match found {
            Some(f) => f,
            None => {
                let (id, _, port, label) = self.open(server_key, None)?;
                let logs = self
                    .st
                    .lock()
                    .expect("tunnel")
                    .get(&id)
                    .map(|t| t.logs.clone())
                    .unwrap_or_default();
                (id, port, label, logs)
            }
        };
        let p = port.as_f64().unwrap_or(0.0) as u16;
        let deadline = kelbo_ext::now_ms() as f64 + timeout_ms;
        while (kelbo_ext::now_ms() as f64) < deadline {
            if port_open(p) {
                return Ok(json!({ "id": id, "port": port, "label": label }));
            }
            let gone = {
                let st = self.st.lock().expect("tunnel");
                st.get(&id).is_none_or(|t| t.reconnect_timer.is_some())
            };
            if gone {
                break; // ssh già uscito: inutile aspettare
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let last = logs
            .lock()
            .expect("log")
            .iter()
            .filter(|l| l.get("code").is_none())
            .map(|l| js::string(l.get("text")).trim().to_string())
            .rfind(|t| !t.is_empty());
        Err(match last {
            Some(log) => Error::new(502, "not_ready_log", json!({ "label": label, "log": log })),
            None => Error::new(502, "not_ready", json!({ "label": label })),
        })
    }

    // ---- rotte ----

    fn state(&self) -> Value {
        let list = self.transports();
        // server con la descrizione del trasporto e, se manca l'estensione, unavailable
        let srv_list: Vec<Value> = self
            .list("servers")
            .into_iter()
            .map(|s| {
                if !js::truthy(s.get("transport")) {
                    return s;
                }
                let mut m = params(s.clone());
                m.insert("description".into(), self.describe(&list, &s));
                m.insert(
                    "unavailable".into(),
                    json!(Self::transport_of(&list, &s["transport"]).is_none()),
                );
                Value::Object(m)
            })
            .collect();
        let by_key = |k: &Value| srv_list.iter().rfind(|s| s.get("key") == Some(k)).cloned();
        let groups: Vec<Value> = self
            .list("groups")
            .into_iter()
            .map(|g| {
                let mut m = params(g.clone());
                let servers: Vec<Value> = g["servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(by_key)
                    .collect();
                m.insert("servers".into(), Value::Array(servers));
                Value::Object(m)
            })
            .collect();
        let st = self.st.lock().expect("tunnel");
        let tunnels: Vec<Value> = st
            .active
            .iter()
            .map(|(id, t)| Self::public_tunnel(id, t))
            .collect();
        let errors: Map<String, Value> = st.last_errors.iter().cloned().collect();
        drop(st);
        let transports: Vec<Value> = list
            .iter()
            .map(|p| json!({ "id": p.id, "title": p.title, "extension": p.extension }))
            .collect();
        json!({ "groups": groups, "servers": srv_list, "tunnels": tunnels, "transports": transports, "errors": errors })
    }

    /// Lo stato per la sezione nativa: ogni server con il suo tunnel (porta, pid, da quanto),
    /// l'ultimo errore e una riga di dettaglio; i gruppi con i tunnel attivi e i server che si
    /// possono aggiungere; i server senza gruppo; le scelte dei form
    fn view(&self, lang: &str) -> Value {
        let mut v = self.state();
        let tunnels = v["tunnels"].as_array().cloned().unwrap_or_default();
        let errors = v["errors"].clone();
        let transports = v["transports"].as_array().cloned().unwrap_or_default();
        let title_of = |id: &Value| {
            transports
                .iter()
                .find(|p| p["id"] == *id)
                .map(|p| pick(&p["title"], lang))
                .unwrap_or_else(|| js::string(Some(id)))
        };
        let now = kelbo_ext::now_ms() as i64;
        let enrich = |s: &Value| -> Value {
            let mut m = params(s.clone());
            let tn = tunnels.iter().find(|t| t["serverKey"] == s["key"]).cloned();
            let tn = tn.map(|mut t| {
                let since = ms_of_iso(t["startedAt"].as_str().unwrap_or("")).unwrap_or(now);
                t["uptime"] = json!(uptime(now - since));
                t
            });
            m.insert("tunnel".into(), tn.unwrap_or(Value::Null));
            m.insert(
                "error".into(),
                errors[js::string(s.get("key")).as_str()].clone(),
            );
            let port = js::string(s.get("port"));
            let transport = js::truthy(s.get("transport")) && s["transport"] != "ssh";
            let meta = if transport {
                let t = title_of(&s["transport"]);
                let d = match js::string_or_empty(s.get("description")) {
                    x if x.is_empty() => t.clone(),
                    x => x,
                };
                format!(":{port} → {d} · {t}")
            } else {
                format!(
                    ":{port} → {} · {}",
                    js::string_or_empty(s.get("remote")),
                    js::string_or_empty(s.get("alias"))
                )
            };
            m.insert("meta".into(), json!(meta));
            m.insert("isTransport".into(), json!(transport));
            Value::Object(m)
        };
        let all: Vec<Value> = v["servers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(enrich)
            .collect();
        let groups: Vec<Value> = v["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| {
                let mut m = params(g.clone());
                let servers: Vec<Value> = g["servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(enrich)
                    .collect();
                let count = servers.iter().filter(|s| !s["tunnel"].is_null()).count();
                let available: Vec<Value> = all
                    .iter()
                    .filter(|s| !servers.iter().any(|x| x["key"] == s["key"]))
                    .map(|s| {
                        let label = format!(
                            "{} ({} :{})",
                            js::string_or_empty(s.get("label")),
                            js::string_or_empty(s.get("type")),
                            js::string(s.get("port"))
                        );
                        json!({ "value": s["key"], "label": label })
                    })
                    .collect();
                m.insert("count".into(), json!(count));
                m.insert("servers".into(), Value::Array(servers));
                m.insert("available".into(), Value::Array(available));
                Value::Object(m)
            })
            .collect();
        let orphans: Vec<Value> = all
            .iter()
            .filter(|s| {
                !groups.iter().any(|g| {
                    g["servers"]
                        .as_array()
                        .is_some_and(|l| l.iter().any(|x| x["key"] == s["key"]))
                })
            })
            .cloned()
            .collect();
        let mut options = vec![json!({ "value": "ssh", "label": "SSH" })];
        for p in &transports {
            options.push(json!({ "value": p["id"], "label": pick(&p["title"], lang) }));
        }
        let mut groups_opt = vec![json!({ "value": "", "label": "—" })];
        for g in &groups {
            groups_opt.push(json!({ "value": g["key"], "label": g["label"] }));
        }
        let types: Vec<Value> = SERVICE_TYPES
            .iter()
            .map(|t| json!({ "value": t, "label": t }))
            .collect();
        let autossh = if kelbo_ext::has_command("autossh") {
            Value::Null
        } else {
            json!(match std::env::consts::OS {
                "macos" => "brew install autossh",
                "windows" => "",
                _ => "sudo apt install autossh",
            })
        };
        v["groups"] = Value::Array(groups);
        v["servers"] = Value::Array(all);
        v["orphans"] = Value::Array(orphans);
        v["transportOptions"] = Value::Array(options);
        v["groupOptions"] = Value::Array(groups_opt);
        v["types"] = Value::Array(types);
        v["autossh"] = autossh;
        v["active"] = json!(tunnels.len());
        v
    }

    fn create_server(&self, b: &Value) -> Result<Value> {
        let get = |k: &str| b.get(k);
        let transport = get("transport");
        let via = transport.is_some_and(|t| !t.is_null() && t != "" && t != "ssh");
        let t = |k: &str| js::truthy(get(k));
        if !t("key") || !t("label") || !t("port") || (!via && (!t("remote") || !t("alias"))) {
            return Err(Error::new(400, "fields_required", json!({})));
        }
        let mut srv_list = self.list("servers");
        if srv_list.iter().any(|s| s.get("key") == get("key")) {
            return Err(Error::new(
                409,
                "key_exists",
                json!({ "key": js::string(get("key")) }),
            ));
        }
        let ty = if t("type") {
            b["type"].clone()
        } else {
            json!("TCP")
        };
        let mut srv = Map::new();
        for k in ["key", "label", "port"] {
            opt_insert(&mut srv, k, get(k));
        }
        if via {
            let list = self.transports();
            let Some(p) = Self::transport_of(&list, transport.unwrap_or(&Value::Null)) else {
                return Err(Error::new(
                    400,
                    "transport_missing",
                    json!({ "transport": js::string(transport), "extension": "?" }),
                ));
            };
            let prm = match get("params") {
                Some(v) if js::truthy(Some(v)) => v.clone(),
                _ => json!({}),
            };
            srv.insert("type".into(), ty);
            srv.insert("transport".into(), json!(p.id));
            srv.insert("transportFrom".into(), json!(p.extension));
            srv.insert("params".into(), self.check_params(&p, &prm)?);
        } else {
            opt_insert(&mut srv, "remote", get("remote"));
            opt_insert(&mut srv, "alias", get("alias"));
            srv.insert("type".into(), ty);
        }
        let mut grp_list = self.list("groups");
        let mut in_group = false;
        if t("groupKey")
            && let Some(g) = grp_list
                .iter_mut()
                .find(|x| x.get("key") == get("groupKey"))
        {
            if let Some(l) = g.get_mut("servers").and_then(Value::as_array_mut) {
                l.push(get("key").cloned().unwrap_or(Value::Null));
            }
            in_group = true;
        }
        srv_list.push(normalize_server(&Value::Object(srv)));
        self.save(in_group.then_some(grp_list), Some(srv_list))?;
        Ok(json!({ "ok": true }))
    }

    fn update_server(&self, key: &str, b: &Value) -> Result<Value> {
        let mut list = self.list("servers");
        let Some(idx) = list.iter().position(|s| s["key"] == key) else {
            return Err(Error::new(404, "server_not_found", json!({ "key": key })));
        };
        let cur = list[idx].clone();
        let b = if js::truthy(Some(b)) {
            b.clone()
        } else {
            json!({})
        };
        let transport = match b.get("transport") {
            Some(t) => {
                if js::truthy(Some(t)) {
                    t.clone()
                } else {
                    json!("ssh")
                }
            }
            None => {
                if js::truthy(cur.get("transport")) {
                    cur["transport"].clone()
                } else {
                    json!("ssh")
                }
            }
        };
        let mut rest = params(cur.clone());
        if transport == "ssh" {
            for k in ["transport", "transportFrom", "params"] {
                rest.shift_remove(k);
            }
            let picked = Value::Object(js::pick(&b, &["label", "port", "remote", "alias", "type"]));
            rest.extend(params(normalize_server(&picked)));
        } else {
            let tl = self.transports();
            let Some(p) = Self::transport_of(&tl, &transport) else {
                return Err(Error::new(
                    400,
                    "transport_missing",
                    json!({ "transport": js::string(Some(&transport)), "extension": or_question(&cur["transportFrom"]) }),
                ));
            };
            rest.shift_remove("remote");
            rest.shift_remove("alias");
            let picked = Value::Object(js::pick(&b, &["label", "port", "type"]));
            rest.extend(params(normalize_server(&picked)));
            rest.insert("transport".into(), json!(p.id));
            rest.insert("transportFrom".into(), json!(p.extension));
            let prm = match b.get("params") {
                Some(v) => v.clone(),
                None => match cur.get("params") {
                    Some(v) if js::truthy(Some(v)) => v.clone(),
                    _ => json!({}),
                },
            };
            rest.insert("params".into(), self.check_params(&p, &prm)?);
        }
        list[idx] = Value::Object(rest);
        self.save(None, Some(list))?;
        Ok(json!({ "ok": true }))
    }

    fn mcp_list(&self) -> Value {
        let list = self.transports();
        let tunnels: Vec<Value> = {
            let st = self.st.lock().expect("tunnel");
            st.active
                .iter()
                .map(|(id, t)| Self::public_tunnel(id, t))
                .collect()
        };
        let servers: Vec<Value> = self
            .list("servers")
            .iter()
            .map(|srv| {
                let tn = tunnels
                    .iter()
                    .find(|x| x.get("serverKey") == srv.get("key"));
                let mut m = Map::new();
                opt_insert(&mut m, "key", srv.get("key"));
                opt_insert(&mut m, "label", srv.get("label"));
                m.insert(
                    "type".into(),
                    if js::truthy(srv.get("type")) {
                        srv["type"].clone()
                    } else {
                        json!("TCP")
                    },
                );
                opt_insert(&mut m, "localPort", srv.get("port"));
                if js::truthy(srv.get("transport")) {
                    m.insert("transport".into(), srv["transport"].clone());
                    m.insert("target".into(), self.describe(&list, srv));
                    m.insert(
                        "available".into(),
                        json!(Self::transport_of(&list, &srv["transport"]).is_some()),
                    );
                } else {
                    m.insert("transport".into(), json!("ssh"));
                    opt_insert(&mut m, "remote", srv.get("remote"));
                    opt_insert(&mut m, "sshAlias", srv.get("alias"));
                }
                m.insert(
                    "tunnel".into(),
                    match tn {
                        Some(t) => {
                            let r = t["reconnecting"] == true;
                            let mut x = Map::new();
                            x.insert("connected".into(), json!(!r));
                            x.insert("reconnecting".into(), json!(r));
                            x.insert("port".into(), t["port"].clone());
                            opt_insert(&mut x, "pid", t.get("pid"));
                            x.insert("startedAt".into(), t["startedAt"].clone());
                            Value::Object(x)
                        }
                        None => Value::Null,
                    },
                );
                Value::Object(m)
            })
            .collect();
        let groups: Vec<Value> = self
            .list("groups")
            .iter()
            .map(|g| {
                let mut m = Map::new();
                opt_insert(&mut m, "key", g.get("key"));
                opt_insert(&mut m, "label", g.get("label"));
                opt_insert(&mut m, "servers", g.get("servers"));
                Value::Object(m)
            })
            .collect();
        json!({ "servers": servers, "groups": groups })
    }
}

impl Extension for Tunnels {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "state",
            "startTunnel",
            "stopAll",
            "stopTunnel",
            "tunnelLogs",
            "transportFields",
            "createGroup",
            "updateGroup",
            "deleteGroup",
            "createServer",
            "updateServer",
            "deleteServer",
            "view",
            "fieldsView",
            "stopGroup",
            "groupAdd",
            "groupRemove",
            "logsView",
            "widgetView",
            "groupAvailable",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["list"]
    }

    fn sections(&self) -> Vec<Section> {
        config::sections()
    }

    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "getServer",
                is_async: false,
            },
            Service {
                name: "ensureTunnel",
                is_async: true,
            },
            Service {
                name: "activeTunnels",
                is_async: false,
            },
            Service {
                name: "stopTunnel",
                is_async: false,
            },
        ]
    }

    fn has_running(&self) -> bool {
        true
    }

    // si fermano al riavvio di Kelbo (conferma dell'aggiornamento)
    fn running(&self) -> Vec<Value> {
        let st = self.0.st.lock().expect("tunnel");
        if st.active.is_empty() {
            return vec![];
        }
        let names: Vec<String> = st
            .active
            .iter()
            .take(5)
            .map(|(_, t)| match &t.label {
                Value::Null => String::new(),
                l => js::string(Some(l)),
            })
            .collect();
        vec![
            json!({ "key": "running.tunnels", "params": { "count": st.active.len(), "names": names.join(", ") } }),
        ]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let mut v = self.route_inner(handler, req)?;
        // la sezione nativa: il messaggio e la sorgente da ricaricare dopo una modifica
        let toast = |key: &str, params: Value| json!({ "toast": { "text": { "key": key, "params": params }, "kind": "success" }, "reload": ["view"] });
        let ui = match handler {
            "startTunnel" => Some(toast("toast.started", json!({ "port": v["port"] }))),
            "stopTunnel" => Some(toast("toast.stopped", json!({}))),
            "stopAll" => Some(toast("toast.stoppedAll", json!({}))),
            "stopGroup" => Some(toast("toast.stoppedGroup", json!({}))),
            "createGroup" | "updateGroup" => Some(toast("toast.groupSaved", json!({}))),
            "deleteGroup" => {
                let mut u = toast("toast.groupDeleted", json!({}));
                u["set"] = json!({ "sgroup": "" });
                Some(u)
            }
            "createServer" | "updateServer" => Some(toast("toast.serverSaved", json!({}))),
            "deleteServer" => Some(toast("toast.serverDeleted", json!({}))),
            "groupAdd" => Some(toast("toast.serverAssigned", json!({}))),
            "groupRemove" => Some(json!({ "reload": ["view"] })),
            _ => None,
        };
        if let (Some(mut ui), Value::Object(m)) = (ui, &mut v) {
            if !matches!(
                handler,
                "stopTunnel" | "stopAll" | "stopGroup" | "groupRemove"
            ) {
                ui["close"] = json!(true);
            }
            m.insert("ui".into(), ui);
        }
        Ok(v)
    }
    fn tool(&self, handler: &str, _args: &Value) -> Result<Value> {
        match handler {
            "list" => Ok(self.0.mcp_list()),
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }

    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        let me = &self.0;
        match name {
            "getServer" => Ok(me.get_server(args.first()).unwrap_or(Value::Null)),
            "ensureTunnel" => {
                let timeout = match args.get(1) {
                    None => 10000.0,
                    v => js::number(v).unwrap_or(f64::NAN),
                };
                me.ensure(args.first(), timeout)
            }
            // per l'estensione ports: tunnel attivi (pid di ssh/autossh) e arresto
            "activeTunnels" => {
                let st = me.st.lock().expect("tunnel");
                Ok(Value::Array(
                    st.active
                        .iter()
                        .map(|(id, t)| {
                            let mut m = Map::new();
                            m.insert("id".into(), json!(id));
                            opt_insert(&mut m, "pid", t.pid.as_ref());
                            m.insert("label".into(), t.label.clone());
                            m.insert("port".into(), t.port.clone());
                            Value::Object(m)
                        })
                        .collect(),
                ))
            }
            "stopTunnel" => {
                let id = js::string_or_undefined(args.first());
                let force = js::truthy(args.get(1).and_then(|o| o.get("force")));
                let h = {
                    let mut st = me.st.lock().expect("tunnel");
                    let Some(mut t) = st.remove(&id) else {
                        return Ok(json!(false));
                    };
                    me.stop(&mut t, force)
                };
                me.changed();
                me.stop_providers(h.into_iter().collect(), force);
                Ok(json!(true))
            }
            other => Err(Error::internal(format!("servizio sconosciuto: {other}"))),
        }
    }

    fn provider_event(&self, handle: u64, event: ProviderEvent) {
        // dal thread che legge node-host: il lavoro in un altro thread, nell'ordine di arrivo
        let me = self.0.clone();
        let queue = {
            let mut st = me.st.lock().expect("tunnel");
            match st.runs.get_mut(&handle) {
                Some(r) if !r.started => {
                    r.queued.push(event);
                    return;
                }
                Some(_) => {}
                None => return,
            }
            drop(st);
            event
        };
        me.apply_event(handle, queue);
    }

    fn shutdown(&self) {
        self.0.stop_all();
    }
}

/// I tipi di servizio di un server (il form)
const SERVICE_TYPES: [&str; 11] = [
    "MySQL",
    "MongoDB",
    "PostgreSQL",
    "SQL Server",
    "HTTP",
    "HTTPS",
    "FTP",
    "LDAP",
    "Elastic",
    "Redis",
    "TCP",
];

/// Un testo o una mappa per lingua (con l'italiano di riserva)
fn pick(v: &Value, lang: &str) -> String {
    match v {
        Value::Object(m) => m
            .get(lang)
            .or_else(|| m.get("it"))
            .or_else(|| m.values().next())
            .map(|x| js::string(Some(x)))
            .unwrap_or_default(),
        Value::Null => String::new(),
        other => js::string(Some(other)),
    }
}

/// La descrizione di un campo di un trasporto con i testi nella lingua `lang`
fn field_view(f: &Value, lang: &str) -> Value {
    let mut m = params(f.clone());
    let mut label = pick(&f["label"], lang);
    if label.is_empty() {
        label = js::string(f.get("key"));
    }
    if f["required"] == true {
        label.push_str(" *");
    }
    m.insert("label".into(), json!(label));
    for k in ["hint", "placeholder", "empty"] {
        m.insert(k.into(), json!(pick(&f[k], lang)));
    }
    let ty = match f["type"].as_str() {
        Some("select") => "select",
        Some("number") => "number",
        _ => "text",
    };
    m.insert("type".into(), json!(ty));
    let options: Vec<Value> = f["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let label = match &o["label"] {
                Value::Null => js::string(o.get("value")),
                l => pick(l, lang),
            };
            json!({ "value": o["value"], "label": label })
        })
        .collect();
    m.insert("options".into(), Value::Array(options));
    Value::Object(m)
}

/// Millisecondi di una data ISO (`2026-01-02T03:04:05.678Z`)
fn ms_of_iso(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let ms = n(20, 23).unwrap_or(0);
    // giorni dal 1970-01-01 (algoritmo di Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000 + ms)
}

/// Da quanto è attivo un tunnel: `45s`, `12m 03s`, `2h 05m`, `3d 04h`
fn uptime(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    let (d, h, m, sec) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {sec:02}s")
    } else {
        format!("{sec}s")
    }
}

impl Tunnels {
    fn route_inner(&self, handler: &str, req: &Request) -> Result<Value> {
        let me = &self.0;
        let body = &req.body;
        match handler {
            // stato completo per la UI: gruppi (con i server risolti), server e tunnel attivi
            "state" => Ok(me.state()),
            // la sezione nativa: lo stato con quello che mostra, nella lingua `lang`
            "view" => Ok(me.view(req.query("lang").unwrap_or("it"))),
            // i campi di un trasporto (GET per la sezione nativa: `values` in JSON nella query)
            "fieldsView" => {
                let lang = req.query("lang").unwrap_or("it");
                let values: Value = req
                    .query("values")
                    .and_then(|v| kelbo_ext::serde_json::from_str(v).ok())
                    .unwrap_or(json!({}));
                if !values.is_object() {
                    return Err(Error::new(400, "params_invalid", json!({})));
                }
                let list = me.transports();
                let Some(p) = list.iter().find(|p| p.id == req.param("id")) else {
                    return Ok(json!({ "fields": [] }));
                };
                let fields = me
                    .ctx
                    .provider_call(CAPABILITY, &p.id, "fields", vec![values])?
                    .filter(Value::is_array)
                    .unwrap_or(json!([]));
                let fields: Vec<Value> = fields
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| field_view(f, lang))
                    .collect();
                Ok(json!({ "fields": fields }))
            }
            "stopGroup" => {
                let keys: Vec<Value> = me
                    .list("groups")
                    .into_iter()
                    .find(|g| g["key"] == req.param("key"))
                    .and_then(|g| g["servers"].as_array().cloned())
                    .unwrap_or_default();
                for k in &keys {
                    me.stop_tunnels_of(k);
                }
                Ok(json!({ "ok": true }))
            }
            // un server in un gruppo, o fuori
            "groupAdd" | "groupRemove" => {
                let key = req.param("key");
                let server = if handler == "groupAdd" {
                    body["server"].clone()
                } else {
                    json!(req.param("server"))
                };
                if !me.list("servers").iter().any(|s| s["key"] == server) {
                    return Err(Error::new(
                        404,
                        "server_not_found",
                        json!({ "key": server }),
                    ));
                }
                let mut list = me.list("groups");
                let Some(g) = list.iter_mut().find(|g| g["key"] == key) else {
                    return Err(Error::new(404, "group_not_found", json!({ "key": key })));
                };
                let mut servers = g["servers"].as_array().cloned().unwrap_or_default();
                servers.retain(|s| *s != server);
                if handler == "groupAdd" {
                    servers.push(server);
                }
                g["servers"] = Value::Array(servers);
                me.save(Some(list), None)?;
                Ok(json!({ "ok": true }))
            }
            // i server che si possono aggiungere a un gruppo (il dialogo "aggiungi esistente")
            "groupAvailable" => {
                let view = me.view("it");
                let g = view["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|g| g["key"] == req.param("key"));
                Ok(json!({ "available": g.map(|g| g["available"].clone()).unwrap_or(json!([])) }))
            }
            // il widget di un progetto: i tunnel usati dalle sue connessioni database
            "widgetView" => {
                let project = json!(req.param("project"));
                let lang = req.query("lang").unwrap_or("it");
                let mut used: Vec<(Value, Vec<String>)> = vec![];
                let mut any = false;
                for code in ["db-client", "mongo-client"] {
                    let Ok(list) =
                        me.ctx
                            .service_call(code, "projectTunnels", std::slice::from_ref(&project))
                    else {
                        continue;
                    };
                    any = true;
                    for c in list.as_array().into_iter().flatten() {
                        let label = js::string_or_empty(c.get("label"));
                        match used.iter_mut().find(|(k, _)| *k == c["tunnel"]) {
                            Some((_, l)) => l.push(label),
                            None => used.push((c["tunnel"].clone(), vec![label])),
                        }
                    }
                }
                let view = me.view(lang);
                let servers = view["servers"].as_array().cloned().unwrap_or_default();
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
                            "key": k,
                            "label": s.map(|s| s["label"].clone()).unwrap_or(k.clone()),
                            "tunnel": tn,
                            "state": state,
                            "usedBy": by.join(", "),
                        })
                    })
                    .collect();
                let open = rows
                    .iter()
                    .filter(|r| r["state"] != "off" && r["state"] != "missing")
                    .count();
                Ok(json!({ "noDb": !any, "rows": rows, "open": open }))
            }
            // le ultime righe del log come testo (la finestra dei log)
            "logsView" => {
                let st = me.st.lock().expect("tunnel");
                let Some(t) = st.get(req.param("id")) else {
                    return Ok(json!({ "text": "" }));
                };
                let l = t.logs.lock().expect("log");
                let text: Vec<String> = l[l.len().saturating_sub(200)..]
                    .iter()
                    .map(|e| {
                        let mut t = js::string_or_empty(e.get("text"));
                        if t.ends_with('\n') {
                            t.pop();
                        }
                        t
                    })
                    .collect();
                Ok(json!({ "text": text.join("\n") }))
            }
            // campi del form di un trasporto per i valori già scelti
            "transportFields" => {
                let id = req.param("id");
                let list = me.transports();
                let Some(p) = list.iter().find(|p| p.id == id) else {
                    return Err(Error::new(
                        404,
                        "transport_missing",
                        json!({ "transport": id, "extension": "?" }),
                    ));
                };
                let values = body.get("values");
                if values.is_some_and(|v| !v.is_null()) && !is_params(values) {
                    return Err(Error::new(400, "params_invalid", json!({})));
                }
                let arg = match values {
                    Some(v) if js::truthy(Some(v)) => v.clone(),
                    _ => json!({}),
                };
                let fields = me
                    .ctx
                    .provider_call(CAPABILITY, &p.id, "fields", vec![arg])?
                    .filter(Value::is_array)
                    .unwrap_or(json!([]));
                Ok(json!({ "fields": fields }))
            }
            "startTunnel" => {
                let (id, pid, port, label) = me.open(body.get("serverKey"), body.get("port"))?;
                let mut m = Map::new();
                m.insert("id".into(), json!(id));
                opt_insert(&mut m, "pid", pid.as_ref());
                m.insert("port".into(), port);
                m.insert("label".into(), label);
                Ok(Value::Object(m))
            }
            "stopTunnel" => {
                let h = {
                    let mut st = me.st.lock().expect("tunnel");
                    let Some(mut t) = st.remove(req.param("id")) else {
                        return Err(Error::new(404, "tunnel_not_found", json!({})));
                    };
                    me.stop(&mut t, false)
                };
                me.changed();
                me.stop_providers(h.into_iter().collect(), false);
                Ok(json!({ "ok": true }))
            }
            "stopAll" => {
                me.stop_all();
                Ok(json!({ "ok": true }))
            }
            "tunnelLogs" => {
                let st = me.st.lock().expect("tunnel");
                let Some(t) = st.get(req.param("id")) else {
                    return Err(Error::new(404, "tunnel_not_found", json!({})));
                };
                let l = t.logs.lock().expect("log");
                Ok(Value::Array(l[l.len().saturating_sub(100)..].to_vec()))
            }
            "createGroup" => {
                let (key, label, color) = (body.get("key"), body.get("label"), body.get("color"));
                if !js::truthy(key) || !js::truthy(label) {
                    return Err(Error::new(400, "key_label_required", json!({})));
                }
                let mut list = me.list("groups");
                if list.iter().any(|g| g.get("key") == key) {
                    return Err(Error::new(
                        409,
                        "key_exists",
                        json!({ "key": js::string(key) }),
                    ));
                }
                let color = if js::truthy(color) {
                    color.cloned().unwrap_or_default()
                } else {
                    json!("#6b7280")
                };
                list.push(json!({ "key": key, "label": label, "color": color, "servers": [] }));
                me.save(Some(list), None)?;
                Ok(json!({ "ok": true }))
            }
            "updateGroup" => {
                let key = req.param("key");
                let mut list = me.list("groups");
                let Some(idx) = list.iter().position(|g| g["key"] == key) else {
                    return Err(Error::new(404, "group_not_found", json!({ "key": key })));
                };
                let mut g = params(list[idx].clone());
                g.extend(js::pick(body, &["label", "color", "servers"]));
                list[idx] = Value::Object(g);
                me.save(Some(list), None)?;
                Ok(json!({ "ok": true }))
            }
            // elimina il gruppo e i suoi server che non stanno in altri gruppi (con i loro tunnel)
            "deleteGroup" => {
                let key = req.param("key");
                let list = me.list("groups");
                let Some(g) = list.iter().find(|x| x["key"] == key).cloned() else {
                    return Err(Error::new(404, "group_not_found", json!({ "key": key })));
                };
                let rest: Vec<Value> = list.into_iter().filter(|x| x["key"] != key).collect();
                let elsewhere: Vec<Value> = rest
                    .iter()
                    .flat_map(|x| match &x["servers"] {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    })
                    .collect();
                let orphans: Vec<Value> = g["servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|k| !elsewhere.contains(k))
                    .cloned()
                    .collect();
                for k in &orphans {
                    me.stop_tunnels_of(k);
                }
                let servers: Vec<Value> = me
                    .list("servers")
                    .into_iter()
                    .filter(|s| !orphans.contains(&s["key"]))
                    .collect();
                me.save(Some(rest), Some(servers))?;
                Ok(json!({ "ok": true, "deletedServers": orphans }))
            }
            "createServer" => me.create_server(body),
            "updateServer" => me.update_server(req.param("key"), body),
            // elimina il server e lo toglie dai gruppi
            "deleteServer" => {
                let key = json!(req.param("key"));
                me.stop_tunnels_of(&key);
                let groups: Vec<Value> = me
                    .list("groups")
                    .into_iter()
                    .map(|g| {
                        let mut m = params(g.clone());
                        let servers: Vec<Value> = g["servers"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|k| **k != key)
                            .cloned()
                            .collect();
                        m.insert("servers".into(), Value::Array(servers));
                        Value::Object(m)
                    })
                    .collect();
                let servers: Vec<Value> = me
                    .list("servers")
                    .into_iter()
                    .filter(|s| s.get("key") != Some(&key))
                    .collect();
                me.save(Some(groups), Some(servers))?;
                Ok(json!({ "ok": true }))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }
}
