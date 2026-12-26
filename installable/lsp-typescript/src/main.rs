//! lsp-typescript (Kelbo 3): il provider `language-server` TypeScript/JavaScript dell'Editor,
//! servito da questo eseguibile. Riscrittura in Rust di `server.js` (1.1.0): stesse risposte.
//! Usa il TypeScript del progetto, cercato dalla cartella del file in su:
//! - TypeScript 7 o successivo (nativo): il suo language server, `tsc --lsp --stdio`;
//! - fino a TypeScript 6: typescript-language-server (dipendenza npm di questa estensione) con il
//!   tsserver del progetto, così i tipi sono quelli della versione che il progetto compila.
//!
//! Senza TypeScript nel progetto il server non parte e l'editor dice perché.

#![allow(clippy::result_large_err)]

use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use kelbo_lsp_support as lsp;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const EXTENSIONS: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

fn language_id(file: &str) -> &'static str {
    match extname(file).to_lowercase().as_str() {
        ".ts" | ".mts" | ".cts" => "typescript",
        ".tsx" => "typescriptreact",
        ".js" | ".mjs" | ".cjs" => "javascript",
        ".jsx" => "javascriptreact",
        _ => "typescript",
    }
}

/// `path.extname`: dall'ultimo punto del nome (non iniziale), punto compreso
fn extname(file: &str) -> String {
    let name = file
        .rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or("");
    match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_string(),
        _ => String::new(),
    }
}

/// `node_modules/typescript` più vicino
#[derive(Debug, PartialEq)]
struct Typescript {
    dir: PathBuf,
    version: String,
    major: i64,
    bin: Option<PathBuf>,
}

/// `parseInt(v, 10) || 0`
fn major_of(v: &str) -> i64 {
    let t = v.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    let n: String = digits.chars().take_while(char::is_ascii_digit).collect();
    n.parse::<i64>().map_or(0, |x| sign * x)
}

fn find_typescript(start: &Path) -> Option<Typescript> {
    let mut dir = start.to_path_buf();
    loop {
        let pkg_file = dir
            .join("node_modules")
            .join("typescript")
            .join("package.json");
        if let Some(pkg) = lsp::read_json(&pkg_file).filter(|p| !p.is_null()) {
            let ts_dir = lsp::dirname(&pkg_file);
            // String(pkg.version || '')
            let version = pkg
                .get("version")
                .filter(|v| kelbo_ext::js::truthy(Some(v)))
                .map_or_else(String::new, |v| kelbo_ext::js::string(Some(v)));
            let bin = lsp::package_bin(&pkg, "tsc")
                .filter(|b| !b.is_empty())
                .map(|b| lsp::join(&ts_dir, &b));
            return Some(Typescript {
                major: major_of(&version),
                dir: ts_dir,
                version,
                bin,
            });
        }
        let up = lsp::dirname(&dir);
        if up == dir {
            return None;
        }
        dir = up;
    }
}

// nomi dei parametri accanto agli argomenti (inlay hints), con le chiavi dei due server: quelle di
// typescript-language-server (include…) e quelle di TypeScript 7 (come VS Code); niente nome quando
// l'argomento si chiama già come il parametro
fn settings() -> Value {
    let inlay = json!({
        "includeInlayParameterNameHints": "all",
        "includeInlayParameterNameHintsWhenArgumentMatchesName": false,
        "parameterNames": { "enabled": "all", "suppressWhenArgumentMatchesName": true },
    });
    json!({ "typescript": { "inlayHints": inlay.clone() }, "javascript": { "inlayHints": inlay } })
}

struct LspTypescript {
    ctx: Arc<dyn Ctx>,
}

