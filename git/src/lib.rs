//! Estensione `git`: status, commit, grafo dei commit, branch, diff, merge e operazioni remote
//! per i repository dei progetti (risalendo dalla cartella del progetto fino a .git).
//! Riscrittura in Rust di `server.js` (Kelbo 2): stesse rotte, risposte, errori, stream,
//! strumenti MCP, servizi e sezione `gitPushPresets`.

#![allow(clippy::result_large_err)]

mod native;
mod push;
mod watch;

use kelbo_ext::process::{self, Options, Stream};
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{
    Ctx, Error, Extension, Map, Request, Result, Section, Service, Sse, Value, js, json,
};
use regex::Regex;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

const GIT_ACTIONS: [&str; 14] = [
    "commit",
    "pull",
    "push",
    "push_force",
    "pull_push",
    "merge",
    "merge_abort",
    "merge_continue",
    "fetch",
    "checkout",
    "checkout_new",
    "branch_delete",
    "stash",
    "stash_pop",
];
// branch obbligatorio
const BRANCH_ACTIONS: [&str; 7] = [
    "push",
    "push_force",
    "pull_push",
    "merge",
    "checkout",
    "checkout_new",
    "branch_delete",
];
// remote usato
const REMOTE_ACTIONS: [&str; 4] = ["pull", "push", "push_force", "pull_push"];
const CONFLICT_XY: [&str; 7] = ["UU", "AA", "DD", "AU", "UA", "DU", "UD"];
const MAX_DIFF: usize = 2 * 1024 * 1024; // testo del diff restituito
const MAX_FILE: usize = 5 * 1024 * 1024; // file letto o scritto dal merge editor
const MAX_COMMIT_FILES: usize = 2000;
const SEP: char = '\x1f';

static MARKERS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(<{7}|>{7})( |$)").unwrap());
static BINARY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^Binary files .* differ$|^GIT binary patch$").unwrap());
static NEW_DELETED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(new|deleted) file mode").unwrap());

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    Box::new(Git(Arc::new(Inner {
        ctx,
        busy: Mutex::new(HashSet::new()),
    })))
}

struct Git(Arc<Inner>);

struct Inner {
    ctx: Arc<dyn Ctx>,
    /// path dei repo con un'azione git in corso
    busy: Mutex<HashSet<String>>,
}

// ---- comandi git ----

pub struct Out {
    pub out: String,
    pub err: String,
    /// None se ucciso da un segnale
    pub code: Option<i32>,
}

fn git_command(cwd: &Path, args: &[&str], optional_locks: bool) -> Command {
    let mut c = Command::new("git");
    c.args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    if optional_locks {
        c.env("GIT_OPTIONAL_LOCKS", "0");
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c
}

fn spawn_message(e: &std::io::Error, cmd: &str) -> String {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => "UNKNOWN",
    };
    format!("spawn {cmd} {code}")
}

/// `gitExec(cwd, args, { allowFail })`: Err con stderr (o stdout, o "git exit N") se il codice
/// non è 0 e `allow_fail` è falso; Err anche se git non parte
pub fn git_exec(cwd: &Path, args: &[&str], allow_fail: bool) -> std::result::Result<Out, String> {
    let o = git_command(cwd, args, true)
        .output()
        .map_err(|e| spawn_message(&e, "git"))?;
    let r = Out {
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: o.status.code(),
    };
    if r.code == Some(0) || allow_fail {
        return Ok(r);
    }
    let msg = if !r.err.trim().is_empty() {
        r.err.trim().to_string()
    } else if !r.out.trim().is_empty() {
        r.out.trim().to_string()
    } else {
        format!(
            "git exit {}",
            r.code.map(|c| c.to_string()).unwrap_or("null".into())
        )
    };
    Err(msg)
}

fn exec_owned(cwd: &Path, args: &[String], allow_fail: bool) -> std::result::Result<Out, String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    git_exec(cwd, &a, allow_fail)
}

/// Codice d'uscita, anche se git non parte (allowFail e niente eccezione)
fn code_of(cwd: &Path, args: &[&str]) -> Option<i32> {
    git_exec(cwd, args, true).ok().and_then(|r| r.code)
}

/// Branch git valido: mai "-" iniziale (sarebbe un'opzione, es. --upload-pack=<comando>)
pub fn is_valid_branch_name(name: &Value) -> bool {
    let Some(name) = name
        .as_str()
        .filter(|n| !n.is_empty() && !n.starts_with('-'))
    else {
        return false;
    };
    let mut c = Command::new("git");
    c.args(["check-ref-format", "--branch", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c.status().is_ok_and(|s| s.success())
}

fn is_valid_commit_hash(hash: &str) -> bool {
    (4..=64).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn command_failed(output: impl Into<String>) -> Error {
    Error::new(500, "command_failed", json!({ "output": output.into() }))
}

// ---- status ----

#[derive(Clone)]
struct Entry {
    xy: String,
    name: String,
    /// rinomina/copia: il path originale (None se manca nell'output)
    orig: Option<Option<String>>,
}

impl Entry {
    fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("xy".into(), json!(self.xy));
        m.insert("name".into(), json!(self.name));
        if let Some(Some(o)) = &self.orig {
            m.insert("orig".into(), json!(o));
        }
        Value::Object(m)
    }
    fn orig(&self) -> Option<&str> {
        self.orig.as_ref().and_then(|o| o.as_deref())
    }
    fn conflicted(&self) -> bool {
        CONFLICT_XY.contains(&self.xy.as_str())
    }
}

/// `slice(a, b)` in unità UTF-16
fn slice16(s: &str, from: usize, to: Option<usize>) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        let start = used;
        used += c.len_utf16();
        if start >= from && to.is_none_or(|t| used <= t) {
            out.push(c);
        }
    }
    out
}

/// git status --porcelain -z: nomi file esatti (niente quoting), rinomine con path originale
fn git_status(cwd: &Path) -> std::result::Result<(String, Vec<Entry>), String> {
    let r = git_exec(cwd, &["status", "--porcelain", "-b", "-z"], true)?;
    let mut fields: Vec<&str> = r.out.split('\0').collect();
    let header = if fields[0].starts_with("## ") {
        fields.remove(0).to_string()
    } else {
        String::new()
    };
    let mut files = vec![];
    let mut i = 0;
    while i < fields.len() {
        let f = fields[i];
        if !f.is_empty() {
            let xy = slice16(f, 0, Some(2));
            let mut e = Entry {
                name: slice16(f, 3, None),
                xy,
                orig: None,
            };
            if e.xy.contains(['R', 'C']) {
                i += 1;
                e.orig = Some(fields.get(i).map(|s| s.to_string()));
            }
            files.push(e);
        }
        i += 1;
    }
    Ok((header, files))
}

fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_path_buf(),
            _ => return None, // filesystem root, non trovato
        }
    }
}

#[derive(Clone)]
struct Repo {
    id: String,
    label: String,
    path: PathBuf,
    folder: Option<String>,
}

impl Repo {
    fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("label".into(), json!(self.label));
        m.insert("path".into(), json!(self.path.to_string_lossy()));
        if let Some(f) = &self.folder {
            m.insert("folder".into(), json!(f));
        }
        Value::Object(m)
    }
    fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

fn status_of(repo: &Repo) -> std::result::Result<Value, String> {
    let branch = git_exec(&repo.path, &["rev-parse", "--abbrev-ref", "HEAD"], true)?;
    let (header, files) = git_status(&repo.path)?;
    let stash = git_exec(&repo.path, &["stash", "list"], true)?;
    let num = |re: &str| {
        Regex::new(re)
            .ok()
            .and_then(|r| r.captures(&header).and_then(|c| c[1].parse::<u64>().ok()))
            .unwrap_or(0)
    };
    let stash_count = stash
        .out
        .trim()
        .split('\n')
        .filter(|l| !l.is_empty())
        .count();
    // merge in corso e file in conflitto (entrambi modificati, aggiunti o cancellati da un lato)
    let merging = merge_in_progress(&repo.path);
    let conflicts: Vec<&str> = files
        .iter()
        .filter(|f| f.conflicted())
        .map(|f| f.name.as_str())
        .collect();
    Ok(json!({
        "branch": branch.out.trim(),
        "ahead": num(r"\[ahead (\d+)"),
        "behind": num(r"behind (\d+)"),
        "files": files.iter().map(Entry::json).collect::<Vec<_>>(),
        "stashCount": stash_count,
        "merging": merging,
        "conflicts": conflicts,
    }))
}

