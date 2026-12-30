//! Language server dei file dell'editor (capability "language-server", vedi LSP.md): un processo
//! per progetto e provider, avviato al primo file aperto che lo riguarda e fermato dopo un po' che
//! nessuno lo usa. Qui il protocollo (JSON-RPC su stdio, Content-Length), il testo dei file
//! aperti tenuto allineato a quello dell'editor (anche non salvato) e le richieste ammesse dal
//! frontend, con i percorsi sempre relativi al progetto e controllati come nel resto dell'editor.
//! I provider restano estensioni JavaScript: `extensions`, `applies`, `start` e `languageId`
//! arrivano con `provider_invoke`.
use crate::{Resolved, err, num, project, resolve};
use kelbo_ext::{Ctx, Error, Map, Request, Result, Sse, Value, js, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const CAPABILITY: &str = "language-server";
const INIT_TIMEOUT: Duration = Duration::from_secs(60); // avvio e initialize
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_STOP: Duration = Duration::from_secs(15 * 60); // fermo dopo un quarto d'ora senza richieste
const UNAVAILABLE_TTL: Duration = Duration::from_secs(30); // "non disponibile" ricordato per un po'
const CRASH_WINDOW: Duration = Duration::from_secs(3 * 60);
const CRASH_MAX: usize = 3;
const MAX_DIAG: usize = 500;
const MAX_REFS: usize = 1000;
const MAX_LOG: usize = 40;
const MAX_SYMBOLS: usize = 5000;
const MAX_HINTS: usize = 2000;

// linguaggio LSP dall'estensione del file, se il provider non lo dice
const LANGUAGE_IDS: [(&str, &str); 26] = [
    (".ts", "typescript"),
    (".mts", "typescript"),
    (".cts", "typescript"),
    (".tsx", "typescriptreact"),
    (".js", "javascript"),
    (".mjs", "javascript"),
    (".cjs", "javascript"),
    (".jsx", "javascriptreact"),
    (".html", "html"),
    (".htm", "html"),
    (".vue", "vue"),
    (".svelte", "svelte"),
    (".php", "php"),
    (".phtml", "php"),
    (".css", "css"),
    (".scss", "scss"),
    (".less", "less"),
    (".json", "json"),
    (".yaml", "yaml"),
    (".yml", "yaml"),
    (".py", "python"),
    (".go", "go"),
    (".rs", "rust"),
    (".java", "java"),
    (".cs", "csharp"),
    (".rb", "ruby"),
];

// richieste che il frontend può fare
const POSITION_METHODS: [&str; 8] = [
    "textDocument/completion",
    "textDocument/hover",
    "textDocument/signatureHelp",
    "textDocument/definition",
    "textDocument/typeDefinition",
    "textDocument/references",
    "textDocument/prepareRename",
    "textDocument/rename",
];
const OTHER_METHODS: [&str; 6] = [
    "completionItem/resolve",
    "textDocument/inlayHint",
    "textDocument/documentSymbol",
    "textDocument/codeAction",
    "codeAction/resolve",
    "workspace/executeCommand",
];
const CODE_ACTION_KINDS: [&str; 10] = [
    "",
    "quickfix",
    "refactor",
    "refactor.extract",
    "refactor.inline",
    "refactor.rewrite",
    "refactor.move",
    "source",
    "source.organizeImports",
    "source.fixAll",
];

/// `s.slice(0, n)` in unità UTF-16 (senza spezzare un carattere)
fn slice(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

fn ext_of(file: &str) -> String {
    // path.extname: dall'ultimo punto del nome (non iniziale)
    let name = file.rsplit(['/', '\\']).next().unwrap_or("");
    match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

fn to_uri(abs: &Path) -> String {
    url::Url::from_file_path(abs)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", abs.to_string_lossy()))
}

fn inside(root: &Path, abs: &Path) -> bool {
    let (r, a) = (root.to_string_lossy(), abs.to_string_lossy());
    let sep = std::path::MAIN_SEPARATOR;
    if cfg!(windows) {
        let (r, a) = (r.to_lowercase(), a.to_lowercase());
        a == r || a.starts_with(&format!("{r}{sep}"))
    } else {
        a == r || a.starts_with(&format!("{r}{sep}"))
    }
}

/// URI del server → `{ path }` dentro il progetto o `{ outside }` (percorso assoluto)
fn from_uri(root: &Path, uri: Option<&Value>) -> Map<String, Value> {
    let mut m = Map::new();
    let text = js::string_or_undefined(uri);
    let abs = url::Url::parse(&text)
        .ok()
        .filter(|u| u.scheme() == "file")
        .and_then(|u| u.to_file_path().ok());
    let Some(abs) = abs else {
        m.insert("outside".into(), json!(text));
        return m;
    };
    let real = std::fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
    for p in [&abs, &real] {
        if inside(root, p) {
            let rel = p
                .strip_prefix(root)
                .map(|r| {
                    r.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            m.insert("path".into(), json!(rel));
            return m;
        }
    }
    m.insert("outside".into(), json!(abs.to_string_lossy()));
    m
}

fn title_of(title: &Value) -> Value {
    match title {
        Value::String(_) | Value::Object(_) | Value::Array(_) => title.clone(),
        _ => Value::Null,
    }
}

/// motivo di "non disponibile" o di un errore: `{ error, code?, params? }` come gli errori di Kelbo
/// (ctx.error del provider, tradotto dal frontend con il suo catalogo) o un testo così com'è
fn reason_of(v: &Value) -> Value {
    let error = |message: String, code: Option<&Value>, params: Option<&Value>| {
        let mut m = Map::new();
        m.insert("error".into(), json!(slice(&message, 2000)));
        if let Some(Value::String(c)) = code
            && c.contains('.')
        {
            m.insert("code".into(), json!(c));
        }
        if let Some(Value::Object(p)) = params
            && !p.is_empty()
        {
            m.insert("params".into(), Value::Object(p.clone()));
        }
        Value::Object(m)
    };
    match v {
        Value::String(s) => json!({ "error": slice(s, 2000) }),
        // un Error (ctx.error del provider): il messaggio in $error
        Value::Object(o) if o.get("$error").is_some_and(Value::is_string) => {
            error(js::string(o.get("$error")), o.get("code"), o.get("params"))
        }
        Value::Object(o) if o.get("error").is_some_and(Value::is_string) => {
            error(js::string(o.get("error")), o.get("code"), o.get("params"))
        }
        _ => Value::Null,
    }
}

/// errore di una chiamata a un provider (`{ error }` di provider.invoke) → motivo
fn invoke_reason(e: &Value) -> Value {
    if let Some(api) = e.get("api") {
        return reason_of(api);
    }
    if let Some(db) = e.get("db") {
        return reason_of(&json!({ "error": js::string(db.get("message")), "code": db["code"] }));
    }
    if let Some(k) = e.get("keyed").or_else(|| e.get("ddl")) {
        return json!({ "error": js::string(k.get("key")) });
    }
    json!({ "error": js::string(Some(e)) })
}

struct Doc {
    version: u64,
    result_id: Option<Value>,
    id: u64,
}

struct Notice {
    message: String,
    at: Instant,
}

struct Inner {
    state: &'static str,
    error: Value,
    caps: Option<Value>,
    docs: Vec<(String, Doc)>,
    diagnostics: Map<String, Value>,
    raw_diagnostics: Map<String, Value>,
    edits: Option<Vec<Value>>,
    edits_refused: bool,
    settings: Value,
    log: Vec<String>,
    last_use: Instant,
    stopping: bool,
    exited: bool,
    progress: Vec<(String, Value)>,
    progress_gen: u64,
    progress_timer: bool,
    pull_gen: u64,
    last_notice: Option<Notice>,
    offered: Vec<String>,
}

type Reply = std::result::Result<Value, (String, bool)>;

pub struct Server {
    key: String,
    project_id: String,
    root: PathBuf,
    title: Value,
    provider: (String, String),
    inner: Mutex<Inner>,
    ready: (Mutex<Option<bool>>, Condvar),
    child: Mutex<Option<Child>>,
    /// coda verso lo stdin del server: la scrive un thread suo, così chi manda un messaggio non
    /// aspetta mai il server (come lo stdin di Node); None quando il server è fermo
    stdin: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Reply>>>,
    next_id: AtomicU64,
}

impl Server {
    fn doc_has(&self, rel: &str) -> bool {
        self.inner
            .lock()
            .expect("server")
            .docs
            .iter()
            .any(|(r, _)| r == rel)
    }
    fn state(&self) -> &'static str {
        self.inner.lock().expect("server").state
    }
}

struct Unavailable {
    at: Instant,
    reason: Value,
}

pub struct Lsp {
    ctx: Arc<dyn Ctx>,
    me: std::sync::Weak<Lsp>,
    max_file: usize,
    servers: Mutex<Vec<Arc<Server>>>,
    unavailable: Mutex<HashMap<String, Unavailable>>,
    crashes: Mutex<HashMap<String, Vec<Instant>>>,
    subscribers: Mutex<HashMap<String, Vec<Arc<dyn Sse>>>>,
    doc_ids: AtomicU64,
    closed: AtomicBool,
}

/// un provider (estensione JavaScript) e le sue estensioni dei file
struct Prov {
    id: String,
    extension: String,
    title: Value,
}

impl Lsp {
    pub fn new(ctx: Arc<dyn Ctx>, max_file: usize) -> Arc<Lsp> {
        let lsp = Arc::new_cyclic(|me| Lsp {
            ctx,
            me: me.clone(),
            max_file,
            servers: Mutex::new(vec![]),
            unavailable: Mutex::new(HashMap::new()),
            crashes: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(HashMap::new()),
            doc_ids: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });
        // fermi dopo IDLE_STOP senza richieste
        let weak = Arc::downgrade(&lsp);
        let _ = std::thread::Builder::new()
            .name("lsp-idle".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                    let Some(lsp) = weak.upgrade() else { return };
                    if lsp.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    let all: Vec<_> = lsp.servers.lock().expect("server").clone();
                    for s in all {
                        let idle = s.inner.lock().expect("server").last_use.elapsed() > IDLE_STOP;
                        if idle {
                            lsp.stop(&s, "idle");
                        }
                    }
                }
            });
        lsp
    }

    fn me(&self) -> Arc<Lsp> {
        self.me.upgrade().expect("lsp")
    }

    fn invoke(&self, id: &str, path: &str, args: Option<Vec<Value>>) -> Value {
        let mut req = json!({ "path": path });
        if let Some(a) = args {
            req["args"] = Value::Array(a);
        }
        self.ctx
            .provider_invoke(CAPABILITY, id, req)
            .unwrap_or_else(|e| json!({ "error": { "api": { "error": self.ctx.message(&e) } } }))
    }

    // provider per l'estensione del file e, se lo dicono (applies), per il progetto: un provider che
    // non riguarda il progetto (es. Angular senza angular.json) non compare nemmeno come non disponibile
    fn providers_for(&self, file: &str, root: &Path) -> Vec<Prov> {
        let ext = ext_of(file);
        let abs = if Path::new(file).is_absolute() {
            PathBuf::from(file)
        } else {
            root.join(file)
        };
        let mut out = vec![];
        for p in self.ctx.providers(CAPABILITY) {
            if p.native {
                continue;
            }
            let exts = self.invoke(&p.id, "extensions", None);
            let Some(Value::Array(list)) = exts.get("ok") else {
                continue;
            };
            if !list
                .iter()
                .any(|x| js::string(Some(x)).to_lowercase() == ext)
            {
                continue;
            }
            let applies = self.invoke(
                &p.id,
                "applies",
                Some(vec![
                    json!({ "root": root.to_string_lossy(), "file": abs.to_string_lossy() }),
                ]),
            );
            if applies.get("ok") == Some(&Value::Bool(false)) {
                continue;
            }
            out.push(Prov {
                id: p.id,
                extension: p.extension,
                title: p.title,
            });
        }
        out
    }

    fn key_of(project_id: &str, p: &Prov) -> String {
        format!("{project_id}|{}/{}", p.extension, p.id)
    }

    /// file da controllare con un language server? (per il frontend, alla lettura del file)
    pub fn has_server(&self, file: &Path, root: &Path) -> bool {
        !self.providers_for(&file.to_string_lossy(), root).is_empty()
    }

    fn publish(&self, project_id: &str, kind: &str, data: Value) {
        let list: Vec<Arc<dyn Sse>> = self
            .subscribers
            .lock()
            .expect("iscritti")
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        for send in list {
            if (!send.send(kind, data.clone()) || send.closed())
                && let Some(v) = self
                    .subscribers
                    .lock()
                    .expect("iscritti")
                    .get_mut(project_id)
            {
                v.retain(|x| !Arc::ptr_eq(x, &send));
            }
        }
    }

    fn server_info(&self, s: &Server) -> Value {
        let i = s.inner.lock().expect("server");
        json!({
            "key": s.key, "title": s.title, "state": i.state,
            "error": if i.error.is_null() { Value::Null } else { i.error.clone() },
            "progress": progress_of(&i),
            "capabilities": i.caps.as_ref().map_or(Value::Null, capabilities_of),
        })
    }

    fn set_state(&self, s: &Server, state: &'static str, error: Value) {
        {
            let mut i = s.inner.lock().expect("server");
            i.state = state;
            i.error = error;
        }
        self.publish(&s.project_id, "state", self.server_info(s));
    }

    // ---- processo e protocollo ----

    fn start_server(
        &self,
        project_id: &str,
        root: &Path,
        prov: &Prov,
        file: &Path,
        locale: Option<String>,
    ) -> Arc<Server> {
        let key = Self::key_of(project_id, prov);
        let s = Arc::new(Server {
            key: key.clone(),
            project_id: project_id.to_string(),
            root: root.to_path_buf(),
            title: title_of(&prov.title),
            provider: (prov.extension.clone(), prov.id.clone()),
            inner: Mutex::new(Inner {
                state: "starting",
                error: Value::Null,
                caps: None,
                docs: vec![],
                diagnostics: Map::new(),
                raw_diagnostics: Map::new(),
                edits: None,
                edits_refused: false,
                settings: json!({}),
                log: vec![],
                last_use: Instant::now(),
                stopping: false,
                exited: false,
                progress: vec![],
                progress_gen: 0,
                progress_timer: false,
                pull_gen: 0,
                last_notice: None,
                offered: vec![],
            }),
            ready: (Mutex::new(None), Condvar::new()),
            child: Mutex::new(None),
            stdin: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        });
        self.servers.lock().expect("server").push(s.clone());
        let me = self.me();
        let (s2, file, root) = (s.clone(), file.to_path_buf(), root.to_path_buf());
        let prov_id = prov.id.clone();
        std::thread::spawn(move || {
            let ok = match me.boot(&s2, &prov_id, &root, &file, locale) {
                Ok(ok) => ok,
                Err(reason) => {
                    me.set_state(&s2, "error", reason);
                    me.kill(&s2);
                    false
                }
            };
            *s2.ready.0.lock().expect("ready") = Some(ok);
            s2.ready.1.notify_all();
        });
        s
    }

    /// avvio: comando dal provider, processo, initialize. Ok(false): non disponibile
    fn boot(
        &self,
        s: &Arc<Server>,
        prov_id: &str,
        root: &Path,
        file: &Path,
        locale: Option<String>,
    ) -> std::result::Result<bool, Value> {
        let res = self.invoke(
            prov_id,
            "start",
            Some(vec![json!({ "root": root.to_string_lossy(), "file": file.to_string_lossy(), "project": s.project_id })]),
        );
        if let Some(e) = res.get("error") {
            let r = invoke_reason(e);
            return Err(if r.is_null() {
                json!({ "error": js::string(Some(e)) })
            } else {
                r
            });
        }
        let spec = res.get("ok").cloned().unwrap_or(Value::Null);
        let unavailable = spec.get("unavailable").filter(|v| js::truthy(Some(v)));
        if !js::truthy(Some(&spec)) || unavailable.is_some() {
            self.servers
                .lock()
                .expect("server")
                .retain(|x| !Arc::ptr_eq(x, s));
            self.unavailable.lock().expect("non disponibili").insert(
                s.key.clone(),
                Unavailable {
                    at: Instant::now(),
                    reason: unavailable.map_or(Value::Null, reason_of),
                },
            );
            return Ok(false);
        }
        let (command, args, env) = check_spec(&spec).map_err(|e| json!({ "error": e }))?;
        let settings = match spec.get("settings") {
            Some(v @ Value::Object(_)) | Some(v @ Value::Array(_)) => v.clone(),
            _ => json!({}),
        };
        s.inner.lock().expect("server").settings = settings.clone();
        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .current_dir(root)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| json!({ "error": slice(&e.to_string(), 2000) }))?;
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        if let Some(mut w) = child.stdin.take() {
            let (tx, rx) = mpsc::channel::<Vec<u8>>();
            std::thread::spawn(move || {
                for out in rx {
                    if w.write_all(&out).and_then(|_| w.flush()).is_err() {
                        return;
                    }
                }
            });
            *s.stdin.lock().expect("stdin") = Some(tx);
        }
        *s.child.lock().expect("processo") = Some(child);
        let me = self.me();
        let s2 = s.clone();
        std::thread::spawn(move || me.read_loop(&s2, stdout));
        let s2 = s.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => add_log(&mut s2.inner.lock().expect("server"), &line),
                }
            }
        });
        let me = self.me();
        let s2 = s.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let status = match s2.child.lock().expect("processo").as_mut() {
                    Some(c) => c.try_wait(),
                    None => return,
                };
                match status {
                    Ok(Some(st)) => return me.exited(&s2, st.code().map(|c| json!(c)), None),
                    Ok(None) => {}
                    Err(e) => return me.exited(&s2, None, Some(e.to_string())),
                }
            }
        });
        let root_uri = to_uri(root);
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Kelbo editor" },
        });
        let locale_ok = locale.filter(|l| locale_valid(l));
        if let Some(l) = locale_ok {
            params["locale"] = json!(l);
        }
        params["rootUri"] = json!(root_uri);
        params["rootPath"] = json!(root.to_string_lossy());
        params["workspaceFolders"] = json!([{ "uri": root_uri, "name": name }]);
        if let Some(o) = spec.get("initializationOptions").filter(|v| !v.is_null()) {
            params["initializationOptions"] = o.clone();
        }
        params["capabilities"] = client_capabilities();
        let init = self
            .request(s, "initialize", params, INIT_TIMEOUT)
            .map_err(|(e, _)| json!({ "error": slice(&e, 2000) }))?;
        let caps = init
            .get("capabilities")
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| json!({}));
        s.inner.lock().expect("server").caps = Some(caps);
        self.notify(s, "initialized", json!({}));
        if settings.as_object().is_some_and(|m| !m.is_empty())
            || settings.as_array().is_some_and(|a| !a.is_empty())
        {
            self.notify(
                s,
                "workspace/didChangeConfiguration",
                json!({ "settings": settings }),
            );
        }
        self.set_state(s, "ready", Value::Null);
        Ok(true)
    }

    fn read_loop(&self, s: &Arc<Server>, mut stdout: impl Read) {
        let mut buf: Vec<u8> = vec![];
        let mut chunk = [0u8; 65536];
        loop {
            let n = match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(head) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&buf[..head]).to_lowercase();
                let len = header.find("content-length:").and_then(|i| {
                    let rest = header[i + 15..].trim_start();
                    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                    digits.parse::<usize>().ok()
                });
                let Some(len) = len else {
                    buf.drain(..head + 4);
                    continue;
                };
                if buf.len() < head + 4 + len {
                    break;
                }
                let body: Vec<u8> = buf[head + 4..head + 4 + len].to_vec();
                buf.drain(..head + 4 + len);
                let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                self.on_message(s, msg);
            }
        }
    }

    fn write(&self, s: &Server, mut msg: Map<String, Value>) -> bool {
        if s.inner.lock().expect("server").exited {
            return false;
        }
        let stdin = s.stdin.lock().expect("stdin");
        let Some(w) = stdin.as_ref() else {
            return false;
        };
        let mut m = Map::new();
        m.insert("jsonrpc".into(), json!("2.0"));
        m.append(&mut msg);
        let body = serde_json::to_vec(&Value::Object(m)).unwrap_or_default();
        let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(&body);
        w.send(out).is_ok()
    }
    fn notify(&self, s: &Server, method: &str, params: Value) -> bool {
        let mut m = Map::new();
        m.insert("method".into(), json!(method));
        m.insert("params".into(), params);
        self.write(s, m)
    }
    /// richiesta al server; Err((messaggio, timeout))
    fn request(&self, s: &Server, method: &str, params: Value, timeout: Duration) -> Reply {
        let id = s.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        s.pending.lock().expect("richieste").insert(id, tx);
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("method".into(), json!(method));
        m.insert("params".into(), params);
        if !self.write(s, m) {
            s.pending.lock().expect("richieste").remove(&id);
            return Err(("language server not running".into(), false));
        }
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(_) => {
                s.pending.lock().expect("richieste").remove(&id);
                self.notify(s, "$/cancelRequest", json!({ "id": id }));
                Err((format!("{method}: timeout"), true))
            }
        }
    }

    fn on_message(&self, s: &Arc<Server>, msg: Value) {
        let id = msg.get("id");
        let method = msg.get("method");
        if id.is_some() && method.is_none() {
            // risposta
            let Some(id) = id.and_then(Value::as_u64) else {
                return;
            };
            let Some(tx) = s.pending.lock().expect("richieste").remove(&id) else {
                return;
            };
            let r = match msg.get("error").filter(|e| js::truthy(Some(e))) {
                Some(e) => {
                    let m = e.get("message").filter(|v| js::truthy(Some(v)));
                    Err((m.map_or("error".into(), |v| js::string(Some(v))), false))
                }
                None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(r);
            return;
        }
        let method = js::string_or_undefined(method);
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        if let Some(id) = id {
            let mut m = Map::new();
            m.insert("id".into(), id.clone());
            for (k, v) in self.server_request(s, &method, &params) {
                m.insert(k, v);
            }
            self.write(s, m);
            return;
        }
        match method.as_str() {
            "textDocument/publishDiagnostics" => {
                let where_ = from_uri(&s.root, params.get("uri"));
                if let Some(Value::String(rel)) = where_.get("path") {
                    self.set_diagnostics(s, rel, params.get("diagnostics"));
                }
            }
            "window/showMessage" => self.notify_user(s, &params),
            "$/progress" => self.on_progress(s, params.get("token"), params.get("value")),
            // Intelephense: indicizzazione del progetto
            "indexingStarted" => self.on_progress(
                s,
                Some(&json!("$indexing")),
                Some(&json!({ "kind": "begin", "title": "indexing" })),
            ),
            "indexingEnded" => self.on_progress(
                s,
                Some(&json!("$indexing")),
                Some(&json!({ "kind": "end" })),
            ),
            // Angular: caricamento del progetto
            "angular/projectLoadingStart" => self.on_progress(
                s,
                Some(&json!("$angular")),
                Some(&json!({ "kind": "begin", "title": "Angular project loading" })),
            ),
            "angular/projectLoadingFinish" => {
                self.on_progress(s, Some(&json!("$angular")), Some(&json!({ "kind": "end" })))
            }
            "window/logMessage" => {
                let t = js::number(params.get("type"))
                    .filter(|n| *n != 0.0)
                    .unwrap_or(4.0);
                if t <= 2.0 {
                    let m = params.get("message").filter(|v| js::truthy(Some(v)));
                    add_log(
                        &mut s.inner.lock().expect("server"),
                        &m.map(|v| js::string(Some(v))).unwrap_or_default(),
                    );
                }
            }
            _ => {}
        }
    }

    // Lavoro in corso del server ($/progress: indicizzazione, analisi del progetto…): il più recente,
    // al frontend al massimo ogni 400 ms; finché c'è, errori e definizioni possono mancare
    fn on_progress(&self, s: &Arc<Server>, token: Option<&Value>, value: Option<&Value>) {
        let key = match token {
            Some(Value::String(t)) => t.clone(),
            Some(n @ Value::Number(_)) => js::string(Some(n)),
            _ => return,
        };
        let Some(value @ Value::Object(_)) = value else {
            return;
        };
        let kind = js::string_or_undefined(value.get("kind"));
        let text = |v: Option<&Value>| match v {
            Some(Value::String(t)) => Some(slice(t, 200)),
            _ => None,
        };
        let generation;
        {
            let mut i = s.inner.lock().expect("server");
            if kind == "end" {
                i.progress.retain(|(k, _)| *k != key);
            } else {
                let prev = i
                    .progress
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| json!({}));
                let pct = js::number(value.get("percentage")).filter(|n| n.is_finite());
                let percentage = match pct {
                    Some(p) => json!(p.round().clamp(0.0, 100.0) as i64),
                    None => prev.get("percentage").cloned().unwrap_or(Value::Null),
                };
                let entry = json!({
                    "title": text(value.get("title")).or_else(|| prev.get("title").and_then(Value::as_str).map(String::from)).unwrap_or_default(),
                    "message": text(value.get("message")).or_else(|| prev.get("message").and_then(Value::as_str).map(String::from)).unwrap_or_default(),
                    "percentage": percentage,
                });
                match i.progress.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = entry,
                    None => i.progress.push((key, entry)),
                }
            }
            if kind == "end" || kind == "begin" {
                i.progress_gen += 1;
                i.progress_timer = false;
                generation = None;
            } else if i.progress_timer {
                return;
            } else {
                i.progress_timer = true;
                generation = Some(i.progress_gen);
            }
        }
        let flush = |me: &Lsp, s: &Server| {
            let p = progress_of(&s.inner.lock().expect("server"));
            me.publish(
                &s.project_id,
                "progress",
                json!({ "key": s.key, "progress": p }),
            );
        };
        match generation {
            None => flush(self, s),
            Some(g) => {
                let me = self.me();
                let s = s.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(400));
                    {
                        let mut i = s.inner.lock().expect("server");
                        if i.progress_gen != g || !i.progress_timer {
                            return;
                        }
                        i.progress_timer = false;
                    }
                    flush(&me, &s);
                });
            }
        }
    }

    // messaggi del server per l'utente (window/showMessage, showMessageRequest): all'editor, che li
    // mostra; gli errori e gli avvisi anche nel log del server. Uguali e ravvicinati: uno solo
    fn notify_user(&self, s: &Server, params: &Value) {
        let m = params.get("message").filter(|v| js::truthy(Some(v)));
        let message = slice(&m.map(|v| js::string(Some(v))).unwrap_or_default(), 2000);
        if message.is_empty() {
            return;
        }
        let ty = params
            .get("type")
            .and_then(Value::as_f64)
            .filter(|t| [1.0, 2.0, 3.0, 4.0].contains(t))
            .unwrap_or(3.0) as i64;
        {
            let mut i = s.inner.lock().expect("server");
            if ty <= 2 {
                add_log(&mut i, &message);
            }
            if let Some(n) = &i.last_notice
                && n.message == message
                && n.at.elapsed() < Duration::from_secs(30)
            {
                return;
            }
            i.last_notice = Some(Notice {
                message: message.clone(),
                at: Instant::now(),
            });
        }
        self.publish(
            &s.project_id,
            "message",
            json!({ "server": s.key, "title": s.title, "type": ty, "message": message }),
        );
    }

    fn set_diagnostics(&self, s: &Server, rel: &str, diagnostics: Option<&Value>) {
        let all: &[Value] = match diagnostics {
            Some(Value::Array(a)) => a,
            _ => &[],
        };
        let raw: Vec<Value> = all.iter().take(MAX_DIAG).cloned().collect();
        let list: Vec<Value> = raw
            .iter()
            .map(|d| {
                let sev = d
                    .get("severity")
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!(1));
                let msg = d.get("message").filter(|v| js::truthy(Some(v)));
                let source = d
                    .get("source")
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut m = Map::new();
                if let Some(r) = d.get("range") {
                    m.insert("range".into(), r.clone());
                }
                m.insert("severity".into(), sev);
                m.insert(
                    "message".into(),
                    json!(slice(
                        &msg.map(|v| js::string(Some(v))).unwrap_or_default(),
                        4000
                    )),
                );
                m.insert("code".into(), d.get("code").cloned().unwrap_or(Value::Null));
                m.insert("source".into(), source);
                Value::Object(m)
            })
            .collect();
        {
            let mut i = s.inner.lock().expect("server");
            if list.is_empty() {
                i.diagnostics.remove(rel);
            } else {
                i.diagnostics.insert(rel.into(), Value::Array(list.clone()));
            }
            // così come le ha mandate il server (con data, codeDescription…): il contesto delle azioni
            if raw.is_empty() {
                i.raw_diagnostics.remove(rel);
            } else {
                i.raw_diagnostics.insert(rel.into(), Value::Array(raw));
            }
        }
        self.publish(
            &s.project_id,
            "diagnostics",
            json!({ "server": s.key, "path": rel, "diagnostics": list }),
        );
    }

    // server che dà i problemi a richiesta (textDocument/diagnostic, es. TypeScript 7): chiesti per
    // tutti i file aperti poco dopo ogni modifica (un file cambiato può cambiare i problemi degli altri)
    fn schedule_pull(&self, s: &Arc<Server>) {
        let generation = {
            let mut i = s.inner.lock().expect("server");
            let has = i
                .caps
                .as_ref()
                .and_then(|c| c.get("diagnosticProvider"))
                .is_some_and(|v| js::truthy(Some(v)));
            if !has {
                return;
            }
            i.pull_gen += 1;
            i.pull_gen
        };
        let me = self.me();
        let s = s.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            if s.inner.lock().expect("server").pull_gen != generation {
                return;
            }
            me.pull_all(&s);
        });
    }
    fn pull_all(&self, s: &Arc<Server>) {
        let (identifier, docs) = {
            let i = s.inner.lock().expect("server");
            if i.state != "ready" {
                return;
            }
            let dp = i
                .caps
                .as_ref()
                .and_then(|c| c.get("diagnosticProvider"))
                .cloned();
            let identifier = dp
                .filter(Value::is_object)
                .and_then(|d| d.get("identifier").cloned());
            let docs: Vec<(String, u64, Option<Value>)> = i
                .docs
                .iter()
                .map(|(r, d)| (r.clone(), d.id, d.result_id.clone()))
                .collect();
            (identifier, docs)
        };
        let threads: Vec<_> = docs
            .into_iter()
            .map(|(rel, doc_id, result_id)| {
                let me = self.me();
                let s = s.clone();
                let identifier = identifier.clone();
                std::thread::spawn(move || {
                    let abs = rel.split('/').fold(s.root.clone(), |p, x| p.join(x));
                    let mut params = json!({ "textDocument": { "uri": to_uri(&abs) } });
                    if let Some(id) = identifier.filter(|v| js::truthy(Some(v))) {
                        params["identifier"] = id;
                    }
                    if let Some(r) = result_id.filter(|v| js::truthy(Some(v))) {
                        params["previousResultId"] = r;
                    }
                    let Ok(r) = me.request(&s, "textDocument/diagnostic", params, REQUEST_TIMEOUT)
                    else {
                        return;
                    };
                    if !js::truthy(Some(&r)) {
                        return;
                    }
                    {
                        let mut i = s.inner.lock().expect("server");
                        let Some((_, doc)) =
                            i.docs.iter_mut().find(|(r, d)| *r == rel && d.id == doc_id)
                        else {
                            return;
                        };
                        if let Some(id) = r.get("resultId").filter(|v| js::truthy(Some(v))) {
                            doc.result_id = Some(id.clone());
                        }
                    }
                    if r.get("kind") != Some(&json!("unchanged")) {
                        me.set_diagnostics(&s, &rel, r.get("items"));
                    }
                })
            })
            .collect();
        for t in threads {
            let _ = t.join();
        }
    }

    // richieste del server al client
    fn server_request(&self, s: &Arc<Server>, method: &str, params: &Value) -> Map<String, Value> {
        let mut out = Map::new();
        let result = |v: Value| {
            let mut m = Map::new();
            m.insert("result".into(), v);
            m
        };
        match method {
            "workspace/diagnostic/refresh" => {
                self.schedule_pull(s);
                return result(Value::Null);
            }
            "workspace/configuration" => {
                let settings = s.inner.lock().expect("server").settings.clone();
                let items = params.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                let list: Vec<Value> = items
                    .iter()
                    .map(|it| match it.get("section").filter(|v| js::truthy(Some(v))) {
                        Some(sec) => {
                            let mut o = Some(&settings);
                            for k in js::string(Some(sec)).split('.') {
                                o = o.filter(|v| v.is_object() || v.is_array()).and_then(|v| v.get(k));
                            }
                            o.cloned().unwrap_or(Value::Null)
                        }
                        None => settings.clone(),
                    })
                    .collect();
                return result(Value::Array(list));
            }
            // modifiche chieste dal server mentre esegue un comando (es. organizza gli import): raccolte e
            // rimandate all'editor con la risposta del comando, che le applica nelle schede da salvare
            "workspace/applyEdit" => {
                let mut i = s.inner.lock().expect("server");
                if i.edits.is_none() {
                    return result(json!({ "applied": false, "failureReason": "no command running" }));
                }
                let e = workspace_edit(&s.root, params.get("edit"));
                if e.get("unsupported").is_some() {
                    i.edits_refused = true;
                    return result(json!({ "applied": false, "failureReason": "file operations are not supported" }));
                }
                i.edits.as_mut().expect("modifiche").push(Value::Object(e));
                return result(json!({ "applied": true }));
            }
            "workspace/workspaceFolders" => {
                let name = s.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                return result(json!([{ "uri": to_uri(&s.root), "name": name }]));
            }
            "window/showMessageRequest" => {
                self.notify_user(s, params);
                return result(Value::Null);
            }
            "client/registerCapability"
            | "client/unregisterCapability"
            | "window/workDoneProgress/create"
            | "workspace/semanticTokens/refresh"
            | "workspace/inlayHint/refresh"
            | "workspace/codeLens/refresh"
            // typescript-language-server dopo un'estrazione: rinominare subito il nuovo nome (con F2)
            | "_typescript.rename" => return result(Value::Null),
            _ => {}
        }
        out.insert(
            "error".into(),
            json!({ "code": -32601, "message": format!("{method} not supported") }),
        );
        out
    }

    fn exited(&self, s: &Arc<Server>, code: Option<Value>, error: Option<String>) {
        let (stopping, rels, last) = {
            let mut i = s.inner.lock().expect("server");
            if i.exited {
                return;
            }
            i.exited = true;
            i.pull_gen += 1;
            i.progress_gen += 1;
            i.progress_timer = false;
            i.progress.clear();
            let rels: Vec<String> = i.diagnostics.keys().cloned().collect();
            let n = i.log.len();
            let last = i.log[n.saturating_sub(6)..].join("\n");
            (i.stopping, rels, last)
        };
        *s.stdin.lock().expect("stdin") = None;
        let pending: Vec<_> = s.pending.lock().expect("richieste").drain().collect();
        for (_, tx) in pending {
            let _ = tx.send(Err(("language server stopped".into(), false)));
        }
        self.servers
            .lock()
            .expect("server")
            .retain(|x| !Arc::ptr_eq(x, s));
        for rel in rels {
            self.publish(
                &s.project_id,
                "diagnostics",
                json!({ "server": s.key, "path": rel, "diagnostics": [] }),
            );
        }
        if stopping {
            self.set_state(s, "stopped", Value::Null);
            return;
        }
        {
            let mut c = self.crashes.lock().expect("uscite");
            let list = c.entry(s.key.clone()).or_default();
            list.retain(|t| t.elapsed() < CRASH_WINDOW);
            list.push(Instant::now());
        }
        let text = error.unwrap_or_else(|| {
            let code = code.map_or("null".into(), |c| js::string(Some(&c)));
            format!(
                "exit {code}{}",
                if last.is_empty() {
                    String::new()
                } else {
                    format!(": {last}")
                }
            )
        });
        self.set_state(s, "error", json!({ "error": slice(&text, 2000) }));
    }
    fn kill(&self, s: &Server) {
        if let Some(c) = s.child.lock().expect("processo").as_mut() {
            let _ = c.kill();
        }
    }
    fn stop(&self, s: &Arc<Server>, why: &str) {
        let ready = {
            let mut i = s.inner.lock().expect("server");
            if i.stopping {
                return;
            }
            i.stopping = true;
            if why == "idle" {
                add_log(&mut i, "stopped after inactivity");
            }
            i.state == "ready"
        };
        self.servers
            .lock()
            .expect("server")
            .retain(|x| !Arc::ptr_eq(x, s));
        let me = self.me();
        let s = s.clone();
        std::thread::spawn(move || {
            let s2 = s.clone();
            let me2 = me.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                me2.kill(&s2);
            });
            if ready {
                match me.request(&s, "shutdown", Value::Null, Duration::from_secs(2)) {
                    Ok(_) => {
                        me.notify(&s, "exit", Value::Null);
                    }
                    Err(_) => me.kill(&s),
                }
            } else {
                me.kill(&s);
            }
        });
    }

    fn info_entry(key: &str, title: &Value, state: &str, error: Value) -> Value {
        json!({ "key": key, "title": title_of(title), "state": state, "error": error })
    }

    /// server del progetto per un file: avviati (o in avvio) e non disponibili, con il motivo
    fn servers_for(
        &self,
        project_id: &str,
        root: &Path,
        rel: &str,
        locale: Option<String>,
    ) -> Vec<std::result::Result<Arc<Server>, Value>> {
        let mut out = vec![];
        for prov in self.providers_for(rel, root) {
            let key = Self::key_of(project_id, &prov);
            let found = self
                .servers
                .lock()
                .expect("server")
                .iter()
                .find(|s| s.key == key)
                .cloned();
            let s = match found {
                Some(s) => s,
                None => {
                    if let Some(u) = self.unavailable.lock().expect("non disponibili").get(&key)
                        && u.at.elapsed() < UNAVAILABLE_TTL
                    {
                        out.push(Err(Self::info_entry(
                            &key,
                            &prov.title,
                            "unavailable",
                            u.reason.clone(),
                        )));
                        continue;
                    }
                    let recent = self
                        .crashes
                        .lock()
                        .expect("uscite")
                        .get(&key)
                        .map_or(0, |l| {
                            l.iter().filter(|t| t.elapsed() < CRASH_WINDOW).count()
                        });
                    if recent >= CRASH_MAX {
                        let mut e = Self::info_entry(&key, &prov.title, "error", Value::Null);
                        e["crashed"] = json!(true);
                        out.push(Err(e));
                        continue;
                    }
                    let file = rel.split('/').fold(root.to_path_buf(), |p, x| p.join(x));
                    self.start_server(project_id, root, &prov, &file, locale.clone())
                }
            };
            let ok = {
                let mut g = s.ready.0.lock().expect("ready");
                while g.is_none() {
                    g = s.ready.1.wait(g).expect("ready");
                }
                g.unwrap_or(false)
            };
            if !ok {
                let u = self
                    .unavailable
                    .lock()
                    .expect("non disponibili")
                    .get(&key)
                    .map(|u| u.reason.clone());
                out.push(Err(match u {
                    Some(reason) => Self::info_entry(&key, &prov.title, "unavailable", reason),
                    None => self.server_info(&s),
                }));
                continue;
            }
            out.push(Ok(s));
        }
        out
    }

    fn find(&self, key: &str) -> Option<Arc<Server>> {
        self.servers
            .lock()
            .expect("server")
            .iter()
            .find(|s| s.key == key)
            .cloned()
    }

    // ---- route ----

    fn project_root(&self, id: &str) -> Result<(kelbo_ext::Project, PathBuf)> {
        let p = project(&*self.ctx, id)?;
        let root = resolve(&p, Some(&json!("")))?.root;
        Ok((p, root))
    }
    fn check_content(&self, content: Option<&Value>) -> Result<String> {
        let Some(Value::String(c)) = content else {
            return Err(err(400, "bad_content", json!({})));
        };
        if c.len() > self.max_file {
            return Err(err(413, "too_large", json!({ "limit": self.max_file })));
        }
        Ok(c.clone())
    }
    fn language_id_of(&self, s: &Server, abs: &Path) -> String {
        let v = self.invoke(
            &s.provider.1,
            "languageId",
            Some(vec![json!(abs.to_string_lossy())]),
        );
        if let Some(Value::String(id)) = v.get("ok")
            && !id.is_empty()
        {
            return id.clone();
        }
        let ext = ext_of(&abs.to_string_lossy());
        LANGUAGE_IDS
            .iter()
            .find(|(e, _)| *e == ext)
            .map_or("plaintext", |(_, l)| l)
            .to_string()
    }
    fn doc_uri(root: &Path, rel: &str) -> String {
        to_uri(&rel.split('/').fold(root.to_path_buf(), |p, x| p.join(x)))
    }

    pub fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let id = req.param("id");
        let b = &req.body;
        match handler {
            // POST { path, content, locale? }: file aperto (o riaperto) nei server che lo riguardano
            "lspOpen" => {
                let (p, root) = self.project_root(id)?;
                let content = self.check_content(b.get("content"))?;
                let r: Resolved = resolve(&p, b.get("path"))?;
                let locale = b.get("locale").and_then(Value::as_str).map(String::from);
                let mut servers = vec![];
                let mut diagnostics = vec![];
                for item in self.servers_for(id, &root, &r.rel, locale) {
                    let s = match item {
                        Ok(s) => s,
                        Err(info) => {
                            servers.push(info);
                            continue;
                        }
                    };
                    let uri = Self::doc_uri(&root, &r.rel);
                    let existing = {
                        let mut i = s.inner.lock().expect("server");
                        i.last_use = Instant::now();
                        i.docs.iter_mut().find(|(x, _)| *x == r.rel).map(|(_, d)| {
                            d.version += 1;
                            d.version
                        })
                    };
                    match existing {
                        Some(version) => {
                            self.notify(
                                &s,
                                "textDocument/didChange",
                                json!({ "textDocument": { "uri": uri, "version": version }, "contentChanges": [{ "text": content }] }),
                            );
                        }
                        None => {
                            let doc_id = self.doc_ids.fetch_add(1, Ordering::Relaxed);
                            s.inner.lock().expect("server").docs.push((
                                r.rel.clone(),
                                Doc {
                                    version: 1,
                                    result_id: None,
                                    id: doc_id,
                                },
                            ));
                            let language = self.language_id_of(&s, &r.real);
                            self.notify(
                                &s,
                                "textDocument/didOpen",
                                json!({ "textDocument": { "uri": uri, "languageId": language, "version": 1, "text": content } }),
                            );
                        }
                    }
                    self.schedule_pull(&s);
                    servers.push(self.server_info(&s));
                    if let Some(d) = s.inner.lock().expect("server").diagnostics.get(&r.rel) {
                        diagnostics.push(json!({ "server": s.key, "diagnostics": d }));
                    }
                }
                Ok(json!({ "servers": servers, "diagnostics": diagnostics }))
            }
            // POST { path, content }: testo cambiato nell'editor
            "lspChange" => {
                let (p, root) = self.project_root(id)?;
                let content = self.check_content(b.get("content"))?;
                let r = resolve(&p, b.get("path"))?;
                let mut sent = 0;
                let all: Vec<_> = self.servers.lock().expect("server").clone();
                for s in all {
                    let version = {
                        let mut i = s.inner.lock().expect("server");
                        if s.project_id != id || i.state != "ready" {
                            continue;
                        }
                        let Some((_, d)) = i.docs.iter_mut().find(|(x, _)| *x == r.rel) else {
                            continue;
                        };
                        d.version += 1;
                        let v = d.version;
                        i.last_use = Instant::now();
                        v
                    };
                    self.notify(
                        &s,
                        "textDocument/didChange",
                        json!({ "textDocument": { "uri": Self::doc_uri(&root, &r.rel), "version": version }, "contentChanges": [{ "text": content }] }),
                    );
                    self.schedule_pull(&s);
                    sent += 1;
                }
                Ok(json!({ "sent": sent }))
            }
            // POST { path }: scheda chiusa (o file rinominato): via dai server
            "lspClose" => {
                let (_, root) = self.project_root(id)?;
                let rel = match b.get("path") {
                    Some(Value::String(p)) => p
                        .split(['/', '\\'])
                        .filter(|x| !x.is_empty())
                        .collect::<Vec<_>>()
                        .join("/"),
                    _ => String::new(),
                };
                if rel.is_empty() || rel.split('/').any(|x| x == ".." || x == ".") {
                    return Err(err(400, "bad_path", json!({})));
                }
                let all: Vec<_> = self.servers.lock().expect("server").clone();
                for s in all {
                    if s.project_id != id || !s.doc_has(&rel) {
                        continue;
                    }
                    s.inner
                        .lock()
                        .expect("server")
                        .docs
                        .retain(|(x, _)| *x != rel);
                    self.notify(
                        &s,
                        "textDocument/didClose",
                        json!({ "textDocument": { "uri": Self::doc_uri(&root, &rel) } }),
                    );
                }
                Ok(json!({ "ok": true }))
            }
            "lspRequest" => self.call(id, b),
            // POST { server }: riavvio (anche dopo troppi errori di fila)
            "lspRestart" => {
                self.project_root(id)?;
                let key = match b.get("server").filter(|v| js::truthy(Some(v))) {
                    Some(v) => js::string(Some(v)),
                    None => String::new(),
                };
                if !key.starts_with(&format!("{id}|")) {
                    return Err(err(400, "lsp_params", json!({})));
                }
                if let Some(s) = self.find(&key) {
                    self.stop(&s, "stop");
                }
                self.crashes.lock().expect("uscite").remove(&key);
                self.unavailable
                    .lock()
                    .expect("non disponibili")
                    .remove(&key);
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    // POST { server, path, method, params }: una delle richieste ammesse, con il risultato in percorsi
    // del progetto
    fn call(&self, id: &str, b: &Value) -> Result<Value> {
        let (p, root) = self.project_root(id)?;
        let method_v = b.get("method");
        let method = match method_v {
            Some(Value::String(m)) => m.clone(),
            _ => String::new(),
        };
        if !POSITION_METHODS.contains(&method.as_str()) && !OTHER_METHODS.contains(&method.as_str())
        {
            return Err(err(
                400,
                "lsp_method",
                json!({ "method": slice(&js::string_or_undefined(method_v), 80) }),
            ));
        }
        let empty = json!({});
        let params = match b.get("params") {
            None => &empty,
            Some(v) => v,
        };
        let key = js::string_or_undefined(b.get("server"));
        let s = self
            .find(&key)
            .filter(|s| s.project_id == id && s.state() == "ready")
            .ok_or_else(|| err(409, "lsp_not_running", json!({})))?;
        let r = resolve(&p, b.get("path"))?;
        s.inner.lock().expect("server").last_use = Instant::now();
        let uri = Self::doc_uri(&root, &r.rel);
        let bad = || err(400, "lsp_params", json!({}));
        let too_big =
            |v: &Value| serde_json::to_string(v).map_or(0, |t| t.encode_utf16().count()) > 200_000;
        let pos_ok = |q: Option<&Value>| {
            let int = |v: Option<&Value>| {
                v.and_then(Value::as_f64)
                    .filter(|n| n.fract() == 0.0 && *n >= 0.0)
            };
            q.is_some_and(|q| int(q.get("line")).is_some() && int(q.get("character")).is_some())
        };
        let pos = |q: &Value| json!({ "line": q["line"], "character": q["character"] });
        let range_of = |params: &Value| -> Result<Value> {
            let rg = params.get("range");
            match rg {
                Some(rg) if pos_ok(rg.get("start")) && pos_ok(rg.get("end")) => {
                    Ok(json!({ "start": pos(&rg["start"]), "end": pos(&rg["end"]) }))
                }
                _ => Err(bad()),
            }
        };
        let out = match method.as_str() {
            "completionItem/resolve" => {
                if !params.is_object() && !params.is_array() || too_big(params) {
                    return Err(bad());
                }
                params.clone()
            }
            "textDocument/documentSymbol" => json!({ "textDocument": { "uri": uri } }),
            "textDocument/codeAction" => {
                let range = range_of(params)?;
                let (sl, el) = (
                    range["start"]["line"].as_f64().unwrap_or(0.0),
                    range["end"]["line"].as_f64().unwrap_or(0.0),
                );
                // i problemi del server che toccano le righe dell'intervallo, così come li ha mandati
                let diagnostics: Vec<Value> = s
                    .inner
                    .lock()
                    .expect("server")
                    .raw_diagnostics
                    .get(&r.rel)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|d| {
                        d.get("range")
                            .filter(|v| js::truthy(Some(v)))
                            .is_some_and(|rg| {
                                rg["start"]["line"].as_f64().is_some_and(|l| l <= el)
                                    && rg["end"]["line"].as_f64().is_some_and(|l| l >= sl)
                            })
                    })
                    .take(50)
                    .collect();
                let only: Option<Vec<Value>> =
                    params.get("only").and_then(Value::as_array).map(|a| {
                        a.iter()
                            .filter(|k| k.as_str().is_some_and(|k| CODE_ACTION_KINDS.contains(&k)))
                            .cloned()
                            .collect()
                    });
                let mut context = json!({ "diagnostics": diagnostics, "triggerKind": if params.get("triggerKind") == Some(&json!(2)) { 2 } else { 1 } });
                if let Some(o) = only.filter(|o| !o.is_empty()) {
                    context["only"] = Value::Array(o);
                }
                json!({ "textDocument": { "uri": uri }, "range": range, "context": context })
            }
            "codeAction/resolve" => {
                if !params.is_object()
                    || !params.get("title").is_some_and(Value::is_string)
                    || too_big(params)
                {
                    return Err(bad());
                }
                params.clone()
            }
            "workspace/executeCommand" => {
                // solo i comandi che il server dichiara (o che ha appena proposto in un'azione)
                let allowed: HashSet<String> = {
                    let i = s.inner.lock().expect("server");
                    let mut set: HashSet<String> = i
                        .caps
                        .as_ref()
                        .and_then(|c| c.get("executeCommandProvider"))
                        .and_then(|e| e.get("commands"))
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(|c| js::string(Some(c))).collect())
                        .unwrap_or_default();
                    set.extend(i.offered.iter().cloned());
                    set
                };
                let cmd = params.get("command");
                let Some(Value::String(c)) =
                    cmd.filter(|c| c.as_str().is_some_and(|c| allowed.contains(c)))
                else {
                    return Err(err(
                        400,
                        "lsp_command",
                        json!({ "command": slice(&js::string_or_undefined(cmd), 80) }),
                    ));
                };
                let args = params.get("arguments");
                if let Some(a) = args
                    && (!a.is_array() || too_big(a))
                {
                    return Err(bad());
                }
                let mut o = json!({ "command": c });
                if let Some(a) = args.filter(|v| js::truthy(Some(v))) {
                    o["arguments"] = a.clone();
                }
                o
            }
            "textDocument/inlayHint" => {
                json!({ "textDocument": { "uri": uri }, "range": range_of(params)? })
            }
            _ => {
                let p = params.get("position");
                if !pos_ok(p) {
                    return Err(bad());
                }
                let mut o = json!({ "textDocument": { "uri": uri }, "position": pos(p.expect("posizione")) });
                let ctx = params.get("context").filter(|v| js::truthy(Some(v)));
                let trigger_kind = |c: &Value| {
                    num(js::number(c.get("triggerKind"))
                        .filter(|n| *n != 0.0 && !n.is_nan())
                        .unwrap_or(1.0))
                };
                let trigger_char = |c: &Value, o: &mut Value| {
                    if let Some(Value::String(t)) = c.get("triggerCharacter") {
                        o["triggerCharacter"] = json!(slice(t, 4));
                    }
                };
                if method == "textDocument/completion"
                    && let Some(c) = ctx
                {
                    let mut cx = json!({ "triggerKind": trigger_kind(c) });
                    trigger_char(c, &mut cx);
                    o["context"] = cx;
                }
                if method == "textDocument/references" {
                    let incl = params
                        .get("context")
                        .and_then(|c| c.get("includeDeclaration"))
                        != Some(&Value::Bool(false));
                    o["context"] = json!({ "includeDeclaration": incl });
                }
                if method == "textDocument/signatureHelp"
                    && let Some(c) = ctx
                {
                    let mut cx = json!({ "triggerKind": trigger_kind(c), "isRetrigger": js::truthy(c.get("isRetrigger")) });
                    trigger_char(c, &mut cx);
                    o["context"] = cx;
                }
                if method == "textDocument/rename" {
                    match params.get("newName") {
                        Some(Value::String(n)) if !n.is_empty() && js::length(n) <= 500 => {
                            o["newName"] = json!(n)
                        }
                        _ => return Err(bad()),
                    }
                }
                o
            }
        };
        let failed = |(e, timeout): (String, bool)| {
            err(
                if timeout { 504 } else { 502 },
                "lsp_failed",
                json!({ "error": e }),
            )
        };
        if method == "workspace/executeCommand" {
            {
                let mut i = s.inner.lock().expect("server");
                if i.edits.is_some() {
                    return Err(err(429, "lsp_busy", json!({})));
                }
                i.edits = Some(vec![]);
                i.edits_refused = false;
            }
            let r = self.request(&s, &method, out, REQUEST_TIMEOUT);
            let (edits, refused) = {
                let mut i = s.inner.lock().expect("server");
                (i.edits.take().unwrap_or_default(), i.edits_refused)
            };
            let result = r.map_err(failed)?;
            let mut o = json!({ "result": result, "edits": edits });
            if refused {
                o["unsupported"] = json!(true);
            }
            return Ok(json!({ "result": o }));
        }
        let result = self
            .request(&s, &method, out, REQUEST_TIMEOUT)
            .map_err(failed)?;
        let result = match method.as_str() {
            "textDocument/definition"
            | "textDocument/typeDefinition"
            | "textDocument/references" => {
                locations(&s.root, &result, method == "textDocument/references")
            }
            "textDocument/rename" => Value::Object(workspace_edit(&s.root, Some(&result))),
            "textDocument/inlayHint" => inlay_hints(&result),
            "textDocument/documentSymbol" => symbols(&result, &uri),
            "textDocument/codeAction" => Value::Array(self.code_actions(&s, &result)),
            "codeAction/resolve" => self
                .code_actions(&s, &Value::Array(vec![result]))
                .into_iter()
                .next()
                .unwrap_or(Value::Null),
            _ => result,
        };
        Ok(json!({ "result": result }))
    }

    // Command | CodeAction → { title, kind, preferred, disabled, edit?, command?, raw? }: edit in
    // percorsi del progetto; raw è l'azione da completare con codeAction/resolve (senza edit)
    fn code_actions(&self, s: &Server, list: &Value) -> Vec<Value> {
        let mut out = vec![];
        let items: &[Value] = list.as_array().map_or(&[], Vec::as_slice);
        for a in items.iter().take(100) {
            let Some(title) = a.get("title").and_then(Value::as_str) else {
                continue;
            };
            let is_command = a.get("command").is_some_and(Value::is_string);
            let command = if is_command {
                let mut c = json!({ "command": a["command"] });
                if let Some(x) = a.get("arguments") {
                    c["arguments"] = x.clone();
                }
                Some(c)
            } else {
                a.get("command")
                    .filter(|c| c.get("command").is_some_and(Value::is_string))
                    .map(|c| {
                        let mut o = json!({ "command": c["command"] });
                        if let Some(x) = c.get("arguments") {
                            o["arguments"] = x.clone();
                        }
                        o
                    })
            };
            if let Some(c) = &command {
                let name = js::string(c.get("command"));
                let mut i = s.inner.lock().expect("server");
                if !i.offered.contains(&name) {
                    i.offered.push(name.clone());
                }
                if i.offered.len() > 200 {
                    i.offered = vec![name];
                }
            }
            let has_edit = a.get("edit").is_some_and(|v| js::truthy(Some(v)));
            let edit = if !is_command && has_edit {
                Value::Object(workspace_edit(&s.root, a.get("edit")))
            } else {
                Value::Null
            };
            let raw = if !is_command && !has_edit {
                let mut r = a.as_object().cloned().unwrap_or_default();
                r.remove("edit");
                Value::Object(r)
            } else {
                Value::Null
            };
            let disabled = a
                .get("disabled")
                .and_then(|d| d.get("reason"))
                .filter(|v| js::truthy(Some(v)))
                .map_or(Value::Null, |r| json!(slice(&js::string(Some(r)), 300)));
            out.push(json!({
                "title": slice(title, 300),
                "kind": if is_command { String::new() } else { a.get("kind").filter(|v| js::truthy(Some(v))).map(|v| js::string(Some(v))).unwrap_or_default() },
                "preferred": js::truthy(a.get("isPreferred")),
                "disabled": disabled,
                "edit": edit,
                "command": command.unwrap_or(Value::Null),
                "raw": raw,
            }));
        }
        out
    }

    // GET (SSE): stato dei server e problemi dei file del progetto
    pub fn events(&self, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let id = req.param("id").to_string();
        self.project_root(&id)?;
        self.subscribers
            .lock()
            .expect("iscritti")
            .entry(id.clone())
            .or_default()
            .push(sse.clone());
        let all: Vec<_> = self.servers.lock().expect("server").clone();
        let list: Vec<Value> = all
            .iter()
            .filter(|s| s.project_id == id)
            .map(|s| self.server_info(s))
            .collect();
        sse.send("hello", json!({ "servers": list }));
        Ok(())
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let all: Vec<_> = self.servers.lock().expect("server").clone();
        for s in all {
            self.stop(&s, "stop");
        }
        let subs: Vec<_> = self
            .subscribers
            .lock()
            .expect("iscritti")
            .drain()
            .flat_map(|(_, v)| v)
            .collect();
        for send in subs {
            send.end();
        }
    }
}

