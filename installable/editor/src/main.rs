//! Editor: cartelle e file di un progetto (una cartella alla volta), lettura e salvataggio dei file
//! di testo, file e cartelle nuovi, rinomina ed eliminazione. Ogni percorso è relativo alla cartella
//! del progetto e resta dentro di essa, anche seguendo i link; un file cambiato sul disco dopo
//! l'apertura non viene sovrascritto senza conferma. .git non si tocca. Più git (stato, blame,
//! file dell'ultimo commit), ricerca e sostituzione nel progetto, Prettier ed ESLint del progetto,
//! sorveglianza dei file, rotte CodeIgniter e language server dei provider (`lsp.rs`).
//! Stesse risposte della versione JavaScript (2.17), chiavi JSON nello stesso ordine.
#![allow(clippy::result_large_err)]
mod jsre;
mod lsp;
mod php;

use kelbo_ext::{Body, Ctx, Error, Extension, Map, Project, Request, Result, Sse, Value, js, json};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const MAX_FILE: usize = 2 * 1024 * 1024; // oltre: non si apre nell'editor
const MAX_ENTRIES: usize = 2000; // voci di una cartella mostrate
const HIDDEN: [&str; 3] = [".git", ".DS_Store", "Thumbs.db"];
const MAX_LIST: usize = 50000; // file del progetto per l'apertura rapida e la ricerca
const SEARCH_MAX: usize = 2000; // risultati della ricerca nel progetto
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15); // poi la ricerca si ferma
const SNIPPET: usize = 240; // caratteri della riga mostrati intorno al risultato
// senza git: cartelle saltate nell'elenco dei file (dipendenze, build, cache)
const SKIP_DIRS: [&str; 21] = [
    ".git",
    "node_modules",
    "bower_components",
    "dist",
    "build",
    "out",
    "coverage",
    ".angular",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".cache",
    ".turbo",
    ".parcel-cache",
    "vendor",
    "__pycache__",
    ".venv",
    "venv",
    "target",
    ".idea",
    ".vscode-test",
];
const MAX_WATCH: usize = 300;
const WATCH_MS: Duration = Duration::from_millis(250);
const MAX_IMAGE: u64 = 20 * 1024 * 1024;
// immagini del progetto per l'anteprima Markdown: il tipo deciso dall'estensione
const IMAGE_TYPES: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
    ("svg", "image/svg+xml"),
];

pub(crate) fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

/// numero JSON come in JavaScript (1 e non 1.0)
pub(crate) fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn ps(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `stat.mtimeMs` di Node
fn mtime_ms(m: &std::fs::Metadata) -> f64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.mtime() as f64 * 1e3 + m.mtime_nsec() as f64 / 1e6
    }
    #[cfg(not(unix))]
    {
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| {
                d.as_secs() as f64 * 1e3 + d.subsec_nanos() as f64 / 1e6
            })
    }
}

/// `err.code || err.message` di Node per un errore del file system
fn io_code(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    if e.raw_os_error() == Some(1) {
        return "EPERM".into();
    }
    match e.kind() {
        K::NotFound => "ENOENT",
        K::PermissionDenied => "EACCES",
        K::AlreadyExists => "EEXIST",
        K::NotADirectory => "ENOTDIR",
        K::IsADirectory => "EISDIR",
        K::DirectoryNotEmpty => "ENOTEMPTY",
        K::CrossesDevices => "EXDEV",
        K::ReadOnlyFilesystem => "EROFS",
        K::StorageFull => "ENOSPC",
        K::ResourceBusy => "EBUSY",
        K::InvalidInput => "EINVAL",
        _ => return e.to_string(),
    }
    .into()
}

pub(crate) fn project(ctx: &dyn Ctx, id: &str) -> Result<Project> {
    ctx.project(id)
        .ok_or_else(|| err(404, "project_not_found", json!({ "project": id })))
}

pub(crate) struct Resolved {
    pub root: PathBuf,
    pub real: PathBuf,
    pub rel: String,
}

fn path_ok(rel: &str) -> bool {
    !rel.contains('\0') && js::length(rel) <= 1024
}
fn is_absolute(rel: &str) -> bool {
    Path::new(rel).is_absolute()
        || (cfg!(windows) && (rel.starts_with('/') || rel.starts_with('\\')))
}
fn split_parts(rel: &str) -> Vec<&str> {
    rel.split(['/', '\\']).filter(|x| !x.is_empty()).collect()
}
fn under(root: &Path, real: &Path) -> bool {
    real == root || ps(real).starts_with(&format!("{}{MAIN_SEPARATOR}", ps(root)))
}

/// percorso relativo ("" la radice) → assoluto, reale, dentro il progetto
pub(crate) fn resolve(p: &Project, rel: Option<&Value>) -> Result<Resolved> {
    let bad = || err(400, "bad_path", json!({}));
    let Some(Value::String(rel)) = rel else {
        return Err(bad());
    };
    if !path_ok(rel) {
        return Err(bad());
    }
    let parts = split_parts(rel);
    if is_absolute(rel)
        || parts
            .iter()
            .any(|x| *x == ".." || *x == "." || *x == ".git")
    {
        return Err(bad());
    }
    let root = std::fs::canonicalize(&p.path)
        .map_err(|_| err(404, "project_missing", json!({ "path": ps(&p.path) })))?;
    let real = std::fs::canonicalize(parts.iter().fold(root.clone(), |a, x| a.join(x)))
        .map_err(|_| err(404, "not_found", json!({ "path": rel })))?;
    if !under(&root, &real) {
        return Err(err(400, "outside", json!({ "path": rel })));
    }
    Ok(Resolved {
        root,
        real,
        rel: parts.join("/"),
    })
}

