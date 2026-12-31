//! Il file system del backend: percorsi canonici, il navigatore interno (da `/` sui sistemi Unix,
//! WSL compreso; dalle lettere delle unità su Windows) e "Apri con l'app di sistema".
use crate::extract::kind_of;
use kelbo_ext::{Error, Result, json};
use serde_json::Value;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 5000;
/// Cartelle saltate quando si aggiunge una cartella intera
const SKIP_DIRS: [&str; 6] = [
    "node_modules",
    ".git",
    "vendor",
    "target",
    "dist",
    "__pycache__",
];

pub fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

/// Percorso canonico, senza il prefisso `\\?\` di Windows
pub fn canon(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(c)
}

/// Percorso assoluto scritto dalla pagina → canonico; errore se non è assoluto o non esiste
pub fn absolute(s: &str) -> Result<PathBuf> {
    if s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control) {
        return Err(err(400, "path_invalid", json!({ "path": s })));
    }
    let p = Path::new(s);
    if !p.is_absolute() {
        return Err(err(400, "path_invalid", json!({ "path": s })));
    }
    canon(p).map_err(|_| err(404, "path_not_found", json!({ "path": s })))
}

/// `rel` del percorso dentro `root` (con `/`), se ci sta
pub fn relative(root: &Path, p: &Path) -> Option<String> {
    let root = canon(root).ok()?;
    let rel = p.strip_prefix(&root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Il percorso relativo di un collegamento di progetto, ricostruito sotto la cartella attuale
/// del progetto; niente componenti che escono (`..`) né assoluti
pub fn under(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for c in rel.split('/') {
        if c.is_empty() || c == "." || c == ".." || c.contains('\\') || c.contains(':') {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

fn hidden(name: &str, _p: &Path) -> bool {
    name.starts_with('.')
}

fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Le radici: `/` sui sistemi Unix, le unità presenti su Windows
pub fn roots() -> Vec<Value> {
    #[cfg(windows)]
    {
        (b'A'..=b'Z')
            .map(|l| format!("{}:\\", l as char))
            .filter(|d| Path::new(d).exists())
            .map(|d| json!({ "name": d, "path": d }))
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![json!({ "name": "/", "path": "/" })]
    }
}

/// Contenuto di una cartella: sottocartelle e file dei tipi supportati, cartelle prima
pub fn list(dir: &Path, show_hidden: bool) -> Result<Value> {
    let rd = std::fs::read_dir(dir).map_err(|_| {
        err(
            403,
            "dir_unreadable",
            json!({ "path": dir.to_string_lossy() }),
        )
    })?;
    let mut entries = vec![];
    let mut truncated = false;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        if !show_hidden && hidden(&name, &path) {
            continue;
        }
        // i collegamenti simbolici seguiti: conta dove portano
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let kind = if is_dir { None } else { kind_of(&name) };
        if !is_dir && kind.is_none() {
            continue;
        }
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        entries.push(json!({
            "name": name,
            "path": path.to_string_lossy(),
            "dir": is_dir,
            "kind": kind,
            "size": if is_dir { Value::Null } else { json!(meta.len()) },
            "mtime": mtime_ms(&meta),
        }));
    }
    entries.sort_by(|a, b| {
        b["dir"].as_bool().cmp(&a["dir"].as_bool()).then_with(|| {
            let (x, y) = (
                a["name"].as_str().unwrap_or(""),
                b["name"].as_str().unwrap_or(""),
            );
            x.to_lowercase().cmp(&y.to_lowercase()).then(x.cmp(y))
        })
    });
    Ok(json!({
        "path": dir.to_string_lossy(),
        "parent": dir.parent().map(|p| p.to_string_lossy().into_owned()),
        "entries": entries,
        "truncated": truncated,
    }))
}

/// File dei tipi supportati sotto `dir` (ricorsivo, al massimo `max`): (cartelle relative, file)
pub fn walk(dir: &Path, show_hidden: bool, max: usize) -> (Vec<(Vec<String>, PathBuf)>, bool) {
    let mut out = vec![];
    let mut stack = vec![(dir.to_path_buf(), Vec::<String>::new(), 0usize)];
    let mut over = false;
    while let Some((d, rel, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut items: Vec<_> = rd.flatten().collect();
        items.sort_by_key(|e| e.file_name());
        for e in items.into_iter().rev() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            if !show_hidden && hidden(&name, &path) {
                continue;
            }
            // niente collegamenti simbolici a cartelle: potrebbero girare in tondo
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 30 && !SKIP_DIRS.contains(&name.as_str()) {
                    let mut r = rel.clone();
                    r.push(name);
                    stack.push((path, r, depth + 1));
                }
            } else if kind_of(&name).is_some()
                && std::fs::metadata(&path).is_ok_and(|m| m.is_file())
            {
                if out.len() >= max {
                    over = true;
                    return (out, over);
                }
                out.push((rel.clone(), path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    (out, over)
}

pub fn home() -> Option<String> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|h| h.to_string_lossy().into_owned())
        .filter(|h| !h.is_empty())
}

/// Dentro WSL (Linux con l'interoperabilità di Windows)
pub fn is_wsl() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .is_ok_and(|s| s.to_lowercase().contains("microsoft")))
}

/// Apre il file con l'app predefinita del sistema. Da WSL con `explorer.exe` e il percorso
/// Windows (`wslpath -w`); sotto `kelbo service` (systemd) manca `WSL_INTEROP`, che si cerca in
/// `/run/WSL`. Restituisce il percorso Windows quando c'è, da mostrare se l'apertura non riesce.
pub fn open_with_system(p: &Path) -> Result<Value> {
    use std::process::{Command, Stdio};
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    };
    if is_wsl() {
        let interop = std::env::var_os("WSL_INTEROP").or_else(|| {
            std::fs::read_dir("/run/WSL").ok()?.flatten().find_map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .ends_with("_interop")
                    .then(|| e.path().into_os_string())
            })
        });
        let win = Command::new("wslpath")
            .arg("-w")
            .arg(p)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(win) = win else {
            return Err(err(
                500,
                "open_failed",
                json!({ "path": p.to_string_lossy() }),
            ));
        };
        let mut ok = false;
        for exe in ["/mnt/c/Windows/explorer.exe", "explorer.exe"] {
            let mut c = Command::new(exe);
            c.arg(&win);
            if let Some(i) = &interop {
                c.env("WSL_INTEROP", i);
            }
            quiet(&mut c);
            // explorer.exe esce con 1 anche quando apre il file: conta che sia partito
            if c.spawn().is_ok() {
                ok = true;
                break;
            }
        }
        if !ok {
            return Err(err(500, "open_failed_wsl", json!({ "path": win })));
        }
        return Ok(json!({ "opened": true, "windowsPath": win }));
    }
    let mut c = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        Command::new("explorer")
    } else {
        Command::new("xdg-open")
    };
    c.arg(p);
    quiet(&mut c);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.spawn()
        .map_err(|_| err(500, "open_failed", json!({ "path": p.to_string_lossy() })))?;
    Ok(json!({ "opened": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percorsi() {
        let root = std::env::temp_dir().join(format!("kelbo-docs-fs-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::write(root.join("a/b/Spec.md"), "x").unwrap();
        std::fs::write(root.join("a/nota.txt"), "x").unwrap();
        std::fs::write(root.join("a/codice.rs"), "x").unwrap();
        std::fs::write(root.join(".segreto.md"), "x").unwrap();
        std::fs::write(root.join("node_modules/x/README.md"), "x").unwrap();
        let c = canon(&root).unwrap();
        let spec = canon(&root.join("a/b/Spec.md")).unwrap();
        assert_eq!(relative(&root, &spec).as_deref(), Some("a/b/Spec.md"));
        assert_eq!(under(&c, "a/b/Spec.md").unwrap(), spec);
        assert!(under(&c, "../x").is_none());
        assert!(under(&c, "/etc/passwd").is_none());
        assert!(absolute("relativo/x").is_err());
        let l = list(&c.join("a"), false).unwrap();
        let names: Vec<&str> = l["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["b", "nota.txt"]);
        assert_eq!(
            list(&c, false).unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        ); // a, node_modules
        assert_eq!(
            list(&c, true).unwrap()["entries"].as_array().unwrap().len(),
            3
        );
        let (files, over) = walk(&c, false, 100);
        assert!(!over);
        let rels: Vec<(Vec<String>, String)> = files
            .iter()
            .map(|(r, p)| {
                (
                    r.clone(),
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            rels,
            [
                (vec!["a".to_string()], "nota.txt".to_string()),
                (vec!["a".into(), "b".into()], "Spec.md".into())
            ]
        );
        assert!(walk(&c, false, 1).1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
