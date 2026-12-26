//! Quello che hanno in comune i provider `language-server` di Kelbo 3 (lsp-typescript,
//! lsp-angular, lsp-php), eseguibili che sostituiscono i `server.js` di node-host:
//! - il Node.js con cui avviare i language server (quello che per node-host era
//!   `process.execPath`): `KELBO_NODE`, altrimenti `node` del PATH, come fa il core;
//! - i pacchetti npm installati con l'estensione, cercati come `require.resolve` dalla cartella
//!   dell'estensione in su;
//! - le richieste di `provider.invoke` (`{ path, args? }`) e le risposte nella forma di
//!   node-host: `{ ok }`, `{ error }`, `{ missing: true }`, un `ctx.error(…)` restituito come
//!   valore con il messaggio in `$error`.

use kelbo_ext::{Ctx, Error, Map, Value, json};
use std::path::{Path, PathBuf};

/// Un metodo del provider: `Some(risultato)`, oppure `None` se il provider non ce l'ha
pub type Answer = Option<std::result::Result<Value, Value>>;

/// `provider.invoke` di node-host: `request` è `{ path, args? }`; `answer(path, args)` dà il
/// valore (o l'errore) dei metodi in `methods` e delle proprietà. Come node-host: chiamare quello
/// che non è un metodo è `{ missing: true }`, leggere un metodo `{ ok: { $function: true } }`,
/// leggere una proprietà che non c'è `{ ok: null }`.
pub fn invoke(
    request: &Value,
    methods: &[&str],
    answer: impl FnOnce(&str, Option<&[Value]>) -> Answer,
) -> Value {
    let path = request.get("path").and_then(Value::as_str).unwrap_or("");
    let args = request
        .get("args")
        .and_then(Value::as_array)
        .map(Vec::as_slice);
    let method = methods.contains(&path);
    match args {
        Some(_) if !method => return json!({ "missing": true }),
        None if method => return json!({ "ok": { "$function": true } }),
        // a.b: dentro una proprietà (nessun provider ne ha di oggetto)
        _ if path.contains('.') => return json!({ "missing": true }),
        _ => {}
    }
    match answer(path, args) {
        None if args.is_none() => json!({ "ok": null }),
        None => json!({ "missing": true }),
        Some(Ok(v)) => json!({ "ok": v }),
        Some(Err(e)) => json!({ "error": e }),
    }
}

/// `path.join(base, rel)`: unito e senza `.` e `..` (un `..` di troppo resta alla radice)
pub fn join(base: &Path, rel: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(rel).components() {
        match c {
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `ctx.error(404, name, params)` restituito come valore (`{ unavailable: ctx.error(…) }`): come
/// node-host lo passa al core, con il messaggio della lingua sorgente in `$error`
pub fn error_value(ctx: &dyn Ctx, status: u16, name: &str, params: Value) -> Value {
    let message = ctx.message(&Error::new(status, name, params.clone()));
    json!({
        "$error": message,
        "status": status,
        "code": format!("{}.{name}", ctx.code()),
        "params": if params.is_object() { params } else { json!({}) },
        "extra": {},
    })
}

/// `{ unavailable: ctx.error(404, name, params) }`
pub fn unavailable(ctx: &dyn Ctx, name: &str, params: Value) -> Value {
    json!({ "unavailable": error_value(ctx, 404, name, params) })
}

/// Un errore lanciato dal provider senza codice di Kelbo (come `require.resolve` che non trova il
/// pacchetto): `{ db: { message, code } }`, la forma di node-host per gli errori qualsiasi
pub fn thrown(message: &str, code: Option<&str>) -> Value {
    json!({ "db": { "message": message, "code": code } })
}

/// `Cannot find module '<name>'` di `require.resolve`
pub fn module_not_found(name: &str) -> Value {
    thrown(
        &format!("Cannot find module '{name}'"),
        Some("MODULE_NOT_FOUND"),
    )
}

/// `path.dirname`: la cartella sopra, o la stessa alla radice
pub fn dirname(p: &Path) -> PathBuf {
    p.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map_or_else(|| p.to_path_buf(), Path::to_path_buf)
}

/// Un file JSON, se si legge e si analizza
pub fn read_json(file: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// `require.resolve('<name>/package.json', { paths: [from] })`: il `package.json` del pacchetto
/// nei `node_modules` di `from` (con i link risolti) o delle cartelle sopra
pub fn resolve_package(from: &Path, name: &str) -> Option<PathBuf> {
    if !valid_package_name(name) {
        return None;
    }
    // la cartella vera, come Node per i moduli (un'estensione installata con un link)
    let mut dir = from.canonicalize().unwrap_or_else(|_| from.to_path_buf());
    loop {
        // `node_modules/node_modules` non viene mai cercato, come in Node
        if dir.file_name().is_none_or(|n| n != "node_modules") {
            let mut f = dir.join("node_modules");
            for part in name.split('/') {
                f.push(part);
            }
            f.push("package.json");
            if f.is_file() {
                return Some(f);
            }
        }
        let up = dirname(&dir);
        if up == dir {
            return None;
        }
        dir = up;
    }
}

// nome di pacchetto npm (con o senza scope): niente percorsi
fn valid_package_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    let ok = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    };
    match parts.as_slice() {
        [one] => ok(one),
        [scope, n] => scope.len() > 1 && scope.starts_with('@') && ok(&scope[1..]) && ok(n),
        _ => false,
    }
}

/// Il comando di un pacchetto (`bin` del suo `package.json`): `key` quando `bin` è un oggetto
pub fn package_bin(pkg: &Value, key: &str) -> Option<String> {
    match pkg.get("bin") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(m)) => m.get(key).and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

/// Il Node.js con cui avviare i language server: `KELBO_NODE` (un percorso, o un nome cercato nel
/// PATH), altrimenti `node` del PATH. Sempre un percorso assoluto, come `process.execPath`.
pub fn node() -> Option<PathBuf> {
    let wanted = std::env::var_os("KELBO_NODE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "node".into());
    let wanted = PathBuf::from(wanted);
    if wanted.components().count() > 1 || wanted.is_absolute() {
        let abs = if wanted.is_absolute() {
            wanted
        } else {
            std::env::current_dir().ok()?.join(wanted)
        };
        return abs.is_file().then(|| abs.canonicalize().unwrap_or(abs));
    }
    let names: Vec<std::ffi::OsString> = if cfg!(windows) && wanted.extension().is_none() {
        vec![
            format!("{}.exe", wanted.display()).into(),
            wanted.clone().into_os_string(),
        ]
    } else {
        vec![wanted.into_os_string()]
    };
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if !dir.is_absolute() {
            continue;
        }
        for n in &names {
            let f = dir.join(n);
            if f.is_file() {
                return Some(f.canonicalize().unwrap_or(f));
            }
        }
    }
    None
}

/// La versione di quel Node.js (`process.versions.node`, senza la `v`)
pub fn node_version(node: &Path) -> Option<String> {
    let out = std::process::Command::new(node)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let v = String::from_utf8(out.stdout).ok()?;
    let v = v.trim().trim_start_matches('v');
    (out.status.success()
        && !v.is_empty()
        && v.len() < 64
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))
    .then(|| v.to_string())
}

/// Un percorso come stringa per le risposte (gli argomenti del language server)
pub fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// L'argomento `{ root, file }` di `start` e `applies`
pub fn root_file(args: Option<&[Value]>) -> (Option<String>, Option<String>) {
    let a = args.and_then(|a| a.first());
    let get = |k: &str| {
        a.and_then(|a| a.get(k))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && !v.contains('\0'))
            .map(str::to_string)
    };
    (get("root"), get("file"))
}