fn locale_valid(l: &str) -> bool {
    // /^[a-z]{2,3}(?:-[A-Za-z]{2,4})?$/
    let (lang, region) = match l.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (l, None),
    };
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|c| c.is_ascii_lowercase())
        && region.is_none_or(|r| {
            (2..=4).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphabetic())
        })
}

fn add_log(i: &mut Inner, text: &str) {
    i.log
        .extend(text.split('\n').filter(|l| !l.is_empty()).map(String::from));
    if i.log.len() > MAX_LOG {
        let extra = i.log.len() - MAX_LOG;
        i.log.drain(..extra);
    }
}

fn progress_of(i: &Inner) -> Value {
    if i.progress.is_empty() || i.state != "ready" {
        return Value::Null;
    }
    i.progress.last().map_or(Value::Null, |(_, v)| v.clone())
}

// il comando dal provider: un eseguibile con percorso assoluto, argomenti e variabili come stringhe
type Spec = (String, Vec<String>, Vec<(String, String)>);
fn check_spec(spec: &Value) -> std::result::Result<Spec, String> {
    let bad = |what: &str| Err(format!("language server: {what}"));
    let command = match spec.get("command") {
        Some(Value::String(c)) if Path::new(c).is_absolute() && !c.contains('\0') => c.clone(),
        _ => return bad("command must be an absolute path"),
    };
    if !Path::new(&command).exists() {
        return bad(&format!("{command} not found"));
    }
    let args = match spec.get("args") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(a))
            if a.len() <= 100
                && a.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|s| js::length(s) <= 4096 && !s.contains('\0'))
                }) =>
        {
            a.iter()
                .map(|x| x.as_str().unwrap_or("").to_string())
                .collect()
        }
        _ => return bad("bad args"),
    };
    let key_ok = |k: &str| {
        let mut cs = k.chars();
        cs.next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let env = match spec.get("env") {
        None | Some(Value::Null) => vec![],
        Some(Value::Object(m))
            if m.iter()
                .all(|(k, v)| key_ok(k) && v.as_str().is_some_and(|s| !s.contains('\0'))) =>
        {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        }
        _ => return bad("bad env"),
    };
    Ok((command, args, env))
}