/// nome di un file o di una cartella nuova: niente separatori né caratteri di controllo (su Windows
/// neanche quelli riservati, il punto o lo spazio finale e i nomi dei dispositivi)
fn name_ok(name: &str) -> bool {
    let n = js::length(name);
    if !(1..=255).contains(&n) || name.chars().any(|c| (c as u32) < 0x20 || c == '/') {
        return false;
    }
    if cfg!(windows) {
        if name.chars().any(|c| "\\:*?\"<>|".contains(c))
            || name.ends_with('.')
            || name.ends_with(' ')
        {
            return false;
        }
        let stem = name.split('.').next().unwrap_or("").to_uppercase();
        let dev = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit());
        if dev {
            return false;
        }
    }
    true
}
fn drive_like(rel: &str) -> bool {
    let b = rel.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

struct Entry {
    abs: PathBuf,
    rel: String,
    stat: Option<std::fs::Metadata>,
}

// Voce da creare, rinominare o eliminare: la cartella che la contiene è reale e dentro il
// progetto, la voce no (un link si rinomina o si elimina lui, non quello a cui punta)
fn entry(p: &Project, rel: Option<&Value>, exists: bool) -> Result<Entry> {
    let bad = || err(400, "bad_path", json!({}));
    let Some(Value::String(rel)) = rel else {
        return Err(bad());
    };
    if !path_ok(rel) || is_absolute(rel) || drive_like(rel) {
        return Err(bad());
    }
    let mut parts = split_parts(rel);
    let name = parts.pop();
    let Some(name) = name.filter(|n| *n != "." && *n != ".." && name_ok(n)) else {
        return Err(err(400, "bad_name", json!({ "name": name.unwrap_or("") })));
    };
    if parts.contains(&".git") || name == ".git" {
        return Err(bad());
    }
    let parent = resolve(p, Some(&json!(parts.join("/"))))?;
    if !std::fs::metadata(&parent.real).is_ok_and(|m| m.is_dir()) {
        return Err(err(400, "not_directory", json!({ "path": parent.rel })));
    }
    let abs = parent.real.join(name);
    let rel_out = if parent.rel.is_empty() {
        name.to_string()
    } else {
        format!("{}/{name}", parent.rel)
    };
    let stat = std::fs::symlink_metadata(&abs).ok();
    if exists && stat.is_none() {
        return Err(err(404, "not_found", json!({ "path": rel_out })));
    }
    if !exists && stat.is_some() {
        return Err(err(409, "exists", json!({ "path": rel_out })));
    }
    Ok(Entry {
        abs,
        rel: rel_out,
        stat,
    })
}

// Cartelle che mancano prima della voce nuova ("a/b/c.ts"): quella più in fondo che esiste è
// reale e dentro il progetto (resolve), le altre si creano con nomi controllati
fn make_parents(p: &Project, rel: Option<&Value>) -> Result<()> {
    let bad = || err(400, "bad_path", json!({}));
    let Some(Value::String(rel)) = rel else {
        return Err(bad());
    };
    if !path_ok(rel) || is_absolute(rel) || drive_like(rel) {
        return Err(bad());
    }
    let mut parts = split_parts(rel);
    parts.pop();
    let mut have = parts.len();
    while have > 0 {
        match resolve(p, Some(&json!(parts[..have].join("/")))) {
            Ok(_) => break,
            Err(e) if e.status == 404 => have -= 1,
            Err(e) => return Err(e),
        }
    }
    if have == parts.len() {
        return Ok(());
    }
    let missing = &parts[have..];
    let wrong = |x: &&&str| [".", "..", ".git"].contains(*x) || !name_ok(x);
    if let Some(n) = missing.iter().find(wrong) {
        return Err(err(400, "bad_name", json!({ "name": n })));
    }
    let base = resolve(p, Some(&json!(parts[..have].join("/"))))?;
    if !std::fs::metadata(&base.real).is_ok_and(|m| m.is_dir()) {
        return Err(err(400, "not_directory", json!({ "path": base.rel })));
    }
    std::fs::create_dir_all(missing.iter().fold(base.real.clone(), |a, x| a.join(x))).map_err(|e| {
        err(
            403,
            "unwritable",
            json!({ "path": parts.join("/"), "error": io_code(&e) }),
        )
    })
}

fn is_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(8000)].contains(&0)
}

// ---- ordine dei nomi: localeCompare(b, undefined, { numeric: true, sensitivity: 'base' }) ----

const ORDER: &[&str] = &[
    " ", "_", "-", ",", ";", ":", "!", "?", ".", "'", "\"", "«", "»", "(", ")", "[", "]", "{", "}",
    "@", "*", "/", "\\", "&", "#", "%", "`", "^", "+", "<", "=", ">", "|", "~", "$",
];
fn weight(c: char) -> u32 {
    if let Some(i) = ORDER.iter().position(|g| g.contains(c)) {
        return i as u32;
    }
    if c.is_ascii_digit() {
        return 100;
    }
    let l = c.to_lowercase().next().unwrap_or(c);
    if l.is_ascii_lowercase() {
        return 200 + (l as u32 - 'a' as u32);
    }
    1000 + l as u32
}
/// elementi di confronto: un carattere (peso) o un numero (peso delle cifre, valore)
fn elements(s: &str) -> Vec<(u32, String)> {
    let mut out = vec![];
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        if cs[i].is_ascii_digit() {
            let start = i;
            while i < cs.len() && cs[i].is_ascii_digit() {
                i += 1;
            }
            let digits: String = cs[start..i].iter().collect();
            let v = digits.trim_start_matches('0');
            out.push((100, format!("{:0>40}", v)));
        } else {
            out.push((weight(cs[i]), String::new()));
            i += 1;
        }
    }
    out
}
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    elements(a).cmp(&elements(b))
}

/// voci di una cartella nell'ordine di readdir di Node (libuv: per nome, byte per byte, su Unix)
fn read_dir_sorted(dir: &Path) -> std::io::Result<Vec<std::fs::DirEntry>> {
    let mut v: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    if cfg!(unix) {
        v.sort_by_key(|e| e.file_name());
    }
    Ok(v)
}

// ---- processi: git e gli strumenti del progetto ----

struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// comando con il testo su stdin, fermato dopo `timeout` o se stdout supera `max`
fn run(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    max: usize,
) -> std::io::Result<Output> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    if let (Some(text), Some(mut w)) = (input, child.stdin.take()) {
        let text = text.to_vec();
        std::thread::spawn(move || {
            let _ = w.write_all(&text);
        });
    }
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut out = child.stdout.take().expect("stdout");
    let over2 = over.clone();
    let t_out = std::thread::spawn(move || {
        let mut buf = vec![];
        let mut chunk = [0u8; 65536];
        while let Ok(n) = out.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > max {
                over2.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
        }
        buf
    });
    let mut errp = child.stderr.take().expect("stderr");
    let t_err = std::thread::spawn(move || {
        let mut buf = vec![];
        let _ = errp.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline || over.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    Ok(Output {
        code: status.and_then(|s| s.code()),
        stdout,
        stderr,
    })
}

fn git_cmd(cwd: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.args(["-c", "core.quotepath=off", "--no-optional-locks"])
        .args(args)
        .current_dir(cwd);
    c
}

/// git nella cartella del progetto; None se git manca o la cartella non è in un repository
fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = run(
        &mut git_cmd(cwd, args),
        None,
        Duration::from_secs(20),
        16 * 1024 * 1024,
    )
    .ok()?;
    (out.code == Some(0)).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

// X/Y di git status → uno stato per il colore
fn status_of(xy: &str) -> &'static str {
    if xy == "??" {
        return "untracked";
    }
    if xy == "!!" {
        return "ignored";
    }
    if xy.contains('U') || xy == "AA" || xy == "DD" {
        return "conflict";
    }
    if xy.contains('D') {
        return "deleted";
    }
    if xy.starts_with('A') {
        return "added";
    }
    if xy.contains('R') || xy.contains('C') {
        return "renamed";
    }
    "modified"
}

struct Tool {
    bin: PathBuf,
    version: Value,
    dir: PathBuf,
}

// pacchetto del progetto (Prettier, ESLint) nella node_modules più vicina, dalla cartella del file
// in su: bin, versione e la cartella che contiene node_modules
fn find_tool(start: &Path, name: &str) -> Option<Tool> {
    let mut dir = start.to_path_buf();
    loop {
        let pkg = dir.join("node_modules").join(name).join("package.json");
        if let Some(j) = std::fs::read(&pkg)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            let bin = match j.get("bin") {
                Some(Value::String(b)) => Some(b.clone()),
                Some(Value::Object(m)) => m
                    .get(name)
                    .filter(|v| js::truthy(Some(v)))
                    .map(|v| js::string(Some(v))),
                _ => None,
            };
            if let Some(bin) = bin.filter(|b| !b.is_empty()) {
                let base = pkg.parent().expect("pacchetto").to_path_buf();
                let bin = split_parts(&bin)
                    .into_iter()
                    .filter(|x| *x != ".")
                    .fold(base, |a, x| {
                        if x == ".." {
                            a.parent().map(Path::to_path_buf).unwrap_or(a)
                        } else {
                            a.join(x)
                        }
                    });
                return Some(Tool {
                    bin,
                    version: j.get("version").cloned().unwrap_or(Value::Null),
                    dir,
                });
            }
        }
        match dir.parent() {
            Some(up) if up != dir => dir = up.to_path_buf(),
            _ => return None,
        }
    }
}
fn find_prettier(dir: &Path) -> Option<Tool> {
    find_tool(dir, "prettier")
}
// ESLint solo per i file che controlla di solito: /\.(?:[cm]?[jt]sx?|vue|svelte)$/i
fn lint_ext(file: &Path) -> bool {
    let name = ps(file).to_lowercase();
    let Some(i) = name.rfind('.') else {
        return false;
    };
    let ext = &name[i + 1..];
    if ext == "vue" || ext == "svelte" {
        return true;
    }
    let e = ext.strip_prefix(['c', 'm']).unwrap_or(ext);
    matches!(e, "js" | "ts" | "jsx" | "tsx")
}
fn find_eslint(dir: &Path, file: &Path) -> Option<Tool> {
    if lint_ext(file) {
        find_tool(dir, "eslint")
    } else {
        None
    }
}