fn merge_in_progress(cwd: &Path) -> bool {
    code_of(cwd, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]) == Some(0)
}

/// File in conflitto che contengono ancora i marcatori <<<<<<< / >>>>>>>
fn unresolved_conflicts(cwd: &Path) -> std::result::Result<Vec<String>, String> {
    Ok(git_status(cwd)?
        .1
        .into_iter()
        .filter(|f| f.conflicted())
        .map(|f| f.name)
        .filter(|name| {
            // cancellato: si risolve con l'add
            std::fs::read(cwd.join(name))
                .map(|b| MARKERS_RE.is_match(&String::from_utf8_lossy(&b)))
                .unwrap_or(false)
        })
        .collect())
}

fn ref_exists(cwd: &Path, r: &str) -> bool {
    code_of(cwd, &["show-ref", "--verify", "--quiet", r]) == Some(0)
}

/// Modifiche ai file tracciati (i file non tracciati seguono il cambio di branch)
fn tracked_changes(cwd: &Path) -> std::result::Result<Vec<String>, String> {
    Ok(git_status(cwd)?
        .1
        .into_iter()
        .filter(|f| f.xy != "??")
        .map(|f| f.name)
        .collect())
}

/// `path.resolve(base, file)` senza toccare il disco
fn resolve(base: &Path, file: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(file).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

struct Step {
    args: Vec<String>,
    optional: bool,
}

fn step(args: &[&str]) -> Step {
    Step {
        args: args.iter().map(|a| a.to_string()).collect(),
        optional: false,
    }
}

// ---- diff ----

struct Hunk {
    head: String,
    lines: Vec<String>,
}

struct FileDiff {
    patch: String,
    header: String,
    hunks: Vec<Hunk>,
    binary: bool,
    blocks_allowed: bool,
}

/// `Math.min(Math.max(parseInt(c) || 3, 0), 1000)`, "all" = tutto
fn context_of(c: Option<&Value>) -> i64 {
    if c.and_then(Value::as_str) == Some("all") {
        return 100000;
    }
    match js::parse_int(c) {
        Some(n) if n != 0.0 => n.clamp(0.0, 1000.0) as i64,
        _ => 3,
    }
}

/// Diff del file rispetto a HEAD (indice e cartella insieme) con il contesto chiesto
fn file_diff(repo: &Repo, entry: &Entry, context: Option<&Value>) -> Result<FileDiff> {
    let u = format!("-U{}", context_of(context));
    let base = [
        "--no-pager",
        "-c",
        "core.quotepath=off",
        "diff",
        "--no-color",
        "--no-ext-diff",
        u.as_str(),
    ];
    let has_head = code_of(&repo.path, &["rev-parse", "--verify", "-q", "HEAD"]) == Some(0);
    let mut args: Vec<&str> = base.to_vec();
    if entry.xy == "??" || !has_head {
        // non tracciato (o repository senza commit): tutto il file come aggiunto
        args.extend([
            "--no-index",
            "--",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            entry.name.as_str(),
        ]);
    } else {
        args.extend(["-M", "HEAD", "--"]);
        if let Some(o) = entry.orig() {
            args.push(o);
        }
        args.push(&entry.name);
    }
    let r = git_exec(&repo.path, &args, true).map_err(command_failed)?;
    if r.code.is_some_and(|c| c > 1) {
        return Err(command_failed(r.err.trim()));
    }
    let patch = r.out;
    let binary = BINARY_RE.is_match(&patch);
    let lines: Vec<&str> = patch.split('\n').collect();
    let first = lines.iter().position(|l| l.starts_with("@@ "));
    let header = first
        .map(|f| format!("{}\n", lines[..f].join("\n")))
        .unwrap_or_default();
    let mut hunks: Vec<Hunk> = vec![];
    for l in first.map(|f| &lines[f..]).unwrap_or(&[]) {
        if l.starts_with("@@ ") {
            hunks.push(Hunk {
                head: l.to_string(),
                lines: vec![],
            });
            continue;
        }
        if l.is_empty() {
            continue;
        }
        if let Some(h) = hunks.last_mut() {
            h.lines.push(l.to_string());
        }
    }
    let blocks_allowed = has_head
        && !binary
        && entry.xy != "??"
        && entry.orig.is_none()
        && !NEW_DELETED_RE.is_match(&header)
        && !hunks.is_empty();
    Ok(FileDiff {
        patch,
        header,
        hunks,
        binary,
        blocks_allowed,
    })
}

/// Patch con un solo blocco di modifiche di un hunk, da applicare al contrario sulla cartella:
/// le altre modifiche del blocco restano come sono. Le righe "\ No newline" seguono la loro riga.
fn block_patch(h: &Hunk, k: f64) -> String {
    static HEAD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").unwrap());
    let Some(m) = HEAD_RE.captures(&h.head) else {
        return String::new();
    };
    let mut out: Vec<String> = vec![];
    let (mut b, mut in_block, mut keep) = (-1f64, false, false);
    for l in &h.lines {
        let t = l.chars().next();
        if t == Some('\\') {
            if keep {
                out.push(l.clone());
            }
            continue;
        }
        if t == Some(' ') {
            in_block = false;
            out.push(l.clone());
            keep = true;
            continue;
        }
        if !in_block {
            b += 1.0;
            in_block = true;
        }
        if b == k {
            out.push(l.clone());
            keep = true;
        } else if t == Some('+') {
            out.push(format!(" {}", &l[1..]));
            keep = true;
        } else {
            keep = false; // riga tolta da un'altra modifica: nel file non c'è più
        }
    }
    if k < 0.0 || k > b {
        return String::new();
    }
    let count = |c: char| {
        out.iter()
            .filter(|l| l.starts_with(' ') || l.starts_with(c))
            .count()
    };
    format!(
        "@@ -{},{} +{},{} @@\n{}\n",
        &m[1],
        count('-'),
        &m[1],
        count('+'),
        out.join("\n")
    )
}

/// Una parte del testo in unità UTF-16, e se è stato tagliato
fn cut(patch: &str) -> (bool, String) {
    let n = js::length(patch);
    if n > MAX_DIFF {
        (true, slice16(patch, 0, Some(MAX_DIFF)))
    } else {
        (false, patch.to_string())
    }
}

/// Contenuto di un file a uno stadio dell'indice (1 base, 2 nostra, 3 loro): (testo, binario,
/// troppo grande); None se non c'è (aggiunto o cancellato da un lato)
fn stage_text(cwd: &Path, stage: u8, file: &str) -> (Option<String>, bool, bool) {
    let spec = format!(":{stage}:{file}");
    let Ok(o) = git_command(cwd, &["show", &spec], false)
        .stderr(Stdio::null())
        .output()
    else {
        return (None, false, false);
    };
    if !o.status.success() {
        return (None, false, false);
    }
    if o.stdout.len() > MAX_FILE {
        return (None, false, true);
    }
    if is_binary(&o.stdout) {
        return (None, true, false);
    }
    (
        Some(String::from_utf8_lossy(&o.stdout).into_owned()),
        false,
        false,
    )
}

fn is_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(8000)].contains(&0)
}

// ---- modifiche di un commit rispetto al precedente (primo parent; tutto aggiunto per il primo) ----

fn commit_parent(repo: &Repo, hash: &str) -> Option<String> {
    let spec = format!("{hash}^1");
    git_exec(&repo.path, &["rev-parse", "--verify", "-q", &spec], true)
        .ok()
        .filter(|r| r.code == Some(0))
        .map(|r| r.out.trim().to_string())
}