// Location | Location[] | LocationLink[] → [{ path | outside, range, text? }]
fn locations(root: &Path, result: &Value, with_text: bool) -> Value {
    let list: Vec<&Value> = match result {
        Value::Array(a) => a.iter().take(MAX_REFS).collect(),
        v if js::truthy(Some(v)) => vec![v],
        _ => vec![],
    };
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    let mut line_of = |rel: &str, n: usize| -> String {
        let lines = files.entry(rel.to_string()).or_insert_with(|| {
            let abs = rel.split('/').fold(root.to_path_buf(), |p, x| p.join(x));
            std::fs::read(abs)
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .split('\n')
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default()
        });
        let l = lines.get(n).map(String::as_str).unwrap_or("");
        slice(l.strip_suffix('\r').unwrap_or(l), 300)
    };
    let pick = |l: &Value, keys: &[&str]| {
        keys.iter()
            .find_map(|k| l.get(*k).filter(|v| js::truthy(Some(v))).cloned())
    };
    Value::Array(
        list.into_iter()
            .map(|l| {
                let uri = pick(l, &["targetUri", "uri"]);
                let range = pick(l, &["targetSelectionRange", "targetRange", "range"]);
                let mut out = from_uri(root, uri.as_ref());
                if let Some(r) = &range {
                    out.insert("range".into(), r.clone());
                }
                if with_text
                    && let (Some(Value::String(p)), Some(r)) = (out.get("path").cloned(), &range)
                {
                    let n = r["start"]["line"].as_u64().unwrap_or(0) as usize;
                    out.insert("text".into(), json!(line_of(&p, n)));
                }
                Value::Object(out)
            })
            .collect(),
    )
}