/// node <bin> args, con il testo su stdin: (code, stdout, stderr); Node: KELBO_NODE o quello del PATH
fn run_tool(bin: &Path, args: &[String], cwd: &Path, input: &str) -> (i64, String, String) {
    let node = std::env::var_os("KELBO_NODE").unwrap_or_else(|| "node".into());
    let mut c = Command::new(node);
    c.arg(bin).args(args).current_dir(cwd);
    match run(
        &mut c,
        Some(input.as_bytes()),
        Duration::from_secs(30),
        usize::MAX,
    ) {
        Ok(o) => (
            o.code.map_or(-1, i64::from),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        ),
        Err(e) => (-1, String::new(), e.to_string()),
    }
}
fn first_lines(text: &str) -> String {
    let lines: Vec<&str> = text.trim().split('\n').take(6).collect();
    lsp_slice(&lines.join("\n"), 1000)
}
fn lsp_slice(s: &str, n: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= n
        })
        .collect()
}

struct Editor {
    ctx: Arc<dyn Ctx>,
    lsp: Arc<lsp::Lsp>,
}

fn check_content(content: Option<&Value>) -> Result<String> {
    let Some(Value::String(c)) = content else {
        return Err(err(400, "bad_content", json!({})));
    };
    if c.len() > MAX_FILE {
        return Err(err(413, "too_large", json!({ "limit": MAX_FILE })));
    }
    Ok(c.clone())
}

impl Editor {
    // Cartelle, file e git solo con la master password sbloccata: con il vault bloccato (o da
    // creare) il 423 del core, che il frontend gestisce chiedendo la password
    fn require_vault(&self) -> Result<()> {
        if self.ctx.vault_state()? != "unlocked" {
            self.ctx.vault_encrypt("")?;
        }
        Ok(())
    }
    fn project(&self, id: &str) -> Result<Project> {
        project(&*self.ctx, id)
    }