/// Oggetto JSON da coppie, nell'ordine dato
pub fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacchetti_come_require_resolve() {
        let t = std::env::temp_dir().join(format!("kelbo-lsp-support-{}", std::process::id()));
        let ext = t.join("ext");
        let pkg = t.join("node_modules").join("@scope").join("x");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(pkg.join("package.json"), r#"{"bin":{"x":"cli.js"}}"#).unwrap();
        let found = resolve_package(&ext, "@scope/x").unwrap();
        assert_eq!(found, pkg.join("package.json"));
        assert_eq!(
            package_bin(&read_json(&found).unwrap(), "x").as_deref(),
            Some("cli.js")
        );
        assert!(resolve_package(&ext, "../x").is_none());
        assert!(resolve_package(&ext, "nope").is_none());
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn risposte_come_node_host() {
        let ans = |p: &str, _: Option<&[Value]>| (p == "extensions").then(|| Ok(json!([".php"])));
        let call = |r: Value| invoke(&r, &["start"], ans);
        assert_eq!(
            call(json!({ "path": "extensions" })),
            json!({ "ok": [".php"] })
        );
        assert_eq!(
            call(json!({ "path": "applies", "args": [{}] })),
            json!({ "missing": true })
        );
        assert_eq!(call(json!({ "path": "nothing" })), json!({ "ok": null }));
        assert_eq!(
            call(json!({ "path": "start" })),
            json!({ "ok": { "$function": true } })
        );
        assert_eq!(
            call(json!({ "path": "extensions", "args": [] })),
            json!({ "missing": true })
        );
        assert_eq!(
            join(Path::new("/a/b"), "./bin/x"),
            PathBuf::from("/a/b/bin/x")
        );
        assert_eq!(join(Path::new("/a/b"), "../c"), PathBuf::from("/a/c"));
        assert_eq!(dirname(Path::new("/")), PathBuf::from("/"));
        assert_eq!(dirname(Path::new("/a/b")), PathBuf::from("/a"));
    }
}

/// Un `ctx` finto per provare i provider senza Kelbo: messaggi `<nome> <params>`, cartella
/// dell'estensione e dei dati date
pub mod testing {
    use kelbo_ext::{Ctx, Error, Map, Project, Provider, Result, Value};
    use std::path::PathBuf;

    pub struct FakeCtx {
        pub code: String,
        pub dir: PathBuf,
        pub data: PathBuf,
    }

    impl Ctx for FakeCtx {
        fn code(&self) -> &str {
            &self.code
        }
        fn projects(&self, _traits: &[&str]) -> Vec<Project> {
            vec![]
        }
        fn project(&self, _id: &str) -> Option<Project> {
            None
        }
        fn message(&self, error: &Error) -> String {
            format!("{} {}", error.name, Value::Object(error.params.clone()))
        }
        fn config_get(&self, _key: &str) -> Value {
            Value::Null
        }
        fn config_update(&self, _values: Map<String, Value>) -> Result<()> {
            Ok(())
        }
        fn emit(&self, _kind: &str, _data: Value) {}
        fn providers(&self, _capability: &str) -> Vec<Provider> {
            vec![]
        }
        fn provider_call(
            &self,
            _c: &str,
            _id: &str,
            _m: &str,
            _a: Vec<Value>,
        ) -> Result<Option<Value>> {
            Ok(None)
        }
        fn provider_start(&self, _c: &str, _id: &str, _h: u64, _a: Vec<Value>) -> Result<Value> {
            Ok(Value::Null)
        }
        fn provider_stop(&self, _handle: u64, _force: bool) {}
        fn data_dir(&self) -> PathBuf {
            self.data.clone()
        }
        fn dir(&self) -> PathBuf {
            self.dir.clone()
        }
    }
}
