//! Estensione `env`: file .env dei progetti, confronto con il modello (.env.example), lettura dei
//! valori uno alla volta e modifica che conserva commenti e ordine. I valori non passano mai dalla
//! configurazione di Kelbo né dagli strumenti MCP. Riscrittura in Rust di `server.js` (Kelbo 2):
//! stesse rotte, stesse risposte, stessi errori.

#![allow(clippy::result_large_err)]

pub mod dotenv;

use kelbo_ext::{Ctx, Error, Extension, Map, Project, Request, Result, Value, js, json};
use regex::Regex;
use sha1::{Digest, Sha1};
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;

static FILE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\.env(\.[A-Za-z0-9_-]+)*$").unwrap());
const TEMPLATES: [&str; 4] = [".env.example", ".env.sample", ".env.template", ".env.dist"];
const MAX_SIZE: u64 = 256 * 1024;

/// L'estensione avviata (nessuno stato: i file si leggono a ogni richiesta)
pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    Box::new(Env { ctx })
}

struct Env {
    ctx: Arc<dyn Ctx>,
}

impl Extension for Env {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "projects",
            "project",
            "value",
            "update",
            "addMissing",
            "create",
        ]
    }

    fn tools(&self) -> &'static [&'static str] {
        &["check"]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let ctx = &*self.ctx;
        match handler {
            "projects" => Ok(Value::Array(
                ctx.projects(&["env"])
                    .iter()
                    .map(|p| {
                        let o = overview(ctx, p);
                        let mut out = Map::new();
                        out.insert("id".into(), json!(p.id));
                        out.insert("label".into(), json!(p.label));
                        if let Some(f) = &p.folder {
                            out.insert("folder".into(), json!(f));
                        }
                        let files: Vec<Value> = o["files"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|f| f["name"].clone())
                            .collect();
                        out.insert("files".into(), Value::Array(files));
                        out.insert("template".into(), o["template"].clone());
                        out.insert("issues".into(), o["issues"].clone());
                        Value::Object(out)
                    })
                    .collect(),
            )),
            "project" => Ok(overview(ctx, &project_or_404(ctx, req.param("id"))?)),
            // un valore alla volta, solo su richiesta
            "value" => {
                let p = project_or_404(ctx, req.param("id"))?;
                let f = read(&p, req.param("file"))?;
                let want = req.query("key");
                let entry = dotenv::parse(&f.text)
                    .entries
                    .into_iter()
                    .rfind(|e| Some(e.key.as_str()) == want);
                let Some(entry) = entry else {
                    return Err(Error::new(
                        404,
                        "key_missing",
                        json!({ "key": want.unwrap_or("") }),
                    ));
                };
                Ok(json!({ "key": entry.key, "value": entry.value, "version": f.version }))
            }
            // { version, changes: [{ op: 'set'|'rename'|'delete', key, value?, to? }] }
            "update" => {
                let p = project_or_404(ctx, req.param("id"))?;
                let changes = req.body["changes"].as_array().cloned().unwrap_or_default();
                write(&p, req.param("file"), req.body.get("version"), &changes)?;
                Ok(overview(ctx, &p))
            }
            // aggiunge in fondo le chiavi del modello che mancano, con i valori del modello
            "addMissing" => {
                let p = project_or_404(ctx, req.param("id"))?;
                let Some(template) = template_of(&env_files(&p)) else {
                    return Err(Error::new(400, "no_template", json!({})));
                };
                if req.param("file") == template {
                    return Err(Error::new(400, "is_template", json!({})));
                }
                let tpl = dotenv::parse(&read(&p, template)?.text).entries;
                let have: Vec<String> = dotenv::parse(&read(&p, req.param("file"))?.text)
                    .entries
                    .into_iter()
                    .map(|e| e.key)
                    .collect();
                // una voce per chiave (l'ultima vince), nell'ordine della prima comparsa
                let mut last: Vec<(String, String)> = Vec::new();
                for e in tpl {
                    match last.iter_mut().find(|(k, _)| *k == e.key) {
                        Some(x) => x.1 = e.value,
                        None => last.push((e.key, e.value)),
                    }
                }
                let changes: Vec<Value> = last
                    .into_iter()
                    .filter(|(k, _)| !have.contains(k))
                    .map(|(k, v)| json!({ "op": "set", "key": k, "value": v }))
                    .collect();
                if !changes.is_empty() {
                    write(&p, req.param("file"), req.body.get("version"), &changes)?;
                }
                let mut out = Map::new();
                out.insert(
                    "added".into(),
                    Value::Array(changes.iter().map(|c| c["key"].clone()).collect()),
                );
                if let Value::Object(o) = overview(ctx, &p) {
                    out.extend(o);
                }
                Ok(Value::Object(out))
            }
            // nuovo file { name } copiato dal modello (o vuoto se non c'è); mai sovrascritto
            "create" => {
                let p = project_or_404(ctx, req.param("id"))?;
                let file = file_of(&p, req.body.get("name"))?;
                let content = match template_of(&env_files(&p)) {
                    Some(t) => read(&p, t)?.text,
                    None => String::new(),
                };
                create_new(&file, &content).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        Error::new(409, "file_exists", json!({ "name": req.body["name"] }))
                    } else {
                        Error::from(e)
                    }
                })?;
                Ok(overview(ctx, &p))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }

    // chiavi e differenze, mai i valori
    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        let ctx = &*self.ctx;
        if handler != "check" {
            return Err(Error::internal(format!("strumento sconosciuto: {handler}")));
        }
        let list = if js::truthy(args.get("project")) {
            vec![project_or_404(ctx, &js::string(args.get("project")))?]
        } else {
            ctx.projects(&[])
        };
        let projects: Vec<Value> = list
            .iter()
            .map(|p| {
                let mut out = Map::new();
                out.insert("id".into(), json!(p.id));
                out.insert("label".into(), json!(p.label));
                if let Value::Object(o) = overview(ctx, p) {
                    out.extend(o);
                }
                Value::Object(out)
            })
            .collect();
        Ok(json!({ "projects": projects }))
    }
}

