//! lsp-angular (Kelbo 3): il language service di Angular per l'Editor (provider
//! `language-server`), servito da questo eseguibile. Riscrittura in Rust di `server.js` (1.0.0):
//! stesse risposte. È @angular/language-server, lo stesso dell'estensione di VS Code: lavora sui
//! template (.html dei componenti e template inline nei .ts) accanto al server TypeScript, che
//! resta quello dei .ts. Usa il @angular/language-service e il TypeScript del progetto quando ci
//! sono, altrimenti quelli installati con l'estensione; vale solo per i progetti Angular
//! (angular.json o @angular/core).

#![allow(clippy::result_large_err)]

use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use kelbo_lsp_support as lsp;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const EXTENSIONS: [&str; 2] = [".html", ".ts"];

fn language_id(file: &str) -> &'static str {
    let name = Path::new(file)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rfind('.') {
        Some(i) if i > 0 => match name[i..].to_lowercase().as_str() {
            ".ts" => "typescript",
            _ => "html",
        },
        _ => "html",
    }
}

/// `String(v).split('.').map(n => parseInt(n, 10) || 0)`
fn version(v: &str) -> Vec<i64> {
    v.split('.')
        .map(|n| {
            let t = n.trim_start();
            let (sign, d) = match t.strip_prefix('-') {
                Some(r) => (-1, r),
                None => (1, t.strip_prefix('+').unwrap_or(t)),
            };
            let digits: String = d.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<i64>().map_or(0, |x| sign * x)
        })
        .collect()
}

fn part(v: &[i64], i: usize) -> Option<i64> {
    v.get(i).copied()
}

// Node richiesto da @angular/language-server
fn node_ok(v: &[i64]) -> bool {
    let (maj, min) = (part(v, 0), part(v, 1));
    (maj == Some(22) && min.is_some_and(|m| m >= 22))
        || (maj == Some(24) && min.is_some_and(|m| m >= 15))
        || maj.is_some_and(|m| m >= 26)
}

fn at_least(v: &str, maj: i64, min: i64) -> bool {
    let p = version(v);
    let (a, b) = (part(&p, 0), part(&p, 1));
    // undefined > maj è falso, undefined >= min è falso: come in JavaScript
    a.is_some_and(|a| a > maj) || (a == Some(maj) && b.is_some_and(|b| b >= min))
}

/// Le cartelle dal file in su fino alla radice del progetto (o a quella del disco)
fn up_from(file: &Path, root: Option<&Path>) -> Vec<PathBuf> {
    let stop = root.map(absolute);
    let mut out = vec![];
    let mut dir = lsp::dirname(&absolute(file));
    loop {
        out.push(dir.clone());
        let up = lsp::dirname(&dir);
        if Some(&dir) == stop.as_ref() || up == dir {
            return out;
        }
        dir = up;
    }
}