type Conv<'a> = dyn Fn(&Value, Option<&Value>) -> Map<String, Value> + 'a;

struct Sym {
    v: Map<String, Value>,
    children: Vec<Sym>,
}
impl Sym {
    fn into_value(self) -> Value {
        let mut v = self.v;
        v.insert(
            "children".into(),
            Value::Array(self.children.into_iter().map(Sym::into_value).collect()),
        );
        Value::Object(v)
    }
}

// DocumentSymbol[] (ad albero) o SymbolInformation[] (piatti, con containerName) →
// [{ name, detail, kind, range, at, children }]: at è dove si va cliccando
fn symbols(result: &Value, uri: &str) -> Value {
    let list: &[Value] = result.as_array().map_or(&[], Vec::as_slice);
    let conv = |d: &Value, range: Option<&Value>| -> Map<String, Value> {
        let range = range.cloned().or_else(|| d.get("range").cloned());
        let detail = d.get("detail").filter(|v| js::truthy(Some(v)));
        let at_from = d
            .get("selectionRange")
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .or_else(|| range.clone());
        let mut m = Map::new();
        m.insert("name".into(), json!(slice(&js::string(d.get("name")), 200)));
        m.insert(
            "detail".into(),
            json!(detail.map_or(String::new(), |v| slice(&js::string(Some(v)), 200))),
        );
        m.insert(
            "kind".into(),
            num(js::number(d.get("kind"))
                .filter(|n| *n != 0.0 && !n.is_nan())
                .unwrap_or(0.0)),
        );
        if let Some(r) = &range {
            m.insert("range".into(), r.clone());
        }
        if let Some(at) = at_from.and_then(|r| r.get("start").cloned()) {
            m.insert("at".into(), at);
        }
        m
    };
    let ok = |d: &Value| {
        d.get("name").is_some_and(Value::is_string)
            && (d.get("range").is_some_and(|v| js::truthy(Some(v)))
                || d.get("location")
                    .and_then(|l| l.get("range"))
                    .is_some_and(|v| js::truthy(Some(v))))
    };
    if list
        .iter()
        .any(|d| d.get("location").is_some_and(|v| js::truthy(Some(v))))
    {
        // piatti: un albero dai range che si contengono
        let mut flat: Vec<Sym> = list
            .iter()
            .filter(|d| {
                ok(d) && {
                    let u = d["location"].get("uri").filter(|v| js::truthy(Some(v)));
                    u.is_none_or(|u| u.as_str() == Some(uri))
                }
            })
            .take(MAX_SYMBOLS)
            .map(|d| Sym {
                v: conv(d, d["location"].get("range")),
                children: vec![],
            })
            .collect();
        let pos = |s: &Sym, end: &str| {
            let p = &s.v["range"][end];
            (
                p["line"].as_f64().unwrap_or(0.0),
                p["character"].as_f64().unwrap_or(0.0),
            )
        };
        let cmp = |p: (f64, f64), q: (f64, f64)| p.0.total_cmp(&q.0).then(p.1.total_cmp(&q.1));
        // a parità di inizio, prima il più grande
        flat.sort_by(|a, b| {
            cmp(pos(a, "start"), pos(b, "start")).then(cmp(pos(b, "end"), pos(a, "end")))
        });
        let before = |a: (f64, f64), b: (f64, f64)| a.0 < b.0 || (a.0 == b.0 && a.1 <= b.1);
        // pila di indici nel percorso dalla radice; i nodi chiusi si attaccano al genitore
        let mut roots: Vec<Sym> = vec![];
        let mut stack: Vec<Sym> = vec![];
        let close = |stack: &mut Vec<Sym>, roots: &mut Vec<Sym>| {
            let n = stack.pop().expect("pila");
            match stack.last_mut() {
                Some(parent) => parent.children.push(n),
                None => roots.push(n),
            }
        };
        for n in flat {
            while let Some(top) = stack.last() {
                if before(pos(&n, "end"), pos(top, "end")) {
                    break;
                }
                close(&mut stack, &mut roots);
            }
            stack.push(n);
        }
        while !stack.is_empty() {
            close(&mut stack, &mut roots);
        }
        return Value::Array(roots.into_iter().map(Sym::into_value).collect());
    }
    let mut budget = MAX_SYMBOLS as i64;
    fn walk(
        arr: Option<&Value>,
        budget: &mut i64,
        ok: &dyn Fn(&Value) -> bool,
        conv: &Conv,
    ) -> Vec<Value> {
        let mut out = vec![];
        for d in arr.and_then(Value::as_array).map_or(&[][..], Vec::as_slice) {
            if !ok(d) {
                continue;
            }
            *budget -= 1;
            if *budget < 0 {
                continue;
            }
            let mut n = conv(d, None);
            n.insert(
                "children".into(),
                Value::Array(walk(d.get("children"), budget, ok, conv)),
            );
            out.push(Value::Object(n));
        }
        out
    }
    Value::Array(walk(Some(result), &mut budget, &ok, &conv))
}

