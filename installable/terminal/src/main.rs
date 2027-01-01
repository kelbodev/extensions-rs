//! Terminale: shell vere in uno pseudo-terminale (portable-pty), nella cartella di un progetto o
//! nella home. Le sessioni restano vive finché Kelbo gira: l'output recente si conserva e si
//! rimanda a chi si ricollega (pagina ricaricata, più finestre). xterm.js è servito da qui
//! (`vendor/`, niente CDN, funziona anche offline). Stesse risposte della versione JavaScript
//! (1.2.0), chiavi JSON nello stesso ordine.
#![allow(clippy::result_large_err)]
use kelbo_ext::{Body, Ctx, Error, Extension, Request, Result, Service, Sse, Value, js, json};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_SESSIONS: usize = 20;
/// output conservato per sessione (caratteri)
const MAX_BUFFER: usize = 512 * 1024;
const MAX_INPUT: usize = 64 * 1024;
/// output raccolto prima di mandarlo (meno eventi, stesso flusso)
const FLUSH: Duration = Duration::from_millis(8);
const VENDOR: [(&str, &str); 3] = [
    ("xterm.mjs", "text/javascript"),
    ("xterm.css", "text/css"),
    ("addon-fit.mjs", "text/javascript"),
];

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

#[cfg(windows)]
const PLATFORM: &str = "win32";
#[cfg(target_os = "macos")]
const PLATFORM: &str = "darwin";
#[cfg(all(unix, not(target_os = "macos")))]
const PLATFORM: &str = "linux";

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[derive(Clone)]
struct Shell {
    path: String,
    name: String,
}