/// [{ status, name, orig }] (orig: nome di prima, per rinominati e copiati)
fn commit_files(repo: &Repo, hash: &str, parent: Option<&str>) -> Result<(Vec<Value>, bool)> {
    let args: Vec<&str> = match parent {
        Some(p) => vec![
            "-c",
            "core.quotepath=off",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--name-status",
            "-z",
            "-M",
            p,
            hash,
            "--",
        ],
        None => vec![
            "-c",
            "core.quotepath=off",
            "diff-tree",
            "--no-commit-id",
            "--root",
            "-r",
            "-z",
            "-M",
            "--name-status",
            hash,
            "--",
        ],
    };
    let r = git_exec(&repo.path, &args, true).map_err(command_failed)?;
    if r.code != Some(0) {
        return Err(Error::new(404, "commit_not_found", json!({ "hash": hash })));
    }
    let tok: Vec<&str> = r.out.split('\0').filter(|s| !s.is_empty()).collect();
    let mut files = vec![];
    let mut i = 0;
    while i < tok.len() && files.len() < MAX_COMMIT_FILES {
        let status = slice16(tok[i], 0, Some(1));
        i += 1;
        let at = |j: usize| tok.get(j).map(|s| json!(s));
        if status == "R" || status == "C" {
            let mut m = Map::new();
            m.insert("status".into(), json!(status));
            if let Some(o) = at(i) {
                m.insert("orig".into(), o);
            }
            if let Some(n) = at(i + 1) {
                m.insert("name".into(), n);
            }
            files.push(Value::Object(m));
            i += 2;
        } else {
            let mut m = Map::new();
            m.insert("status".into(), json!(status));
            if let Some(n) = at(i) {
                m.insert("name".into(), n);
            }
            m.insert("orig".into(), Value::Null);
            files.push(Value::Object(m));
            i += 1;
        }
    }
    let truncated = !tok.is_empty() && files.len() >= MAX_COMMIT_FILES;
    Ok((files, truncated))
}

/// Nome leggibile del commit che si sta unendo (branch, se c'è)
fn merge_head_name(cwd: &Path) -> String {
    let name = git_exec(
        cwd,
        &["name-rev", "--name-only", "--exclude=tags/*", "MERGE_HEAD"],
        true,
    )
    .map(|r| r.out.trim().to_string())
    .unwrap_or_default();
    if !name.is_empty() && name != "undefined" {
        return name.strip_prefix("remotes/").unwrap_or(&name).to_string();
    }
    let short = git_exec(cwd, &["rev-parse", "--short", "MERGE_HEAD"], true)
        .map(|r| r.out.trim().to_string())
        .unwrap_or_default();
    if short.is_empty() {
        "MERGE_HEAD".into()
    } else {
        short
    }
}

fn split_sep(l: &str) -> Vec<&str> {
    l.split(SEP).collect()
}

/// Oggetto con i campi dati nell'ordine; i valori mancanti (undefined) non ci sono
fn fields(keys: &[&str], vals: &[&str]) -> Value {
    let mut m = Map::new();
    for (i, k) in keys.iter().enumerate() {
        if let Some(v) = vals.get(i) {
            m.insert(k.to_string(), json!(v));
        }
    }
    Value::Object(m)
}

impl Inner {
    fn repos(&self) -> Vec<Repo> {
        let mut seen = HashSet::new();
        let mut out = vec![];
        for p in self.ctx.projects(&["git"]) {
            let Some(root) = find_git_root(&p.path) else {
                continue;
            };
            // più progetti nella stessa repo: una sola voce
            if !seen.insert(root.clone()) {
                continue;
            }
            out.push(Repo {
                id: p.id,
                label: p.label,
                path: root,
                folder: p.folder,
            });
        }
        out
    }