// InlayHint[] → [{ position, label, kind, left, right }] (label: testo, anche se il server lo dà a pezzi)
fn inlay_hints(result: &Value) -> Value {
    let list: &[Value] = result.as_array().map_or(&[], Vec::as_slice);
    let int = |v: &Value| v.as_f64().is_some_and(|n| n.fract() == 0.0);
    Value::Array(
        list.iter()
            .take(MAX_HINTS)
            .filter_map(|h| {
                let label = match h.get("label") {
                    Some(Value::Array(parts)) => parts
                        .iter()
                        .map(|p| match p.get("value") {
                            None | Some(Value::Null) => String::new(),
                            v => js::string(v),
                        })
                        .collect::<String>(),
                    None | Some(Value::Null) => String::new(),
                    v => js::string(v),
                };
                let label = slice(&label, 200);
                let position = h.get("position").cloned().unwrap_or(Value::Null);
                if label.is_empty() || !js::truthy(Some(&position)) || !int(&position["line"]) || !int(&position["character"]) {
                    return None;
                }
                let kind = match h.get("kind").and_then(Value::as_f64) {
                    Some(1.0) => json!("type"),
                    Some(2.0) => json!("parameter"),
                    _ => Value::Null,
                };
                Some(json!({
                    "position": position, "label": label, "kind": kind,
                    "left": js::truthy(h.get("paddingLeft")), "right": js::truthy(h.get("paddingRight")),
                }))
            })
            .collect(),
    )
}