/// shell installate: quella dell'utente per prima
fn shells() -> Vec<Shell> {
    let mut out: Vec<Shell> = vec![];
    let mut add = |p: Option<String>, name: Option<&str>| {
        let Some(p) = p.filter(|p| !p.is_empty()) else {
            return;
        };
        if out.iter().any(|s| s.path == p) || !Path::new(&p).exists() {
            return;
        }
        let name = name.map(String::from).unwrap_or_else(|| {
            Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        out.push(Shell { path: p, name });
    };
    if cfg!(windows) {
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let join = |parts: &[&str]| {
            let mut p = PathBuf::from(&sys);
            p.extend(parts);
            p.to_string_lossy().into_owned()
        };
        add(
            Some(join(&[
                "System32",
                "WindowsPowerShell",
                "v1.0",
                "powershell.exe",
            ])),
            Some("PowerShell"),
        );
        for dir in std::env::var("PATH").unwrap_or_default().split(';') {
            add(
                Some(
                    Path::new(dir)
                        .join("pwsh.exe")
                        .to_string_lossy()
                        .into_owned(),
                ),
                Some("PowerShell 7"),
            );
        }
        add(
            Some(std::env::var("ComSpec").unwrap_or_else(|_| join(&["System32", "cmd.exe"]))),
            Some("cmd"),
        );
        add(
            Some("C:\\Program Files\\Git\\bin\\bash.exe".into()),
            Some("Git Bash"),
        );
    } else {
        add(std::env::var("SHELL").ok(), None);
        for p in [
            "/bin/zsh",
            "/bin/bash",
            "/usr/bin/fish",
            "/opt/homebrew/bin/fish",
            "/usr/local/bin/fish",
            "/bin/sh",
        ] {
            add(Some(p.into()), None);
        }
    }
    out
}

/// `Number(v)` intero tra 2 e `max`
fn size(v: Option<&Value>, max: i64) -> Option<i64> {
    let n = js::number(Some(v.unwrap_or(&Value::Null)))?;
    (n.fract() == 0.0 && n >= 2.0 && n <= max as f64).then_some(n as i64)
}

/// `[\u0000-\u001f\u007f]`
fn has_ctrl(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

fn base36(mut n: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = vec![];
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).expect("ascii")
}

/// Le ultime `max` unità UTF-16 di `s` (`s.slice(-max)`), senza spezzare un carattere
fn tail(s: &mut String, max: usize) {
    let len = js::length(s);
    if len <= max {
        return;
    }
    let mut drop = len - max;
    let mut cut = 0;
    for c in s.chars() {
        if drop == 0 {
            break;
        }
        drop = drop.saturating_sub(c.len_utf16());
        cut += c.len_utf8();
    }
    s.drain(..cut);
}

/// Decodifica UTF-8 a pezzi: una sequenza tagliata a metà aspetta il pezzo dopo
#[derive(Default)]
struct Utf8 {
    rest: Vec<u8>,
}

impl Utf8 {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.rest.extend_from_slice(chunk);
        let mut keep = 0;
        // al massimo 3 byte di una sequenza incompleta in fondo
        for back in 1..=self.rest.len().min(3) {
            let b = self.rest[self.rest.len() - back];
            if b & 0xC0 == 0x80 {
                continue;
            }
            let need = match b {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 0,
            };
            if need > back {
                keep = back;
            }
            break;
        }
        let tail = self.rest.split_off(self.rest.len() - keep);
        let out = String::from_utf8_lossy(&self.rest).into_owned();
        self.rest = tail;
        out
    }
}

/// Un evento per chi è collegato allo stream di una sessione
enum Event {
    Data(String),
    Exit(Value),
    Closed,
}

struct State {
    title: String,
    cols: i64,
    rows: i64,
    buffer: String,
    exited: bool,
    exit_code: Value,
    listeners: Vec<Arc<dyn Sse>>,
}

struct Session {
    id: String,
    pid: Value,
    shell: String,
    cwd: String,
    project_id: Value,
    tag: Value,
    created_at: String,
    master: Mutex<Box<dyn MasterPty + Send>>,
    /// coda verso il pty: la scrive un thread suo, così l'input non aspetta mai che il programma
    /// legga (il buffer del pty è piccolo, su macOS circa 1 KB), come node-pty
    writer: Mutex<Sender<Vec<u8>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    state: Mutex<State>,
}

impl Session {
    fn info(&self) -> Value {
        let st = self.state.lock().expect("sessione");
        self.info_of(&st)
    }
    fn info_of(&self, st: &State) -> Value {
        json!({
            "id": self.id, "title": st.title, "tag": self.tag, "shell": self.shell, "cwd": self.cwd,
            "projectId": self.project_id, "cols": st.cols, "rows": st.rows, "exited": st.exited,
            "exitCode": st.exit_code, "createdAt": self.created_at, "pid": self.pid,
        })
    }
    fn broadcast(st: &mut State, ev: Event) {
        st.listeners.retain(|l| match &ev {
            Event::Data(d) => l.send("data", json!(d)),
            Event::Exit(c) => l.send("exit", c.clone()),
            Event::Closed => {
                l.send("closed", Value::Null);
                l.end();
                false
            }
        });
    }
    fn write(&self, data: &str) {
        let _ = self
            .writer
            .lock()
            .expect("pty")
            .send(data.as_bytes().to_vec());
    }
}

/// Cosa arriva al thread che raccoglie l'output di una sessione
enum Pty {
    Data(Vec<u8>),
    Eof,
    Exit(Value),
}

/// Raccoglie l'output (a gruppi di 8 ms), lo conserva e lo manda a chi è collegato; all'uscita
/// della shell l'output rimasto e poi `exit`
fn pump(s: Arc<Session>, rx: mpsc::Receiver<Pty>, first: Option<Sender<()>>) {
    let mut dec = Utf8::default();
    let mut first = first;
    let mut exit: Option<Value> = None;
    let mut eof = false;
    let flush = |pending: &mut String| {
        if pending.is_empty() {
            return;
        }
        let data = std::mem::take(pending);
        let mut st = s.state.lock().expect("sessione");
        st.buffer.push_str(&data);
        tail(&mut st.buffer, MAX_BUFFER);
        Session::broadcast(&mut st, Event::Data(data));
    };
    let mut pending = String::new();
    loop {
        match rx.recv() {
            Ok(Pty::Data(d)) => {
                if let Some(f) = first.take() {
                    let _ = f.send(());
                }
                pending.push_str(&dec.push(&d));
                // il resto del gruppo: quello che arriva entro 8 ms
                let end = Instant::now() + FLUSH;
                loop {
                    let left = end.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(Pty::Data(d)) => pending.push_str(&dec.push(&d)),
                        Ok(Pty::Eof) => {
                            eof = true;
                            break;
                        }
                        Ok(Pty::Exit(c)) => {
                            exit = Some(c);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                flush(&mut pending);
            }
            Ok(Pty::Eof) | Err(_) => eof = true,
            Ok(Pty::Exit(c)) => exit = Some(c),
        }
        // fine del pty: l'uscita della shell arriva subito dopo
        if eof && exit.is_none() {
            exit = Some(
                rx.iter()
                    .find_map(|m| match m {
                        Pty::Exit(c) => Some(c),
                        _ => None,
                    })
                    .unwrap_or(Value::Null),
            );
        }
        if let Some(code) = exit {
            if !eof {
                continue_drain(&rx, &mut dec, &mut pending);
            }
            flush(&mut pending);
            let mut st = s.state.lock().expect("sessione");
            st.exited = true;
            st.exit_code = code.clone();
            Session::broadcast(&mut st, Event::Exit(code));
            return;
        }
    }
}

/// Dopo l'uscita: l'output già letto dal pty (fino a una pausa di 150 ms o alla fine)
fn continue_drain(rx: &mpsc::Receiver<Pty>, dec: &mut Utf8, pending: &mut String) {
    while let Ok(m) = rx.recv_timeout(Duration::from_millis(150)) {
        match m {
            Pty::Data(d) => pending.push_str(&dec.push(&d)),
            Pty::Eof => break,
            Pty::Exit(_) => {}
        }
    }
}

// ---- programma avviato da un'altra estensione (servizio openSession): argomenti e ambiente
// espliciti, senza passare dal parsing della shell (un pre-prompt con virgolette e a capo arriva
// com'è) ----

const MAX_ARGS: usize = 64;
const MAX_ARGV_LEN: usize = 256 * 1024;
const MAX_ENV: usize = 32;
const MAX_ENV_VALUE: usize = 32 * 1024;

struct Exec {
    argv: Vec<String>,
    env: Vec<(String, String)>,
}

/// Variabile d'ambiente che un'altra estensione può impostare: un nome da shell, non quelle che
/// cambiano quale codice si carica o dove si cercano i comandi
fn env_name_ok(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        && !["LD_", "DYLD_"]
            .iter()
            .any(|p| k.to_ascii_uppercase().starts_with(p))
        && !["PATH", "PATHEXT", "COMSPEC", "SHELL", "HOME", "USERPROFILE"]
            .contains(&k.to_ascii_uppercase().as_str())
}

fn check_exec(b: &Value) -> Result<Exec> {
    let bad = || err(400, "exec_invalid");
    let list = b
        .get("argv")
        .and_then(Value::as_array)
        .filter(|a| (1..=MAX_ARGS).contains(&a.len()))
        .ok_or_else(bad)?;
    let mut argv = Vec::new();
    let mut total = 0;
    for (i, a) in list.iter().enumerate() {
        let a = a.as_str().ok_or_else(bad)?;
        total += a.len();
        if a.contains('\0') || (i == 0 && (a.trim().is_empty() || a.len() > 1024 || has_ctrl(a))) {
            return Err(bad());
        }
        argv.push(a.to_string());
    }
    if total > MAX_ARGV_LEN {
        return Err(bad());
    }
    let mut env = Vec::new();
    match b.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) if m.len() <= MAX_ENV => {
            for (k, v) in m {
                let v = v.as_str().ok_or_else(bad)?;
                if !env_name_ok(k) || v.len() > MAX_ENV_VALUE || v.contains('\0') {
                    return Err(bad());
                }
                env.push((k.clone(), v.to_string()));
            }
        }
        Some(_) => return Err(bad()),
    }
    Ok(Exec { argv, env })
}

struct Terminal {
    ctx: Arc<dyn Ctx>,
    sessions: Mutex<Vec<Arc<Session>>>,
    seq: AtomicU64,
}

impl Terminal {
    fn session_or_404(&self, id: &str) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .expect("sessioni")
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| err(404, "session_not_found"))
    }

    fn create(&self, b: &Value, exec: Option<Exec>) -> Result<Arc<Session>> {
        let get = |k: &str| b.get(k).filter(|v| !v.is_null());
        if let Some(t) = get("title") {
            let ok = t.as_str().is_some_and(|t| {
                let t = js::trim(t);
                (1..=80).contains(&js::length(t)) && !has_ctrl(t)
            });
            if !ok {
                return Err(err(400, "title_invalid"));
            }
        }
        if let Some(t) = get("tag") {
            let ok = t.as_str().is_some_and(|t| {
                (1..=60).contains(&t.len())
                    && t.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || b":_-".contains(&c)
                    })
            });
            if !ok {
                return Err(err(400, "tag_invalid"));
            }
        }
        if self.sessions.lock().expect("sessioni").len() >= MAX_SESSIONS {
            return Err(Error::new(429, "too_many", json!({ "max": MAX_SESSIONS })));
        }
        let mut cwd = home();
        let mut project = None;
        if let Some(pid) = get("projectId").filter(|v| *v != "") {
            let id = js::string(Some(pid));
            let p = self
                .ctx
                .project(&id)
                .ok_or_else(|| Error::new(404, "project_not_found", json!({ "project": id })))?;
            if !p.path.exists() {
                return Err(Error::new(
                    404,
                    "folder_missing",
                    json!({ "path": p.path.to_string_lossy() }),
                ));
            }
            cwd = p.path.clone();
            project = Some(p);
        }
        let available = shells();
        let sh = match get("shell") {
            None => available.first().cloned(),
            Some(s) => available
                .iter()
                .find(|x| Some(x.path.as_str()) == s.as_str())
                .cloned(),
        };
        let Some(sh) = sh else {
            return Err(Error::new(
                400,
                "shell_invalid",
                json!({ "shell": js::string(get("shell")) }),
            ));
        };
        let command = match get("command") {
            None => None,
            Some(Value::String(c)) if js::length(c) <= 2000 && !c.contains(['\r', '\n']) => {
                Some(c.clone()).filter(|c| !c.is_empty())
            }
            Some(_) => return Err(err(400, "command_invalid")),
        };
        let cols = size(b.get("cols"), 500).unwrap_or(100);
        let rows = size(b.get("rows"), 300).unwrap_or(30);

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(Error::internal)?;
        let mut cmd = match &exec {
            // il programma al posto della shell; su Unix dalla shell di login (il PATH e l'ambiente
            // dell'utente, come dal suo terminale) con exec e gli argomenti passati come sono
            Some(x) if cfg!(windows) => {
                let mut c = CommandBuilder::new(&x.argv[0]);
                c.args(&x.argv[1..]);
                c
            }
            Some(x) => {
                let mut c = CommandBuilder::new(&sh.path);
                let fish = sh.name == "fish" || sh.path.ends_with("/fish");
                c.args([
                    "-l",
                    "-c",
                    if fish {
                        "exec $argv"
                    } else {
                        "exec \"$0\" \"$@\""
                    },
                ]);
                c.args(&x.argv);
                c
            }
            None => {
                let mut c = CommandBuilder::new(&sh.path);
                if !cfg!(windows) {
                    c.arg("-l");
                }
                c
            }
        };
        cmd.cwd(&cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "Kelbo");
        for (k, v) in exec.iter().flat_map(|x| &x.env) {
            cmd.env(k, v);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(Error::internal)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(Error::internal)?;
        let mut pty_in = pair.master.take_writer().map_err(Error::internal)?;
        let (writer, input) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for data in input {
                if pty_in
                    .write_all(&data)
                    .and_then(|_| pty_in.flush())
                    .is_err()
                {
                    return;
                }
            }
        });
        let killer = child.clone_killer();
        let pid = child.process_id().map(Value::from).unwrap_or(Value::Null);

        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("t{}{}", base36(kelbo_ext::now_ms() as u64), base36(n));
        let title = match get("title").and_then(Value::as_str) {
            Some(t) => js::trim(t).to_string(),
            None => match &project {
                Some(p) => format!("{} · {}", p.label, sh.name),
                None => format!("{} · ~", sh.name),
            },
        };
        let s = Arc::new(Session {
            id,
            pid,
            shell: sh.name.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            project_id: project
                .as_ref()
                .map(|p| json!(p.id))
                .filter(|v| v != "")
                .unwrap_or(Value::Null),
            tag: get("tag").cloned().unwrap_or(Value::Null),
            created_at: kelbo_ext::iso_now(),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            killer: Mutex::new(killer),
            state: Mutex::new(State {
                title,
                cols,
                rows,
                buffer: String::new(),
                exited: false,
                exit_code: Value::Null,
                listeners: vec![],
            }),
        });

        let (tx, rx) = mpsc::channel();
        let out = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.send(Pty::Data(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = out.send(Pty::Eof);
        });
        std::thread::spawn(move || {
            let code = child
                .wait()
                .map(|st| Value::from(st.exit_code()))
                .unwrap_or(Value::Null);
            let _ = tx.send(Pty::Exit(code));
        });
        // comando da eseguire appena la shell è pronta (aperto da un'altra estensione): al primo
        // output (il prompt); scritto prima, il terminale lo scarterebbe mentre la shell si prepara
        let first = command.map(|command| {
            let (ftx, frx) = mpsc::channel::<()>();
            let s = s.clone();
            std::thread::spawn(move || {
                if frx.recv_timeout(Duration::from_millis(2000)).is_ok() {
                    std::thread::sleep(Duration::from_millis(60));
                }
                if !s.state.lock().expect("sessione").exited {
                    s.write(&format!("{command}\r"));
                }
            });
            ftx
        });
        let pumped = s.clone();
        std::thread::spawn(move || pump(pumped, rx, first));
        self.sessions.lock().expect("sessioni").push(s.clone());
        Ok(s)
    }

    fn close(&self, s: &Arc<Session>) {
        {
            let mut st = s.state.lock().expect("sessione");
            if !st.exited {
                let _ = s.killer.lock().expect("kill").kill();
            }
            Session::broadcast(&mut st, Event::Closed);
            st.listeners.clear();
        }
        self.sessions
            .lock()
            .expect("sessioni")
            .retain(|x| !Arc::ptr_eq(x, s));
    }
}

