//! Script (Kelbo 3): i file eseguibili delle cartelle di script dei progetti (bin, scripts,
//! tools…) avviati come processi tracciati, come gli script npm: output in streaming, arresto,
//! riavvio. L'interprete dipende dal tipo di file e dal sistema operativo; i file che qui non si
//! possono eseguire (un .bat su macOS) non sono elencati, quelli senza interprete installato sì,
//! spenti. Prescript cifrati con il vault e copie degli script con argomenti fissi.
//! Riscrittura in Rust di `server.js` (1.7.0): stesse rotte, risposte, errori, sezioni di
//! config.json, eventi, servizi e strumenti MCP.

#![allow(clippy::result_large_err)]

mod native;
use kelbo_ext::process::{self, Options, Proc};
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{
    Ctx, Error, Extension, Map, Project, Request, Result, Section, Service, Sse, Value, js, json,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

const MAX_LOG_LINES: usize = 1000;
/// cartella di script e due livelli sotto
const MAX_DEPTH: usize = 2;
const MAX_FILES: usize = 500;
const MAX_ARGS: usize = 50;
const MAX_ARG_LEN: usize = 1000;
const MAX_PRESCRIPT: usize = 2000;
const MAX_VARIANTS: usize = 100;
const MAX_LABEL: usize = 80;
const WIN: bool = cfg!(windows);

/// Cartelle cercate nella radice del progetto (le stesse del tratto "scripts" nel manifest)
const FOLDERS: [&str; 13] = [
    "bin",
    "script",
    "scripts",
    "local-scripts",
    "local_scripts",
    "dev-scripts",
    "tools",
    "tasks",
    ".scripts",
    "deploy",
    "deployment",
    "ops",
    "ci",
];

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

// ---- interpreti ----

/// comando → disponibile (cache: non cambia mentre Kelbo gira)
/// righe dell'output nel testo di un processo
const LOG_TEXT_LINES: usize = 400;
/// le rotte che il servizio `call` può usare
const CALLABLE: [&str; 5] = [
    "listProcesses",
    "processLogText",
    "run",
    "restartProcess",
    "stopProcess",
];

static COMMANDS: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Default::default);

fn has(cmd: &str) -> bool {
    if let Some(v) = COMMANDS.lock().expect("comandi").get(cmd) {
        return *v;
    }
    let v = kelbo_ext::has_command(cmd);
    COMMANDS.lock().expect("comandi").insert(cmd.into(), v);
    v
}

/// Node con i tipi TypeScript tolti: predefinito da Node 22.18 / 23.6, prima serve il flag
fn node_strips_types() -> bool {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    let (major, minor) = *VERSION.get_or_init(|| {
        let out = std::process::Command::new("node")
            .arg("-v")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let mut n = out
            .trim_start_matches('v')
            .split('.')
            .map(|x| x.parse::<u32>().unwrap_or(0));
        (n.next().unwrap_or(0), n.next().unwrap_or(0))
    });
    major > 23 || (major == 23 && minor >= 6) || (major == 22 && minor >= 18)
}

/// `\s` delle espressioni regolari di JavaScript
fn js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// `path.basename` (separatori del sistema)
fn basename(p: &str) -> String {
    let t = p.trim_end_matches(|c| c == '/' || (WIN && c == '\\'));
    t.rsplit(|c| c == '/' || (WIN && c == '\\'))
        .next()
        .unwrap_or("")
        .to_string()
}

/// `path.extname(name)`: dall'ultimo punto, se non è il primo carattere
fn extname(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && name[..i].chars().any(|c| c != '.') => &name[i..],
        _ => "",
    }
}

/// Prima riga "#!…" → [comando, ...argomenti] ("/usr/bin/env node" → ["node"])
fn shebang(file: &Path) -> Option<Vec<String>> {
    use std::io::Read;
    let mut buf = [0u8; 256];
    let mut f = std::fs::File::open(file).ok()?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let rest = head.strip_prefix("#!")?;
    let line = rest.split('\n').next().unwrap_or("");
    let line = line.strip_suffix('\r').unwrap_or(line);
    let parts: Vec<String> = js::trim(line)
        .split(js_space)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if parts.is_empty() {
        return None;
    }
    if basename(&parts[0]) == "env" {
        let rest: Vec<String> = parts[1..].iter().filter(|x| *x != "-S").cloned().collect();
        return (!rest.is_empty()).then_some(rest);
    }
    Some(parts)
}

/// Come si esegue un file: comando e argomenti prima del file, oppure `missing` se
/// l'interprete non c'è
#[derive(Clone, Debug, PartialEq)]
struct Runner {
    kind: &'static str,
    label: String,
    cmd: String,
    args: Vec<String>,
    shell: bool,
    missing: Option<String>,
}

fn runner(kind: &'static str, label: &str, cmd: &str, args: &[&str]) -> Runner {
    Runner {
        kind,
        label: label.into(),
        cmd: cmd.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        shell: false,
        missing: None,
    }
}

fn missing(kind: &'static str, label: &str, cmd: &str) -> Runner {
    Runner {
        missing: Some(cmd.into()),
        ..runner(kind, label, "", &[])
    }
}

/// Node: quello nel PATH (in Kelbo 2 era quello che faceva girare Kelbo)
fn node_runner(kind: &'static str, label: &str, args: Vec<String>) -> Runner {
    if !has("node") {
        return missing(kind, label, "node");
    }
    Runner {
        args,
        ..runner(kind, label, "node", &[])
    }
}