// WorkspaceEdit → { changes: [{ path | outside, edits: [{ range, newText }] }] }
fn workspace_edit(root: &Path, edit: Option<&Value>) -> Map<String, Value> {
    let mut by_uri: Vec<(String, Vec<Value>)> = vec![];
    let add = |uri: String,
               edits: &[Value],
               by_uri: &mut Vec<(String, Vec<Value>)>,
               replace: bool| match by_uri.iter_mut().find(|(u, _)| *u == uri) {
        Some(slot) => {
            if replace {
                slot.1 = edits.to_vec();
            } else {
                slot.1.extend_from_slice(edits);
            }
        }
        None => by_uri.push((uri, edits.to_vec())),
    };
    if let Some(Value::Object(changes)) = edit.and_then(|e| e.get("changes")) {
        for (uri, edits) in changes {
            add(
                uri.clone(),
                edits.as_array().map_or(&[], Vec::as_slice),
                &mut by_uri,
                true,
            );
        }
    }
    if let Some(Value::Array(dcs)) = edit.and_then(|e| e.get("documentChanges")) {
        for dc in dcs {
            if dc.get("kind").is_some_and(|v| js::truthy(Some(v))) {
                // crea, rinomina o elimina file: non ancora
                let mut m = Map::new();
                m.insert("unsupported".into(), json!(true));
                return m;
            }
            let uri = js::string_or_undefined(dc.get("textDocument").and_then(|t| t.get("uri")));
            add(
                uri,
                dc.get("edits")
                    .and_then(Value::as_array)
                    .map_or(&[], Vec::as_slice),
                &mut by_uri,
                false,
            );
        }
    }
    let changes: Vec<Value> = by_uri
        .into_iter()
        .map(|(uri, edits)| {
            let mut m = from_uri(root, Some(&json!(uri)));
            m.insert(
                "edits".into(),
                Value::Array(
                    edits
                        .iter()
                        .map(|e| {
                            let text = match e.get("newText") {
                                None | Some(Value::Null) => String::new(),
                                v => js::string(v),
                            };
                            let mut o = Map::new();
                            if let Some(r) = e.get("range") {
                                o.insert("range".into(), r.clone());
                            }
                            o.insert("newText".into(), json!(text));
                            Value::Object(o)
                        })
                        .collect(),
                ),
            );
            Value::Object(m)
        })
        .collect();
    let mut m = Map::new();
    m.insert("changes".into(), Value::Array(changes));
    m
}