    fn tree(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let q = req.query("path").filter(|s| !s.is_empty()).unwrap_or("");
        let r = resolve(&p, Some(&json!(q)))?;
        let st = std::fs::metadata(&r.real)
            .map_err(|_| err(404, "not_found", json!({ "path": r.rel })))?;
        if !st.is_dir() {
            return Err(err(400, "not_directory", json!({ "path": r.rel })));
        }
        let dirents = read_dir_sorted(&r.real).map_err(|e| {
            err(
                403,
                "unreadable",
                json!({ "path": r.rel, "error": io_code(&e) }),
            )
        })?;
        let mut entries: Vec<(String, &'static str, Option<u64>)> = vec![];
        for d in dirents {
            let name = d.file_name().to_string_lossy().into_owned();
            if HIDDEN.contains(&name.as_str()) {
                continue;
            }
            let Ok(ft) = d.file_type() else { continue };
            let mut ty = if ft.is_dir() {
                Some("dir")
            } else if ft.is_file() {
                Some("file")
            } else {
                None
            };
            let mut size = None;
            if ft.is_symlink() || ty == Some("file") {
                // un link vale per quello a cui punta (fuori dal progetto: non si apre, ma si vede)
                ty = match std::fs::metadata(r.real.join(&name)) {
                    Ok(s) => {
                        size = Some(s.len());
                        if s.is_dir() {
                            Some("dir")
                        } else if s.is_file() {
                            Some("file")
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                };
            }
            let Some(ty) = ty else { continue };
            entries.push((name, ty, size));
        }
        entries.sort_by(|a, b| {
            if a.1 == b.1 {
                natural_cmp(&a.0, &b.0)
            } else if a.1 == "dir" {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });
        let truncated = entries.len() > MAX_ENTRIES;
        let list: Vec<Value> = entries
            .into_iter()
            .take(MAX_ENTRIES)
            .map(|(name, ty, size)| {
                if ty == "file" {
                    json!({ "name": name, "type": ty, "size": size })
                } else {
                    json!({ "name": name, "type": ty })
                }
            })
            .collect();
        Ok(json!({ "path": r.rel, "entries": list, "truncated": truncated }))
    }

    fn read_file(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let q = req.query("path").filter(|s| !s.is_empty()).unwrap_or("");
        let r = resolve(&p, Some(&json!(q)))?;
        let st = std::fs::metadata(&r.real)?;
        if !st.is_file() {
            return Err(err(400, "not_file", json!({ "path": r.rel })));
        }
        let mut info = Map::new();
        info.insert("path".into(), json!(r.rel));
        info.insert("size".into(), json!(st.len()));
        info.insert("mtime".into(), num(mtime_ms(&st)));
        if st.len() > MAX_FILE as u64 {
            info.insert("tooLarge".into(), json!(true));
            info.insert("limit".into(), json!(MAX_FILE));
            return Ok(Value::Object(info));
        }
        let buf = std::fs::read(&r.real)?;
        if is_binary(&buf) {
            info.insert("binary".into(), json!(true));
            return Ok(Value::Object(info));
        }
        let writable = std::fs::OpenOptions::new()
            .write(true)
            .open(&r.real)
            .is_ok();
        let dir = r.real.parent().unwrap_or(&r.real);
        info.insert("content".into(), json!(String::from_utf8_lossy(&buf)));
        info.insert("writable".into(), json!(writable));
        info.insert("formatter".into(), json!(find_prettier(dir).is_some()));
        info.insert("linter".into(), json!(find_eslint(dir, &r.real).is_some()));
        info.insert(
            "languageServer".into(),
            json!(self.lsp.has_server(&r.real, &p.path)),
        );
        Ok(Value::Object(info))
    }

    fn write_file(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let b = &req.body;
        let content = check_content(b.get("content"))?;
        let r = resolve(&p, b.get("path"))?;
        let st = std::fs::metadata(&r.real)?;
        if !st.is_file() {
            return Err(err(400, "not_file", json!({ "path": r.rel })));
        }
        // cambiato sul disco dopo l'apertura (un altro editor, git checkout…): serve la conferma
        if !js::truthy(b.get("force"))
            && let Some(m) = b.get("mtime").and_then(Value::as_f64)
            && (mtime_ms(&st) - m).abs() > 1.0
        {
            return Err(err(409, "changed_on_disk", json!({ "path": r.rel }))
                .with_extra(json!({ "mtime": num(mtime_ms(&st)) })));
        }
        // scritto sul posto (non con rename): restano permessi, proprietario e link del file
        std::fs::write(&r.real, content.as_bytes()).map_err(|e| {
            err(
                403,
                "unwritable",
                json!({ "path": r.rel, "error": io_code(&e) }),
            )
        })?;
        let after = std::fs::metadata(&r.real)?;
        Ok(json!({ "path": r.rel, "size": after.len(), "mtime": num(mtime_ms(&after)) }))
    }

    // POST { path, type: file|dir }: file vuoto o cartella (con le cartelle che mancano prima)
    fn create(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let b = &req.body;
        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != "file" && ty != "dir" {
            return Err(err(400, "bad_type", json!({})));
        }
        make_parents(&p, b.get("path"))?;
        let e = entry(&p, b.get("path"), false)?;
        let res = if ty == "dir" {
            std::fs::create_dir(&e.abs)
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&e.abs)
                .map(|_| ())
        };
        res.map_err(|x| {
            if x.kind() == std::io::ErrorKind::AlreadyExists {
                err(409, "exists", json!({ "path": e.rel }))
            } else {
                err(
                    403,
                    "unwritable",
                    json!({ "path": e.rel, "error": io_code(&x) }),
                )
            }
        })?;
        Ok(json!({ "path": e.rel, "type": ty }))
    }

    // POST { from, to }: rinomina o sposta dentro il progetto, mai sopra una voce che esiste
    fn rename(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let src = entry(&p, req.body.get("from"), true)?;
        let dst = entry(&p, req.body.get("to"), false)?;
        // una cartella non va dentro se stessa
        let is_dir = src.stat.as_ref().is_some_and(|m| m.is_dir());
        if is_dir
            && format!("{}{MAIN_SEPARATOR}", ps(&dst.abs))
                .starts_with(&format!("{}{MAIN_SEPARATOR}", ps(&src.abs)))
        {
            return Err(err(400, "into_itself", json!({ "path": src.rel })));
        }
        std::fs::rename(&src.abs, &dst.abs).map_err(|e| {
            err(
                403,
                "unwritable",
                json!({ "path": src.rel, "error": io_code(&e) }),
            )
        })?;
        Ok(json!({ "from": src.rel, "to": dst.rel }))
    }

    // DELETE ?path=: file, link o cartella con tutto quello che contiene
    fn remove(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let q = req.query("path").map(|s| json!(s));
        let e = entry(&p, q.as_ref(), true)?;
        let res = if e.stat.as_ref().is_some_and(|m| m.is_dir()) {
            std::fs::remove_dir_all(&e.abs)
        } else {
            std::fs::remove_file(&e.abs)
        };
        res.map_err(|x| {
            err(
                403,
                "unwritable",
                json!({ "path": e.rel, "error": io_code(&x) }),
            )
        })?;
        Ok(json!({ "path": e.rel, "deleted": true }))
    }

    // { repo, branch, files: { <percorso nel progetto>: stato } }; le cartelle non tracciate o
    // ignorate per intero finiscono con "/"
    fn git_status(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let root = resolve(&p, Some(&json!("")))?.root;
        let Some(prefix) = git(&root, &["rev-parse", "--show-prefix"]) else {
            return Ok(json!({ "repo": false }));
        };
        let pre = prefix.trim();
        let Some(out) = git(
            &root,
            &[
                "status",
                "--porcelain",
                "-b",
                "-z",
                "--ignored=matching",
                "--",
                ".",
            ],
        ) else {
            return Ok(json!({ "repo": false }));
        };
        let mut fields: Vec<&str> = out.split('\0').collect();
        let mut branch = Value::Null;
        if fields.first().is_some_and(|f| f.starts_with("## ")) {
            let head = fields.remove(0);
            let b = head[3..].split("...").next().unwrap_or("");
            branch = json!(b.strip_prefix("No commits yet on ").unwrap_or(b));
        }
        let mut files = Map::new();
        let mut i = 0;
        while i < fields.len() {
            let f = fields[i];
            i += 1;
            if f.is_empty() {
                continue;
            }
            let xy = f.get(..2).unwrap_or(f);
            let name = f.get(3..).unwrap_or("");
            if xy.contains('R') || xy.contains('C') {
                i += 1; // rinomina: segue il percorso di prima
            }
            // percorsi del repository → percorsi del progetto (che può esserne una sottocartella)
            if !pre.is_empty() && !name.starts_with(pre) {
                continue;
            }
            files.insert(name[pre.len()..].to_string(), json!(status_of(xy)));
        }
        let head = git(&root, &["rev-parse", "--verify", "-q", "HEAD"])
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty());
        Ok(json!({ "repo": true, "branch": branch, "head": head, "files": files }))
    }

    // GET ?path=: il file com'è nell'ultimo commit, per le righe cambiate nel margine.
    // { tracked: false } se git non c'è, il file non è nel commit o è troppo grande o binario
    fn head_file(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let q = req.query("path").map(|s| json!(s));
        let r = resolve(&p, q.as_ref())?;
        if r.rel.is_empty() {
            return Err(err(400, "bad_path", json!({})));
        }
        let spec = format!("HEAD:./{}", r.rel);
        let size = git(&r.root, &["cat-file", "-s", &spec]);
        let too_big = size
            .as_deref()
            .map(|s| js::number(Some(&json!(s))).is_none_or(|n| n > MAX_FILE as f64))
            .unwrap_or(true);
        if too_big {
            return Ok(json!({ "tracked": false }));
        }
        match git(&r.root, &["show", &spec]) {
            Some(content) if !content.contains('\0') => {
                Ok(json!({ "tracked": true, "content": content }))
            }
            _ => Ok(json!({ "tracked": false })),
        }
    }

    // POST { path, content }: chi ha scritto ogni riga (git blame sul testo dell'editor, anche non
    // salvato: le righe cambiate risultano non ancora nel commit)
    fn blame(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let content = check_content(req.body.get("content"))?;
        let r = resolve(&p, req.body.get("path"))?;
        let root = resolve(&p, Some(&json!("")))?.root;
        let mut cmd = git_cmd(
            &root,
            &["blame", "--porcelain", "--contents", "-", "--", &r.rel],
        );
        let Ok(out) = run(
            &mut cmd,
            Some(content.as_bytes()),
            Duration::from_secs(20),
            64 * 1024 * 1024,
        ) else {
            return Ok(json!({ "tracked": false }));
        };
        if out.code != Some(0) {
            let e = String::from_utf8_lossy(&out.stderr).into_owned();
            if e.to_lowercase().contains("not a git repository") {
                return Ok(json!({ "tracked": false }));
            }
            return Ok(
                json!({ "tracked": false, "reason": lsp_slice(e.split('\n').next().unwrap_or(""), 300) }),
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut commits: Vec<Map<String, Value>> = vec![];
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut lines: Vec<Value> = vec![];
        let mut cur: Option<String> = None;
        // /^([0-9a-f]{40}) \d+ \d+/
        let is_head = |l: &str| {
            let b = l.as_bytes();
            if b.len() < 44
                || !b[..40]
                    .iter()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                || b[40] != b' '
            {
                return false;
            }
            let mut it = l[41..].split(' ');
            let n1 = it
                .next()
                .is_some_and(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()));
            let n2 = it
                .next()
                .is_some_and(|x| x.bytes().next().is_some_and(|c| c.is_ascii_digit()));
            n1 && n2
        };
        for line in text.split('\n') {
            if line.starts_with('\t') {
                lines.push(
                    cur.as_ref()
                        .and_then(|c| index.get(c))
                        .map_or(Value::Null, |i| json!(i)),
                );
                continue;
            }
            if is_head(line) {
                let sha = line[..40].to_string();
                if !index.contains_key(&sha) {
                    index.insert(sha.clone(), commits.len());
                    let mut c = Map::new();
                    c.insert("sha".into(), json!(sha));
                    if sha.bytes().all(|b| b == b'0') {
                        c.insert("uncommitted".into(), json!(true));
                    }
                    commits.push(c);
                }
                cur = Some(sha);
                continue;
            }
            let Some(c) = cur
                .as_ref()
                .and_then(|c| index.get(c))
                .map(|i| &mut commits[*i])
            else {
                continue;
            };
            let (k, v) = line.split_once(' ').unwrap_or((line, ""));
            match k {
                "author" => {
                    c.insert("author".into(), json!(lsp_slice(v, 200)));
                }
                "author-mail" => {
                    let v = v.strip_prefix('<').unwrap_or(v);
                    let v = v.strip_suffix('>').unwrap_or(v);
                    c.insert("email".into(), json!(lsp_slice(v, 200)));
                }
                "author-time" => {
                    let t = js::number(Some(&json!(v))).map_or(Value::Null, |n| num(n * 1000.0));
                    c.insert("time".into(), t);
                }
                "summary" => {
                    c.insert("summary".into(), json!(lsp_slice(v, 500)));
                }
                _ => {}
            }
        }
        // righe non ancora nel commit: git ci mette "External file (--contents)", testo suo
        for c in &mut commits {
            if c.contains_key("uncommitted") {
                for k in ["author", "email", "summary", "time"] {
                    c.remove(k);
                }
            }
        }
        Ok(json!({ "tracked": true, "commits": commits, "lines": lines }))
    }

    // GET ?sha=: messaggio completo e file cambiati di un commit (per il blame)
    fn commit_info(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let root = resolve(&p, Some(&json!("")))?.root;
        let sha = req.query("sha").unwrap_or("");
        let ok = (7..=40).contains(&sha.len())
            && sha
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if !ok {
            return Err(err(400, "bad_sha", json!({})));
        }
        let out = git(
            &root,
            &[
                "show",
                "--no-color",
                "--format=%H%x00%an%x00%ae%x00%at%x00%B%x00",
                "--stat=200",
                "--no-renames",
                sha,
            ],
        )
        .ok_or_else(|| err(404, "no_commit", json!({ "sha": sha })))?;
        let parts: Vec<&str> = out.split('\0').collect();
        let at = |i: usize| parts.get(i).copied();
        let time =
            js::number(Some(&json!(at(3).unwrap_or("")))).map_or(json!(null), |n| num(n * 1000.0));
        let stat: Vec<&str> = at(5).unwrap_or("").trim().split('\n').take(200).collect();
        Ok(json!({
            "sha": at(0), "author": at(1), "email": at(2), "time": time,
            "message": lsp_slice(at(4).unwrap_or("").trim(), 20000),
            "stat": stat.join("\n"),
        }))
    }

    // File del progetto (percorsi relativi): con git quelli tracciati e i nuovi non ignorati,
    // altrimenti la cartella senza dipendenze e build. { files, truncated }
    fn list_files(root: &Path) -> (Vec<String>, bool) {
        let mut files: Vec<String> =
            match git(root, &["ls-files", "-co", "--exclude-standard", "-z"]) {
                Some(out) => out
                    .split('\0')
                    .filter(|f| !f.is_empty() && !f.split('/').any(|x| x == ".git"))
                    // tracciati ma eliminati: fuori
                    .filter(|f| std::fs::metadata(root.join(f)).is_ok_and(|m| m.is_file()))
                    .map(String::from)
                    .collect(),
                None => {
                    let mut files = vec![];
                    fn walk(dir: &Path, rel: &str, files: &mut Vec<String>) {
                        let Ok(list) = read_dir_sorted(dir) else {
                            return;
                        };
                        for d in list {
                            if files.len() > MAX_LIST {
                                return;
                            }
                            let name = d.file_name().to_string_lossy().into_owned();
                            if HIDDEN.contains(&name.as_str()) {
                                continue;
                            }
                            let r = if rel.is_empty() {
                                name.clone()
                            } else {
                                format!("{rel}/{name}")
                            };
                            let Ok(ft) = d.file_type() else { continue };
                            if ft.is_dir() {
                                if !SKIP_DIRS.contains(&name.as_str()) {
                                    walk(&dir.join(&name), &r, files);
                                }
                            } else if ft.is_file() {
                                files.push(r);
                            }
                        }
                    }
                    walk(root, "", &mut files);
                    files
                }
            };
        files.sort_by(|a, b| natural_cmp(a, b));
        let truncated = files.len() > MAX_LIST;
        files.truncate(MAX_LIST);
        (files, truncated)
    }

    fn query_of(b: &Value) -> Result<String> {
        match b.get("q") {
            Some(Value::String(q)) if !q.is_empty() && js::length(q) <= 500 => Ok(q.clone()),
            _ => Err(err(400, "bad_query", json!({}))),
        }
    }

    fn compile(&self, b: &Value, q: &str) -> Result<regress::Regex> {
        let (source, flags) = jsre::build_query(
            q,
            js::truthy(b.get("regex")),
            js::truthy(b.get("matchCase")),
            js::truthy(b.get("word")),
        );
        jsre::compile(&source, &flags).map_err(|e| err(400, "bad_regex", json!({ "error": e })))
    }

    // Ricerca di testo (o espressione regolare) nei file del progetto, fermata dopo SEARCH_TIMEOUT:
    // { results: [{ path, line, column, length, text, offset }], files, truncated, timedOut }
    fn search(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let root = resolve(&p, Some(&json!("")))?.root;
        let b = &req.body;
        let q = Self::query_of(b)?;
        let re = self.compile(b, &q)?;
        let (list, _) = Self::list_files(&root);
        // risultati e file letti come li manda il worker di Node: un file alla volta
        let shared = Arc::new(Mutex::new((Vec::<Value>::new(), 0usize)));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<()>();
        {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::spawn(move || {
                search_files(&root, &list, &re, SEARCH_MAX + 1, &shared, &stop);
                let _ = tx.send(());
            });
        }
        let timed_out = rx.recv_timeout(SEARCH_TIMEOUT).is_err();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (results, searched) = {
            let g = shared.lock().expect("ricerca");
            (g.0.clone(), g.1)
        };
        let truncated = results.len() > SEARCH_MAX;
        let results: Vec<Value> = results.into_iter().take(SEARCH_MAX).collect();
        Ok(
            json!({ "results": results, "files": searched, "truncated": truncated, "timedOut": timed_out }),
        )
    }

    // POST { q, regex, matchCase, word, replace, files: [{ path, skip?: [[riga, colonna]] }] }: sostituisce
    // nei file (sul disco, scritti sul posto) le corrispondenze della ricerca, tranne quelle in skip.
    fn replace(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let b = &req.body;
        let q = Self::query_of(b)?;
        let template = match b.get("replace") {
            Some(Value::String(t)) if js::length(t) <= 10000 => t.clone(),
            _ => return Err(err(400, "bad_replace", json!({}))),
        };
        let list = match b.get("files") {
            Some(Value::Array(l)) if !l.is_empty() && l.len() <= 5000 => l.clone(),
            _ => return Err(err(400, "bad_files", json!({}))),
        };
        let re = self.compile(b, &q)?;
        let mut done = vec![];
        let mut errors = vec![];
        let mut replaced = 0;
        let started = Instant::now();
        for f in &list {
            let r = match resolve(&p, f.get("path")) {
                Ok(r) => r,
                Err(e) => {
                    errors.push(json!({ "path": lsp_slice(&js::string_or_undefined(f.get("path")), 300), "error": self.ctx.message(&e) }));
                    continue;
                }
            };
            let one = || -> std::result::Result<Option<Value>, String> {
                if started.elapsed() > SEARCH_TIMEOUT {
                    return Err("timeout".into());
                }
                let st = std::fs::metadata(&r.real).map_err(|e| io_code(&e))?;
                if !st.is_file() || st.len() > MAX_FILE as u64 {
                    return Err("not a text file".into());
                }
                let buf = std::fs::read(&r.real).map_err(|e| io_code(&e))?;
                if is_binary(&buf) {
                    return Err("binary".into());
                }
                let skip: HashSet<String> = f
                    .get("skip")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .take(10000)
                            .filter_map(|x| {
                                let int = |v: Option<&Value>| {
                                    v.and_then(Value::as_f64).filter(|n| n.fract() == 0.0)
                                };
                                match (int(x.get(0)), int(x.get(1))) {
                                    (Some(l), Some(c)) if x.is_array() => {
                                        Some(format!("{}:{}", l as i64, c as i64))
                                    }
                                    _ => None,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let (text, count) =
                    jsre::replace_text(&String::from_utf8_lossy(&buf), &re, &template, &skip);
                if count == 0 {
                    return Ok(None);
                }
                std::fs::write(&r.real, text.as_bytes()).map_err(|e| io_code(&e))?;
                let after = std::fs::metadata(&r.real).map_err(|e| io_code(&e))?;
                Ok(Some(
                    json!({ "path": r.rel, "count": count, "size": after.len(), "mtime": num(mtime_ms(&after)) }),
                ))
            };
            match one() {
                Ok(Some(v)) => {
                    replaced += v["count"].as_u64().unwrap_or(0);
                    done.push(v);
                }
                Ok(None) => {}
                Err(e) => errors.push(json!({ "path": r.rel, "error": e })),
            }
        }
        Ok(json!({ "files": done, "replaced": replaced, "errors": errors }))
    }

    // Percorso scritto in un'uscita (src/app.ts, /home/x/a.js, ~/p/b.ts, C:\x\c.cs) → progetto e
    // percorso relativo del file, se è in un progetto: { project, path } o 404
    fn locate(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let text = match b.get("path") {
            Some(Value::String(t)) if !t.is_empty() && path_ok(t) => t.clone(),
            _ => return Err(err(400, "bad_path", json!({}))),
        };
        let preferred = b.get("project").and_then(Value::as_str).unwrap_or("");
        let target = match text.strip_prefix("~/") {
            Some(rest) => std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest),
            None => PathBuf::from(&text),
        };
        let projects = self.ctx.projects(&[]);
        let real = |abs: &Path| std::fs::canonicalize(abs).ok();
        let found = |p: &Project, root: &Path, abs: &Path| -> Option<Value> {
            if !std::fs::metadata(abs).is_ok_and(|m| m.is_file()) {
                return None;
            }
            let rel = abs
                .strip_prefix(root)
                .ok()?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            Some(json!({ "project": p.id, "path": rel }))
        };
        let t = ps(&target);
        let win_abs = cfg!(windows) && drive_like(&t) && t[2..].starts_with(['\\', '/']);
        if target.is_absolute() || win_abs {
            if let Some(abs) = real(&target) {
                // il progetto più interno che lo contiene
                let mut hits: Vec<(&Project, PathBuf)> = projects
                    .iter()
                    .filter_map(|p| real(&p.path).map(|r| (p, r)))
                    .filter(|(_, r)| under(r, &abs))
                    .collect();
                hits.sort_by_key(|(_, r)| std::cmp::Reverse(ps(r).len()));
                for (p, root) in hits {
                    if let Some(v) = found(p, &root, &abs) {
                        return Ok(v);
                    }
                }
            }
        } else {
            let parts: Vec<&str> = split_parts(&text)
                .into_iter()
                .filter(|x| *x != ".")
                .collect();
            if !parts.contains(&"..") && !parts.contains(&".git") {
                let mut order: Vec<&Project> = projects.iter().collect();
                order.sort_by_key(|p| p.id != preferred);
                for p in order {
                    let Some(root) = real(&p.path) else { continue };
                    let Some(abs) = real(&parts.iter().fold(root.clone(), |a, x| a.join(x))) else {
                        continue;
                    };
                    if under(&root, &abs)
                        && let Some(v) = found(p, &root, &abs)
                    {
                        return Ok(v);
                    }
                }
            }
        }
        Err(err(404, "not_located", json!({ "path": text })))
    }

    // POST { path, content }: il testo formattato con il Prettier e la configurazione del progetto
    fn format(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let content = check_content(req.body.get("content"))?;
        let r = resolve(&p, req.body.get("path"))?;
        let prettier = find_prettier(r.real.parent().unwrap_or(&r.real))
            .ok_or_else(|| err(404, "no_prettier", json!({})))?;
        let (code, stdout, stderr) = run_tool(
            &prettier.bin,
            &["--stdin-filepath".into(), ps(&r.real)],
            &r.root,
            &content,
        );
        if code != 0 {
            return Err(err(
                422,
                "format_failed",
                json!({ "error": first_lines(&stderr) }),
            ));
        }
        Ok(json!({ "content": stdout, "prettier": prettier.version }))
    }

    // POST { path, content }: i problemi trovati dall'ESLint e dalla configurazione del progetto sul
    // testo dell'editor (anche non salvato)
    fn lint(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let content = check_content(req.body.get("content"))?;
        let fix_all = js::truthy(req.body.get("fixAll"));
        let r = resolve(&p, req.body.get("path"))?;
        let eslint = find_eslint(r.real.parent().unwrap_or(&r.real), &r.real)
            .ok_or_else(|| err(404, "no_eslint", json!({})))?;
        let mut args: Vec<String> = ["--stdin", "--stdin-filename"].map(String::from).to_vec();
        args.push(ps(&r.real));
        args.extend(["--format".to_string(), "json".to_string()]);
        if fix_all {
            args.push("--fix-dry-run".into());
        }
        let (code, stdout, stderr) = run_tool(&eslint.bin, &args, &eslint.dir, &content);
        let report = if code == 0 || code == 1 {
            serde_json::from_str::<Value>(&stdout)
                .ok()
                .filter(Value::is_array)
        } else {
            None
        };
        let Some(report) = report else {
            let mut e = first_lines(if stderr.is_empty() { &stdout } else { &stderr });
            if e.is_empty() {
                e = format!("exit {code}");
            }
            return Ok(json!({ "diagnostics": [], "eslint": eslint.version, "error": e }));
        };
        if fix_all {
            let output = report[0]
                .get("output")
                .filter(|v| v.is_string())
                .cloned()
                .unwrap_or(Value::Null);
            return Ok(json!({ "output": output, "eslint": eslint.version }));
        }
        // correzioni di ESLint (fix e suggestions): da offset del testo a { line, character } da 0,
        // senza i \r (le colonne dell'editor)
        let units: Vec<u16> = content.encode_utf16().collect();
        let mut starts = vec![0usize];
        for (i, c) in units.iter().enumerate() {
            if *c == b'\n' as u16 {
                starts.push(i + 1);
            }
        }
        let pos_of = |off: f64| -> Value {
            let (mut lo, mut hi) = (0usize, starts.len() - 1);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if starts[mid] as f64 <= off {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let line_end = if lo + 1 < starts.len() {
                starts[lo + 1] - 1
            } else {
                units.len()
            };
            let end = if line_end > starts[lo] && units.get(line_end - 1) == Some(&(b'\r' as u16)) {
                line_end - 1
            } else {
                line_end
            };
            json!({ "line": lo, "character": num(off.min(end as f64) - starts[lo] as f64) })
        };
        let fix_of = |f: Option<&Value>| -> Option<Value> {
            let f = f?;
            let range = f.get("range")?.as_array()?;
            let text = f.get("text")?.as_str()?;
            let a = js::number(range.first()).unwrap_or(f64::NAN);
            let b = js::number(range.get(1)).unwrap_or(f64::NAN);
            Some(
                json!({ "range": { "start": pos_of(a), "end": pos_of(b) }, "newText": text.replace("\r\n", "\n") }),
            )
        };
        let nz = |v: Option<&Value>, d: f64| {
            num(js::number(v)
                .filter(|n| *n != 0.0 && !n.is_nan())
                .unwrap_or(d))
        };
        let mut diagnostics = vec![];
        let messages = report[0]
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for m in &messages {
            // "File ignored because…": il file è fuori dalla configurazione, nessun problema
            let msg = m
                .get("message")
                .filter(|v| js::truthy(Some(v)))
                .map(|v| js::string(Some(v)))
                .unwrap_or_default();
            if !js::truthy(m.get("ruleId"))
                && !js::truthy(m.get("fatal"))
                && msg.to_lowercase().contains("ignored")
            {
                continue;
            }
            let mut d = Map::new();
            d.insert("line".into(), nz(m.get("line"), 1.0));
            d.insert("column".into(), nz(m.get("column"), 1.0));
            if js::truthy(m.get("endLine")) {
                d.insert(
                    "endLine".into(),
                    num(js::number(m.get("endLine")).unwrap_or(f64::NAN)),
                );
                d.insert("endColumn".into(), nz(m.get("endColumn"), 1.0));
            }
            let error = m.get("severity") == Some(&json!(2)) || js::truthy(m.get("fatal"));
            d.insert(
                "severity".into(),
                json!(if error { "error" } else { "warning" }),
            );
            d.insert("message".into(), json!(lsp_slice(&msg, 2000)));
            d.insert(
                "rule".into(),
                m.get("ruleId")
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            if let Some(f) = fix_of(m.get("fix")) {
                d.insert("fix".into(), f);
            }
            if let Some(Value::Array(s)) = m.get("suggestions")
                && !s.is_empty()
            {
                let list: Vec<Value> = s
                    .iter()
                    .take(10)
                    .filter_map(|x| {
                        let desc = x
                            .get("desc")
                            .filter(|v| js::truthy(Some(v)))
                            .map(|v| js::string(Some(v)))
                            .unwrap_or_default();
                        fix_of(x.get("fix"))
                            .map(|f| json!({ "desc": lsp_slice(&desc, 300), "fix": f }))
                    })
                    .collect();
                d.insert("suggestions".into(), Value::Array(list));
            }
            diagnostics.push(Value::Object(d));
        }
        Ok(json!({ "diagnostics": diagnostics, "eslint": eslint.version }))
    }

    // data di modifica dei file aperti, per riprendere quelli cambiati su disco (da un agente, un
    // altro editor, git…): un file che non c'è più (o non si legge) è missing
    fn stat_files(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let list = match req.body.get("paths") {
            Some(Value::Array(l)) if l.len() <= 300 && l.iter().all(Value::is_string) => l.clone(),
            _ => return Err(err(400, "bad_files", json!({}))),
        };
        let files: Vec<Value> = list
            .iter()
            .map(|rel| {
                let st = resolve(&p, Some(rel))
                    .ok()
                    .and_then(|r| std::fs::metadata(&r.real).ok());
                match st {
                    Some(st) if st.is_file() => {
                        json!({ "path": rel, "mtime": num(mtime_ms(&st)), "size": st.len() })
                    }
                    _ => json!({ "path": rel, "missing": true }),
                }
            })
            .collect();
        Ok(json!({ "files": files }))
    }

    // rotte HTTP dei progetti CodeIgniter (quelle Express le trova il modulo HTTP)
    fn php_routes(&self, req: &Request) -> Result<Value> {
        let p = self.project(req.param("id"))?;
        let root = std::fs::canonicalize(&p.path)
            .map_err(|_| err(404, "project_missing", json!({ "path": ps(&p.path) })))?;
        Ok(php::discover(&root))
    }

    // Sorveglianza dei file al posto del polling: la pagina dice quali cartelle le servono (quelle
    // aperte nell'albero e quelle dei file nelle schede) e riceve, via SSE, i nomi cambiati in ognuna
    // (changed: { paths, dirs } — dirs le cartelle in cui qualcosa è stato creato, rinominato o tolto)
    // e i cambiamenti della cartella di git (git: HEAD, index, rami). Una cartella alla volta, non
    // ricorsiva. Eventi raccolti in pacchetti di WATCH_MS; un cambio delle cartelle è un nuovo stream.
    fn watch_files(&self, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};
        let p = self.project(req.param("id"))?;
        let list: Option<Vec<Value>> = match req.query("dirs") {
            Some(d) => serde_json::from_str::<Value>(d)
                .ok()
                .and_then(|v| v.as_array().cloned()),
            None => Some(vec![json!("")]),
        };
        let Some(list) = list.filter(|l| l.len() <= MAX_WATCH && l.iter().all(Value::is_string))
        else {
            return Err(err(400, "bad_path", json!({})));
        };
        let root = resolve(&p, Some(&json!("")))?.root;
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let watcher = notify::recommended_watcher(move |r| {
            let _ = tx.send(r);
        });
        // cartella reale → (rel, è la cartella di git)
        let mut dirs: Vec<(PathBuf, String, bool)> = vec![];
        let mut watching = 0;
        let mut watcher = watcher.ok();
        let mut watch =
            |abs: &Path, rel: String, is_git: bool, dirs: &mut Vec<(PathBuf, String, bool)>| {
                if let Some(w) = watcher.as_mut()
                    && w.watch(abs, RecursiveMode::NonRecursive).is_ok()
                {
                    dirs.push((abs.to_path_buf(), rel, is_git));
                    watching += 1;
                }
            };
        let mut seen = HashSet::new();
        for d in &list {
            let d = d.as_str().unwrap_or("");
            if !seen.insert(d.to_string()) {
                continue;
            }
            let Ok(r) = resolve(&p, Some(&json!(d))) else {
                continue;
            };
            if !std::fs::metadata(&r.real).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            watch(&r.real, r.rel, false, &mut dirs);
        }
        if let Some(git_dir) = git(&root, &["rev-parse", "--absolute-git-dir"])
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty())
        {
            let g = PathBuf::from(git_dir);
            for d in [g.clone(), g.join("refs").join("heads")] {
                watch(&d, String::new(), true, &mut dirs);
            }
        }
        drop(watch);
        sse.send("ready", json!({ "watching": watching }));
        let Some(watcher) = watcher else {
            return Ok(());
        };
        std::thread::spawn(move || {
            let _keep = watcher;
            let mut paths: Vec<String> = vec![];
            let mut changed_dirs: Vec<String> = vec![];
            let mut git_hit = false;
            let mut deadline: Option<Instant> = None;
            let add = |v: &mut Vec<String>, x: String| {
                if !v.contains(&x) {
                    v.push(x);
                }
            };
            loop {
                if sse.closed() {
                    return;
                }
                let wait = deadline.map_or(WATCH_MS, |d| {
                    d.saturating_duration_since(Instant::now()).min(WATCH_MS)
                });
                match rx.recv_timeout(wait) {
                    Ok(Ok(ev)) => {
                        // come fs.watch: rename per voci create, tolte o rinominate, change per il resto
                        let rename = match ev.kind {
                            EventKind::Access(_) => continue,
                            EventKind::Create(_)
                            | EventKind::Remove(_)
                            | EventKind::Modify(ModifyKind::Name(_)) => true,
                            _ => false,
                        };
                        let mut hit = false;
                        for path in &ev.paths {
                            for (dir, rel, is_git) in &dirs {
                                let name = if path == dir {
                                    None
                                } else if path.parent() == Some(dir.as_path()) {
                                    path.file_name().map(|n| n.to_string_lossy().into_owned())
                                } else {
                                    continue;
                                };
                                if *is_git {
                                    // i .lock vanno e vengono a ogni comando: conta solo il file vero
                                    if name.as_ref().is_some_and(|n| n.ends_with(".lock")) {
                                        continue;
                                    }
                                    git_hit = true;
                                    hit = true;
                                    continue;
                                }
                                if name.as_ref().is_some_and(|n| HIDDEN.contains(&n.as_str())) {
                                    continue;
                                }
                                if let Some(n) = &name {
                                    add(
                                        &mut paths,
                                        if rel.is_empty() {
                                            n.clone()
                                        } else {
                                            format!("{rel}/{n}")
                                        },
                                    );
                                }
                                if rename || name.is_none() {
                                    add(&mut changed_dirs, rel.clone());
                                }
                                hit = true;
                            }
                        }
                        if hit && deadline.is_none() {
                            deadline = Some(Instant::now() + WATCH_MS);
                        }
                    }
                    Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    deadline = None;
                    if !paths.is_empty() || !changed_dirs.is_empty() {
                        sse.send("changed", json!({ "paths": paths, "dirs": changed_dirs }));
                    }
                    if git_hit {
                        sse.send("git", json!({}));
                    }
                    paths.clear();
                    changed_dirs.clear();
                    git_hit = false;
                }
            }
        });
        Ok(())
    }
}

/// ricerca nei file (il worker di search-worker.js): risultati e file letti in `shared`
fn search_files(
    root: &Path,
    files: &[String],
    re: &regress::Regex,
    max: usize,
    shared: &Mutex<(Vec<Value>, usize)>,
    stop: &std::sync::atomic::AtomicBool,
) {
    let mut count = 0;
    let mut searched = 0;
    for rel in files {
        if count >= max || stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        searched += 1;
        let abs = root.join(rel);
        if std::fs::metadata(&abs).map_or(true, |m| m.len() > MAX_FILE as u64) {
            continue;
        }
        let Ok(buf) = std::fs::read(&abs) else {
            continue;
        };
        if is_binary(&buf) {
            continue; // binario
        }
        let text = String::from_utf8_lossy(&buf);
        let mut results = vec![];
        for (i, line) in text.split('\n').enumerate() {
            if count >= max || stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let units = jsre::utf16(line);
            let mut last = 0;
            while count < max {
                let Some(m) = jsre::exec(re, &units, last) else {
                    break;
                };
                if m.range.is_empty() {
                    last = m.range.end + 1;
                    continue;
                }
                last = m.range.end;
                let start = m.range.start.saturating_sub(60);
                let end = (start + SNIPPET).min(units.len());
                results.push(json!({
                    "path": rel, "line": i + 1, "column": m.range.start + 1, "length": m.range.len(),
                    "text": jsre::text(&units[start..end]), "offset": m.range.start - start,
                }));
                count += 1;
            }
        }
        if !results.is_empty() || searched % 200 == 0 {
            let mut g = shared.lock().expect("ricerca");
            g.0.extend(results);
            g.1 = searched;
        }
    }
    shared.lock().expect("ricerca").1 = searched;
}

impl Extension for Editor {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "tree",
            "readFile",
            "writeFile",
            "create",
            "rename",
            "remove",
            "gitStatus",
            "blame",
            "commitInfo",
            "headFile",
            "statFiles",
            "watchFiles",
            "image",
            "phpRoutes",
            "files",
            "search",
            "replace",
            "locate",
            "format",
            "lint",
            "codemirror",
            "lspOpen",
            "lspChange",
            "lspClose",
            "lspRequest",
            "lspRestart",
            "lspEvents",
        ]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.require_vault()?;
        match handler {
            "tree" => self.tree(req),
            "readFile" => self.read_file(req),
            "writeFile" => self.write_file(req),
            "create" => self.create(req),
            "rename" => self.rename(req),
            "remove" => self.remove(req),
            "gitStatus" => self.git_status(req),
            "blame" => self.blame(req),
            "commitInfo" => self.commit_info(req),
            "headFile" => self.head_file(req),
            "statFiles" => self.stat_files(req),
            "phpRoutes" => self.php_routes(req),
            "files" => {
                let p = self.project(req.param("id"))?;
                let root = resolve(&p, Some(&json!("")))?.root;
                let (files, truncated) = Self::list_files(&root);
                Ok(json!({ "files": files, "truncated": truncated }))
            }
            "search" => self.search(req),
            "replace" => self.replace(req),
            "locate" => self.locate(req),
            "format" => self.format(req),
            "lint" => self.lint(req),
            h if h.starts_with("lsp") => self.lsp.route(h, req),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        self.require_vault()?;
        match handler {
            "watchFiles" => self.watch_files(req, sse),
            "lspEvents" => self.lsp.events(req, sse),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn download(&self, handler: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        match handler {
            // CodeMirror 6 (MIT, vendor/, da scripts/codemirror del repository)
            "codemirror" => {
                let bytes = std::fs::read(self.ctx.dir().join("vendor").join("codemirror.min.js"))?;
                let cache = if req.query("v").is_some_and(|v| !v.is_empty()) {
                    "public, max-age=31536000, immutable"
                } else {
                    "no-cache"
                };
                body.head(
                    200,
                    vec![
                        (
                            "Content-Type".into(),
                            "application/javascript; charset=utf-8".into(),
                        ),
                        ("Cache-Control".into(), cache.into()),
                        ("Content-Length".into(), bytes.len().to_string()),
                    ],
                );
                body.write(&bytes);
                Ok(())
            }
            // immagini del progetto per l'anteprima Markdown (<img> della stessa origine): solo i
            // tipi di immagine, con il tipo deciso dall'estensione e niente script (anche negli SVG)
            "image" => {
                self.require_vault()?;
                let p = self.project(req.param("id"))?;
                let q = req.query("path").filter(|s| !s.is_empty()).unwrap_or("");
                let r = resolve(&p, Some(&json!(q)))?;
                let name = r.rel.rsplit('/').next().unwrap_or("");
                let ext = match name.rfind('.') {
                    Some(i) if i > 0 => name[i + 1..].to_lowercase(),
                    _ => String::new(),
                };
                let Some((_, ty)) = IMAGE_TYPES.iter().find(|(e, _)| *e == ext) else {
                    return Err(err(400, "not_image", json!({ "path": r.rel })));
                };
                let st = std::fs::metadata(&r.real)?;
                if !st.is_file() {
                    return Err(err(400, "not_file", json!({ "path": r.rel })));
                }
                if st.len() > MAX_IMAGE {
                    return Err(err(413, "too_large", json!({ "limit": MAX_IMAGE })));
                }
                let bytes = std::fs::read(&r.real)?;
                body.head(
                    200,
                    vec![
                        ("Content-Type".into(), (*ty).into()),
                        ("X-Content-Type-Options".into(), "nosniff".into()),
                        (
                            "Content-Security-Policy".into(),
                            "default-src 'none'; style-src 'unsafe-inline'; sandbox".into(),
                        ),
                        ("Cache-Control".into(), "no-cache".into()),
                        ("Content-Length".into(), bytes.len().to_string()),
                    ],
                );
                body.write(&bytes);
                Ok(())
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn shutdown(&self) {
        self.lsp.shutdown();
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        let lsp = lsp::Lsp::new(ctx.clone(), MAX_FILE);
        Box::new(Editor { ctx, lsp })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomi_in_ordine_naturale_e_strumenti() {
        let mut v = vec!["b10.ts", "b2.ts", "B1.ts", "_x", "a.ts"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["_x", "a.ts", "B1.ts", "b2.ts", "b10.ts"]);
        assert!(
            lint_ext(Path::new("/a/b.MTS"))
                && lint_ext(Path::new("x.vue"))
                && !lint_ext(Path::new("x.css"))
        );
        assert_eq!(status_of("??"), "untracked");
        assert_eq!(status_of("R "), "renamed");
        assert_eq!(num(3.0), json!(3));
        assert_eq!(num(1.5), json!(1.5));
        assert!(name_ok("a.ts") && !name_ok("a/b") && !name_ok("") && !name_ok("a\u{1}"));
    }
}
