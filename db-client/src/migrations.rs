//! Migration collegate a un repository (`migrations.js`): cartella dentro il repository, file
//! `NNN_<tabella>_<operazione>.sql` con NNN incrementale (almeno 3 cifre). Nomi e numerazione,
//! più l'accesso controllato alle cartelle.

use kelbo_ext::js::locale_compare;
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub static FILE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+)_([a-z0-9_]+)\.sql$").unwrap());
static DIR_SEGMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9._-]{0,99}$").unwrap());
static SLUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(_[a-z0-9]+)*$").unwrap());
static NON_SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
pub const MIN_WIDTH: usize = 3;
const SKIP_DIRS: [&str; 2] = ["node_modules", "vendor"];

/// Errore con chiave e parametri (`errors.<key>`)
#[derive(Debug, Clone)]
pub struct MigrationError {
    pub key: String,
    pub params: Value,
}

pub type Result<T> = std::result::Result<T, MigrationError>;

fn fail<T>(key: &str, params: Value) -> Result<T> {
    Err(MigrationError {
        key: key.into(),
        params,
    })
}

fn is_sql(name: &str) -> bool {
    name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".sql")
}

/// Cartella relativa al repository: segmenti semplici separati da "/"
pub fn is_valid_dir(dir: &str) -> bool {
    kelbo_ext::js::length(dir) <= 255
        && (dir.is_empty() || dir.split('/').all(|s| DIR_SEGMENT_RE.is_match(s)))
}

/// `path.join(root, dir)` (dir già valida: niente "..")
fn join(root: &Path, dir: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for s in dir.split('/').filter(|s| !s.is_empty()) {
        p.push(s);
    }
    p
}

/// Percorso assoluto di dir dentro root; None se esce dal repository (anche tramite link)
pub fn resolve_inside(root: &Path, dir: &str) -> Option<PathBuf> {
    if !is_valid_dir(dir) {
        return None;
    }
    let target = join(root, dir);
    let real_root = std::fs::canonicalize(root).ok()?;
    let real_target = std::fs::canonicalize(&target).unwrap_or_else(|_| join(&real_root, dir));
    (real_target == real_root || real_target.starts_with(&real_root)).then_some(target)
}

/// Sottocartelle visibili (niente nascoste, node_modules, vendor), in ordine alfabetico
pub fn list_folders(root: &Path, dir: &str) -> Result<Value> {
    let Some(abs) = resolve_inside(root, dir) else {
        return fail("dir_invalid", json!({ "dir": dir }));
    };
    let Ok(rd) = std::fs::read_dir(&abs) else {
        return fail("dir_not_found", json!({ "dir": dir }));
    };
    let (mut folders, mut sql_files) = (vec![], 0);
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() && DIR_SEGMENT_RE.is_match(&name) && !SKIP_DIRS.contains(&name.as_str()) {
            folders.push(name);
        } else if ft.is_file() && is_sql(&name) {
            sql_files += 1;
        }
    }
    folders.sort_by(|a, b| locale_compare(a, b));
    Ok(json!({ "dir": dir, "folders": folders, "sqlFiles": sql_files }))
}

/// Nuova cartella name dentro parent (anche parent deve stare nel repository)
pub fn create_folder(root: &Path, parent: &str, name: Option<&Value>) -> Result<String> {
    let n = name.and_then(Value::as_str).unwrap_or("");
    if !DIR_SEGMENT_RE.is_match(n) {
        let shown = match name {
            None | Some(Value::Null) => String::new(),
            v => kelbo_ext::js::string(v),
        };
        return fail("folder_name_invalid", json!({ "name": shown }));
    }
    let dir = if parent.is_empty() {
        n.to_string()
    } else {
        format!("{parent}/{n}")
    };
    let abs = resolve_inside(root, &dir);
    let (Some(abs), Some(_)) = (abs, resolve_inside(root, parent)) else {
        return fail("dir_invalid", json!({ "dir": dir }));
    };
    if abs.exists() {
        return fail("folder_exists", json!({ "dir": dir }));
    }
    std::fs::create_dir(&abs).map_err(|e| MigrationError {
        key: "io".into(),
        params: json!({ "message": e.to_string() }),
    })?;
    Ok(dir)
}