#[cfg(unix)]
fn executable(file: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(file.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: access(2) su una stringa C valida
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn executable(_file: &Path) -> bool {
    false
}

/// la shell dell'utente se è una di queste (stessa sintassi del suo terminale), altrimenti
/// bash o sh
fn pre_shell() -> String {
    if let Ok(user) = std::env::var("SHELL")
        && !user.is_empty()
        && ["bash", "zsh", "sh", "fish"].contains(&basename(&user).as_str())
        && Path::new(&user).exists()
    {
        return user;
    }
    if has("bash") { "bash" } else { "sh" }.into()
}

fn runner_for(file: &Path, project_dir: &Path) -> Option<Runner> {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = extname(&name).to_lowercase();
    let name = name.to_lowercase();
    if name.ends_with(".d.ts") || name.ends_with(".d.mts") || name.ends_with(".d.cts") {
        return None;
    }
    match ext.as_str() {
        ".js" | ".mjs" | ".cjs" => return Some(node_runner("node", "node", vec![])),
        ".ts" | ".mts" | ".cts" => {
            let tsx = project_dir.join("node_modules").join(".bin").join(if WIN {
                "tsx.cmd"
            } else {
                "tsx"
            });
            if tsx.exists() {
                return Some(Runner {
                    shell: WIN,
                    ..runner("ts", "tsx", &tsx.to_string_lossy(), &[])
                });
            }
            let args = if node_strips_types() {
                vec![]
            } else {
                vec!["--experimental-strip-types".to_string()]
            };
            return Some(node_runner("ts", "node", args));
        }
        _ => {}
    }
    // .sh: lo lancia la shell di default dell'utente come shell di login (-l: profilo caricato,
    // quindi ssh-agent, PATH, variabili del terminale). Eseguibile: la shell lo esegue ("$0"
    // "$@", come ./script.sh), quindi conta la sua riga "#!"; altrimenti la shell lo legge.
    // Su Windows bash (Git Bash)
    if ext == ".sh" && !WIN {
        let sh = pre_shell();
        let label = basename(&sh);
        let fish = label == "fish";
        if executable(file) {
            let c = if fish {
                "exec $argv"
            } else {
                "exec \"$0\" \"$@\""
            };
            return Some(runner("shell", &label, &sh, &["-l", "-c", c]));
        }
        // fish non legge gli script POSIX: sh
        return Some(if fish {
            runner("shell", "sh", "sh", &["-l"])
        } else {
            runner("shell", &label, &sh, &["-l"])
        });
    }
    let shell = |cmd: &str| {
        Some(if has(cmd) {
            runner("shell", cmd, cmd, &[])
        } else {
            missing("shell", cmd, cmd)
        })
    };
    match ext.as_str() {
        ".sh" | ".bash" => shell("bash"),
        ".zsh" => shell("zsh"),
        // fish: carica anche config.fish (funzioni, nvm.fish, fnm…), come nel terminale
        ".fish" => shell("fish"),
        ".ps1" if WIN => Some(runner(
            "powershell",
            "powershell",
            "powershell.exe",
            &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"],
        )),
        ".ps1" => {
            has("pwsh").then(|| runner("powershell", "pwsh", "pwsh", &["-NoProfile", "-File"]))
        }
        ".bat" | ".cmd" => WIN.then(|| runner("batch", "cmd", "cmd.exe", &["/d", "/c"])),
        // senza estensione (o con un'altra): solo se ha "#!", e non su Windows
        _ if WIN => None,
        _ => shebang_runner(file),
    }
}

/// Interprete dalla riga "#!" (anche "#!/usr/bin/env cmd"); None senza "#!"
fn shebang_runner(file: &Path) -> Option<Runner> {
    let sb = shebang(file)?;
    let (cmd, args) = (sb[0].clone(), sb[1..].to_vec());
    let label = basename(&cmd);
    if label == "node" {
        return Some(node_runner("node", &label, args));
    }
    let absolute = Path::new(&cmd).is_absolute();
    if (!absolute && !has(&cmd)) || (absolute && !Path::new(&cmd).exists()) {
        return Some(missing("shebang", &label, &cmd));
    }
    Some(Runner {
        args,
        ..runner("shebang", &label, &cmd, &[])
    })
}

// ---- ricerca degli script ----

/// percorso relativo alla radice del progetto, con "/"
fn to_rel(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

struct Entry {
    name: String,
    is_dir: bool,
    is_file: bool,
    is_link: bool,
}

/// `readdirSync(dir, { withFileTypes: true })` ordinato con `localeCompare` (None se non si legge)
fn entries(dir: &Path) -> Option<Vec<Entry>> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| {
            let t = e.file_type().ok();
            Entry {
                name: e.file_name().to_string_lossy().to_string(),
                is_dir: t.is_some_and(|t| t.is_dir()),
                is_file: t.is_some_and(|t| t.is_file()),
                is_link: t.is_some_and(|t| t.is_symlink()),
            }
        })
        .collect();
    out.sort_by(|a, b| js::locale_compare(&a.name, &b.name));
    Some(out)
}

fn script_entry(id: String, name: &str, folder: String, r: &Runner) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("name".into(), json!(name));
    o.insert("folder".into(), json!(folder));
    o.insert("kind".into(), json!(r.kind));
    o.insert("runner".into(), json!(r.label));
    o.insert("available".into(), json!(r.missing.is_none()));
    if let Some(m) = &r.missing {
        o.insert("missing".into(), json!(m));
    }
    Value::Object(o)
}

const SHELL_EXTS: &[&str] = if WIN {
    &[".sh", ".bash", ".zsh", ".fish", ".ps1", ".bat", ".cmd"]
} else {
    &[".sh", ".bash", ".zsh", ".fish", ".ps1"]
};

/// File della radice che vale come script: di shell per estensione, oppure eseguibile con "#!"
fn is_root_script(root: &Path, name: &str) -> bool {
    let full = root.join(name);
    let Ok(st) = std::fs::metadata(&full) else {
        return false;
    };
    if !st.is_file() {
        return false;
    }
    if SHELL_EXTS.contains(&extname(name).to_lowercase().as_str()) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        st.permissions().mode() & 0o111 != 0 && shebang(&full).is_some()
    }
    #[cfg(not(unix))]
    false
}

