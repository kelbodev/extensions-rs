//! Estensione `npm`: script di package.json dei progetti eseguiti come processi tracciati in un
//! process group dedicato, porte in ascolto, dipendenze, tunnel avviati prima degli script.
//! Riscrittura in Rust di `server.js` (Kelbo 2): stesse rotte, risposte, errori, eventi, servizi
//! e strumenti MCP.

#![allow(clippy::result_large_err)]

use kelbo_ext::process::{self, Options, Proc};
use kelbo_ext::validate::{KEY_RE, NPM_NAME_RE};
use kelbo_ext::{
    Ctx, Error, Extension, Map, Project, Request, Result, Section, Service, Sse, Value, js, json,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

mod native;

/// le rotte che il servizio `call` può usare (Monitor)
const CALLABLE: [&str; 5] = [
    "listProcesses",
    "logText",
    "runScript",
    "restartProcess",
    "stopProcess",
];
const MAX_LOG_LINES: usize = 500;
const MAX_TUNNELS: usize = 20;
const LOGS_SHOWN: usize = 200;

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    let inner = Arc::new_cyclic(|me| Inner {
        me: me.clone(),
        ctx,
        st: Mutex::new(State::default()),
    });
    Box::new(Npm(inner))
}

pub(crate) struct Npm(Arc<Inner>);

struct Line {
    ts: i64,
    seq: u64,
    text: String,
}

/// Un processo tracciato (`pd` di Kelbo 2): resta lo stesso oggetto anche dopo un riavvio
struct Pd {
    /// identità dell'oggetto (`processes.get(id) === pd`)
    uid: u64,
    id: String,
    project_id: String,
    project_label: String,
    script: String,
    args: Vec<String>,
    /// None: `pid` undefined (avvio non riuscito), assente nel JSON
    pid: Option<Value>,
    proc: Option<Proc>,
    /// cambia a ogni avvio: gli eventi del processo sostituito da un riavvio si ignorano
    generation: u64,
    started_at: Value,
    logs: Vec<Line>,
    seq: u64,
    running: bool,
    exit_code: Value,
    ports_key: String,
    ports_pending: bool,
    listeners: Vec<(u64, Sender<()>)>,
}

#[derive(Default)]
struct State {
    processes: Vec<Pd>,
    notify_pending: bool,
    notify_generation: u64,
}

impl State {
    fn get(&mut self, id: &str) -> Option<&mut Pd> {
        self.processes.iter_mut().find(|p| p.id == id)
    }
    fn by_uid(&mut self, uid: u64) -> Option<&mut Pd> {
        self.processes.iter_mut().find(|p| p.uid == uid)
    }
}

pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) ctx: Arc<dyn Ctx>,
    st: Mutex<State>,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next() -> u64 {
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// package.json del progetto (None se assente o non valido)
fn read_package(dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(|v| !v.is_null())
}

/// `pkg?.[key] || {}`
fn or_object(pkg: Option<&Value>, key: &str) -> Value {
    pkg.and_then(|p| p.get(key))
        .filter(|v| js::truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `Object.hasOwn(obj, key)` (oggetti, array e stringhe come in JavaScript)
fn has_own(obj: &Value, key: &str) -> bool {
    match obj {
        Value::Object(m) => m.contains_key(key),
        Value::Array(a) => key
            .parse::<usize>()
            .is_ok_and(|i| i.to_string() == key && i < a.len()),
        Value::String(s) => key
            .parse::<usize>()
            .is_ok_and(|i| i.to_string() == key && i < js::length(s)),
        _ => false,
    }
}

fn wake(pd: &mut Pd) {
    pd.listeners.retain(|(_, tx)| tx.send(()).is_ok());
}

fn log(pd: &mut Pd, text: String) {
    pd.seq += 1;
    pd.logs.push(Line {
        ts: kelbo_ext::now_ms(),
        seq: pd.seq,
        text,
    });
    if pd.logs.len() > MAX_LOG_LINES {
        let n = pd.logs.len() - MAX_LOG_LINES;
        pd.logs.drain(..n);
    }
    wake(pd);
}

fn ports_json(ports: &[u16]) -> Value {
    Value::Array(ports.iter().map(|p| json!(p)).collect())
}

fn pid_number(pd: &Pd) -> Option<u32> {
    pd.pid.as_ref().and_then(Value::as_u64).map(|p| p as u32)
}

/// `getPortsForPgid(pd.pid)` (pid assente: `ps -p undefined`, nessuna porta)
fn ports_of(pid: Option<u32>) -> Vec<u16> {
    pid.map(kelbo_ext::ports::for_pgid).unwrap_or_default()
}

/// `publicProcess(pd)` con le porte già lette (fuori dal lock)
fn public_process(pd: &Pd, ports: &[u16]) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(pd.id));
    o.insert("projectId".into(), json!(pd.project_id));
    o.insert("projectLabel".into(), json!(pd.project_label));
    o.insert("script".into(), json!(pd.script));
    if let Some(pid) = &pd.pid {
        o.insert("pid".into(), pid.clone());
    }
    o.insert(
        "ports".into(),
        ports_json(if pd.running { ports } else { &[] }),
    );
    o.insert("startedAt".into(), pd.started_at.clone());
    o.insert("running".into(), json!(pd.running));
    o.insert("exitCode".into(), pd.exit_code.clone());
    Value::Object(o)
}

fn id_pid(pd: &mut Pd) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(pd.id));
    if let Some(pid) = &pd.pid {
        o.insert("pid".into(), pid.clone());
    }
    Value::Object(o)
}