    fn repo_or_404(&self, id: &str) -> Result<Repo> {
        self.repos()
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| Error::new(404, "repo_not_found", json!({})))
    }

    /// Evento SSE con codice traducibile (stesso formato delle risposte di errore)
    fn notice(&self, name: &str, params: Value) -> Value {
        let p = match &params {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        json!({ "error": self.ctx.text(name, &p), "code": format!("{}.{name}", self.ctx.code()), "params": params })
    }

    fn presets_of(&self, id: &str) -> Value {
        self.ctx
            .config_get("gitPushPresets")
            .get(id)
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .unwrap_or(json!([]))
    }

    /// Solo file presenti in git status (niente percorsi arbitrari), dentro il repository
    fn changed_file(&self, repo: &Repo, file: Option<&Value>) -> Result<(Entry, PathBuf)> {
        let Some(file) = file
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty() && !f.contains('\0'))
        else {
            return Err(Error::new(400, "file_required", json!({})));
        };
        let (_, files) = git_status(&repo.path).map_err(command_failed)?;
        let Some(entry) = files.into_iter().find(|f| f.name == file) else {
            return Err(Error::new(404, "file_not_changed", json!({ "file": file })));
        };
        let abs = resolve(&repo.path, file);
        if abs != repo.path && !abs.starts_with(&repo.path) {
            return Err(Error::new(400, "file_outside", json!({ "file": file })));
        }
        Ok((entry, abs))
    }

    /// Una sola operazione alla volta per repository (come le azioni)
    fn exclusive<T>(&self, repo: &Repo, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.busy.lock().expect("git").insert(repo.key()) {
            return Err(Error::new(409, "busy", json!({})));
        }
        let r = f();
        self.busy.lock().expect("git").remove(&repo.key());
        r.map_err(|e| {
            if e.internal {
                command_failed(js::string(e.params.get("error")))
            } else {
                e
            }
        })
    }

    /// Restituisce l'errore (400) o None se i parametri sono validi
    fn validate_action(
        &self,
        repo: &Repo,
        action: Option<&Value>,
        branch: Option<&Value>,
        remote: &Value,
        message: Option<&Value>,
    ) -> Option<Error> {
        let a = action.and_then(Value::as_str).unwrap_or("");
        if !action.is_some_and(|v| v.is_string()) || !GIT_ACTIONS.contains(&a) {
            return Some(Error::new(
                400,
                "action_unsupported",
                json!({ "action": js::string_or_undefined(action) }),
            ));
        }
        if BRANCH_ACTIONS.contains(&a) && !js::truthy(branch) {
            return Some(Error::new(400, "branch_required", json!({})));
        }
        if let Some(b) = branch.filter(|b| !b.is_null() && b.as_str() != Some(""))
            && !is_valid_branch_name(b)
        {
            return Some(Error::new(
                400,
                "branch_invalid",
                json!({ "branch": js::string(Some(b)) }),
            ));
        }
        if REMOTE_ACTIONS.contains(&a) {
            let remotes: Vec<String> = git_exec(&repo.path, &["remote"], true)
                .map(|r| {
                    r.out
                        .split('\n')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if !remote
                .as_str()
                .is_some_and(|r| remotes.iter().any(|x| x == r))
            {
                return Some(Error::new(
                    400,
                    "remote_unknown",
                    json!({ "remote": js::string_or_undefined(Some(remote)) }),
                ));
            }
        }
        if message.is_some_and(|m| !m.is_null() && !m.is_string()) {
            return Some(Error::new(400, "message_invalid", json!({})));
        }
        None
    }

    /// Passi per checkout / checkout_new, oppure l'errore da restituire subito
    fn prepare_switch(
        &self,
        cwd: &Path,
        action: &str,
        branch: &str,
        start_point: Option<&Value>,
        stash: bool,
    ) -> Result<Vec<Step>> {
        let mut target = branch.to_string();
        let mut needs_clean = true;
        let mut steps;
        if action == "checkout_new" {
            if ref_exists(cwd, &format!("refs/heads/{branch}")) {
                return Err(Error::new(409, "exists", json!({ "branch": branch })));
            }
            match start_point.filter(|s| !s.is_null() && s.as_str() != Some("")) {
                Some(sp) => {
                    let ok = sp.as_str().is_some_and(|s| {
                        !s.starts_with('-')
                            && code_of(
                                cwd,
                                &[
                                    "rev-parse",
                                    "--verify",
                                    "--quiet",
                                    &format!("{s}^{{commit}}"),
                                ],
                            ) == Some(0)
                    });
                    if !ok {
                        return Err(Error::new(
                            400,
                            "start_point_invalid",
                            json!({ "startPoint": js::string(Some(sp)) }),
                        ));
                    }
                    steps = vec![step(&["checkout", "-b", branch, sp.as_str().unwrap_or("")])];
                }
                None => {
                    steps = vec![step(&["checkout", "-b", branch])];
                    needs_clean = false; // dal commit attuale: le modifiche restano dove sono
                }
            }
        } else if ref_exists(cwd, &format!("refs/heads/{branch}")) {
            steps = vec![step(&["checkout", branch, "--"])];
        } else if ref_exists(cwd, &format!("refs/remotes/{branch}")) {
            // branch remoto (es. origin/feature): copia locale che lo segue, se non c'è già
            target = branch
                .split_once('/')
                .map(|(_, b)| b.to_string())
                .unwrap_or_else(|| branch.to_string());
            steps = if ref_exists(cwd, &format!("refs/heads/{target}")) {
                vec![step(&["checkout", &target, "--"])]
            } else {
                vec![step(&["checkout", "--track", branch])]
            };
        } else {
            return Err(Error::new(404, "not_found", json!({ "branch": branch })));
        }
        if needs_clean {
            let dirty = tracked_changes(cwd).map_err(command_failed)?;
            if !dirty.is_empty() && !stash {
                return Err(Error::new(409, "dirty", json!({ "count": dirty.len() }))
                    .with_extra(json!({ "files": dirty })));
            }
            if !dirty.is_empty() {
                steps.insert(
                    0,
                    step(&["stash", "push", "-m", &format!("devdock → {target}")]),
                );
            }
        }
        Ok(steps)
    }

    // ---- azioni in streaming ----

    /// Esegue un comando git mostrando "$ git …" e l'output; il codice d'uscita
    fn run_step(&self, cwd: &Path, args: &[String], sse: &Arc<dyn Sse>) -> i32 {
        sse.send("stdout", json!(format!("$ git {}\n", args.join(" "))));
        let (tx, rx) = std::sync::mpsc::channel();
        let out = sse.clone();
        let opts = Options {
            cwd: Some(cwd),
            env: &[("GIT_TERMINAL_PROMPT", "0")],
            ..Default::default()
        };
        let r = process::spawn_streams(
            "git",
            args,
            opts,
            move |s, t| {
                out.send(
                    if s == Stream::Stdout {
                        "stdout"
                    } else {
                        "stderr"
                    },
                    json!(t),
                );
            },
            move |code| {
                let _ = tx.send(code);
            },
        );
        match r {
            Err(e) => {
                sse.send("error", json!({ "error": format!("spawn git {}", e.code) }));
                1
            }
            Ok(_) => rx
                .recv()
                .ok()
                .flatten()
                .and_then(|c| c.as_i64())
                .map(|c| c as i32)
                .unwrap_or(1),
        }
    }

    /// Esegue i passi in sequenza; si ferma al primo errore di un passo non opzionale
    fn run_steps(&self, cwd: &Path, steps: &[Step], sse: &Arc<dyn Sse>) -> i32 {
        for s in steps {
            let code = self.run_step(cwd, &s.args, sse);
            if code != 0 && !s.optional {
                return code;
            }
            // messaggio di Kelbo: { error, code, params } tradotto dal frontend
            if code != 0 {
                sse.send(
                    "notice",
                    self.notice("step_failed", json!({ "command": s.args[0] })),
                );
            }
        }
        0
    }

    fn action(self: &Arc<Self>, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let repo = self.repo_or_404(req.param("id"))?;
        let b = &req.body;
        let action = b.get("action");
        let a = action.and_then(Value::as_str).unwrap_or("").to_string();
        let message = b.get("message");
        let files = b.get("files").cloned().unwrap_or(json!([]));
        let mut branch = b.get("branch").cloned();
        let mut remote = b.get("remote").cloned().unwrap_or(json!("origin"));
        // push con i parametri di un profilo salvato del progetto (mai parametri arbitrari dal
        // client); remote e branch del profilo, se ci sono, al posto di quelli della barra
        let mut push_args: Vec<String> = vec![];
        if let Some(preset) = b.get("preset").filter(|p| !p.is_null()) {
            if action.and_then(Value::as_str) != Some("push") {
                return Err(Error::new(400, "push_preset_action", json!({})));
            }
            let list = self.presets_of(&repo.id);
            let Some(p) = list
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x.get("id") == Some(preset))
            else {
                return Err(Error::new(
                    404,
                    "push_preset_not_found",
                    json!({ "id": js::string(Some(preset)) }),
                ));
            };
            push_args = p["args"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| js::string(Some(v)))
                .collect();
            if js::truthy(p.get("remote")) {
                remote = p["remote"].clone();
            }
            if js::truthy(p.get("branch")) {
                branch = Some(p["branch"].clone());
            }
        }
        let mode = b.get("mode");
        if a == "merge"
            && action.is_some_and(Value::is_string)
            && mode.is_some_and(|m| {
                !m.is_null() && !["ff", "no-ff", "squash"].contains(&m.as_str().unwrap_or("\0"))
            })
        {
            return Err(Error::new(400, "merge_mode_invalid", json!({})));
        }
        // validazione prima di aprire lo stream SSE, così l'errore arriva come JSON 400
        if let Some(e) = self.validate_action(&repo, action, branch.as_ref(), &remote, message) {
            return Err(e);
        }
        let branch_s = branch
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let cwd = repo.path.clone();
        // merge: niente merge sopra un altro in corso; per concluderlo i conflitti vanno risolti
        let mut switch_steps: Option<Vec<Step>> = None;
        if a == "merge" && merge_in_progress(&cwd) {
            return Err(Error::new(409, "merging", json!({})));
        }
        if a == "merge_abort" && !merge_in_progress(&cwd) {
            return Err(Error::new(409, "no_merge", json!({})));
        }
        if a == "merge_continue" {
            if !merge_in_progress(&cwd) {
                return Err(Error::new(409, "no_merge", json!({})));
            }
            let left = unresolved_conflicts(&cwd).map_err(Error::internal)?;
            if !left.is_empty() {
                return Err(Error::new(409, "conflicts", json!({ "count": left.len() }))
                    .with_extra(json!({ "files": left })));
            }
            let to_add: Vec<String> = git_status(&cwd)
                .map_err(Error::internal)?
                .1
                .into_iter()
                .filter(|f| f.conflicted())
                .map(|f| f.name)
                .collect();
            let mut s = vec![];
            if !to_add.is_empty() {
                let mut args = vec!["add".to_string(), "-A".into(), "--".into()];
                args.extend(to_add);
                s.push(Step {
                    args,
                    optional: false,
                });
            }
            s.push(step(&["commit", "--no-edit"]));
            switch_steps = Some(s);
        }
        // eliminazione di un branch locale: mai quello corrente; se non è unito serve force
        if a == "branch_delete" {
            if !ref_exists(&cwd, &format!("refs/heads/{branch_s}")) {
                return Err(Error::new(
                    404,
                    "local_not_found",
                    json!({ "branch": branch_s }),
                ));
            }
            let current = git_exec(&cwd, &["branch", "--show-current"], true)
                .map(|r| r.out.trim().to_string())
                .unwrap_or_default();
            if branch_s == current {
                return Err(Error::new(409, "current", json!({})));
            }
            let merged =
                code_of(&cwd, &["merge-base", "--is-ancestor", &branch_s, "HEAD"]) == Some(0);
            if !merged && b.get("force") != Some(&json!(true)) {
                let cur = if current.is_empty() {
                    "HEAD".to_string()
                } else {
                    current
                };
                return Err(Error::new(
                    409,
                    "unmerged",
                    json!({ "branch": branch_s, "current": cur }),
                ));
            }
            switch_steps = Some(vec![step(&[
                "branch",
                if merged { "-d" } else { "-D" },
                &branch_s,
            ])]);
        }
        // cambio/creazione di branch: modifiche non committate, branch esistente o mancante
        if a == "checkout" || a == "checkout_new" {
            let stash = b.get("stash") == Some(&json!(true));
            switch_steps =
                Some(self.prepare_switch(&cwd, &a, &branch_s, b.get("startPoint"), stash)?);
        }
        // una sola operazione git alla volta per repo: due push concorrenti si contendono
        // l'aggiornamento dei ref. Il lock dura quanto i comandi, anche se il client se ne va.
        if !self.busy.lock().expect("git").insert(repo.key()) {
            return Err(Error::new(409, "busy", json!({})));
        }
        let me = self.clone();
        let remote_s = js::string_or_undefined(Some(&remote));
        let message = message.cloned();
        let mode = mode.and_then(Value::as_str).unwrap_or("").to_string();
        std::thread::spawn(move || {
            let run = || {
                let steps: Vec<Step> = if a == "commit" {
                    // solo file presenti in git status: un nome arbitrario potrebbe essere
                    // un'opzione di git add o un path fuori dalle modifiche mostrate
                    let Some(list) = files.as_array() else {
                        sse.send("error", me.notice("files_invalid", json!({})));
                        return;
                    };
                    let known: Vec<String> = git_status(&cwd)
                        .map(|s| s.1.into_iter().map(|f| f.name).collect())
                        .unwrap_or_default();
                    let unknown: Vec<String> = list
                        .iter()
                        .filter(|f| !f.as_str().is_some_and(|f| known.iter().any(|k| k == f)))
                        .map(|f| js::string_or_undefined(Some(f)))
                        .collect();
                    if !unknown.is_empty() {
                        sse.send(
                            "error",
                            me.notice("files_unknown", json!({ "files": unknown.join(", ") })),
                        );
                        return;
                    }
                    let mut add = vec!["add".to_string(), "-A".into()];
                    if !list.is_empty() {
                        add.push("--".into());
                        add.extend(list.iter().map(|f| js::string(Some(f))));
                    }
                    let msg = message
                        .filter(|m| js::truthy(Some(m)))
                        .map(|m| js::string(Some(&m)))
                        .unwrap_or("Update".into());
                    vec![
                        Step {
                            args: add,
                            optional: false,
                        },
                        Step {
                            args: vec!["commit".into(), "-m".into(), msg],
                            optional: false,
                        },
                    ]
                } else if let Some(s) = switch_steps {
                    s
                } else {
                    action_steps(&a, &remote_s, &branch_s, &mode, &push_args)
                };
                let code = me.run_steps(&cwd, &steps, &sse);
                sse.send("exit", json!(code));
            };
            run();
            me.busy
                .lock()
                .expect("git")
                .remove(&cwd.to_string_lossy().into_owned());
            sse.end();
        });
        Ok(())
    }
}