fn project_or_404(ctx: &dyn Ctx, id: &str) -> Result<Project> {
    ctx.project(id)
        .ok_or_else(|| Error::new(404, "project_not_found", json!({ "id": id })))
}

// ordine di localeCompare per questi nomi: _ - . poi cifre e lettere, maiuscole e minuscole
// insieme (a parità, le minuscole prima)
fn collate(a: &str, b: &str) -> Ordering {
    let rank = |c: char| -> (u32, u32) {
        match c {
            '_' => (0, 0),
            '-' => (1, 0),
            '.' => (2, 0),
            '0'..='9' => (10 + c as u32 - '0' as u32, 0),
            'a'..='z' => (100 + c as u32 - 'a' as u32, 0),
            'A'..='Z' => (100 + c as u32 - 'A' as u32, 1),
            _ => (1000 + c as u32, 0),
        }
    };
    let (ra, rb): (Vec<_>, Vec<_>) = (a.chars().map(rank).collect(), b.chars().map(rank).collect());
    let primary = |r: &[(u32, u32)]| r.iter().map(|x| x.0).collect::<Vec<_>>();
    primary(&ra)
        .cmp(&primary(&rb))
        .then_with(|| ra.iter().map(|x| x.1).cmp(rb.iter().map(|x| x.1)))
}

// nomi dei file .env* nella cartella del progetto (solo file, niente sottocartelle)
fn env_files(p: &Project) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(&p.path) else {
        return vec![];
    };
    let mut names: Vec<String> = dir
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| FILE_RE.is_match(n))
        .collect();
    names.sort_by(|a, b| match (a == ".env", b == ".env") {
        (true, _) => Ordering::Less,
        (_, true) => Ordering::Greater,
        _ => collate(a, b),
    });
    names
}

fn template_of(names: &[String]) -> Option<&'static str> {
    TEMPLATES.into_iter().find(|t| names.iter().any(|n| n == t))
}

fn file_of(p: &Project, name: Option<&Value>) -> Result<PathBuf> {
    let n = js::string_or_empty(name);
    if !FILE_RE.is_match(&n) {
        return Err(Error::new(
            400,
            "file_invalid",
            json!({ "name": js::string(name) }),
        ));
    }
    Ok(p.path.join(n))
}

struct Read {
    file: PathBuf,
    text: String,
    version: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

fn read(p: &Project, name: &str) -> Result<Read> {
    let file = file_of(p, Some(&json!(name)))?;
    let not_found = || Error::new(404, "file_not_found", json!({ "name": name }));
    let meta = std::fs::metadata(&file).map_err(|_| not_found())?;
    if !meta.is_file() {
        return Err(not_found());
    }
    if meta.len() > MAX_SIZE {
        return Err(Error::new(413, "file_too_large", json!({ "name": name })));
    }
    let text = String::from_utf8_lossy(&std::fs::read(&file)?).into_owned();
    let version = Sha1::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions());
    #[cfg(not(unix))]
    let mode = 0o644;
    Ok(Read {
        file,
        text,
        version,
        mode,
    })
}