/// `killGroup(pd, force)`: tutto il process group (anche i figli che tengono la porta)
fn kill_group(pd: &Pd, force: bool) {
    if let Some(p) = &pd.proc {
        p.kill_group(force);
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().expect("npm")
    }

    // ---- tunnel collegati ai progetti: { <progetto>: [<chiave del server tunnel>, …] } ----

    pub(crate) fn linked(&self) -> Map<String, Value> {
        match self.ctx.config_get("npmTunnels") {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    pub(crate) fn has_tunnels(&self) -> bool {
        self.ctx.require("tunnels")
    }

    fn get_server(&self, key: &str) -> Value {
        self.ctx
            .service_call("tunnels", "getServer", &[json!(key)])
            .unwrap_or(Value::Null)
    }

    /// Prima di avviare uno script: i tunnel del progetto pronti (avviati se serve). Un tunnel che
    /// non parte non blocca lo script: il motivo finisce nell'output, prima del comando
    fn tunnels_prelude(&self, project: &str) -> String {
        let keys: Vec<String> = self
            .linked()
            .get(project)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|k| js::string(Some(k))).collect())
            .unwrap_or_default();
        if keys.is_empty() {
            return String::new();
        }
        if !self.has_tunnels() {
            let msg = self
                .ctx
                .message(&Error::new(400, "tunnels_unavailable", json!({})));
            return format!("! tunnel: {msg}\n");
        }
        // in parallelo, come Promise.allSettled
        let threads: Vec<_> = keys
            .iter()
            .map(|k| {
                let me = self.me.upgrade();
                let k = k.clone();
                std::thread::spawn(move || -> std::result::Result<Value, String> {
                    let me = me.ok_or_else(String::new)?;
                    if me.get_server(&k).is_null() {
                        let e = Error::new(400, "tunnel_unknown", json!({ "tunnel": k }));
                        return Err(me.ctx.message(&e));
                    }
                    me.ctx
                        .service_call("tunnels", "ensureTunnel", &[json!(k)])
                        .map_err(|e| me.ctx.message(&e))
                })
            })
            .collect();
        let mut out = String::new();
        for (i, t) in threads.into_iter().enumerate() {
            match t.join().unwrap_or_else(|_| Err(String::new())) {
                Ok(v) => out.push_str(&format!(
                    "$ tunnel {} → 127.0.0.1:{}\n",
                    js::string_or_undefined(v.get("label")),
                    js::string_or_undefined(v.get("port"))
                )),
                Err(msg) => {
                    let srv = self.get_server(&keys[i]);
                    let label = srv
                        .get("label")
                        .filter(|l| js::truthy(Some(l)))
                        .map(|l| js::string(Some(l)))
                        .unwrap_or_else(|| keys[i].clone());
                    out.push_str(&format!("! tunnel {label}: {msg}\n"));
                }
            }
        }
        out
    }

    // ---- avvisi alle pagine ----

    /// "processes" quando un processo parte, finisce, si ferma, sparisce dall'elenco o cambia
    /// porte (raccolti per 100 ms)
    fn notify(&self) {
        let generation = {
            let mut st = self.lock();
            if st.notify_pending {
                return;
            }
            st.notify_pending = true;
            st.notify_generation
        };
        let Some(me) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let fire = {
                let mut st = me.lock();
                let fire = st.notify_pending && st.notify_generation == generation;
                if fire {
                    st.notify_pending = false;
                }
                fire
            };
            if fire {
                me.ctx.emit("processes", Value::Null);
            }
        });
    }

    /// la fine di un processo non si fonde con la sua partenza (script brevi, meno di 100 ms):
    /// le pagine vedono "partito" e poi "finito"
    fn notify_end(&self) {
        let pending = {
            let mut st = self.lock();
            let p = st.notify_pending;
            if p {
                st.notify_pending = false;
                st.notify_generation += 1;
            }
            p
        };
        if pending {
            self.ctx.emit("processes", Value::Null);
        }
        self.notify();
    }

    /// Le porte si aprono dopo l'avvio, di solito con un messaggio nell'output ("listening
    /// on…"): ricontrollate a ogni output (al più una volta al secondo) e qualche secondo dopo
    fn check_ports(&self, uid: u64, delay: Duration) {
        {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else { return };
            if pd.ports_pending {
                return;
            }
            pd.ports_pending = true;
        }
        let Some(me) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let pid = {
                let mut st = me.lock();
                let Some(pd) = st.by_uid(uid) else { return };
                pd.ports_pending = false;
                if !pd.running {
                    return;
                }
                pid_number(pd)
            };
            let key = ports_of(pid)
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let changed = {
                let mut st = me.lock();
                let Some(pd) = st.by_uid(uid) else { return };
                let changed = pd.ports_key != key;
                pd.ports_key = key;
                changed
            };
            if changed {
                me.notify();
            }
        });
    }

    // ---- processi ----

    /// Avvia (o riavvia) npm con pd.args in un process group dedicato
    fn spawn_npm(&self, uid: u64, cwd: &Path, header: &str) {
        let (args, generation) = {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else { return };
            pd.generation = next();
            (pd.args.clone(), pd.generation)
        };
        let cmd_text = format!("$ npm {}", args.join(" "));
        let line = match kelbo_ext::system::command_line("npm", &args) {
            Ok(c) => c,
            Err(e) => {
                // spawn che lancia subito: niente processo
                {
                    let mut st = self.lock();
                    let Some(pd) = st.by_uid(uid) else { return };
                    pd.proc = None;
                    pd.pid = Some(Value::Null);
                    pd.running = false;
                    pd.exit_code = Value::Null;
                    pd.started_at = json!(kelbo_ext::iso_now());
                    log(pd, format!("{header}{cmd_text}\n[error: {e}]"));
                }
                self.notify();
                return;
            }
        };
        let current = move |me: &Inner| -> bool {
            let mut st = me.lock();
            st.by_uid(uid).is_some_and(|pd| pd.generation == generation)
        };
        let me_out = self.me.clone();
        let output = move |text: String| {
            let Some(me) = me_out.upgrade() else { return };
            {
                let mut st = me.lock();
                let Some(pd) = st.by_uid(uid) else { return };
                log(pd, text);
            }
            me.check_ports(uid, Duration::from_secs(1));
        };
        let me_exit = self.me.clone();
        let exit = move |code: Option<Value>| {
            let Some(me) = me_exit.upgrade() else { return };
            if !current(&me) {
                return;
            }
            {
                let mut st = me.lock();
                let Some(pd) = st.by_uid(uid) else { return };
                let code = code.unwrap_or(Value::Null);
                pd.running = false;
                pd.exit_code = code.clone();
                log(
                    pd,
                    format!("\n[exit {}]", js::string_or_undefined(Some(&code))),
                );
            }
            me.notify_end();
        };
        let opts = Options {
            cwd: Some(cwd),
            group: !cfg!(windows),
            shell: line.shell,
            no_stderr: false,
            env: &[],
        };
        match process::spawn_with(&line.command, &line.args, opts, output, exit) {
            Ok(proc) => {
                {
                    let mut st = self.lock();
                    let Some(pd) = st.by_uid(uid) else { return };
                    pd.pid = Some(json!(proc.pid()));
                    pd.proc = Some(proc.clone());
                    pd.started_at = json!(kelbo_ext::iso_now());
                    pd.running = true;
                    pd.exit_code = Value::Null;
                    pd.ports_key = String::new();
                    log(pd, format!("{header}{cmd_text} (pid {})\n", proc.pid()));
                }
                self.notify();
                for secs in [3, 10] {
                    let me = self.me.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(secs));
                        if let Some(me) = me.upgrade()
                            && current(&me)
                        {
                            me.check_ports(uid, Duration::ZERO);
                        }
                    });
                }
            }
            Err(e) => {
                // come Node: pid undefined e processo "avviato", poi gli eventi "error" e "close"
                // (codice negativo) subito dopo
                {
                    let mut st = self.lock();
                    let Some(pd) = st.by_uid(uid) else { return };
                    pd.pid = None;
                    pd.proc = None;
                    pd.started_at = json!(kelbo_ext::iso_now());
                    pd.running = true;
                    pd.exit_code = Value::Null;
                    pd.ports_key = String::new();
                    log(pd, format!("{header}{cmd_text} (pid undefined)\n"));
                }
                self.notify();
                let me = self.me.clone();
                let command = line.command.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(5));
                    let Some(me) = me.upgrade() else { return };
                    if !current(&me) {
                        return;
                    }
                    {
                        let mut st = me.lock();
                        let Some(pd) = st.by_uid(uid) else { return };
                        pd.running = false;
                        log(pd, format!("\n[error: spawn {command} {}]", e.code));
                    }
                    me.notify_end();
                    if !current(&me) {
                        return;
                    }
                    {
                        let mut st = me.lock();
                        let Some(pd) = st.by_uid(uid) else { return };
                        pd.running = false;
                        pd.exit_code = json!(e.errno);
                        log(pd, format!("\n[exit {}]", e.errno));
                    }
                    me.notify_end();
                });
            }
        }
    }

    fn start_npm(&self, p: &Project, script: &str, args: Vec<String>, header: &str) -> u64 {
        let uid = next();
        self.lock().processes.push(Pd {
            uid,
            id: kelbo_ext::random_uuid(),
            project_id: p.id.clone(),
            project_label: p.label.clone(),
            script: script.to_string(),
            args,
            pid: Some(Value::Null),
            proc: None,
            generation: 0,
            started_at: Value::Null,
            logs: vec![],
            seq: 0,
            running: false,
            exit_code: Value::Null,
            ports_key: String::new(),
            ports_pending: false,
            listeners: vec![],
        });
        self.spawn_npm(uid, &p.path, header);
        uid
    }

    /// Ferma e toglie dall'elenco (stopProcess, strumento stop, servizio stopProcess)
    fn stop(&self, id: &str, force: bool) -> bool {
        {
            let mut st = self.lock();
            let Some(i) = st.processes.iter().position(|p| p.id == id) else {
                return false;
            };
            kill_group(&st.processes[i], force);
            let mut pd = st.processes.remove(i);
            pd.running = false;
            wake(&mut pd);
        }
        self.notify();
        true
    }

    fn public(&self, uid: u64) -> Value {
        let (pid, running) = {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else {
                return Value::Null;
            };
            (pid_number(pd), pd.running)
        };
        let ports = if running { ports_of(pid) } else { vec![] };
        let mut st = self.lock();
        st.by_uid(uid)
            .map(|pd| public_process(pd, &ports))
            .unwrap_or(Value::Null)
    }

    pub(crate) fn public_all(&self) -> Vec<Value> {
        let uids: Vec<u64> = self.lock().processes.iter().map(|p| p.uid).collect();
        uids.into_iter()
            .map(|u| self.public(u))
            .filter(|v| !v.is_null())
            .collect()
    }

    pub(crate) fn project_or_404(&self, req: &Request) -> Result<Project> {
        let id = req.param("id");
        self.ctx
            .project(id)
            .ok_or_else(|| Error::new(404, "project_not_found", json!({ "id": id })))
    }

    /// Solo "install" o script definiti in package.json
    fn script_args(p: &Project, script: Option<&Value>) -> Result<(String, Vec<String>)> {
        let Some(script) = script.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return Err(Error::new(400, "script_required", json!({})));
        };
        if script == "install" {
            return Ok((script.into(), vec!["install".into()]));
        }
        let scripts = or_object(read_package(&p.path).as_ref(), "scripts");
        if !has_own(&scripts, script) {
            return Err(Error::new(
                400,
                "script_not_defined",
                json!({ "script": script }),
            ));
        }
        Ok((script.into(), vec!["run".into(), script.into()]))
    }

    // ---- avvii degli script per progetto (widget "più usati"): cartella dati, non config.json ----

    fn usage_file(&self) -> PathBuf {
        self.ctx.data_dir().join("runs.json")
    }

    pub(crate) fn read_usage(&self) -> Value {
        std::fs::read_to_string(self.usage_file())
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| js::truthy(Some(v)))
            .unwrap_or_else(|| json!({}))
    }

    fn count_run(&self, project: &str, script: &str) {
        let mut all = self.read_usage();
        let Some(all_map) = all.as_object_mut() else {
            return;
        };
        let per = all_map
            .entry(project.to_string())
            .or_insert_with(|| json!({}));
        if !js::truthy(Some(per)) {
            *per = json!({});
        }
        let Some(per) = per.as_object_mut() else {
            return;
        };
        let entry = per
            .entry(script.to_string())
            .or_insert_with(|| json!({ "count": 0, "last": null }));
        if !js::truthy(Some(entry)) {
            *entry = json!({ "count": 0, "last": null });
        }
        if let Some(e) = entry.as_object_mut() {
            let n = js::number(e.get("count")).unwrap_or(f64::NAN) + 1.0;
            e.insert("count".into(), js::num(n));
            e.insert("last".into(), json!(kelbo_ext::iso_now()));
        }
        if let Err(e) = std::fs::write(self.usage_file(), all.to_string()) {
            eprintln!("[ext:npm] contatore degli script non salvato: {e}");
        }
    }

    // ---- log in streaming ----

    /// Prima lo storico, poi le righe nuove (raccolte per 50 ms). Ogni evento porta il numero
    /// dell'ultima riga (id SSE): riconnettendosi con Last-Event-ID si riceve solo il seguito
    fn stream(&self, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let id = req.param("id").to_string();
        let resume = req
            .header("last-event-id")
            .filter(|v| (1..=15).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse::<u64>().ok());
        let flush = |pd: &Pd, last: &mut u64, kind: &str, sse: &Arc<dyn Sse>| {
            let fresh: Vec<&Line> = pd.logs.iter().filter(|l| l.seq > *last).collect();
            let Some(end) = fresh.last() else { return };
            *last = end.seq;
            let text: String = fresh.iter().map(|l| l.text.as_str()).collect();
            sse.send_id(kind, json!(text), &last.to_string());
        };
        let (tx, rx): (Sender<()>, Receiver<()>) = channel();
        let listener = next();
        let mut last = resume.unwrap_or(0);
        let uid = {
            let mut st = self.lock();
            let Some(pd) = st.get(&id) else {
                return Err(Error::new(404, "process_not_found", json!({})));
            };
            flush(
                pd,
                &mut last,
                if resume.is_none() {
                    "history"
                } else {
                    "stdout"
                },
                &sse,
            );
            // exit: { exitCode } oppure { removed: true }; il testo lo compone il frontend
            if !pd.running {
                sse.send("exit", json!({ "exitCode": pd.exit_code, "ended": true }));
                sse.end();
                return Ok(());
            }
            pd.listeners.push((listener, tx));
            pd.uid
        };
        let me = self.me.clone();
        std::thread::spawn(move || {
            loop {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(()) => {}
                    Err(RecvTimeoutError::Timeout) => {
                        if sse.closed() {
                            break;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {}
                }
                std::thread::sleep(Duration::from_millis(50));
                while rx.try_recv().is_ok() {}
                let Some(me) = me.upgrade() else { break };
                let mut st = me.lock();
                let Some(pd) = st.by_uid(uid) else {
                    drop(st);
                    sse.send("exit", json!({ "removed": true }));
                    sse.end();
                    return;
                };
                flush(pd, &mut last, "stdout", &sse);
                if !pd.running {
                    pd.listeners.retain(|(l, _)| *l != listener);
                    let code = pd.exit_code.clone();
                    drop(st);
                    sse.send("exit", json!({ "exitCode": code }));
                    sse.end();
                    return;
                }
            }
            if let Some(me) = me.upgrade()
                && let Some(pd) = me.lock().by_uid(uid)
            {
                pd.listeners.retain(|(l, _)| *l != listener);
            }
        });
        Ok(())
    }
}