/// Comandi di ogni azione (commit a parte: dipende dai file selezionati). optional: un errore
/// non interrompe la sequenza (es. il fetch prima del push, che aggiorna solo i remote-tracking ref)
fn action_steps(
    action: &str,
    remote: &str,
    branch: &str,
    mode: &str,
    push_args: &[String],
) -> Vec<Step> {
    match action {
        "pull" => vec![step(&[
            "pull",
            remote,
            if branch.is_empty() {
                "--rebase=false"
            } else {
                branch
            },
        ])],
        "push" => {
            let mut args = vec!["push".to_string()];
            args.extend(push_args.iter().cloned());
            args.extend([remote.to_string(), branch.to_string()]);
            vec![
                Step {
                    args: vec!["fetch".into(), remote.into()],
                    optional: true,
                },
                Step {
                    args,
                    optional: false,
                },
            ]
        }
        "push_force" => vec![step(&["push", "--force-with-lease", remote, branch])],
        "pull_push" => vec![
            step(&["pull", remote, branch]),
            step(&["push", remote, branch]),
        ],
        "merge" => {
            let mut args = vec!["merge"];
            match mode {
                "no-ff" => args.push("--no-ff"),
                "squash" => args.push("--squash"),
                _ => {}
            }
            args.push(branch);
            vec![step(&args)]
        }
        "merge_abort" => vec![step(&["merge", "--abort"])],
        "fetch" => vec![step(&["fetch", "--all", "--prune"])],
        "checkout" => vec![step(&["checkout", branch, "--"])],
        "stash" => vec![step(&["stash"])],
        "stash_pop" => vec![step(&["stash", "pop"])],
        _ => vec![],
    }
}