impl Extension for Terminal {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "info", "list", "create", "stream", "input", "resize", "rename", "close", "vendor",
        ]
    }

    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "openSession",
                is_async: false,
            },
            Service {
                name: "sessions",
                is_async: false,
            },
            Service {
                name: "closeSession",
                is_async: false,
            },
        ]
    }

    /// `openSession({ projectId, title?, tag?, cols?, rows?, argv, env? })`: una sessione che esegue
    /// un programma (un agente) al posto della shell; torna `info()` della sessione, che la pagina
    /// mostra con le rotte di sempre (TERMINAL.md)
    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        match name {
            "openSession" => {
                let b = args
                    .first()
                    .filter(|v| v.is_object())
                    .ok_or_else(|| err(400, "exec_invalid"))?;
                if b.get("command").is_some_and(|v| !v.is_null()) {
                    return Err(err(400, "exec_invalid"));
                }
                let exec = check_exec(b)?;
                Ok(self.create(b, Some(exec))?.info())
            }
            // `sessions()`: le sessioni aperte, come GET /sessions
            "sessions" => {
                let list: Vec<Value> = self
                    .sessions
                    .lock()
                    .expect("sessioni")
                    .iter()
                    .map(|s| s.info())
                    .collect();
                Ok(json!(list))
            }
            // `closeSession(id)`: chiude una sessione; una che non c'è più non è un errore
            "closeSession" => {
                let id = args.first().and_then(Value::as_str).unwrap_or("");
                if let Ok(s) = self.session_or_404(id) {
                    self.close(&s);
                }
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::internal("servizio sconosciuto")),
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let b = &req.body;
        match handler {
            "info" => {
                let shells: Vec<Value> = shells()
                    .into_iter()
                    .map(|s| json!({ "path": s.path, "name": s.name }))
                    .collect();
                Ok(
                    json!({ "available": true, "error": null, "shells": shells, "platform": PLATFORM,
                    "home": home().to_string_lossy() }),
                )
            }
            "list" => {
                let list: Vec<Value> = self
                    .sessions
                    .lock()
                    .expect("sessioni")
                    .iter()
                    .map(|s| s.info())
                    .collect();
                Ok(json!({ "sessions": list }))
            }
            "create" => {
                let empty = json!({});
                let body = if b.is_object() { b } else { &empty };
                Ok(json!({ "session": self.create(body, None)?.info() }))
            }
            "input" => {
                let s = self.session_or_404(req.param("id"))?;
                let Some(data) = b
                    .get("data")
                    .and_then(Value::as_str)
                    .filter(|d| js::length(d) <= MAX_INPUT)
                else {
                    return Err(err(400, "input_invalid"));
                };
                if !s.state.lock().expect("sessione").exited {
                    s.write(data);
                }
                Ok(json!({ "ok": true }))
            }
            "resize" => {
                let s = self.session_or_404(req.param("id"))?;
                let (Some(c), Some(r)) = (size(b.get("cols"), 500), size(b.get("rows"), 300))
                else {
                    return Err(err(400, "size_invalid"));
                };
                let mut st = s.state.lock().expect("sessione");
                if !st.exited && (c != st.cols || r != st.rows) {
                    let _ = s.master.lock().expect("pty").resize(PtySize {
                        rows: r as u16,
                        cols: c as u16,
                        pixel_width: 0,
                        pixel_height: 0,
                    });
                }
                st.cols = c;
                st.rows = r;
                Ok(json!({ "ok": true }))
            }
            "rename" => {
                let s = self.session_or_404(req.param("id"))?;
                let title = js::trim(&js::string(b.get("title"))).to_string();
                if title.is_empty()
                    || js::length(&title) > 80
                    || title.chars().any(|c| (c as u32) < 0x20)
                {
                    return Err(err(400, "title_invalid"));
                }
                let mut st = s.state.lock().expect("sessione");
                st.title = title;
                Ok(json!({ "session": s.info_of(&st) }))
            }
            "close" => {
                let s = self.session_or_404(req.param("id"))?;
                self.close(&s);
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    // SSE: l'output conservato, poi quello nuovo; exit quando la shell finisce
    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        if handler != "stream" {
            return Err(Error::internal(format!("gestore sconosciuto: {handler}")));
        }
        let s = self.session_or_404(req.param("id"))?;
        let mut st = s.state.lock().expect("sessione");
        sse.send("init", s.info_of(&st));
        if !st.buffer.is_empty() {
            sse.send("data", json!(st.buffer));
        }
        if st.exited {
            sse.send("exit", st.exit_code.clone());
        }
        st.listeners.push(sse);
        Ok(())
    }

    // xterm.js dai file dell'estensione
    fn download(&self, handler: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        if handler != "vendor" {
            return Err(Error::internal(format!("gestore sconosciuto: {handler}")));
        }
        let file = req.param("file");
        let Some((name, mime)) = VENDOR.iter().find(|(n, _)| *n == file) else {
            return Err(err(404, "file_not_found"));
        };
        let bytes = std::fs::read(self.ctx.dir().join("vendor").join(name))?;
        body.head(
            200,
            vec![
                ("Content-Type".into(), format!("{mime}; charset=utf-8")),
                ("Cache-Control".into(), "public, max-age=86400".into()),
                ("Content-Length".into(), bytes.len().to_string()),
            ],
        );
        body.write(&bytes);
        Ok(())
    }

    // per il dialogo di aggiornamento e il riavvio: le shell aperte si chiudono
    fn has_running(&self) -> bool {
        true
    }
    fn running(&self) -> Vec<Value> {
        self.sessions
            .lock()
            .expect("sessioni")
            .iter()
            .filter_map(|s| {
                let st = s.state.lock().expect("sessione");
                (!st.exited)
                    .then(|| json!({ "key": "running.session", "params": { "title": st.title } }))
            })
            .collect()
    }
    fn shutdown(&self) {
        let all: Vec<_> = self.sessions.lock().expect("sessioni").clone();
        for s in all {
            self.close(&s);
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Terminal {
            ctx,
            sessions: Mutex::new(vec![]),
            seq: AtomicU64::new(0),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_a_pezzi_e_coda() {
        let mut d = Utf8::default();
        let bytes = "aè😀".as_bytes();
        assert_eq!(d.push(&bytes[..2]), "a");
        assert_eq!(d.push(&bytes[2..4]), "è");
        assert_eq!(d.push(&bytes[4..6]), "");
        assert_eq!(d.push(&bytes[6..]), "😀");
        let mut s = "ab😀c".to_string();
        tail(&mut s, 3);
        assert_eq!(s, "😀c");
        let mut s = "ab😀c".to_string();
        tail(&mut s, 2);
        assert_eq!(s, "c");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }

    #[test]
    fn programma_controllato() {
        let x = check_exec(&json!({ "argv": ["claude", "a \"b\"\nc"], "env": { "KELBO_X": "1" } }))
            .unwrap();
        assert_eq!(x.argv[1], "a \"b\"\nc");
        assert_eq!(x.env, vec![("KELBO_X".to_string(), "1".to_string())]);
        for bad in [
            json!({ "argv": [] }),
            json!({ "argv": [""] }),
            json!({ "argv": ["a\nb"] }),
            json!({ "argv": ["a", "x\0"] }),
            json!({ "argv": ["a"], "env": { "LD_PRELOAD": "x" } }),
            json!({ "argv": ["a"], "env": { "PATH": "/tmp" } }),
            json!({ "argv": ["a"], "env": { "A-B": "x" } }),
            json!({ "argv": ["a"], "env": { "A": 1 } }),
        ] {
            assert!(check_exec(&bad).is_err(), "{bad}");
        }
    }
}