// ---- config ----

fn config_error(name: &str, params: Value) -> Error {
    Error::new(400, name, params)
}

fn validate(value: &Value) -> Result<()> {
    let Some(m) = value.as_object() else {
        return Err(config_error("not_an_object", json!({})));
    };
    for (project, keys) in m {
        if !KEY_RE.is_match(project) {
            return Err(config_error("project_id", json!({ "id": project })));
        }
        let ok = keys.as_array().is_some_and(|a| {
            let strs: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            a.len() <= MAX_TUNNELS
                && strs.len() == a.len()
                && strs.iter().all(|k| KEY_RE.is_match(k))
                && strs.iter().enumerate().all(|(i, k)| !strs[..i].contains(k))
        });
        if !ok {
            return Err(config_error("tunnel_list", json!({ "id": project })));
        }
    }
    Ok(())
}

impl Extension for Npm {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "packageInfo",
            "installedVersions",
            "outdated",
            "getTunnels",
            "setTunnels",
            "runScript",
            "prepare",
            "usage",
            "updatePackage",
            "listProcesses",
            "stopProcess",
            "restartProcess",
            "dismissProcess",
            "processLogs",
            "processStream",
            "projectsView",
            "view",
            "logText",
            "tunnelsView",
            "toggleTunnel",
            "widgetView",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["projects", "processes", "run", "stop", "output"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "npmTunnels".into(),
            empty: Some(json!({})),
            validate: Some(Arc::new(|v, _| validate(v))),
            ..Default::default()
        }]
    }

    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "readPackage",
                is_async: false,
            },
            Service {
                name: "processes",
                is_async: false,
            },
            Service {
                name: "stopProcess",
                is_async: false,
            },
            Service {
                name: "call",
                is_async: false,
            },
        ]
    }

    fn has_running(&self) -> bool {
        true
    }

    fn has_project_links(&self) -> bool {
        true
    }

    // si fermano al riavvio di Kelbo (conferma dell'aggiornamento)
    fn running(&self) -> Vec<Value> {
        let st = self.0.lock();
        let list: Vec<&Pd> = st.processes.iter().filter(|p| p.running).collect();
        if list.is_empty() {
            return vec![];
        }
        let names: Vec<String> = list
            .iter()
            .take(5)
            .map(|p| format!("{} {}", p.project_label, p.script))
            .collect();
        vec![
            json!({ "key": "running.processes", "params": { "count": list.len(), "names": names.join(", ") } }),
        ]
    }

    // collegamenti mostrati nel pannello Progetti
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = js::string_or_undefined(project.get("id"));
        let n = match self.0.linked().get(&id) {
            Some(Value::Array(a)) => a.len(),
            Some(Value::String(t)) => js::length(t),
            _ => 0,
        };
        if n == 0 {
            vec![]
        } else {
            vec![json!({ "key": "links.tunnels", "params": { "count": n } })]
        }
    }

    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        let me = &self.0;
        match name {
            // per Monitor: le rotte dei processi, con i loro controlli ([gestore, parametri, corpo])
            "call" => {
                let handler = js::string_or_empty(args.first());
                if !CALLABLE.contains(&handler.as_str()) {
                    return Err(Error::internal(format!(
                        "gestore non chiamabile: {handler}"
                    )));
                }
                let params = args
                    .get(1)
                    .and_then(Value::as_object)
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), js::string(Some(v))))
                            .collect()
                    })
                    .unwrap_or_default();
                let req = Request {
                    params,
                    query: std::collections::HashMap::new(),
                    body: args.get(2).cloned().unwrap_or(json!({})),
                    headers: std::collections::HashMap::new(),
                };
                self.route(&handler, &req)
            }
            "readPackage" => {
                let path = args
                    .first()
                    .and_then(|p| p.get("path"))
                    .map(|p| js::string(Some(p)));
                Ok(path
                    .and_then(|p| read_package(Path::new(&p)))
                    .unwrap_or(Value::Null))
            }
            // per l'estensione ports: processi avviati da Kelbo (pid = process group) e arresto
            "processes" => {
                let st = me.lock();
                Ok(Value::Array(
                    st.processes
                        .iter()
                        .filter(|p| p.running)
                        .map(|p| {
                            let mut o = Map::new();
                            o.insert("id".into(), json!(p.id));
                            if let Some(pid) = &p.pid {
                                o.insert("pid".into(), pid.clone());
                            }
                            o.insert("project".into(), json!(p.project_label));
                            o.insert("projectId".into(), json!(p.project_id));
                            o.insert("script".into(), json!(p.script));
                            Value::Object(o)
                        })
                        .collect(),
                ))
            }
            "stopProcess" => {
                let force = js::truthy(args.get(1).and_then(|o| o.get("force")));
                let id = js::string_or_undefined(args.first());
                Ok(json!(me.stop(&id, force)))
            }
            other => Err(Error::internal(format!("servizio sconosciuto: {other}"))),
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        let me = &self.0;
        match handler {
            "projects" => Ok(json!({
                "projects": me.ctx.projects(&["node"]).iter().map(|p| {
                    let pkg = read_package(&p.path);
                    let name = pkg.as_ref().and_then(|k| k.get("name")).filter(|n| js::truthy(Some(n))).cloned().unwrap_or(Value::Null);
                    json!({
                        "id": p.id,
                        "label": p.label,
                        "path": p.path.to_string_lossy(),
                        "name": name,
                        "scripts": or_object(pkg.as_ref(), "scripts"),
                    })
                }).collect::<Vec<_>>()
            })),
            "processes" => Ok(json!({ "processes": me.public_all() })),
            "run" => {
                let id = args.get("project");
                let p = id
                    .and_then(Value::as_str)
                    .and_then(|i| me.ctx.project(i))
                    .ok_or_else(|| {
                        Error::new(
                            404,
                            "project_not_found",
                            json!({ "id": js::string_or_undefined(id) }),
                        )
                    })?;
                let (script, a) = Inner::script_args(&p, args.get("script"))?;
                let prelude = me.tunnels_prelude(&p.id);
                let uid = me.start_npm(&p, &script, a, &prelude);
                Ok(json!({ "started": true, "process": me.public(uid) }))
            }
            "stop" => {
                let id = args.get("process").cloned().unwrap_or(Value::Null);
                let key = id.as_str().unwrap_or("\u{0}");
                if !me.stop(key, false) {
                    return Err(Error::new(404, "process_not_found", json!({})));
                }
                Ok(json!({ "stopped": true, "id": id }))
            }
            "output" => {
                let key = args
                    .get("process")
                    .and_then(Value::as_str)
                    .unwrap_or("\u{0}");
                let uid = me
                    .lock()
                    .get(key)
                    .map(|p| p.uid)
                    .ok_or_else(|| Error::new(404, "process_not_found", json!({})))?;
                let lines = match args.get("lines") {
                    None => Some(100.0),
                    v => js::parse_int(v),
                };
                let n = match lines {
                    Some(n) if n != 0.0 => n,
                    _ => 100.0,
                }
                .clamp(1.0, 2000.0) as usize;
                let mut out = match me.public(uid) {
                    Value::Object(o) => o,
                    _ => return Err(Error::new(404, "process_not_found", json!({}))),
                };
                let text: String = {
                    let mut st = me.lock();
                    st.by_uid(uid)
                        .map(|p| p.logs.iter().map(|l| l.text.as_str()).collect())
                        .unwrap_or_default()
                };
                let parts: Vec<&str> = text.split('\n').collect();
                let from = parts.len().saturating_sub(n);
                out.insert("output".into(), json!(parts[from..].join("\n")));
                out.insert("truncated".into(), json!(parts.len() > n));
                Ok(Value::Object(out))
            }
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let v = self.route_inner(handler, req)?;
        Ok(self.with_ui(handler, req, v))
    }

    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        match handler {
            "processStream" => self.0.stream(req, sse),
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    fn shutdown(&self) {
        for pd in &self.0.lock().processes {
            kill_group(pd, false);
        }
    }
}