/// Numerazione da un elenco di nomi file: `{ files, ignored, current, width, duplicates }`
pub fn scan(names: &[String]) -> Value {
    let (mut files, mut ignored): (Vec<(String, f64, usize)>, Vec<String>) = (vec![], vec![]);
    for name in names {
        if let Some(m) = FILE_RE.captures(name) {
            let digits = &m[1];
            files.push((
                name.clone(),
                digits.parse::<f64>().unwrap_or(f64::INFINITY),
                digits.len(),
            ));
        } else if is_sql(name) {
            ignored.push(name.clone());
        }
    }
    files.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| locale_compare(&a.0, &b.0))
    });
    let current = files.iter().fold(0f64, |m, f| m.max(f.1));
    let width = files.iter().fold(MIN_WIDTH, |w, f| w.max(f.2));
    // numeri ripetuti (es. due rami che hanno creato lo stesso numero), in ordine di comparsa
    let mut seen: Vec<(f64, usize)> = vec![];
    for f in &files {
        match seen.iter_mut().find(|(n, _)| *n == f.1) {
            Some(s) => s.1 += 1,
            None => seen.push((f.1, 1)),
        }
    }
    let duplicates: Vec<Value> = seen
        .iter()
        .filter(|(_, c)| *c > 1)
        .map(|(n, _)| kelbo_ext::js::num(*n))
        .collect();
    json!({
        "files": files.iter().map(|(name, n, _)| json!({ "name": name, "number": kelbo_ext::js::num(*n) })).collect::<Vec<_>>(),
        "ignored": ignored,
        "current": kelbo_ext::js::num(current),
        "width": width,
        "duplicates": duplicates,
    })
}

/// `String(n).padStart(max(width, 3), '0')`
pub fn pad(n: f64, width: usize) -> String {
    let s = kelbo_ext::js::string(Some(&kelbo_ext::js::num(n)));
    let w = width.max(MIN_WIDTH);
    if s.len() >= w {
        s
    } else {
        format!("{}{s}", "0".repeat(w - s.len()))
    }
}

/// Tabella e operazione come slug (accenti tolti, al massimo 60 caratteri)
pub fn slug(text: Option<&Value>) -> String {
    let s = match text {
        None | Some(Value::Null) => String::new(),
        v => kelbo_ext::js::string(v),
    };
    let plain: String = s
        .to_lowercase()
        .nfkd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect();
    let out = NON_SLUG.replace_all(&plain, "_");
    out.trim_matches('_').chars().take(60).collect()
}

pub fn file_name(
    number: f64,
    width: usize,
    table: Option<&Value>,
    operation: Option<&Value>,
) -> Result<String> {
    let (t, op) = (slug(table), slug(operation));
    let shown = |v: Option<&Value>| match v {
        None | Some(Value::Null) => String::new(),
        v => kelbo_ext::js::string(v),
    };
    if !SLUG_RE.is_match(&t) {
        return fail("table_slug_invalid", json!({ "table": shown(table) }));
    }
    if !SLUG_RE.is_match(&op) {
        return fail(
            "operation_slug_invalid",
            json!({ "operation": shown(operation) }),
        );
    }
    Ok(format!("{}_{t}_{op}.sql", pad(number, width)))
}

/// Nomi dei file presenti nella cartella (vuoto se non esiste ancora), nell'ordine di readdir
pub fn folder_files(root: &Path, dir: &str) -> Result<Vec<String>> {
    let Some(abs) = resolve_inside(root, dir) else {
        return fail("dir_invalid", json!({ "dir": dir }));
    };
    let Ok(rd) = std::fs::read_dir(&abs) else {
        return Ok(vec![]);
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    // readdir di Node: ordine per nome in byte
    names.sort();
    Ok(names)
}

fn stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{}", std::process::id(), now.as_millis())
}