/// (cartelle trovate, script `{ id, name, folder, kind, runner, available, missing? }`).
/// `limit`: si ferma al primo n-esimo script (per il rilevamento del tratto)
fn discover(root: &Path, limit: usize, only_available: bool) -> (Vec<String>, Vec<Value>) {
    let mut found: Vec<Value> = Vec::new();
    let mut folders: Vec<String> = Vec::new();
    fn walk(
        root: &Path,
        dir: &Path,
        depth: usize,
        limit: usize,
        only_available: bool,
        found: &mut Vec<Value>,
    ) {
        let Some(list) = entries(dir) else { return };
        for e in list {
            if found.len() >= limit {
                return;
            }
            if e.name.starts_with('.') || e.name == "node_modules" {
                continue;
            }
            let full = dir.join(&e.name);
            if e.is_dir {
                if depth < MAX_DEPTH {
                    walk(root, &full, depth + 1, limit, only_available, found);
                }
                continue;
            }
            // link a un file (bin/x → ../lib/x.js): elencato; al momento di avviarlo si
            // controlla che punti dentro il progetto
            if !e.is_file && !(e.is_link && std::fs::metadata(&full).is_ok_and(|m| m.is_file())) {
                continue;
            }
            let Some(r) = runner_for(&full, root) else {
                continue;
            };
            if only_available && r.missing.is_some() {
                continue;
            }
            found.push(script_entry(
                to_rel(root, &full),
                &e.name,
                to_rel(root, dir),
                &r,
            ));
        }
    }
    // radice del progetto, senza sottocartelle: solo script di shell (deploy.sh, setup.ps1…) e
    // file eseguibili con "#!" (non i .js/.ts di configurazione: vite.config.ts, .eslintrc.js…)
    for e in entries(root).unwrap_or_default() {
        if found.len() >= limit {
            break;
        }
        if e.name.starts_with('.') || !is_root_script(root, &e.name) {
            continue;
        }
        let Some(r) = runner_for(&root.join(&e.name), root) else {
            continue;
        };
        if only_available && r.missing.is_some() {
            continue;
        }
        found.push(script_entry(e.name.clone(), &e.name, ".".into(), &r));
    }
    for f in FOLDERS {
        if found.len() >= limit {
            break;
        }
        let dir = root.join(f);
        if !std::fs::metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        folders.push(f.into());
        walk(root, &dir, 0, limit, only_available, &mut found);
        if found.len() >= limit {
            break;
        }
    }
    (folders, found)
}

fn discover_all(p: &Project) -> (Vec<String>, Vec<Value>) {
    discover(&p.path, MAX_FILES, false)
}

fn has_script(p: &Project, id: &str) -> bool {
    discover_all(p).1.iter().any(|s| s["id"] == id)
}

/// Script richiesto: deve essere fra quelli trovati (niente percorsi arbitrari) e restare
/// dentro il progetto anche seguendo i link simbolici
fn resolve_script(p: &Project, id: Option<&Value>) -> Result<(String, PathBuf, Runner)> {
    let id = match id {
        Some(Value::String(s)) if !s.is_empty() && js::length(s) <= 1024 => s.clone(),
        _ => return Err(err(400, "script_required", json!({}))),
    };
    let not_found = || err(404, "script_not_found", json!({ "script": id }));
    if !has_script(p, &id) {
        return Err(not_found());
    }
    let file = id
        .split('/')
        .fold(p.path.clone(), |acc, part| acc.join(part));
    let (Ok(real), Ok(real_root)) = (std::fs::canonicalize(&file), std::fs::canonicalize(&p.path))
    else {
        return Err(not_found());
    };
    if real != real_root && !real.starts_with(&real_root) {
        return Err(err(400, "script_outside", json!({ "script": id })));
    }
    let Some(r) = runner_for(&file, &p.path) else {
        return Err(not_found());
    };
    if let Some(m) = &r.missing {
        return Err(err(
            400,
            "runner_missing",
            json!({ "command": m, "script": id }),
        ));
    }
    Ok((id, file, r))
}

fn valid_args(a: &Value) -> Option<Vec<String>> {
    let list = a.as_array()?;
    if list.len() > MAX_ARGS {
        return None;
    }
    list.iter()
        .map(|x| match x {
            Value::String(s) if js::length(s) <= MAX_ARG_LEN && !s.contains('\0') => {
                Some(s.clone())
            }
            _ => None,
        })
        .collect()
}

fn check_args(args: Option<&Value>) -> Result<Vec<String>> {
    match args {
        None | Some(Value::Null) => Ok(vec![]),
        Some(a) => valid_args(a).ok_or_else(|| err(400, "args_invalid", json!({}))),
    }
}

// ---- prescript e copie: regole ----

fn is_command(c: &Value) -> bool {
    match c {
        Value::String(s) => {
            !js::trim(s).is_empty() && js::length(s) <= MAX_PRESCRIPT && !s.contains('\0')
        }
        _ => false,
    }
}

fn valid_label(l: Option<&Value>) -> bool {
    match l {
        Some(Value::String(s)) => {
            !js::trim(s).is_empty()
                && js::length(s) <= MAX_LABEL
                && !s.chars().any(|c| (c as u32) < 0x20)
        }
        _ => false,
    }
}

/// `/^[a-z0-9]{8,32}$/.test(v.id || '')`
fn valid_variant_id(id: Option<&Value>) -> bool {
    let s = if js::truthy(id) {
        js::string(id)
    } else {
        String::new()
    };
    (8..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn validate_variants(value: &Value) -> Result<()> {
    let bad = || err(400, "variants_invalid", json!({}));
    let Some(m) = value.as_object() else {
        return Err(bad());
    };
    for (project, list) in m {
        let Some(list) = list.as_array().filter(|l| l.len() <= MAX_VARIANTS) else {
            return Err(bad());
        };
        if !KEY_RE.is_match(project) {
            return Err(bad());
        }
        let mut ids: Vec<&Value> = Vec::new();
        for v in list {
            let ok = (v.is_object() || v.is_array())
                && valid_variant_id(v.get("id"))
                && !ids.contains(&&v["id"])
                && matches!(v.get("script"), Some(Value::String(s)) if !s.is_empty() && js::length(s) <= 1024)
                && valid_label(v.get("label"))
                && v.get("args").and_then(valid_args).is_some();
            if !ok {
                return Err(bad());
            }
            ids.push(&v["id"]);
        }
    }
    Ok(())
}

/// import in aggiunta: per progetto si aggiungono le copie che non ci sono (per id)
fn merge_variants(current: Option<&Value>, incoming: Value) -> Result<Value> {
    let mut out = current
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Value::Object(inc) = incoming {
        for (project, list) in inc {
            let have: Vec<Option<Value>> = out
                .get(&project)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|v| v.get("id").cloned())
                .collect();
            let mut next: Vec<Value> = out
                .get(&project)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Value::Array(l) = list {
                next.extend(
                    l.into_iter()
                        .filter(|v| !have.contains(&v.get("id").cloned())),
                );
            }
            out.insert(project, Value::Array(next));
        }
    }
    Ok(Value::Object(out))
}

fn validate_prescripts(value: &Value, cfg: &Map<String, Value>) -> Result<()> {
    let bad = |name: &str| err(400, name, json!({}));
    let Some(m) = value.as_object() else {
        return Err(bad("prescripts_invalid"));
    };
    for (project, bx) in m {
        if !KEY_RE.is_match(project) || !kelbo_ext::is_box(bx) {
            return Err(bad("prescripts_invalid"));
        }
    }
    if !m.is_empty() && !js::truthy(cfg.get("vault")) {
        return Err(bad("prescripts_without_vault"));
    }
    Ok(())
}

/// `process.platform`
fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        o => o,
    }
}