impl LspTypescript {
    fn start(&self, args: Option<&[Value]>) -> std::result::Result<Value, Value> {
        let (root, file) = lsp::root_file(args);
        let root = root.unwrap_or_default();
        let file = file.map_or_else(|| Path::new(&root).join("x"), PathBuf::from);
        let ctx = &*self.ctx;
        let Some(ts) = find_typescript(&lsp::dirname(&file)) else {
            return Ok(lsp::unavailable(ctx, "no_typescript", json!({})));
        };
        // il Node.js con cui node-host girava (process.execPath): qui va cercato
        let node = || lsp::node().ok_or_else(|| lsp::unavailable(ctx, "no_node", json!({})));
        if ts.major >= 7 {
            let Some(bin) = ts.bin.filter(|b| b.exists()) else {
                return Ok(lsp::unavailable(
                    ctx,
                    "no_tsc",
                    json!({ "version": ts.version }),
                ));
            };
            let node = match node() {
                Ok(n) => n,
                Err(u) => return Ok(u),
            };
            return Ok(json!({
                "command": lsp::s(&node),
                "args": [lsp::s(&bin), "--lsp", "--stdio"],
                "settings": settings(),
            }));
        }
        let tsserver = ts.dir.join("lib").join("tsserver.js");
        if !tsserver.exists() {
            return Ok(lsp::unavailable(
                ctx,
                "no_tsserver",
                json!({ "version": ts.version }),
            ));
        }
        let cli = language_server_cli(&ctx.dir())?;
        let node = match node() {
            Ok(n) => n,
            Err(u) => return Ok(u),
        };
        Ok(json!({
            "command": lsp::s(&node),
            "args": [lsp::s(&cli), "--stdio"],
            "settings": settings(),
            "initializationOptions": {
                "tsserver": { "path": lsp::s(&tsserver) },
                "preferences": {
                    "includeCompletionsForModuleExports": true,
                    "includeCompletionsForImportStatements": true,
                    "includeCompletionsWithInsertText": true,
                    "importModuleSpecifierPreference": "shortest",
                    "quotePreference": "auto",
                },
            },
        }))
    }
}

// cli di typescript-language-server installato con l'estensione
fn language_server_cli(ext_dir: &Path) -> std::result::Result<PathBuf, Value> {
    const NAME: &str = "typescript-language-server";
    let pkg_file = lsp::resolve_package(ext_dir, NAME)
        .ok_or_else(|| lsp::module_not_found(&format!("{NAME}/package.json")))?;
    let pkg = lsp::read_json(&pkg_file)
        .ok_or_else(|| lsp::thrown(&format!("{}: JSON non valido", pkg_file.display()), None))?;
    let bin = lsp::package_bin(&pkg, NAME)
        .ok_or_else(|| lsp::thrown("typescript-language-server: bin mancante", None))?;
    Ok(lsp::join(&lsp::dirname(&pkg_file), &bin))
}

impl Extension for LspTypescript {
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
        if handler != "typescript" {
            return Ok(json!({ "missing": true }));
        }
        Ok(lsp::invoke(
            request,
            &["languageId", "start"],
            |path, args| match (path, args) {
                ("extensions", None) => Some(Ok(json!(EXTENSIONS))),
                ("languageId", Some(a)) => {
                    let file = a.first().and_then(Value::as_str).unwrap_or("");
                    Some(Ok(json!(language_id(file))))
                }
                ("start", Some(a)) => Some(self.start(Some(a))),
                _ => None,
            },
        ))
    }
}

fn main() {
    kelbo_ext_process::run(|ctx: Arc<dyn Ctx>| Box::new(LspTypescript { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linguaggi_ed_estensioni() {
        assert_eq!(language_id("/p/a.TSX"), "typescriptreact");
        assert_eq!(language_id("/p/a.mjs"), "javascript");
        assert_eq!(language_id("/p/README"), "typescript");
        assert_eq!(extname("/p/.eslintrc"), "");
        assert_eq!(major_of("5.4.2"), 5);
        assert_eq!(major_of("7.0.0-dev"), 7);
        assert_eq!(major_of(""), 0);
    }

    #[test]
    fn typescript_del_progetto() {
        let t = std::env::temp_dir().join(format!("kelbo-lspts-{}", std::process::id()));
        let ts = t.join("node_modules").join("typescript");
        std::fs::create_dir_all(&ts).unwrap();
        std::fs::create_dir_all(t.join("src").join("deep")).unwrap();
        std::fs::write(
            ts.join("package.json"),
            r#"{"version":"5.9.3","bin":{"tsc":"./bin/tsc"}}"#,
        )
        .unwrap();
        let found = find_typescript(&t.join("src").join("deep")).unwrap();
        assert_eq!(found.major, 5);
        assert_eq!(found.version, "5.9.3");
        assert_eq!(found.dir, ts);
        assert_eq!(found.bin, Some(ts.join("bin").join("tsc")));
        std::fs::remove_dir_all(&t).unwrap();
    }
}