impl Npm {
    pub(crate) fn route_inner(&self, handler: &str, req: &Request) -> Result<Value> {
        let me = &self.0;
        match handler {
            "packageInfo" => {
                let p = me.project_or_404(req)?;
                if !p.path.join("package.json").exists() {
                    return Ok(
                        json!({ "name": null, "scripts": {}, "dependencies": {}, "devDependencies": {} }),
                    );
                }
                let pkg = read_package(&p.path)
                    .ok_or_else(|| Error::new(500, "package_invalid", json!({})))?;
                let or_null = |k: &str| {
                    pkg.get(k)
                        .filter(|v| js::truthy(Some(v)))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                Ok(json!({
                    "name": or_null("name"),
                    "version": or_null("version"),
                    "scripts": or_object(Some(&pkg), "scripts"),
                    "dependencies": or_object(Some(&pkg), "dependencies"),
                    "devDependencies": or_object(Some(&pkg), "devDependencies"),
                }))
            }
            // Versioni installate (da node_modules/<pkg>/package.json); nomi non validi ignorati
            "installedVersions" => {
                let p = me.project_or_404(req)?;
                let mut out = Map::new();
                for name in req.body["packages"].as_array().into_iter().flatten() {
                    let Some(name) = name.as_str().filter(|n| NPM_NAME_RE.is_match(n)) else {
                        continue;
                    };
                    let dir = name
                        .split('/')
                        .fold(p.path.join("node_modules"), |d, s| d.join(s));
                    let v = read_package(&dir)
                        .and_then(|pkg| pkg.get("version").filter(|v| js::truthy(Some(v))).cloned())
                        .unwrap_or(Value::Null);
                    out.insert(name.to_string(), v);
                }
                Ok(Value::Object(out))
            }
            // npm outdated --json esce con codice 1 se ci sono aggiornamenti: l'output resta valido
            "outdated" => {
                let p = me.project_or_404(req)?;
                let args = vec!["outdated".to_string(), "--json".to_string()];
                let out = match kelbo_ext::system::command_line("npm", &args) {
                    Ok(c) => run_output(&c, &p.path, Duration::from_secs(30)),
                    Err(_) => String::new(),
                };
                let text = if out.is_empty() { "{}" } else { out.as_str() };
                serde_json::from_str::<Value>(text)
                    .map_err(|_| Error::new(500, "outdated_invalid", json!({})))
            }
            // Tunnel collegati al progetto: { tunnels: [chiavi], available } (available: c'è l'estensione)
            "getTunnels" => {
                let p = me.project_or_404(req)?;
                let list = me
                    .linked()
                    .get(&p.id)
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!([]));
                Ok(json!({ "tunnels": list, "available": me.has_tunnels() }))
            }
            "setTunnels" => {
                let p = me.project_or_404(req)?;
                let keys = req.body.get("tunnels");
                let valid = keys.and_then(Value::as_array).filter(|a| {
                    a.len() <= MAX_TUNNELS
                        && a.iter()
                            .all(|k| k.as_str().is_some_and(|k| KEY_RE.is_match(k)))
                });
                let Some(keys) = valid else {
                    return Err(Error::new(400, "tunnel_list", json!({ "id": p.id })));
                };
                let mut list: Vec<String> = vec![];
                for k in keys.iter().filter_map(Value::as_str) {
                    if !list.iter().any(|x| x == k) {
                        list.push(k.to_string());
                    }
                }
                let available = me.has_tunnels();
                if !list.is_empty() && !available {
                    return Err(Error::new(400, "tunnels_unavailable", json!({})));
                }
                if let Some(unknown) = list.iter().find(|k| me.get_server(k).is_null()) {
                    return Err(Error::new(
                        400,
                        "tunnel_unknown",
                        json!({ "tunnel": unknown }),
                    ));
                }
                let mut all = me.linked();
                if list.is_empty() {
                    all.shift_remove(&p.id);
                } else {
                    all.insert(p.id.clone(), json!(list));
                }
                let mut values = Map::new();
                values.insert("npmTunnels".into(), Value::Object(all));
                me.ctx.config_update(values)?;
                Ok(json!({ "tunnels": list, "available": available }))
            }
            // Solo "install" o script definiti in package.json; prima i tunnel del progetto
            "runScript" => {
                let p = me.project_or_404(req)?;
                let (script, args) = Inner::script_args(&p, req.body.get("script"))?;
                let prelude = me.tunnels_prelude(&p.id);
                let uid = me.start_npm(&p, &script, args, &prelude);
                me.count_run(&p.id, &script);
                let mut st = me.lock();
                Ok(st.by_uid(uid).map(id_pid).unwrap_or(Value::Null))
            }
            // Quello che "Esegui" fa prima di uno script, per chi lo esegue altrove (l'add-on del
            // terminale): i tunnel collegati al progetto avviati. { log, failed }
            "prepare" => {
                let p = me.project_or_404(req)?;
                let log = me.tunnels_prelude(&p.id);
                let failed: Vec<&str> = log
                    .split('\n')
                    .filter_map(|l| l.strip_prefix("! "))
                    .collect();
                Ok(json!({ "log": log, "failed": failed }))
            }
            // Avvii degli script del progetto: { <script>: { count, last } }
            "usage" => {
                let p = me.project_or_404(req)?;
                let scripts = me
                    .read_usage()
                    .get(&p.id)
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!({}));
                Ok(json!({ "scripts": scripts }))
            }
            // npm update <pkg>: solo pacchetti dichiarati in package.json
            "updatePackage" => {
                let p = me.project_or_404(req)?;
                let name = req.body.get("package");
                let pkg = read_package(&p.path);
                let declared = |n: &str| {
                    ["dependencies", "devDependencies"].iter().any(|k| {
                        pkg.as_ref()
                            .and_then(|p| p.get(*k))
                            .is_some_and(|d| d.is_object() && has_own(d, n))
                    })
                };
                let Some(n) = name
                    .and_then(Value::as_str)
                    .filter(|n| NPM_NAME_RE.is_match(n) && declared(n))
                else {
                    return Err(Error::new(
                        400,
                        "package_not_declared",
                        json!({ "name": js::string_or_undefined(name) }),
                    ));
                };
                let uid = me.start_npm(
                    &p,
                    &format!("update {n}"),
                    vec!["update".into(), n.into()],
                    "",
                );
                let mut st = me.lock();
                Ok(st.by_uid(uid).map(id_pid).unwrap_or(Value::Null))
            }
            "listProcesses" => Ok(Value::Array(me.public_all())),
            "stopProcess" => {
                if !me.stop(req.param("id"), false) {
                    return Err(Error::new(404, "process_not_found", json!({})));
                }
                Ok(json!({ "ok": true }))
            }
            "restartProcess" => {
                let (uid, project) = {
                    let mut st = me.lock();
                    let pd = st
                        .get(req.param("id"))
                        .ok_or_else(|| Error::new(404, "process_not_found", json!({})))?;
                    (pd.uid, pd.project_id.clone())
                };
                let p = me
                    .ctx
                    .project(&project)
                    .ok_or_else(|| Error::new(400, "project_gone", json!({})))?;
                let prelude = me.tunnels_prelude(&p.id); // prima di fermarlo: intanto continua a girare
                {
                    let mut st = me.lock();
                    if let Some(pd) = st.by_uid(uid) {
                        kill_group(pd, false);
                    }
                }
                me.spawn_npm(uid, &p.path, &format!("\n--- ↻ ---\n{prelude}"));
                let mut st = me.lock();
                let mut o = Map::new();
                o.insert("ok".into(), json!(true));
                if let Some(pid) = st.by_uid(uid).and_then(|pd| pd.pid.clone()) {
                    o.insert("pid".into(), pid);
                }
                Ok(Value::Object(o))
            }
            // Toglie dalla lista un processo già terminato
            "dismissProcess" => {
                {
                    let mut st = me.lock();
                    let i = st
                        .processes
                        .iter()
                        .position(|p| p.id == req.param("id"))
                        .ok_or_else(|| Error::new(404, "process_not_found", json!({})))?;
                    if st.processes[i].running {
                        return Err(Error::new(409, "process_running", json!({})));
                    }
                    let mut pd = st.processes.remove(i);
                    wake(&mut pd);
                }
                me.notify();
                Ok(json!({ "ok": true }))
            }
            "processLogs" => {
                let mut st = me.lock();
                let pd = st
                    .get(req.param("id"))
                    .ok_or_else(|| Error::new(404, "process_not_found", json!({})))?;
                let from = pd.logs.len().saturating_sub(LOGS_SHOWN);
                let logs: Vec<Value> = pd.logs[from..]
                    .iter()
                    .map(|l| json!({ "ts": l.ts, "seq": l.seq, "text": l.text }))
                    .collect();
                Ok(json!({ "running": pd.running, "exitCode": pd.exit_code, "logs": logs }))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }
}

/// `execFileSync(cmd, args, { cwd, timeout, stdio: ['ignore', 'pipe', 'ignore'] })`: stdout,
/// anche se il comando esce con codice ≠ 0 o scade
fn run_output(c: &kelbo_ext::system::CommandLine, cwd: &Path, timeout: Duration) -> String {
    let (tx, rx) = channel();
    let buf = Arc::new(Mutex::new(String::new()));
    let b = buf.clone();
    let opts = Options {
        cwd: Some(cwd),
        group: false,
        shell: c.shell,
        no_stderr: true,
        env: &[],
    };
    let proc = process::spawn_with(
        &c.command,
        &c.args,
        opts,
        move |t| b.lock().expect("out").push_str(&t),
        move |_| {
            let _ = tx.send(());
        },
    );
    let Ok(proc) = proc else { return String::new() };
    if rx.recv_timeout(timeout).is_err() {
        proc.kill(false);
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
    buf.lock().expect("out").clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_e_pacchetti() {
        assert!(validate(&json!({ "p1": ["a", "b"] })).is_ok());
        assert_eq!(validate(&json!([])).unwrap_err().name, "not_an_object");
        assert_eq!(
            validate(&json!({ "p 1": [] })).unwrap_err().name,
            "project_id"
        );
        assert_eq!(
            validate(&json!({ "p": ["a", "a"] })).unwrap_err().name,
            "tunnel_list"
        );
        assert_eq!(
            validate(&json!({ "p": "a" })).unwrap_err().name,
            "tunnel_list"
        );
        assert!(has_own(&json!({ "dev": 1 }), "dev") && !has_own(&json!({}), "toString"));
        assert!(has_own(&json!(["x"]), "0") && !has_own(&json!(["x"]), "00"));
        assert!(NPM_NAME_RE.is_match("@scope/pkg") && !NPM_NAME_RE.is_match("../x"));
    }
}