/// Scrittura atomica (file temporaneo + rename)
pub fn write_atomic(abs: &Path, content: &str) -> std::io::Result<()> {
    let tmp = PathBuf::from(format!("{}.{}.tmp", abs.display(), stamp()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, abs)
}

/// Nuovo file name nella cartella, mai sovrascritto (link fallisce se il nome esiste già)
pub fn write_exclusive(
    dir: &Path,
    name: &str,
    content: &str,
) -> std::result::Result<PathBuf, WriteError> {
    let final_path = dir.join(name);
    let tmp = dir.join(format!(".{name}.{}.tmp", stamp()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(WriteError::Io)?;
        f.write_all(content.as_bytes()).map_err(WriteError::Io)?;
    }
    let out = std::fs::hard_link(&tmp, &final_path);
    let _ = std::fs::remove_file(&tmp);
    match out {
        Ok(()) => Ok(final_path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(WriteError::Migration(MigrationError {
                key: "file_exists".into(),
                params: json!({ "name": name }),
            }))
        }
        Err(e) => Err(WriteError::Io(e)),
    }
}

#[derive(Debug)]
pub enum WriteError {
    Migration(MigrationError),
    Io(std::io::Error),
}

/// Istruzione senza il nome del database davanti alle tabelle: `shop`.`users` → `users`;
/// le stringhe SQL ('…') restano com'erano
pub fn unqualify(statement: &str, qualifier: Option<&str>) -> String {
    let Some(q) = qualifier.filter(|q| !q.is_empty()) else {
        return statement.to_string();
    };
    static STR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"'(?:[^']|'')*'").unwrap());
    let dotted = format!("{q}.");
    let mut out = String::new();
    let mut last = 0;
    for m in STR.find_iter(statement) {
        out.push_str(&statement[last..m.start()].replace(&dotted, ""));
        out.push_str(m.as_str());
        last = m.end();
    }
    out.push_str(&statement[last..].replace(&dotted, ""));
    out
}

/// Contenuto del file: intestazione e istruzioni separate da ";"
pub fn migration_content(
    name: &str,
    connection: &str,
    qualifier: Option<&str>,
    date: &str,
    statements: &[String],
) -> String {
    let body: Vec<String> = statements
        .iter()
        .map(|s| format!("{};", unqualify(s, qualifier)))
        .collect();
    format!(
        "-- {name}\n-- Kelbo · {connection} · {date}\n\n{}\n",
        body.join("\n\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomi_e_numerazione() {
        assert_eq!(slug(Some(&json!("Perché Città-2"))), "perche_citta_2");
        assert_eq!(
            file_name(7.0, 3, Some(&json!("Clienti")), Some(&json!("add_note"))).unwrap(),
            "007_clienti_add_note.sql"
        );
        assert_eq!(
            file_name(1.0, 4, Some(&json!("")), Some(&json!("x")))
                .unwrap_err()
                .key,
            "table_slug_invalid"
        );
        let names: Vec<String> = [
            "002_b_x.sql",
            "001_a_x.sql",
            "0010_c_y.sql",
            "note.SQL",
            "x.txt",
            "002_a_y.sql",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let s = scan(&names);
        assert_eq!(s["current"], 10);
        assert_eq!(s["width"], 4);
        assert_eq!(s["duplicates"], json!([2]));
        assert_eq!(s["ignored"], json!(["note.SQL"]));
        assert_eq!(s["files"][1]["name"], "002_a_y.sql");
        assert_eq!(
            unqualify("INSERT INTO `db`.`t` VALUES ('`db`.x')", Some("`db`")),
            "INSERT INTO `t` VALUES ('`db`.x')"
        );
        assert!(
            is_valid_dir("db/migrations")
                && !is_valid_dir("../x")
                && !is_valid_dir(".git")
                && is_valid_dir("")
        );
    }
}