// chiavi di ogni file (mai i valori) e differenze con il modello
fn overview(ctx: &dyn Ctx, p: &Project) -> Value {
    let names = env_files(p);
    let template = template_of(&names);
    let mut files: Vec<Map<String, Value>> = names
        .iter()
        .map(|name| {
            let mut f = Map::new();
            f.insert("name".into(), json!(name));
            match read(p, name) {
                Ok(r) => {
                    // l'ultima voce con una chiave vince, al posto della prima
                    let mut keys: Vec<(String, bool)> = Vec::new();
                    for e in dotenv::parse(&r.text).entries {
                        let empty = e.value.is_empty();
                        match keys.iter_mut().find(|(k, _)| *k == e.key) {
                            Some(x) => x.1 = empty,
                            None => keys.push((e.key, empty)),
                        }
                    }
                    f.insert("version".into(), json!(r.version));
                    f.insert(
                        "keys".into(),
                        Value::Array(
                            keys.iter()
                                .map(|(k, e)| json!({ "key": k, "empty": e }))
                                .collect(),
                        ),
                    );
                }
                Err(e) => {
                    f.insert("error".into(), json!(ctx.message(&e)));
                }
            }
            f
        })
        .collect();
    let key_list = |f: &Map<String, Value>| -> Option<Vec<String>> {
        f.get("keys").and_then(Value::as_array).map(|l| {
            l.iter()
                .filter_map(|k| k["key"].as_str().map(str::to_string))
                .collect()
        })
    };
    let tpl = files
        .iter()
        .find(|f| Some(f["name"].as_str().unwrap_or("")) == template);
    let tpl_keys: Option<Vec<String>> = tpl.map(|t| key_list(t).unwrap_or_default());
    if let Some(tpl_keys) = tpl_keys {
        for f in files.iter_mut() {
            let Some(own) = key_list(f) else { continue };
            if Some(f["name"].as_str().unwrap_or("")) == template {
                continue;
            }
            let missing: Vec<&String> = tpl_keys.iter().filter(|k| !own.contains(k)).collect();
            let extra: Vec<&String> = own.iter().filter(|k| !tpl_keys.contains(k)).collect();
            f.insert("missing".into(), json!(missing));
            f.insert("extra".into(), json!(extra));
        }
    }
    for f in files.iter_mut() {
        if let Some(keys) = f.get("keys").and_then(Value::as_array) {
            let empty: Vec<Value> = keys
                .iter()
                .filter(|k| k["empty"] == true)
                .map(|k| k["key"].clone())
                .collect();
            f.insert("empty".into(), Value::Array(empty));
        }
    }
    let issues: usize = files
        .iter()
        .map(|f| {
            f.get("missing")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        })
        .sum();
    json!({
        "project": p.id,
        "template": template,
        "files": files,
        "issues": issues,
    })
}

// modifica di un file con il controllo di versione (contenuto letto dall'editor)
fn write(p: &Project, name: &str, version: Option<&Value>, changes: &[Value]) -> Result<()> {
    let cur = read(p, name)?;
    if version.and_then(Value::as_str) != Some(cur.version.as_str()) {
        return Err(Error::new(409, "file_changed", json!({ "name": name })));
    }
    let text = dotenv::apply(&cur.text, changes)
        .map_err(|e| Error::new(400, e.key, Value::Object(e.params)))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut tmp = cur.file.clone().into_os_string();
    tmp.push(format!(".{}.{stamp}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let written = write_with_mode(&tmp, &text, cur.mode & 0o777)
        .and_then(|_| std::fs::rename(&tmp, &cur.file));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(unix)]
fn write_with_mode(path: &std::path::Path, text: &str, mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    f.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_with_mode(path: &std::path::Path, text: &str, _mode: u32) -> std::io::Result<()> {
    std::fs::write(path, text)
}

// come writeFileSync(file, content, { flag: 'wx', mode: 0o600 })
fn create_new(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordine_dei_file_come_locale_compare() {
        let mut v = vec![
            ".env.Prod".to_string(),
            ".env.local".into(),
            ".env".into(),
            ".env.example".into(),
            ".env.dev".into(),
            ".env.2".into(),
            ".env.a.b".into(),
            ".env.a-b".into(),
            ".env.A".into(),
            ".env.a_b".into(),
            ".env.a".into(),
        ];
        v.sort_by(|a, b| match (a == ".env", b == ".env") {
            (true, _) => Ordering::Less,
            (_, true) => Ordering::Greater,
            _ => collate(a, b),
        });
        assert_eq!(
            v,
            [
                ".env",
                ".env.2",
                ".env.a",
                ".env.A",
                ".env.a_b",
                ".env.a-b",
                ".env.a.b",
                ".env.dev",
                ".env.example",
                ".env.local",
                ".env.Prod"
            ]
        );
        assert_eq!(collate(".env.a", ".env.A"), Ordering::Less);
    }
}