impl Extension for Git {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listRepos",
            "watch",
            "status",
            "branches",
            "mergePreview",
            "log",
            "summary",
            "commitMessage",
            "commitDiff",
            "diff",
            "revertFile",
            "revertBlock",
            "conflict",
            "resolve",
            "pushPresets",
            "savePushPresets",
            "action",
            "nativeRepos",
            "nativeView",
            "nativeLog",
            "nativeCommit",
            "nativeBranches",
            "nativeDiff",
            "nativeConflict",
            "nativeMergePreview",
            "nativeJob",
            "nativeWidget",
            "nativeOp",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["repos", "status", "log"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "gitPushPresets".into(),
            empty: Some(json!({})),
            validate: Some(Arc::new(|v, _| push::validate(v))),
            ..Default::default()
        }]
    }

    fn services(&self) -> &'static [Service] {
        // per le altre estensioni (es. db-client per le migration)
        &[Service {
            name: "repos",
            is_async: false,
        }]
    }

    fn service(&self, name: &str, _args: &[Value]) -> Result<Value> {
        match name {
            "repos" => Ok(Value::Array(
                self.0.repos().iter().map(Repo::json).collect(),
            )),
            other => Err(Error::internal(format!("servizio sconosciuto: {other}"))),
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        let me = &self.0;
        let find = || {
            let id = args.get("repo");
            me.repos()
                .into_iter()
                .find(|r| id.and_then(Value::as_str) == Some(r.id.as_str()))
                .ok_or_else(|| Error::new(404, "repo_not_found", json!({})))
        };
        match handler {
            "repos" => {
                let list: Vec<Value> = me
                    .repos()
                    .iter()
                    .map(|repo| match status_of(repo) {
                        Ok(st) => json!({
                            "id": repo.id, "label": repo.label, "path": repo.path.to_string_lossy(),
                            "branch": st["branch"], "ahead": st["ahead"], "behind": st["behind"],
                            "changedFiles": st["files"].as_array().map(Vec::len).unwrap_or(0), "merging": st["merging"],
                        }),
                        Err(e) => json!({ "id": repo.id, "label": repo.label, "path": repo.path.to_string_lossy(), "error": e }),
                    })
                    .collect();
                Ok(json!({ "repos": list }))
            }
            "status" => {
                let r = find()?;
                let st = status_of(&r).map_err(Error::internal)?;
                let mut m = Map::new();
                m.insert("repo".into(), json!(r.id));
                if let Value::Object(s) = st {
                    m.extend(s);
                }
                Ok(Value::Object(m))
            }
            "log" => {
                let r = find()?;
                let limit = match args.get("limit") {
                    None => Some(30.0),
                    v => js::parse_int(v),
                };
                let n = match limit {
                    Some(n) if n != 0.0 => n,
                    _ => 30.0,
                }
                .clamp(1.0, 500.0) as usize;
                let fmt = format!("--format=%h{SEP}%an{SEP}%aI{SEP}%D{SEP}%s");
                let count = format!("-{}", n + 1);
                let out =
                    git_exec(&r.path, &["log", &fmt, &count], true).map_err(Error::internal)?;
                let lines: Vec<&str> = out.out.split('\n').filter(|l| !l.is_empty()).collect();
                let commits: Vec<Value> = lines
                    .iter()
                    .take(n)
                    .map(|l| {
                        let p = split_sep(l);
                        let mut m = Map::new();
                        for (i, k) in ["hash", "author", "date"].iter().enumerate() {
                            if let Some(v) = p.get(i) {
                                m.insert(k.to_string(), json!(v));
                            }
                        }
                        let refs = p
                            .get(3)
                            .filter(|r| !r.is_empty())
                            .map(|r| r.split(", ").collect::<Vec<_>>())
                            .unwrap_or_default();
                        m.insert("refs".into(), json!(refs));
                        if let Some(s) = p.get(4) {
                            m.insert("subject".into(), json!(s));
                        }
                        Value::Object(m)
                    })
                    .collect();
                Ok(json!({ "repo": r.id, "commits": commits, "truncated": lines.len() > n }))
            }
            other => Err(Error::internal(format!("strumento sconosciuto: {other}"))),
        }
    }

    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        match handler {
            "watch" => {
                let repo = self.0.repo_or_404(req.param("id"))?;
                watch::start(&repo.path, sse);
                Ok(())
            }
            "action" => self.0.action(req, sse),
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let me = &self.0;
        match handler {
            "listRepos" => Ok(Value::Array(me.repos().iter().map(Repo::json).collect())),
            // branch, ahead/behind, modifiche
            "status" => {
                let repo = me.repo_or_404(req.param("id"))?;
                status_of(&repo).map_err(command_failed)
            }
            // log per il grafo: commit di tutti i branch (--all) con parent e ref, più la mappa
            // hash → branch
            "log" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let q = req.query("limit").map(|s| json!(s));
                let limit = match js::parse_int(q.as_ref()) {
                    Some(n) if n != 0.0 => n.min(2000.0),
                    _ => 40.0,
                };
                let mut ref_map = Map::new();
                let mut local = vec![];
                if let Ok(r) = git_exec(
                    &repo.path,
                    &[
                        "for-each-ref",
                        "--format=%(objectname) %(refname) %(refname:short)",
                        "refs/heads/",
                        "refs/remotes/",
                    ],
                    true,
                ) {
                    for line in r.out.split('\n').filter(|l| !l.is_empty()) {
                        let p: Vec<&str> = line.split(' ').collect();
                        let (hash, full, name) = (
                            p.first().copied().unwrap_or(""),
                            p.get(1).copied().unwrap_or(""),
                            p.get(2).copied().unwrap_or(""),
                        );
                        if hash.is_empty() || name.is_empty() || full.ends_with("/HEAD") {
                            continue; // origin/HEAD è solo un alias
                        }
                        let e = ref_map.entry(hash.to_string()).or_insert_with(|| json!([]));
                        if let Some(a) = e.as_array_mut() {
                            a.push(json!(name));
                        }
                        if full.starts_with("refs/heads/") {
                            local.push(name.to_string());
                        }
                    }
                }
                let n = format!("-{}", js::num(limit));
                let r = git_exec(
                    &repo.path,
                    &[
                        "log",
                        "--all",
                        "--pretty=format:%H%x01%h%x01%P%x01%s%x01%an%x01%aI%x01%d",
                        &n,
                    ],
                    true,
                )
                .map_err(command_failed)?;
                let entries: Vec<Value> = r
                    .out
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .map(|line| {
                        let p: Vec<&str> = line.split('\x01').collect();
                        let get = |i: usize| p.get(i).copied();
                        let refs_log: Vec<String> = get(6)
                            .filter(|r| !r.is_empty())
                            .map(|r| {
                                r.trim()
                                    .replace(['(', ')'], "")
                                    .split(", ")
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let from_map: Vec<String> = ref_map
                            .get(get(0).unwrap_or(""))
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .filter(|n| !refs_log.iter().any(|r| r == n || r.ends_with(n)))
                            .map(str::to_string)
                            .collect();
                        let mut m = Map::new();
                        if let Some(h) = get(0) {
                            m.insert("hash".into(), json!(h));
                        }
                        if let Some(s) = get(1) {
                            m.insert("short".into(), json!(s));
                        }
                        let parents: Vec<&str> = get(2)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.trim().split(' ').filter(|x| !x.is_empty()).collect())
                            .unwrap_or_default();
                        m.insert("parents".into(), json!(parents));
                        for (i, k) in [(3, "subject"), (4, "author"), (5, "date")] {
                            if let Some(v) = get(i) {
                                m.insert(k.into(), json!(v));
                            }
                        }
                        let mut refs = refs_log.clone();
                        refs.extend(from_map);
                        m.insert("refs".into(), json!(refs));
                        Value::Object(m)
                    })
                    .collect();
                Ok(json!({ "entries": entries, "refs": ref_map, "localBranches": local }))
            }
            // branch locali (upstream, ahead/behind, ultimo commit, già uniti in HEAD) e remoti
            "branches" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let fmt = format!(
                    "--format={}",
                    [
                        "%(refname)",
                        "%(refname:short)",
                        "%(upstream:short)",
                        "%(upstream:track)",
                        "%(objectname:short)",
                        "%(committerdate:iso-strict)",
                        "%(subject)"
                    ]
                    .join(&SEP.to_string())
                );
                let refs = git_exec(
                    &repo.path,
                    &[
                        "for-each-ref",
                        &fmt,
                        "--sort=-committerdate",
                        "refs/heads/",
                        "refs/remotes/",
                    ],
                    true,
                )
                .map_err(Error::internal)?;
                let current = git_exec(&repo.path, &["branch", "--show-current"], true)
                    .map_err(Error::internal)?;
                let merged = git_exec(
                    &repo.path,
                    &["branch", "--merged", "HEAD", "--format=%(refname:short)"],
                    true,
                )
                .map_err(Error::internal)?;
                let merged: HashSet<&str> = merged
                    .out
                    .split('\n')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .collect();
                let (mut local, mut remote): (Vec<Value>, Vec<Map<String, Value>>) =
                    (vec![], vec![]);
                let num = |re: &str, t: &str| {
                    Regex::new(re)
                        .ok()
                        .and_then(|r| r.captures(t).and_then(|c| c[1].parse::<u64>().ok()))
                        .unwrap_or(0)
                };
                for line in refs.out.split('\n').filter(|l| !l.is_empty()) {
                    let p = split_sep(line);
                    let g = |i: usize| p.get(i).copied();
                    let full = g(0).unwrap_or("");
                    if full.ends_with("/HEAD") {
                        continue; // origin/HEAD è solo un alias
                    }
                    let last = fields(
                        &["hash", "date", "subject"],
                        &[g(4), g(5), g(6)].into_iter().flatten().collect::<Vec<_>>(),
                    );
                    let name = g(1).unwrap_or("");
                    if full.starts_with("refs/heads/") {
                        let track = g(3).unwrap_or("");
                        let mut m = Map::new();
                        if let Some(n) = g(1) {
                            m.insert("name".into(), json!(n));
                        }
                        m.insert(
                            "upstream".into(),
                            g(2).filter(|u| !u.is_empty())
                                .map(|u| json!(u))
                                .unwrap_or(Value::Null),
                        );
                        m.insert("gone".into(), json!(track == "[gone]"));
                        m.insert("ahead".into(), json!(num(r"ahead (\d+)", track)));
                        m.insert("behind".into(), json!(num(r"behind (\d+)", track)));
                        m.insert("merged".into(), json!(merged.contains(name)));
                        m.insert("lastCommit".into(), last);
                        local.push(Value::Object(m));
                    } else {
                        let (r, br) = match name.find('/') {
                            Some(i) => (slice16(name, 0, Some(i)), name[i + 1..].to_string()),
                            None => (slice16(name, 0, Some(0)), name.to_string()),
                        };
                        let mut m = Map::new();
                        m.insert("name".into(), json!(name));
                        m.insert("remote".into(), json!(r));
                        m.insert("branch".into(), json!(br));
                        m.insert("lastCommit".into(), last);
                        remote.push(m);
                    }
                }
                let local_names: HashSet<String> = local
                    .iter()
                    .filter_map(|b| b["name"].as_str().map(str::to_string))
                    .collect();
                let remote: Vec<Value> = remote
                    .into_iter()
                    .map(|mut m| {
                        let has = m["branch"]
                            .as_str()
                            .is_some_and(|b| local_names.contains(b));
                        m.insert("hasLocal".into(), json!(has));
                        Value::Object(m)
                    })
                    .collect();
                let cur = current.out.trim();
                Ok(
                    json!({ "current": if cur.is_empty() { Value::Null } else { json!(cur) }, "detached": cur.is_empty(), "local": local, "remote": remote }),
                )
            }
            // anteprima del merge di un branch nel corrente: commit in arrivo, file, fast-forward
            "mergePreview" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let branch = req.query("branch").unwrap_or("").to_string();
                let spec = format!("{branch}^{{commit}}");
                if !is_valid_branch_name(&json!(branch))
                    || code_of(&repo.path, &["rev-parse", "--verify", "--quiet", &spec]) != Some(0)
                {
                    return Err(Error::new(
                        400,
                        "branch_invalid",
                        json!({ "branch": branch }),
                    ));
                }
                let fmt = format!("--format=%h{SEP}%s{SEP}%an{SEP}%aI");
                let range = format!("HEAD..{branch}");
                let log = git_exec(&repo.path, &["log", &fmt, "-200", &range, "--"], true)
                    .map_err(Error::internal)?;
                let three = format!("HEAD...{branch}");
                let diff = git_exec(&repo.path, &["diff", "--name-status", &three, "--"], true)
                    .map_err(Error::internal)?;
                let ff = code_of(
                    &repo.path,
                    &["merge-base", "--is-ancestor", "HEAD", &branch],
                );
                let up = code_of(
                    &repo.path,
                    &["merge-base", "--is-ancestor", &branch, "HEAD"],
                );
                let commits: Vec<Value> = log
                    .out
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .map(|l| fields(&["hash", "subject", "author", "date"], &split_sep(l)))
                    .collect();
                let files: Vec<Value> = diff
                    .out
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .map(|l| {
                        let mut p = l.split('\t');
                        let status = p.next().unwrap_or("");
                        json!({ "status": status, "name": p.collect::<Vec<_>>().join(" → ") })
                    })
                    .collect();
                Ok(json!({
                    "branch": branch, "commits": commits, "files": files,
                    "fastForward": ff == Some(0), "upToDate": up == Some(0), "merging": merge_in_progress(&repo.path),
                }))
            }
            // messaggio completo di un commit (subject + body) e file cambiati rispetto al precedente
            "commitMessage" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let hash = req.param("hash");
                if !is_valid_commit_hash(hash) {
                    return Err(Error::new(400, "hash_invalid", json!({})));
                }
                let body = git_exec(
                    &repo.path,
                    &["show", "--no-patch", "--format=%B", hash, "--"],
                    true,
                )
                .map_err(command_failed)?;
                let parent = commit_parent(&repo, hash);
                let (files, truncated) = commit_files(&repo, hash, parent.as_deref())?;
                Ok(
                    json!({ "body": body.out.trim(), "parent": parent, "files": files, "filesTruncated": truncated }),
                )
            }
            // differenze di un file del commit rispetto al precedente
            "commitDiff" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let hash = req.param("hash");
                if !is_valid_commit_hash(hash) {
                    return Err(Error::new(400, "hash_invalid", json!({})));
                }
                let parent = commit_parent(&repo, hash);
                let (files, _) = commit_files(&repo, hash, parent.as_deref())?;
                let want = req.query("file");
                let Some(entry) = files
                    .into_iter()
                    .find(|f| want.is_some() && f["name"].as_str() == want)
                else {
                    return Err(Error::new(
                        404,
                        "file_not_in_commit",
                        json!({ "file": want.unwrap_or("") }),
                    ));
                };
                let context = if req.query("context") == Some("all") {
                    100000
                } else {
                    3
                };
                let u = format!("-U{context}");
                let mut paths = vec!["--".to_string()];
                if let Some(o) = entry["orig"].as_str() {
                    paths.push(o.into());
                }
                paths.push(js::string(entry.get("name")));
                let mut args: Vec<String> = match &parent {
                    Some(p) => [
                        "--no-pager",
                        "-c",
                        "core.quotepath=off",
                        "diff",
                        "--no-color",
                        "--no-ext-diff",
                        &u,
                        "-M",
                        p,
                        hash,
                    ]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                    None => [
                        "--no-pager",
                        "-c",
                        "core.quotepath=off",
                        "diff-tree",
                        "-p",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-commit-id",
                        "--root",
                        &u,
                        "-M",
                        hash,
                    ]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                };
                args.extend(paths);
                let r = exec_owned(&repo.path, &args, true).map_err(command_failed)?;
                if r.code != Some(0) {
                    return Err(command_failed(r.err.trim()));
                }
                let (truncated, patch) = cut(&r.out);
                Ok(json!({
                    "file": entry["name"], "orig": entry["orig"], "status": entry["status"], "parent": parent,
                    "binary": BINARY_RE.is_match(&r.out), "truncated": truncated, "patch": patch,
                }))
            }
            // per il widget: ultimi commit del branch e commit non ancora su nessun remoto
            "summary" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let fmt = format!("--format=%h{SEP}%an{SEP}%aI{SEP}%s");
                let parse = |out: &str| -> Vec<Value> {
                    out.split('\n')
                        .filter(|l| !l.is_empty())
                        .map(|l| fields(&["hash", "author", "date", "subject"], &split_sep(l)))
                        .collect()
                };
                let recent =
                    git_exec(&repo.path, &["log", &fmt, "-5"], true).map_err(command_failed)?;
                let outgoing = git_exec(
                    &repo.path,
                    &["log", &fmt, "-50", "HEAD", "--not", "--remotes"],
                    true,
                )
                .map_err(command_failed)?;
                Ok(json!({ "recent": parse(&recent.out), "outgoing": parse(&outgoing.out) }))
            }
            // differenze di un file modificato rispetto all'ultimo commit (indice e cartella insieme)
            "diff" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let q = |k: &str| req.query(k).map(|s| json!(s));
                let (entry, _) = me.changed_file(&repo, q("file").as_ref())?;
                let d = file_diff(&repo, &entry, q("context").as_ref())?;
                let (truncated, patch) = cut(&d.patch);
                Ok(json!({
                    "file": entry.name, "orig": entry.orig().map(|o| json!(o)).filter(|o| o != "").unwrap_or(Value::Null), "xy": entry.xy, "binary": d.binary,
                    // si può riportare a HEAD una modifica alla volta: file tracciato, non rinominato, testo
                    "blocks": d.blocks_allowed, "truncated": truncated, "patch": patch,
                }))
            }
            // tutte le modifiche del file tolte: com'è in HEAD (indice e cartella); un file nuovo
            // viene eliminato, uno rinominato torna al nome di prima
            "revertFile" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let (entry, abs) = me.changed_file(&repo, req.body.get("file"))?;
                if entry.conflicted() {
                    return Err(Error::new(409, "conflicted", json!({ "file": entry.name })));
                }
                me.exclusive(&repo, || {
                    let cwd = &repo.path;
                    let ex = |args: &[&str]| {
                        git_exec(cwd, args, false)
                            .map(|_| ())
                            .map_err(Error::internal)
                    };
                    if entry.xy == "??" {
                        return match std::fs::remove_file(&abs) {
                            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                                Err(Error::internal(e))
                            }
                            _ => Ok(()),
                        };
                    }
                    if let Some(o) = entry.orig() {
                        ex(&["rm", "-q", "-f", "--", &entry.name])?;
                        return ex(&[
                            "restore",
                            "--source=HEAD",
                            "--staged",
                            "--worktree",
                            "--",
                            o,
                        ]);
                    }
                    let spec = format!("HEAD:{}", entry.name);
                    if code_of(cwd, &["cat-file", "-e", &spec]) == Some(0) {
                        ex(&[
                            "restore",
                            "--source=HEAD",
                            "--staged",
                            "--worktree",
                            "--",
                            &entry.name,
                        ])
                    } else {
                        ex(&["rm", "-q", "-f", "--", &entry.name]) // aggiunto all'indice, non in HEAD
                    }
                })?;
                let st = status_of(&repo).map_err(Error::internal)?;
                let mut m = Map::new();
                m.insert("ok".into(), json!(true));
                if let Value::Object(s) = st {
                    m.extend(s);
                }
                Ok(Value::Object(m))
            }
            // una sola modifica (blocco di righe tolte/aggiunte consecutive) riportata a HEAD;
            // expect è il testo del blocco @@ come lo ha mostrato l'interfaccia
            "revertBlock" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let b = &req.body;
                let (entry, _) = me.changed_file(&repo, b.get("file"))?;
                if entry.conflicted() {
                    return Err(Error::new(409, "conflicted", json!({ "file": entry.name })));
                }
                let d = file_diff(&repo, &entry, b.get("context"))?;
                if !d.blocks_allowed {
                    return Err(Error::new(
                        409,
                        "revert_block_unsupported",
                        json!({ "file": entry.name }),
                    ));
                }
                let hi = js::number(b.get("hunk")).unwrap_or(f64::NAN);
                let h = (hi.fract() == 0.0 && hi >= 0.0)
                    .then(|| d.hunks.get(hi as usize))
                    .flatten();
                let Some(h) = h.filter(|h| {
                    b.get("expect").and_then(Value::as_str) == Some(h.lines.join("\n").as_str())
                }) else {
                    return Err(Error::new(
                        409,
                        "diff_changed",
                        json!({ "file": entry.name }),
                    ));
                };
                let patch = format!(
                    "{}{}",
                    d.header,
                    block_patch(h, js::number(b.get("block")).unwrap_or(f64::NAN))
                );
                if patch.is_empty() {
                    return Err(Error::new(400, "block_invalid", json!({})));
                }
                let tmp = std::env::temp_dir().join(format!(
                    "kelbo-revert-{}-{}.patch",
                    std::process::id(),
                    kelbo_ext::now_ms()
                ));
                std::fs::write(&tmp, &patch).map_err(Error::internal)?;
                let t = tmp.to_string_lossy().into_owned();
                let r = me.exclusive(&repo, || {
                    let r = git_exec(
                        &repo.path,
                        &["apply", "-R", "--recount", "--whitespace=nowarn", &t],
                        true,
                    )
                    .map_err(Error::internal)?;
                    if r.code != Some(0) {
                        let o = if r.err.is_empty() { r.out } else { r.err };
                        return Err(Error::new(
                            409,
                            "revert_failed",
                            json!({ "output": o.trim() }),
                        ));
                    }
                    // se la modifica era anche in stage, la si toglie anche dall'indice
                    let _ = git_exec(
                        &repo.path,
                        &[
                            "apply",
                            "-R",
                            "--recount",
                            "--cached",
                            "--whitespace=nowarn",
                            &t,
                        ],
                        true,
                    );
                    Ok(())
                });
                let _ = std::fs::remove_file(&tmp);
                r?;
                Ok(json!({ "ok": true }))
            }
            // file in conflitto: base, nostra, loro (dall'indice) e il file com'è ora
            "conflict" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let f = req.query("file").map(|s| json!(s));
                let (entry, abs) = me.changed_file(&repo, f.as_ref())?;
                if !entry.conflicted() {
                    return Err(Error::new(
                        409,
                        "not_conflicted",
                        json!({ "file": entry.name }),
                    ));
                }
                let base = stage_text(&repo.path, 1, &entry.name);
                let ours = stage_text(&repo.path, 2, &entry.name);
                let theirs = stage_text(&repo.path, 3, &entry.name);
                let mut binary = ours.1 || theirs.1;
                let mut too_large = ours.2 || theirs.2;
                let mut working = Value::Null;
                if let Ok(md) = std::fs::metadata(&abs) {
                    if md.len() as usize > MAX_FILE {
                        too_large = true;
                    } else if let Ok(buf) = std::fs::read(&abs) {
                        if is_binary(&buf) {
                            binary = true;
                        } else {
                            working = json!(String::from_utf8_lossy(&buf));
                        }
                    }
                }
                let branch = git_exec(&repo.path, &["branch", "--show-current"], true)
                    .map(|r| r.out.trim().to_string())
                    .unwrap_or_default();
                Ok(json!({
                    "file": entry.name, "xy": entry.xy, "binary": binary, "tooLarge": too_large,
                    "base": base.0, "ours": ours.0, "theirs": theirs.0, "working": working,
                    "oursLabel": if branch.is_empty() { "HEAD".to_string() } else { branch },
                    "theirsLabel": merge_head_name(&repo.path),
                }))
            }
            // risoluzione: { file, content } scrive il file risolto, { file, delete: true } lo
            // toglie; poi git add (o git rm). Il contenuto non deve avere più marcatori.
            "resolve" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let b = &req.body;
                let (entry, abs) = me.changed_file(&repo, b.get("file"))?;
                if !entry.conflicted() {
                    return Err(Error::new(
                        409,
                        "not_conflicted",
                        json!({ "file": entry.name }),
                    ));
                }
                me.exclusive(&repo, || {
                    let ex = |args: &[&str]| {
                        git_exec(&repo.path, args, false)
                            .map(|_| ())
                            .map_err(Error::internal)
                    };
                    if b.get("delete") == Some(&json!(true)) {
                        return ex(&["rm", "-q", "--", &entry.name]);
                    }
                    let Some(content) = b
                        .get("content")
                        .and_then(Value::as_str)
                        .filter(|c| c.len() <= MAX_FILE)
                    else {
                        return Err(Error::new(400, "content_invalid", json!({})));
                    };
                    if MARKERS_RE.is_match(content) {
                        return Err(Error::new(400, "markers_left", json!({})));
                    }
                    std::fs::write(&abs, content).map_err(Error::internal)?;
                    ex(&["add", "--", &entry.name])
                })?;
                let st = status_of(&repo).map_err(Error::internal)?;
                let mut m = Map::new();
                m.insert("ok".into(), json!(true));
                if let Value::Object(s) = st {
                    m.extend(s);
                }
                Ok(Value::Object(m))
            }
            // profili di push del progetto: [{ id, label, args }]
            "pushPresets" => {
                let repo = me.repo_or_404(req.param("id"))?;
                Ok(json!({ "presets": me.presets_of(&repo.id) }))
            }
            // [{ id?, label, args: "-o promote --tags" }]: parametri controllati
            "savePushPresets" => {
                let repo = me.repo_or_404(req.param("id"))?;
                let Some(list) = req
                    .body
                    .get("presets")
                    .and_then(Value::as_array)
                    .filter(|l| l.len() <= push::MAX_PRESETS)
                else {
                    return Err(Error::new(
                        400,
                        "push_presets_invalid",
                        json!({ "id": repo.id }),
                    ));
                };
                let mut presets = vec![];
                for p in list {
                    let label = match p.get("label") {
                        None | Some(Value::Null) => String::new(),
                        v => js::string(v),
                    };
                    let label = js::trim(&label).to_string();
                    if label.is_empty() || !push::is_text(Some(&json!(label)), 60) {
                        return Err(Error::new(400, "push_preset_label", json!({})));
                    }
                    let parsed = match p.get("args") {
                        Some(Value::Array(a)) => {
                            let mut all: Vec<Value> = a.clone();
                            for k in ["remote", "branch"] {
                                if js::truthy(p.get(k)) {
                                    all.push(p[k].clone());
                                }
                            }
                            push::parse(Some(&Value::Array(all)))?
                        }
                        v => push::parse(v)?,
                    };
                    let id_ok = match p.get("id") {
                        v if js::truthy(v) => KEY_RE.is_match(&js::string(v)),
                        _ => false,
                    };
                    let id = if id_ok {
                        p["id"].clone()
                    } else {
                        json!(kelbo_ext::random_uuid()[..8])
                    };
                    let mut m = Map::new();
                    m.insert("id".into(), id);
                    m.insert("label".into(), json!(label));
                    m.extend(parsed.to_map());
                    presets.push(Value::Object(m));
                }
                let mut all = match me.ctx.config_get("gitPushPresets") {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                if presets.is_empty() {
                    all.shift_remove(&repo.id);
                } else {
                    all.insert(repo.id.clone(), json!(presets));
                }
                let mut values = Map::new();
                values.insert("gitPushPresets".into(), Value::Object(all));
                me.ctx.config_update(values)?;
                Ok(json!({ "presets": presets }))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocchi_e_percorsi() {
        let h = Hunk {
            head: "@@ -1,4 +1,4 @@".into(),
            lines: vec![
                " a".into(),
                "-b".into(),
                "+B".into(),
                " c".into(),
                "-d".into(),
                "+D".into(),
            ],
        };
        assert_eq!(
            block_patch(&h, 1.0),
            "@@ -1,4 +1,4 @@\n a\n B\n c\n-d\n+D\n"
        );
        assert_eq!(block_patch(&h, 2.0), "");
        assert_eq!(
            block_patch(&h, f64::NAN),
            "@@ -1,4 +1,4 @@\n a\n B\n c\n D\n"
        );
        assert_eq!(resolve(Path::new("/r"), "a/../../x"), PathBuf::from("/x"));
        assert!(
            is_valid_commit_hash("abcd")
                && !is_valid_commit_hash("abc")
                && !is_valid_commit_hash("zzzz")
        );
        assert_eq!(context_of(Some(&json!("0"))), 3);
        assert_eq!(context_of(Some(&json!("all"))), 100000);
        assert_eq!(slice16("XY name", 3, None), "name");
    }
}