// ---- processi tracciati (come gli script npm) ----

struct Line {
    seq: u64,
    text: String,
}

/// Un processo tracciato (`pd` di Kelbo 2): resta lo stesso oggetto anche dopo un riavvio
struct Pd {
    uid: u64,
    id: String,
    project_id: String,
    project_label: String,
    script: String,
    args: Vec<String>,
    variant: Value,
    runner: Value,
    prescript: bool,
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
    listeners: Vec<(u64, Sender<()>)>,
}

#[derive(Default)]
struct State {
    processes: Vec<Pd>,
    notify_pending: bool,
}

impl State {
    fn get(&mut self, id: &str) -> Option<&mut Pd> {
        self.processes.iter_mut().find(|p| p.id == id)
    }
    fn by_uid(&mut self, uid: u64) -> Option<&mut Pd> {
        self.processes.iter_mut().find(|p| p.uid == uid)
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next() -> u64 {
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// stream dell'output aperti su un processo: svegliati a ogni riga, alla fine e alla rimozione
fn wake(pd: &mut Pd) {
    pd.listeners.retain(|(_, tx)| tx.send(()).is_ok());
}

fn log(pd: &mut Pd, text: String) {
    pd.seq += 1;
    pd.logs.push(Line { seq: pd.seq, text });
    if pd.logs.len() > MAX_LOG_LINES {
        let n = pd.logs.len() - MAX_LOG_LINES;
        pd.logs.drain(..n);
    }
    wake(pd);
}

/// Ferma l'intero albero del processo; force: SIGKILL (processi che non rispondono)
fn kill_tree(pd: &Pd) {
    if let (Some(p), Some(Value::Number(_))) = (&pd.proc, &pd.pid) {
        p.kill_group(false);
    }
}

fn public_process(pd: &Pd) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(pd.id));
    o.insert("projectId".into(), json!(pd.project_id));
    o.insert("projectLabel".into(), json!(pd.project_label));
    o.insert("script".into(), json!(pd.script));
    o.insert("args".into(), json!(pd.args));
    o.insert(
        "variant".into(),
        if js::truthy(Some(&pd.variant)) {
            pd.variant.clone()
        } else {
            Value::Null
        },
    );
    o.insert("runner".into(), pd.runner.clone());
    o.insert("prescript".into(), json!(pd.prescript));
    if let Some(pid) = &pd.pid {
        o.insert("pid".into(), pid.clone());
    }
    o.insert("startedAt".into(), pd.started_at.clone());
    o.insert("running".into(), json!(pd.running));
    o.insert("exitCode".into(), pd.exit_code.clone());
    Value::Object(o)
}

/// `{ id, pid }` (pid assente se undefined)
fn with_pid(mut o: Map<String, Value>, pd: &Pd) -> Value {
    if let Some(pid) = &pd.pid {
        o.insert("pid".into(), pid.clone());
    }
    Value::Object(o)
}

/// Uno script pronto da avviare: controlli fatti, prescript letto
struct Launch {
    script: String,
    file: PathBuf,
    runner: Runner,
    pre: Option<String>,
    cwd: PathBuf,
}

/// `JSON.stringify` per gli argomenti con spazi, virgolette o barre nella riga mostrata
fn shown_arg(x: &str) -> String {
    if x.is_empty()
        || x.chars()
            .any(|c| js_space(c) || matches!(c, '"' | '\'' | '\\'))
    {
        serde_json::to_string(x).unwrap_or_default()
    } else {
        x.to_string()
    }
}

struct Inner {
    me: Weak<Inner>,
    ctx: Arc<dyn Ctx>,
    st: Mutex<State>,
}

struct Script(Arc<Inner>);

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().expect("processi")
    }

    /// Avvisi alle pagine ("processes" quando un processo parte, finisce, si ferma o sparisce
    /// dall'elenco), raccolti per 100 ms
    fn notify(&self) {
        {
            let mut st = self.lock();
            if st.notify_pending {
                return;
            }
            st.notify_pending = true;
        }
        let Some(me) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            me.lock().notify_pending = false;
            me.ctx.emit("processes", Value::Null);
        });
    }

    // ---- prescript: comandi di shell prima dello script, cifrati con la master password ----
    // Possono contenere token e password: in config.json (sezione scriptPrescripts) c'è solo una
    // scatola del vault per progetto, { <progetto>: box }, che contiene { all?, scripts?: {
    // <script>: comando } }; quello dello script vince su quello del progetto. Con il vault
    // bloccato non si leggono né si usano (423)

    fn boxes(&self) -> Map<String, Value> {
        match self.ctx.config_get("scriptPrescripts") {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    /// (all, scripts) del progetto (vuoto se non ne ha); 423 con il vault bloccato
    fn read_prescripts(&self, project: &str) -> Result<(Option<String>, Map<String, Value>)> {
        let boxes = self.boxes();
        let Some(bx) = boxes.get(project).filter(|b| js::truthy(Some(b))) else {
            return Ok((None, Map::new()));
        };
        let unreadable = || err(500, "prescripts_unreadable", json!({}));
        let text = match self.ctx.vault_decrypt(bx) {
            Ok(t) => t,
            // gli errori del core (vault bloccato…) restano quelli; una scatola rovinata no
            Err(e) if e.internal => return Err(unreadable()),
            Err(e) => return Err(e),
        };
        let data: Value = serde_json::from_str(&text).map_err(|_| unreadable())?;
        let mut scripts = Map::new();
        if let Some(Value::Object(m)) = data.get("scripts") {
            for (id, cmd) in m {
                if is_command(cmd) {
                    scripts.insert(id.clone(), cmd.clone());
                }
            }
        }
        let all = data
            .get("all")
            .filter(|a| is_command(a))
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((all, scripts))
    }

    fn write_prescripts(
        &self,
        project: &str,
        all: &Option<String>,
        scripts: &Map<String, Value>,
    ) -> Result<()> {
        let mut rest = self.boxes();
        if all.is_some() || !scripts.is_empty() {
            let mut data = Map::new();
            if let Some(a) = all {
                data.insert("all".into(), json!(a));
            }
            data.insert("scripts".into(), Value::Object(scripts.clone()));
            let bx = self
                .ctx
                .vault_encrypt(&serde_json::to_string(&data).unwrap_or_default())?;
            rest.insert(project.into(), bx);
        } else {
            rest.shift_remove(project);
        }
        self.set("scriptPrescripts", Value::Object(rest))
    }

    fn prescript_of(&self, project: &str, script: &str) -> Result<Option<String>> {
        // senza prescript non serve il vault
        if !js::truthy(self.boxes().get(project)) {
            return Ok(None);
        }
        let (all, scripts) = self.read_prescripts(project)?;
        Ok(scripts
            .get(script)
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(all))
    }

    fn set(&self, key: &str, value: Value) -> Result<()> {
        let mut m = Map::new();
        m.insert(key.into(), value);
        self.ctx.config_update(m)
    }

    // ---- copie degli script: lo stesso script con un nome proprio e argomenti fissi ----
    // In config.json (sezione scriptVariants): { <progetto>: [{ id, script, label, args }] }, in
    // chiaro (i segreti vanno nel prescript, cifrato)

    fn all_variants(&self) -> Map<String, Value> {
        match self.ctx.config_get("scriptVariants") {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    fn variants_of(&self, project: &str) -> Vec<Value> {
        self.all_variants()
            .get(project)
            .filter(|v| js::truthy(Some(v)))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn save_variants(&self, project: &str, list: Vec<Value>) -> Result<()> {
        let mut rest = self.all_variants();
        if list.is_empty() {
            rest.shift_remove(project);
        } else {
            rest.insert(project.into(), Value::Array(list));
        }
        self.set("scriptVariants", Value::Object(rest))
    }

    fn variant_or_404(&self, project: &str, id: &Value) -> Result<Value> {
        self.variants_of(project)
            .into_iter()
            .find(|x| x.get("id") == Some(id))
            .ok_or_else(|| err(404, "variant_not_found", json!({})))
    }

    // ---- avvio ----

    fn prepare(&self, p: &Project, script: Option<&Value>) -> Result<Launch> {
        let (script, file, runner) = resolve_script(p, script)?;
        let pre = self.prescript_of(&p.id, &script)?;
        Ok(Launch {
            script,
            file,
            runner,
            pre,
            cwd: p.path.clone(),
        })
    }

    /// Avvia (o riavvia) lo script in un process group dedicato
    fn launch(&self, uid: u64, l: Launch, header: &str) {
        let args = {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else { return };
            pd.args.clone()
        };
        let r = &l.runner;
        let mut argv: Vec<String> = r.args.clone();
        argv.push(l.file.to_string_lossy().to_string());
        argv.extend(args.iter().cloned());
        let (cmd, cmd_args, shell) = match &l.pre {
            // stessa shell: variabili, nvm use, cd… del prescript valgono per lo script; se il
            // prescript fallisce lo script non parte. Script e argomenti arrivano come "$@",
            // mai dentro il testo
            Some(pre) if !WIN => {
                let sh = pre_shell();
                let mut a: Vec<String> = if basename(&sh) == "fish" {
                    // fish: niente "set -e", conta l'esito dell'ultimo comando; argomenti in $argv
                    vec![
                        "-c".into(),
                        format!("begin\n{pre}\nend; or exit $status\nexec $argv"),
                    ]
                } else {
                    vec![
                        "-c".into(),
                        format!("set -e\n{pre}\nset +e\nexec \"$@\""),
                        "kelbo-prescript".into(),
                    ]
                };
                a.push(r.cmd.clone());
                a.extend(argv);
                (sh, a, false)
            }
            Some(pre) => {
                let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
                let line = std::iter::once(r.cmd.as_str())
                    .chain(argv.iter().map(String::as_str))
                    .map(q)
                    .collect::<Vec<_>>()
                    .join(" ");
                (format!("{pre} && {line}"), vec![], true)
            }
            // tsx.cmd su Windows passa da cmd.exe: argomenti già validati
            None => (r.cmd.clone(), argv, r.shell),
        };
        let generation = next();
        let shown = r
            .args
            .iter()
            .chain(std::iter::once(&l.script))
            .chain(args.iter())
            .map(|x| shown_arg(x))
            .collect::<Vec<_>>()
            .join(" ");
        // il testo del prescript non va nell'output (può contenere token): solo che c'è
        let line = format!(
            "{header}$ {}{} {shown}",
            if l.pre.is_some() {
                "(prescript) && "
            } else {
                ""
            },
            r.label
        );
        let current = move |me: &Inner| -> bool {
            me.lock()
                .by_uid(uid)
                .is_some_and(|pd| pd.generation == generation)
        };
        let me_out = self.me.clone();
        let output = move |text: String| {
            // come stdout.on('data') di Kelbo 2: anche l'output del processo sostituito
            let Some(me) = me_out.upgrade() else { return };
            if let Some(pd) = me.lock().by_uid(uid) {
                log(pd, text);
            }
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
                // sveglia anche gli stream, che vedono running false
                log(
                    pd,
                    format!("\n[exit {}]", js::string_or_undefined(Some(&code))),
                );
            }
            me.notify();
        };
        let opts = Options {
            cwd: Some(&l.cwd),
            group: !WIN,
            shell,
            no_stderr: false,
            env: &[],
        };
        // generazione nuova prima di avviare: l'uscita del processo sostituito non conta più
        {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else { return };
            pd.generation = generation;
        }
        let spawned = process::spawn_with(&cmd, &cmd_args, opts, output, exit);
        {
            let mut st = self.lock();
            let Some(pd) = st.by_uid(uid) else { return };
            pd.proc = spawned.as_ref().ok().cloned();
            pd.pid = spawned.as_ref().ok().map(|p| json!(p.pid()));
            pd.runner = json!(r.label);
            pd.prescript = l.pre.is_some();
            pd.started_at = json!(kelbo_ext::iso_now());
            pd.running = true;
            pd.exit_code = Value::Null;
            let pid = match &pd.pid {
                Some(p) => p.to_string(),
                None => "undefined".into(),
            };
            log(pd, format!("{line} (pid {pid})\n"));
        }
        self.notify();
        if let Err(e) = spawned {
            // come Node: evento "error" e poi "close" con il codice negativo, subito dopo
            let me = self.me.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(5));
                let Some(me) = me.upgrade() else { return };
                for step in 0..2 {
                    if !current(&me) {
                        return;
                    }
                    {
                        let mut st = me.lock();
                        let Some(pd) = st.by_uid(uid) else { return };
                        pd.running = false;
                        if step == 0 {
                            log(pd, format!("\n[error: spawn {cmd} {}]", e.code));
                        } else {
                            pd.exit_code = json!(e.errno);
                            log(pd, format!("\n[exit {}]", e.errno));
                        }
                    }
                    me.notify();
                }
            });
        }
    }

    fn start_script(
        &self,
        p: &Project,
        script: Option<&Value>,
        args: Vec<String>,
        variant: Value,
    ) -> Result<String> {
        // prima i controlli: se lo script non è valido non resta un processo vuoto
        let l = self.prepare(p, script)?;
        let uid = next();
        let id = kelbo_ext::random_uuid();
        self.lock().processes.push(Pd {
            uid,
            id: id.clone(),
            project_id: p.id.clone(),
            project_label: p.label.clone(),
            script: l.script.clone(),
            args,
            variant,
            runner: Value::Null,
            prescript: false,
            pid: Some(Value::Null),
            proc: None,
            generation: 0,
            started_at: Value::Null,
            logs: vec![],
            seq: 0,
            running: false,
            exit_code: Value::Null,
            listeners: vec![],
        });
        self.launch(uid, l, "");
        self.notify();
        Ok(id)
    }

    /// `{ script, args, variant? }`: con variant, script e argomenti sono quelli della copia
    fn start_from(&self, p: &Project, body: &Value) -> Result<String> {
        match body.get("variant") {
            Some(v) if !v.is_null() => {
                let v = self.variant_or_404(&p.id, v)?;
                let args = v.get("args").and_then(valid_args).unwrap_or_default();
                self.start_script(p, v.get("script"), args, v["id"].clone())
            }
            _ => {
                let args = check_args(body.get("args"))?;
                // gli argomenti prima dello script (argomenti di startScript in Kelbo 2)
                self.start_script(p, body.get("script"), args, Value::Null)
            }
        }
    }

    fn public_of(&self, id: &str) -> Option<Value> {
        self.lock().get(id).map(|pd| public_process(pd))
    }

    fn stop(&self, id: &str) -> Result<()> {
        let pd = {
            let mut st = self.lock();
            let Some(i) = st.processes.iter().position(|p| p.id == id) else {
                return Err(err(404, "process_not_found", json!({})));
            };
            st.processes.remove(i)
        };
        kill_tree(&pd);
        // via dall'elenco: gli stream aperti si svegliano e vedono che non c'è più
        drop(pd);
        self.notify();
        Ok(())
    }

    fn project_or_404(&self, id: Option<&Value>) -> Result<Project> {
        let p = match id {
            Some(Value::String(s)) => self.ctx.project(s),
            _ => None,
        };
        p.ok_or_else(|| {
            err(
                404,
                "project_not_found",
                json!({ "id": js::string_or_undefined(id) }),
            )
        })
    }

    fn list(&self, req: &Request) -> Result<Value> {
        let p = self.project_or_404(Some(&json!(req.param("id"))))?;
        // prescript solo con il vault sbloccato; bloccato: si sa solo che ci sono
        let (prescripts, locked) = match self.read_prescripts(&p.id) {
            Ok((all, scripts)) => (json!({ "all": all, "scripts": scripts }), false),
            Err(e) if e.status == 423 => (Value::Null, true),
            Err(e) => return Err(e),
        };
        let (folders, scripts) = discover_all(&p);
        Ok(json!({
            "folders": folders,
            "scripts": scripts,
            "platform": platform(),
            "prescripts": prescripts,
            "prescriptsLocked": locked,
            "variants": self.variants_of(&p.id),
        }))
    }

    /// `{ label, args }` dal corpo della richiesta, validati
    fn variant_fields(body: &Value) -> Result<(Value, Vec<String>)> {
        let label = match body.get("label") {
            Some(Value::String(s)) => Some(json!(js::trim(s))),
            l => l.cloned(),
        };
        if !valid_label(label.as_ref()) {
            return Err(err(400, "variant_label", json!({ "max": MAX_LABEL })));
        }
        Ok((label.unwrap_or_default(), check_args(body.get("args"))?))
    }

    fn create_variant(&self, req: &Request) -> Result<Value> {
        let p = self.project_or_404(Some(&json!(req.param("id"))))?;
        let script = req.body.get("script");
        let Some(script) = script
            .and_then(Value::as_str)
            .filter(|s| has_script(&p, s))
            .map(str::to_string)
        else {
            return Err(err(
                404,
                "script_not_found",
                json!({ "script": js::string_or_undefined(script) }),
            ));
        };
        let list = self.variants_of(&p.id);
        if list.len() >= MAX_VARIANTS {
            return Err(err(
                400,
                "variants_too_many",
                json!({ "max": MAX_VARIANTS }),
            ));
        }
        let (label, args) = Self::variant_fields(&req.body)?;
        // 6 byte casuali in esadecimale (i primi 12 caratteri di un UUID v4 lo sono)
        let id: String = kelbo_ext::random_uuid()
            .chars()
            .filter(|c| *c != '-')
            .take(12)
            .collect();
        let v = json!({ "id": id, "script": script, "label": label, "args": args });
        // subito dopo le altre copie dello stesso script
        let after = list.iter().rposition(|x| x["script"] == script.as_str());
        let mut next = list;
        next.insert(after.map_or(next.len(), |i| i + 1), v.clone());
        self.save_variants(&p.id, next)?;
        Ok(v)
    }

    fn update_variant(&self, req: &Request) -> Result<Value> {
        let p = self.project_or_404(Some(&json!(req.param("id"))))?;
        let v = self.variant_or_404(&p.id, &json!(req.param("vid")))?;
        let (label, args) = Self::variant_fields(&req.body)?;
        let mut next = v.as_object().cloned().unwrap_or_default();
        next.insert("label".into(), label);
        next.insert("args".into(), json!(args));
        let next = Value::Object(next);
        let list = self
            .variants_of(&p.id)
            .into_iter()
            .map(|x| if x["id"] == v["id"] { next.clone() } else { x })
            .collect();
        self.save_variants(&p.id, list)?;
        Ok(next)
    }

    fn delete_variant(&self, req: &Request) -> Result<Value> {
        let p = self.project_or_404(Some(&json!(req.param("id"))))?;
        let v = self.variant_or_404(&p.id, &json!(req.param("vid")))?;
        let list = self
            .variants_of(&p.id)
            .into_iter()
            .filter(|x| x["id"] != v["id"])
            .collect();
        self.save_variants(&p.id, list)?;
        Ok(json!({ "ok": true }))
    }

    /// `{ script?, command }`: prescript dello script (o del progetto senza script); vuoto lo
    /// toglie
    fn set_prescript(&self, req: &Request) -> Result<Value> {
        let p = self.project_or_404(Some(&json!(req.param("id"))))?;
        let script = req.body.get("script");
        let text = match req.body.get("command") {
            Some(Value::String(s)) => Some(json!(js::trim(&s.replace("\r\n", "\n")))),
            c => c.cloned(),
        };
        let empty = matches!(&text, None | Some(Value::Null))
            || text.as_ref().and_then(Value::as_str) == Some("");
        if !empty && !text.as_ref().is_some_and(is_command) {
            return Err(err(400, "prescript_invalid", json!({})));
        }
        if let Some(s) = script.filter(|s| !s.is_null())
            && !s.as_str().is_some_and(|s| has_script(&p, s))
        {
            return Err(err(
                404,
                "script_not_found",
                json!({ "script": js::string(Some(s)) }),
            ));
        }
        // serve il vault anche per togliere: la scatola contiene gli altri prescript del progetto
        let (mut all, mut scripts) = self.read_prescripts(&p.id)?;
        let text = text
            .as_ref()
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        match script.and_then(Value::as_str).filter(|s| !s.is_empty()) {
            Some(s) => match &text {
                Some(t) => {
                    scripts.insert(s.into(), json!(t));
                }
                None => {
                    scripts.shift_remove(s);
                }
            },
            None => all = text,
        }
        self.write_prescripts(&p.id, &all, &scripts)?;
        Ok(json!({ "all": all, "scripts": scripts }))
    }

    fn restart(&self, req: &Request) -> Result<Value> {
        let id = req.param("id");
        let (uid, project_id, script) = {
            let mut st = self.lock();
            let Some(pd) = st.get(id) else {
                return Err(err(404, "process_not_found", json!({})));
            };
            (pd.uid, pd.project_id.clone(), pd.script.clone())
        };
        let Some(p) = self.ctx.project(&project_id) else {
            return Err(err(400, "project_gone", json!({})));
        };
        // vault bloccato: 423 prima di fermare quello che gira
        self.prescript_of(&p.id, &script)?;
        let prepared = self.prepare(&p, Some(&json!(script)));
        if let Some(pd) = self.lock().by_uid(uid) {
            kill_tree(pd);
        }
        self.launch(uid, prepared?, "\n--- ↻ ---\n");
        let mut st = self.lock();
        let Some(pd) = st.by_uid(uid) else {
            return Ok(json!({ "ok": true }));
        };
        Ok(with_pid(
            {
                let mut m = Map::new();
                m.insert("ok".into(), json!(true));
                m
            },
            pd,
        ))
    }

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
                return Err(err(404, "process_not_found", json!({})));
            };
            let kind = if resume.is_none() {
                "history"
            } else {
                "stdout"
            };
            flush(pd, &mut last, kind, &sse);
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