// quello che l'editor sa fare, per initialize
fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-16"] },
        "workspace": { "configuration": true, "workspaceFolders": true, "applyEdit": true, "workspaceEdit": { "documentChanges": true }, "executeCommand": { "dynamicRegistration": false } },
        "textDocument": {
            "synchronization": { "dynamicRegistration": false, "didSave": false, "willSave": false },
            "completion": {
                "contextSupport": true,
                "completionItem": { "snippetSupport": false, "documentationFormat": ["markdown", "plaintext"], "labelDetailsSupport": true, "deprecatedSupport": true, "insertReplaceSupport": false, "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits"] } },
                "completionItemKind": { "valueSet": (1..=25).collect::<Vec<u32>>() },
            },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "signatureHelp": { "contextSupport": true, "signatureInformation": { "documentationFormat": ["markdown", "plaintext"], "parameterInformation": { "labelOffsetSupport": true }, "activeParameterSupport": true } },
            "definition": { "linkSupport": true },
            "typeDefinition": { "linkSupport": true },
            "references": {},
            "rename": { "prepareSupport": true },
            "publishDiagnostics": { "relatedInformation": false, "versionSupport": false },
            "diagnostic": { "dynamicRegistration": false, "relatedDocumentSupport": false },
            "inlayHint": { "dynamicRegistration": false },
            "documentSymbol": { "dynamicRegistration": false, "hierarchicalDocumentSymbolSupport": true },
            "codeAction": {
                "codeActionLiteralSupport": { "codeActionKind": { "valueSet": CODE_ACTION_KINDS } },
                "isPreferredSupport": true, "disabledSupport": true, "dataSupport": true,
                "resolveSupport": { "properties": ["edit"] },
            },
        },
        "window": { "workDoneProgress": true },
    })
}

