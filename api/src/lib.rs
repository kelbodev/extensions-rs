//! Interfaccia fra Kelbo 3 e le estensioni scritte in Rust. È il contratto delle estensioni di
//! Kelbo 2 (`docs/EXTENSIONS.md`) per un backend compilato dentro il core:
//!
//! - le rotte restano dichiarate nel manifest (`backend.routes`, con `"native": true` al posto di
//!   `"module"`): il core abbina metodo e percorso e chiama [`Extension::route`] con il nome del
//!   gestore, come node-host chiama `handlers[nome]` di un'estensione JavaScript;
//! - gli strumenti MCP del manifest (`mcp.tools[].handler`) arrivano a [`Extension::tool`];
//! - gli errori sono [`Error`] con un nome: il messaggio viene dal catalogo dell'estensione
//!   (`errors.<nome>`) e il codice è `<estensione>.<nome>`, come `ctx.error()`;
//! - quello che un'estensione chiede al core passa da [`Ctx`] (progetti, per ora).
//!
//! I valori sono JSON (`serde_json::Value`), con le chiavi nell'ordine di inserimento: le risposte
//! sono le stesse, byte per byte, di quelle dell'estensione JavaScript che sostituiscono.

pub use serde_json::{self, Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

/// Errore di un gestore: `status` HTTP, `name` (chiave `errors.<name>` nel catalogo
/// dell'estensione), parametri del messaggio. `internal`: errore imprevisto (500 `core.internal`,
/// con il testo in `params.error`), come un'eccezione non gestita in JavaScript.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub status: u16,
    pub name: String,
    pub params: Map<String, Value>,
    pub internal: bool,
}

impl Error {
    /// `ctx.error(status, name, params)`: `params` è un oggetto JSON (o `null`)
    pub fn new(status: u16, name: &str, params: Value) -> Self {
        Error {
            status,
            name: name.to_string(),
            params: match params {
                Value::Object(m) => m,
                _ => Map::new(),
            },
            internal: false,
        }
    }

    /// Errore imprevisto (I/O e simili): 500 `core.internal` con il testo
    pub fn internal(error: impl std::fmt::Display) -> Self {
        let mut params = Map::new();
        params.insert("error".into(), Value::String(error.to_string()));
        Error {
            status: 500,
            name: "internal".into(),
            params,
            internal: true,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::internal(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Una richiesta a una rotta: parametri del percorso (già decodificati, come `req.params`),
/// query (`req.query`, il primo valore di ogni chiave), corpo JSON (`req.body`, `{}` se manca)
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub params: HashMap<String, String>,
    pub query: HashMap<String, String>,
    pub body: Value,
}

impl Request {
    pub fn param(&self, name: &str) -> &str {
        self.params.get(name).map(String::as_str).unwrap_or("")
    }
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(String::as_str)
    }
}

/// Un progetto come lo vede un'estensione (`ctx.projects.get/list`): `path` assoluto, `raw` il
/// record com'è in config.json
#[derive(Debug, Clone)]
pub struct Project {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    pub folder: Option<String>,
    pub raw: Value,
}

/// Quello che il core offre a un'estensione (il `ctx` del backend)
pub trait Ctx: Send + Sync {
    /// `ctx.projects.list({ traits })`: tutti i progetti, o quelli con almeno uno dei tratti
    fn projects(&self, traits: &[&str]) -> Vec<Project>;
    /// `ctx.projects.get(id)`
    fn project(&self, id: &str) -> Option<Project>;
    /// Il messaggio di un errore nella lingua sorgente (`err.message` in JavaScript)
    fn message(&self, error: &Error) -> String;
}

/// Il backend di un'estensione. Un valore per estensione avviata: `shutdown` quando si ferma.
pub trait Extension: Send + Sync {
    /// Nomi dei gestori delle rotte (ogni `backend.routes[].handler` del manifest deve esserci)
    fn handlers(&self) -> &'static [&'static str];
    /// Nomi dei gestori degli strumenti MCP (`mcp.tools[].handler`)
    fn tools(&self) -> &'static [&'static str] {
        &[]
    }
    /// Una rotta: la risposta JSON (200) o un errore
    fn route(&self, ctx: &dyn Ctx, handler: &str, req: &Request) -> Result<Value>;
    /// Uno strumento MCP con i suoi argomenti (`{}` se mancano)
    fn tool(&self, _ctx: &dyn Ctx, handler: &str, _args: &Value) -> Result<Value> {
        Err(Error::internal(format!("strumento sconosciuto: {handler}")))
    }
    /// L'estensione si ferma (spenta, ricaricata, Kelbo che esce)
    fn shutdown(&self) {}
}

/// Valori JSON letti come in JavaScript, per tradurre i gestori senza cambiarne il comportamento
pub mod js {
    use super::Value;

    /// `String(v ?? '')`
    pub fn string(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(b)) => b.to_string(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| match x {
                    Value::Null => String::new(),
                    other => string(Some(other)),
                })
                .collect::<Vec<_>>()
                .join(","),
            Some(Value::Object(_)) => "[object Object]".into(),
        }
    }

    /// `!!v`
    pub fn truthy(v: Option<&Value>) -> bool {
        match v {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        }
    }

    /// `String(v || '')`
    pub fn string_or_empty(v: Option<&Value>) -> String {
        if truthy(v) { string(v) } else { String::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valori_come_in_javascript() {
        assert_eq!(js::string(None), "");
        assert_eq!(js::string(Some(&json!(12))), "12");
        assert_eq!(js::string(Some(&json!(["a", null, 1]))), "a,,1");
        assert_eq!(js::string(Some(&json!({}))), "[object Object]");
        assert!(!js::truthy(Some(&json!(0))));
        assert!(js::truthy(Some(&json!([]))));
        assert_eq!(js::string_or_empty(Some(&json!(0))), "");
        let e = Error::new(404, "x", json!({ "id": "a" }));
        assert_eq!((e.status, e.params["id"].as_str()), (404, Some("a")));
        assert!(Error::from(std::io::Error::other("no")).internal);
    }
}
