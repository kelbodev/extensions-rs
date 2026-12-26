//! lsp-php (Kelbo 3): il language server PHP dell'Editor (provider `language-server`), servito
//! da questo eseguibile. Riscrittura in Rust di `server.js` (1.0.0): stesse risposte.
//! Intelephense, dipendenza npm dell'estensione, sul progetto. Per CodeIgniter 3 e 4 scrive a ogni
//! avvio uno stub con quello che il framework crea a runtime (vedi `codeigniter.rs`), nella
//! cartella dati dell'estensione, e lo passa al server come includePaths: il progetto non viene
//! toccato.

#![allow(clippy::result_large_err)]

mod codeigniter;

use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use kelbo_lsp_support as lsp;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const EXTENSIONS: [&str; 3] = [".php", ".phtml", ".inc"];

// cartelle da non indicizzare: quelle predefinite di Intelephense, più cache e log di CodeIgniter
// (i log di CodeIgniter 3 sono file .php)
const EXCLUDE: [&str; 13] = [
    "**/.git/**",
    "**/.svn/**",
    "**/.hg/**",
    "**/CVS/**",
    "**/.DS_Store/**",
    "**/node_modules/**",
    "**/bower_components/**",
    "**/vendor/**/{Tests,tests}/**",
    "**/.history/**",
    "**/vendor/**/vendor/**",
    "**/writable/**",
    "**/application/cache/**",
    "**/application/logs/**",
];

fn intelephense_cli(ext_dir: &Path) -> Option<PathBuf> {
    let pkg_file = lsp::resolve_package(ext_dir, "intelephense")?;
    let pkg = lsp::read_json(&pkg_file).filter(|p| !p.is_null())?;
    let bin = lsp::package_bin(&pkg, "intelephense")
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "lib/intelephense.js".into());
    let file = lsp::join(&lsp::dirname(&pkg_file), &bin);
    file.exists().then_some(file)
}

// versione di PHP dal composer.json del progetto (require.php: "^7.4", ">=8.1"…), per non segnalare
// come errori le differenze tra versioni
fn php_version(dir: &Path) -> Option<String> {
    let composer = lsp::read_json(&dir.join("composer.json"))?;
    let req = composer.get("require")?.get("php")?.as_str()?;
    let re = regex::Regex::new(r"([0-9]+)\.([0-9]+)").expect("regex");
    let m = re.captures(req)?;
    Some(format!("{}.{}.0", &m[1], &m[2]))
}

struct LspPhp {
    ctx: Arc<dyn Ctx>,
}

impl LspPhp {
    fn start(&self, a: &[Value]) -> Value {
        let ctx = &*self.ctx;
        let (root, file) = lsp::root_file(Some(a));
        let root = root.unwrap_or_default();
        let Some(cli) = intelephense_cli(&ctx.dir()) else {
            return lsp::unavailable(ctx, "no_intelephense", json!({}));
        };
        let data = ctx.data_dir();
        let id: String = Sha1::digest(root.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()[..16]
            .to_string();
        let mut environment = kelbo_ext::Map::new();

        let root_path = PathBuf::from(&root);
        let ci = codeigniter::detect(&root_path, file.as_deref().map(Path::new));
        if let Some(ci) = &ci {
            let dir = data.join("stubs").join(&id);
            let written = (|| -> std::io::Result<()> {
                std::fs::create_dir_all(&dir)?;
                let tmp = dir.join(format!(".codeigniter.{}.tmp", std::process::id()));
                std::fs::write(&tmp, codeigniter::stub(ci))?;
                std::fs::rename(&tmp, dir.join("codeigniter.php"))
            })();
            match written {
                Ok(()) => {
                    environment.insert("includePaths".into(), json!([lsp::s(&dir)]));
                }
                Err(e) => eprintln!("[lsp-php] stub CodeIgniter non scritto: {e}"),
            }
        }
        let version = ci
            .as_ref()
            .and_then(|c| php_version(&c.base))
            .or_else(|| php_version(&root_path));
        if let Some(v) = version {
            environment.insert("phpVersion".into(), json!(v));
        }

        let Some(node) = lsp::node() else {
            return lsp::unavailable(ctx, "no_node", json!({}));
        };
        json!({
            "command": lsp::s(&node),
            "args": [lsp::s(&cli), "--stdio"],
            "initializationOptions": {
                "storagePath": lsp::s(&data.join("cache")),
                "globalStoragePath": lsp::s(&data.join("global")),
            },
            "settings": {
                "intelephense": {
                    "environment": environment,
                    "files": { "exclude": EXCLUDE, "maxSize": 1000000 },
                    "telemetry": { "enabled": false },
                },
            },
        })
    }
}

impl Extension for LspPhp {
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
        if handler != "php" {
            return Ok(json!({ "missing": true }));
        }
        Ok(lsp::invoke(
            request,
            &["languageId", "start"],
            |path, args| match (path, args) {
                ("extensions", None) => Some(Ok(json!(EXTENSIONS))),
                ("languageId", Some(_)) => Some(Ok(json!("php"))),
                ("start", Some(a)) => Some(Ok(self.start(a))),
                _ => None,
            },
        ))
    }
}

fn main() {
    kelbo_ext_process::run(|ctx: Arc<dyn Ctx>| Box::new(LspPhp { ctx }))
}