// capacità del server che il frontend usa
fn capabilities_of(c: &Value) -> Value {
    let on = |k: &str| js::truthy(c.get(k));
    let first = |v: Option<&Value>, n: usize| {
        Value::Array(
            v.and_then(Value::as_array)
                .map(|a| a.iter().take(n).cloned().collect())
                .unwrap_or_default(),
        )
    };
    let cp = c.get("completionProvider").filter(|v| js::truthy(Some(v)));
    let sp = c
        .get("signatureHelpProvider")
        .filter(|v| js::truthy(Some(v)));
    let rp = c.get("renameProvider");
    let ap = c.get("codeActionProvider");
    json!({
        "completion": cp.map_or(Value::Null, |cp| json!({ "triggerCharacters": first(cp.get("triggerCharacters"), 20), "resolve": js::truthy(cp.get("resolveProvider")) })),
        "hover": on("hoverProvider"),
        "signatureHelp": sp.map_or(Value::Null, |sp| json!({ "triggerCharacters": first(sp.get("triggerCharacters"), 10), "retriggerCharacters": first(sp.get("retriggerCharacters"), 10) })),
        "definition": on("definitionProvider"),
        "typeDefinition": on("typeDefinitionProvider"),
        "references": on("referencesProvider"),
        "rename": on("renameProvider"),
        "prepareRename": rp.is_some_and(|r| r.is_object() && js::truthy(r.get("prepareProvider"))),
        "inlayHint": on("inlayHintProvider"),
        "documentSymbol": on("documentSymbolProvider"),
        "codeAction": on("codeActionProvider"),
        "codeActionResolve": ap.is_some_and(|a| a.is_object() && js::truthy(a.get("resolveProvider"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simboli_piatti_in_albero_e_modifiche() {
        let r = |l1: u32, c1: u32, l2: u32, c2: u32| json!({ "start": { "line": l1, "character": c1 }, "end": { "line": l2, "character": c2 } });
        let flat = json!([
            { "name": "m", "kind": 6, "location": { "uri": "file:///a.ts", "range": r(1, 2, 2, 3) } },
            { "name": "C", "kind": 5, "location": { "uri": "file:///a.ts", "range": r(0, 0, 5, 1) } },
            { "name": "x", "kind": 13, "location": { "uri": "file:///b.ts", "range": r(7, 0, 7, 1) } },
            { "name": "f", "kind": 12, "location": { "uri": "file:///a.ts", "range": r(6, 0, 8, 1) } },
        ]);
        let t = symbols(&flat, "file:///a.ts");
        let names: Vec<_> = t
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["name"].clone())
            .collect();
        assert_eq!(names, [json!("C"), json!("f")]);
        assert_eq!(t[0]["children"][0]["name"], "m");
        assert_eq!(t[0]["at"], json!({ "line": 0, "character": 0 }));
        let e = workspace_edit(
            Path::new("/p"),
            Some(
                &json!({ "changes": { "file:///p/a.ts": [{ "range": r(0, 0, 0, 1), "newText": "x" }] }, "documentChanges": [{ "textDocument": { "uri": "file:///p/a.ts" }, "edits": [{ "range": r(1, 0, 1, 1) }] }] }),
            ),
        );
        assert_eq!(e["changes"][0]["path"], "a.ts");
        assert_eq!(e["changes"][0]["edits"][1]["newText"], "");
        assert!(
            workspace_edit(
                Path::new("/p"),
                Some(&json!({ "documentChanges": [{ "kind": "create" }] }))
            )
            .contains_key("unsupported")
        );
        assert_eq!(
            from_uri(Path::new("/p"), Some(&json!("http://x"))).get("outside"),
            Some(&json!("http://x"))
        );
        assert!(
            locale_valid("it")
                && locale_valid("pt-BR")
                && !locale_valid("IT")
                && !locale_valid("it-")
        );
        assert_eq!(ext_of("/a/b.Test.TS"), ".ts");
        assert_eq!(ext_of(".bashrc"), "");
    }
}