impl Extension for Script {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "list",
            "setPrescript",
            "createVariant",
            "updateVariant",
            "deleteVariant",
            "run",
            "listProcesses",
            "stopProcess",
            "restartProcess",
            "dismissProcess",
            "processStream",
            "processLogText",
            "nativeProjects",
            "nativeView",
            "nativeOp",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["scripts", "processes", "run", "stop", "output"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![
            Section {
                key: "scriptVariants".into(),
                empty: Some(json!({})),
                validate: Some(Arc::new(|v, _| validate_variants(v))),
                merge: Some(Arc::new(merge_variants)),
                ..Default::default()
            },
            Section {
                key: "scriptPrescripts".into(),
                empty: Some(json!({})),
                validate: Some(Arc::new(validate_prescripts)),
                ..Default::default()
            },
        ]
    }

    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "processes",
                is_async: false,
            },
            Service {
                name: "call",
                is_async: false,
            },
        ]
    }

    fn has_project_links(&self) -> bool {
        true
    }

    /// Dati collegati a un progetto (pannello 📁 Progetti, prima di rimuoverlo); cifrati: se
    /// ne segnala solo la presenza
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = js::string(project.get("id"));
        let mut out = vec![];
        if js::truthy(self.0.boxes().get(&id)) {
            out.push(json!({ "key": "links.prescripts" }));
        }
        let n = self.0.variants_of(&id).len();
        if n > 0 {
            out.push(json!({ "key": "links.variants", "params": { "count": n } }));
        }
        out
    }

    /// Tratto "scripts": la cartella c'è (filtro del core), qui si conferma che contiene almeno
    /// uno script eseguibile su questo computer
    fn detect_trait(&self, id: &str, dir: &Path) -> bool {
        id == "scripts" && !discover(dir, 1, true).1.is_empty()
    }

    /// per l'estensione ports o altre: processi in esecuzione (pid = process group)
    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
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
                    query: HashMap::new(),
                    body: args.get(2).cloned().unwrap_or(json!({})),
                    headers: HashMap::new(),
                };
                self.route(&handler, &req)
            }
            "processes" => Ok(Value::Array(
                self.0
                    .lock()
                    .processes
                    .iter()
                    .filter(|pd| pd.running)
                    .map(|pd| {
                        let mut o = Map::new();
                        o.insert("id".into(), json!(pd.id));
                        if let Some(pid) = &pd.pid {
                            o.insert("pid".into(), pid.clone());
                        }
                        o.insert("project".into(), json!(pd.project_label));
                        o.insert("projectId".into(), json!(pd.project_id));
                        o.insert("script".into(), json!(pd.script));
                        Value::Object(o)
                    })
                    .collect(),
            )),
            _ => Err(Error::internal(format!("servizio sconosciuto: {name}"))),
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        let me = &self.0;
        match handler {
            "scripts" => {
                let project = args.get("project");
                let list = if js::truthy(project) {
                    vec![me.project_or_404(project)?]
                } else {
                    me.ctx.projects(&["scripts"])
                };
                let projects: Vec<Value> = list
                    .iter()
                    .map(|p| {
                        let (folders, scripts) = discover_all(p);
                        json!({
                            "id": p.id, "label": p.label, "path": p.path.to_string_lossy(),
                            "folders": folders, "scripts": scripts, "variants": me.variants_of(&p.id),
                        })
                    })
                    .collect();
                Ok(json!({ "projects": projects }))
            }
            "processes" => Ok(json!({
                "processes": me.lock().processes.iter().map(public_process).collect::<Vec<_>>()
            })),
            "run" => {
                let p = me.project_or_404(args.get("project"))?;
                let id = me.start_from(&p, args)?;
                Ok(json!({ "started": true, "process": me.public_of(&id) }))
            }
            "stop" => {
                let id = args.get("process");
                me.stop(id.and_then(Value::as_str).unwrap_or("\0"))?;
                let mut o = Map::new();
                o.insert("stopped".into(), json!(true));
                if let Some(id) = id {
                    o.insert("id".into(), id.clone());
                }
                Ok(Value::Object(o))
            }
            "output" => {
                let lines = match args.get("lines") {
                    None => Some(100.0),
                    l => js::parse_int(l),
                };
                let n = lines
                    .filter(|n| *n != 0.0)
                    .unwrap_or(100.0)
                    .clamp(1.0, 2000.0) as usize;
                let st = me.lock();
                let pd = args
                    .get("process")
                    .and_then(Value::as_str)
                    .and_then(|id| st.processes.iter().find(|p| p.id == id))
                    .ok_or_else(|| err(404, "process_not_found", json!({})))?;
                let text: String = pd.logs.iter().map(|l| l.text.as_str()).collect();
                let parts: Vec<&str> = text.split('\n').collect();
                let mut o = match public_process(pd) {
                    Value::Object(o) => o,
                    _ => Map::new(),
                };
                o.insert(
                    "output".into(),
                    json!(parts[parts.len().saturating_sub(n)..].join("\n")),
                );
                o.insert("truncated".into(), json!(parts.len() > n));
                Ok(Value::Object(o))
            }
            _ => Err(Error::internal(format!("strumento sconosciuto: {handler}"))),
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let me = &self.0;
        match handler {
            "list" => me.list(req),
            "createVariant" => me.create_variant(req),
            "updateVariant" => me.update_variant(req),
            "deleteVariant" => me.delete_variant(req),
            "setPrescript" => me.set_prescript(req),
            "run" => {
                let p = me.project_or_404(Some(&json!(req.param("id"))))?;
                let id = me.start_from(&p, &req.body)?;
                let mut st = me.lock();
                let mut o = Map::new();
                o.insert("id".into(), json!(id));
                Ok(match st.get(&id) {
                    Some(pd) => with_pid(o, pd),
                    None => Value::Object(o),
                })
            }
            "listProcesses" => Ok(Value::Array(
                me.lock().processes.iter().map(public_process).collect(),
            )),
            // le ultime righe dell'output come testo (interfaccia nativa, Monitor)
            "processLogText" => {
                let mut st = me.lock();
                let pd = st
                    .get(req.param("id"))
                    .ok_or_else(|| err(404, "process_not_found", json!({})))?;
                let from = pd.logs.len().saturating_sub(LOG_TEXT_LINES);
                let text: String = pd.logs[from..].iter().map(|l| l.text.as_str()).collect();
                Ok(json!({ "text": text, "running": pd.running, "exitCode": pd.exit_code }))
            }
            "stopProcess" => {
                me.stop(req.param("id"))?;
                Ok(json!({ "ok": true }))
            }
            "restartProcess" => me.restart(req),
            // Toglie dalla lista un processo già terminato
            "dismissProcess" => {
                {
                    let mut st = me.lock();
                    let Some(i) = st.processes.iter().position(|p| p.id == req.param("id")) else {
                        return Err(err(404, "process_not_found", json!({})));
                    };
                    if st.processes[i].running {
                        return Err(err(409, "process_running", json!({})));
                    }
                    st.processes.remove(i);
                }
                me.notify();
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        match handler {
            "processStream" => self.0.stream(req, sse),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    /// ri-cifrati dal core al cambio della master password; persi con il reset
    fn vault_reset(&self, _cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        let mut m = Map::new();
        m.insert("scriptPrescripts".into(), json!({}));
        Ok(m)
    }

    fn shutdown(&self) {
        for pd in &self.0.lock().processes {
            kill_tree(pd);
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        let inner = Arc::new_cyclic(|me| Inner {
            me: me.clone(),
            ctx,
            st: Mutex::new(State::default()),
        });
        Box::new(Script(inner))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shebang_e_estensioni() {
        let dir = std::env::temp_dir().join(format!("kelbo-script-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x");
        std::fs::write(&f, "#!/usr/bin/env -S python3 -u\r\nprint(1)").unwrap();
        assert_eq!(shebang(&f), Some(vec!["python3".into(), "-u".into()]));
        std::fs::write(&f, "#!/bin/sh\n").unwrap();
        assert_eq!(shebang(&f), Some(vec!["/bin/sh".into()]));
        std::fs::write(&f, "echo").unwrap();
        assert_eq!(shebang(&f), None);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(extname("a.SH"), ".SH");
        assert_eq!(extname(".bashrc"), "");
        assert_eq!(extname("tool"), "");
        assert_eq!(shown_arg("a b"), "\"a b\"");
        assert_eq!(shown_arg(""), "\"\"");
        assert_eq!(shown_arg("--x"), "--x");
    }

    #[test]
    fn copie_e_unione() {
        let ok =
            json!({ "p": [{ "id": "abcdefgh", "script": "bin/x", "label": "X", "args": [] }] });
        assert!(validate_variants(&ok).is_ok());
        let dup = json!({ "p": [ok["p"][0], ok["p"][0]] });
        assert!(validate_variants(&dup).is_err());
        assert!(
            validate_variants(
                &json!({ "p": [{ "id": "short", "script": "a", "label": "X", "args": [] }] })
            )
            .is_err()
        );
        let merged = merge_variants(
            Some(&ok),
            json!({ "p": [ok["p"][0], { "id": "zzzzzzzz" }], "q": [] }),
        )
        .unwrap();
        assert_eq!(merged["p"].as_array().unwrap().len(), 2);
        assert_eq!(merged["q"], json!([]));
    }
}