/// `path.resolve`: assoluto e senza `.` e `..`
fn absolute(p: &Path) -> PathBuf {
    let base = if p.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    let mut out = PathBuf::new();
    for c in base.join(p).components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

// progetto Angular: angular.json, o @angular/core installato (workspace Nx, librerie)
fn is_angular(file: &Path, root: Option<&Path>) -> bool {
    up_from(file, root).iter().any(|dir| {
        dir.join("angular.json").exists()
            || dir
                .join("node_modules")
                .join("@angular")
                .join("core")
                .join("package.json")
                .exists()
    })
}

/// I `node_modules` più vicini che contengono un pacchetto, con la sua versione
fn find_package(file: &Path, root: Option<&Path>, name: &str) -> Option<(PathBuf, String)> {
    for dir in up_from(file, root) {
        let modules = dir.join("node_modules");
        let mut f = modules.clone();
        for p in name.split('/') {
            f.push(p);
        }
        if let Some(pkg) = lsp::read_json(&f.join("package.json")).filter(js_truthy) {
            let version = pkg
                .get("version")
                .filter(|v| js_truthy(v))
                .map_or_else(String::new, |v| kelbo_ext::js::string(Some(v)));
            return Some((modules, version));
        }
    }
    None
}

fn js_truthy(v: &Value) -> bool {
    kelbo_ext::js::truthy(Some(v))
}

/// Dove npm ha messo le dipendenze dell'estensione: il cli di @angular/language-server, i
/// `node_modules` del suo @angular/language-service (se c'è) e del suo typescript
struct Bundled {
    bin: PathBuf,
    ng_modules: Option<PathBuf>,
    ts_modules: PathBuf,
}

fn bundled(ext_dir: &Path) -> std::result::Result<Bundled, Value> {
    const SERVER: &str = "@angular/language-server";
    let pkg_file = lsp::resolve_package(ext_dir, SERVER)
        .ok_or_else(|| lsp::module_not_found(&format!("{SERVER}/package.json")))?;
    let pkg = lsp::read_json(&pkg_file).unwrap_or(Value::Null);
    let dir = lsp::dirname(&pkg_file);
    let bin = lsp::package_bin(&pkg, "ngserver")
        .ok_or_else(|| lsp::thrown("@angular/language-server: bin mancante", None))?;
    // pacchetto/package.json → node_modules (due livelli con lo scope)
    let ng_modules = lsp::resolve_package(&dir, "@angular/language-service")
        .map(|f| lsp::dirname(&lsp::dirname(&lsp::dirname(&f))));
    let ts_modules = lsp::resolve_package(&dir, "typescript")
        .map(|f| lsp::dirname(&lsp::dirname(&f)))
        .ok_or_else(|| lsp::module_not_found("typescript/package.json"))?;
    Ok(Bundled {
        bin: lsp::join(&dir, &bin),
        ng_modules,
        ts_modules,
    })
}

/// Gli argomenti di ngserver, o il motivo per cui non parte (nome dell'errore e parametri)
fn args(
    ext_dir: &Path,
    root: Option<&Path>,
    file: &Path,
) -> std::result::Result<std::result::Result<Vec<String>, (&'static str, Value)>, Value> {
    let Some((_, core)) = find_package(file, root, "@angular/core") else {
        return Ok(Err(("no_angular", json!({}))));
    };
    if !at_least(&core, 14, 0) {
        return Ok(Err(("old_angular", json!({ "version": core }))));
    }
    let own = bundled(ext_dir)?;
    // prima quelli del progetto (gli stessi errori di ng build), poi quelli dell'estensione
    let ng = find_package(file, root, "@angular/language-service");
    let ts = find_package(file, root, "typescript");
    let ng_probe: Vec<String> = [ng.map(|x| x.0), own.ng_modules]
        .into_iter()
        .flatten()
        .map(|p| lsp::s(&p))
        .collect();
    let ts_probe: Vec<String> = [ts.map(|x| x.0), Some(own.ts_modules)]
        .into_iter()
        .flatten()
        .map(|p| lsp::s(&p))
        .collect();
    let mut list = vec![
        lsp::s(&own.bin),
        "--stdio".into(),
        "--tsProbeLocations".into(),
        ts_probe.join(","),
        "--ngProbeLocations".into(),
        ng_probe.join(","),
        "--angularCoreVersion".into(),
        core.clone(),
    ];
    if !at_least(&core, 17, 0) {
        list.push("--disableBlockSyntax".into());
    }
    if !at_least(&core, 18, 1) {
        list.push("--disableLetSyntax".into());
    }
    Ok(Ok(list))
}

struct LspAngular {
    ctx: Arc<dyn Ctx>,
}

impl LspAngular {
    fn start(&self, a: &[Value]) -> std::result::Result<Value, Value> {
        let ctx = &*self.ctx;
        let (root, file) = lsp::root_file(Some(a));
        let Some(node) = lsp::node() else {
            return Ok(lsp::unavailable(ctx, "no_node", json!({})));
        };
        let node_version = lsp::node_version(&node).unwrap_or_default();
        if !node_ok(&version(&node_version)) {
            return Ok(lsp::unavailable(
                ctx,
                "old_node",
                json!({ "version": node_version }),
            ));
        }
        let root = root.map(PathBuf::from);
        let file = file
            .map(PathBuf::from)
            .unwrap_or_else(|| root.clone().unwrap_or_default().join("x"));
        match args(&ctx.dir(), root.as_deref(), &file)? {
            Err((name, params)) => Ok(lsp::unavailable(ctx, name, params)),
            Ok(list) => Ok(json!({ "command": lsp::s(&node), "args": list })),
        }
    }
}

impl Extension for LspAngular {
    fn handlers(&self) -> &'static [&'static str] {
        &[]
    }
    fn route(&self, handler: &str, _req: &Request) -> Result<Value> {
        Err(Error::internal(format!("gestore sconosciuto: {handler}")))
    }
    fn serves_providers(&self) -> bool {
        true
    }
    fn served_invoke(&self, handler: &str, request: &Value) -> Result<Value> {
        if handler != "angular" {
            return Ok(json!({ "missing": true }));
        }
        Ok(lsp::invoke(
            request,
            &["languageId", "applies", "start"],
            |path, args| match (path, args) {
                ("extensions", None) => Some(Ok(json!(EXTENSIONS))),
                ("languageId", Some(a)) => {
                    let file = a.first().and_then(Value::as_str).unwrap_or("");
                    Some(Ok(json!(language_id(file))))
                }
                ("applies", Some(a)) => {
                    let (root, file) = lsp::root_file(Some(a));
                    let Some(file) = file else {
                        return Some(Err(lsp::thrown(
                            "The \"paths[0]\" argument must be of type string. Received undefined",
                            Some("ERR_INVALID_ARG_TYPE"),
                        )));
                    };
                    let root = root.map(PathBuf::from);
                    Some(Ok(json!(is_angular(Path::new(&file), root.as_deref()))))
                }
                ("start", Some(a)) => Some(self.start(a)),
                _ => None,
            },
        ))
    }
}

fn main() {
    kelbo_ext_process::run(|ctx: Arc<dyn Ctx>| Box::new(LspAngular { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioni_come_in_javascript() {
        assert!(node_ok(&version("22.22.0")));
        assert!(!node_ok(&version("22.21.9")));
        assert!(node_ok(&version("24.15.1")));
        assert!(!node_ok(&version("23.9.0")));
        assert!(node_ok(&version("26.0.0")));
        assert!(at_least("18.1.0", 18, 1));
        assert!(!at_least("18.0.3", 18, 1));
        assert!(at_least("19.0.0-rc.1", 18, 1));
        assert!(!at_least("", 14, 0));
        assert_eq!(language_id("/a/b.component.TS"), "typescript");
        assert_eq!(language_id("/a/b.html"), "html");
    }

    #[test]
    fn progetto_angular_e_argomenti() {
        let t = std::env::temp_dir().join(format!("kelbo-lspng-{}", std::process::id()));
        let app = t.join("app");
        let core = app.join("node_modules").join("@angular").join("core");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(core.join("package.json"), r#"{"version":"17.3.0"}"#).unwrap();
        let file = app.join("src").join("a.component.html");
        assert!(is_angular(&file, Some(&app)));
        assert!(!is_angular(&t.join("x.html"), Some(&t)));
        let ext = t.join("ext");
        let srv = ext
            .join("node_modules")
            .join("@angular")
            .join("language-server");
        let ts = ext.join("node_modules").join("typescript");
        std::fs::create_dir_all(&srv).unwrap();
        std::fs::create_dir_all(&ts).unwrap();
        std::fs::write(
            srv.join("package.json"),
            r#"{"bin":{"ngserver":"./bin/ngserver"}}"#,
        )
        .unwrap();
        std::fs::write(ts.join("package.json"), r#"{"version":"5.4.0"}"#).unwrap();
        let list = args(&ext, Some(&app), &file).unwrap().unwrap();
        let modules = |p: &Path| lsp::s(&p.join("node_modules"));
        assert_eq!(
            list,
            vec![
                lsp::s(&srv.join("bin").join("ngserver")),
                "--stdio".into(),
                "--tsProbeLocations".into(),
                modules(&ext),
                "--ngProbeLocations".into(),
                String::new(),
                "--angularCoreVersion".into(),
                "17.3.0".into(),
                "--disableLetSyntax".into(),
            ]
        );
        std::fs::remove_dir_all(&t).unwrap();
    }
}
