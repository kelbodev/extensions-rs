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

#![allow(clippy::result_large_err)] // Error porta il corpo della risposta: non è su percorsi caldi

pub use serde_json::{self, Map, Value, json};
pub mod ports;
pub mod process;
pub mod system;
pub mod wire;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Errore di un gestore: `status` HTTP, `name` (chiave `errors.<name>` nel catalogo
/// dell'estensione), parametri del messaggio. `internal`: errore imprevisto (500 `core.internal`,
/// con il testo in `params.error`), come un'eccezione non gestita in JavaScript. `body`: errore già
/// fatto da un altro (il core, un'estensione JavaScript), da rimandare così com'è.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub status: u16,
    pub name: String,
    pub params: Map<String, Value>,
    pub internal: bool,
    pub body: Option<Map<String, Value>>,
    /// campi in più nel corpo della risposta (`ctx.error(status, name, params, extra)`)
    pub extra: Map<String, Value>,
    /// risposta che non è un errore del catalogo (`res.status(428).json({...})`): `body` così com'è
    pub raw: bool,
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
            body: None,
            extra: Map::new(),
            raw: false,
        }
    }

    /// `ctx.error(status, name, params, extra)`: campi in più nel corpo, dopo `params`
    pub fn with_extra(mut self, extra: Value) -> Self {
        if let Value::Object(m) = extra {
            self.extra = m;
        }
        self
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
            body: None,
            extra: Map::new(),
            raw: false,
        }
    }

    /// Errore già fatto: stato e corpo `{ error, code, params, … }` come arrivano
    /// `res.status(status).json(body)`: una risposta qualsiasi da un gestore (conferme 428 e simili)
    pub fn reply(status: u16, body: Value) -> Self {
        let mut e = Error::new(status, "", Value::Null);
        e.body = Some(match body {
            Value::Object(m) => m,
            _ => Map::new(),
        });
        e.raw = true;
        e
    }

    pub fn with_body(status: u16, body: Map<String, Value>) -> Self {
        let mut e = Error::new(status, "", Value::Null);
        e.body = Some(body);
        e
    }

    /// Il testo dell'errore com'è, quando non viene dal catalogo dell'estensione (`err.message`
    /// di un errore che arriva da fuori); None per gli errori dell'estensione
    pub fn foreign_message(&self) -> Option<String> {
        if let Some(b) = &self.body {
            return Some(js::string(b.get("error")));
        }
        self.internal.then(|| js::string(self.params.get("error")))
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::internal(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Risposta in streaming (Server-Sent Events), come `ctx.sse(res)` di Kelbo 2
pub trait Sse: Send + Sync {
    /// `send(type, data)`: una riga `data: {"type","data"}`; false se il client se n'è andato
    fn send(&self, kind: &str, data: Value) -> bool;
    /// Un commento (`: <text>`), es. un ping; false se il client se n'è andato
    fn comment(&self, text: &str) -> bool;
    /// Il client se n'è andato (lo si scopre scrivendo: il core manda un ping ogni 15 s)
    fn closed(&self) -> bool;
    /// `send(type, data, id)`: con `id: <id>` prima dei dati se l'id è `[\w.-]{1,64}` (lo rimanda
    /// EventSource in `Last-Event-ID` riconnettendosi)
    fn send_id(&self, kind: &str, data: Value, _id: &str) -> bool {
        self.send(kind, data)
    }
    /// `send.end()`: chiude lo stream
    fn end(&self) {}
}

/// Una richiesta a una rotta: parametri del percorso (già decodificati, come `req.params`),
/// query (`req.query`, il primo valore di ogni chiave), corpo JSON (`req.body`, `{}` se manca),
/// header (nomi in minuscolo, i doppioni uniti con ", " come `req.get()`)
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub params: HashMap<String, String>,
    pub query: HashMap<String, String>,
    pub body: Value,
    pub headers: HashMap<String, String>,
}

impl Request {
    /// `req.get(name)`
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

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

/// Un provider di una capacità (`ctx.providers(capability)`): di un'estensione JavaScript, o in
/// Rust (`native`, l'oggetto con [`Ctx::provider_object`])
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub title: Value,
    pub extension: String,
    pub native: bool,
}

/// Il corpo di una rotta di download (`"download": true` nel manifest), scritto a pezzi come
/// `res.write` di Express: `head` prima del primo pezzo; `write` aspetta se il client è lento
/// (backpressure) e torna false se il client se n'è andato. La risposta finisce quando il
/// gestore torna: con un errore prima di `head` è la solita risposta di errore, dopo la
/// connessione si chiude (`res.destroy`).
pub trait Body: Send + Sync {
    fn head(&self, status: u16, headers: Vec<(String, String)>);
    fn write(&self, chunk: &[u8]) -> bool;
    fn closed(&self) -> bool;
}

/// Dove vanno gli eventi di un processo avviato con [`Extension::served_start`]
pub type ProviderEvents = Arc<dyn Fn(ProviderEvent) + Send + Sync>;

/// Quello che succede a un processo avviato da un provider (`start(…, { onOutput, onReady, onExit })`)
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    Output(String),
    Ready,
    /// codice d'uscita (None se il processo è stato ucciso da un segnale)
    Exit(Option<Value>),
}

/// Quello che il core offre a un'estensione (il `ctx` del backend). Resta valido finché
/// l'estensione è avviata: si può tenere e usare da altri thread.
pub trait Ctx: Send + Sync {
    /// Codice dell'estensione
    fn code(&self) -> &str;
    /// `ctx.projects.list({ traits })`: tutti i progetti, o quelli con almeno uno dei tratti
    fn projects(&self, traits: &[&str]) -> Vec<Project>;
    /// `ctx.projects.get(id)`
    fn project(&self, id: &str) -> Option<Project>;
    /// I widget delle estensioni attive per un progetto (quelle senza tratti, o con un tratto
    /// attivo nel progetto): `{ key: "<codice>/<id>", extension, title, size }`, nell'ordine
    /// delle estensioni. Solo per le estensioni incluse nel core (la dashboard)
    fn widgets(&self, _project: &str) -> Vec<Value> {
        vec![]
    }
    /// Il messaggio di un errore nella lingua sorgente (`err.message` in JavaScript)
    fn message(&self, error: &Error) -> String;
    /// `ctx.error.message(name, params)`: testo del catalogo dell'estensione
    fn text(&self, name: &str, params: &Map<String, Value>) -> String {
        self.message(&Error::new(400, name, Value::Object(params.clone())))
    }
    /// `ctx.config.get(key)`: una sezione dichiarata nel manifest
    fn config_get(&self, key: &str) -> Value;
    /// `ctx.config.update(values)`: più sezioni in una scrittura, validate dal core
    fn config_update(&self, values: Map<String, Value>) -> Result<()>;
    /// `ctx.events.emit(type, data)`: avviso alle pagine (`<codice>:<type>`)
    fn emit(&self, kind: &str, data: Value);
    /// `ctx.providers(capability)` delle estensioni JavaScript avviate
    fn providers(&self, capability: &str) -> Vec<Provider>;
    /// Un metodo di un provider con i suoi argomenti: Ok(None) se il provider non ha quel metodo.
    /// Le Promise sono aspettate; gli errori del provider arrivano come sono.
    fn provider_call(
        &self,
        capability: &str,
        id: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Option<Value>>;
    /// `start(args…, callbacks)` di un provider: `handle` lo sceglie l'estensione (gli eventi
    /// possono arrivare prima che questa chiamata torni) e torna a [`Extension::provider_event`].
    /// Restituisce il valore di `handle.pid` (o null).
    fn provider_start(
        &self,
        capability: &str,
        id: &str,
        handle: u64,
        args: Vec<Value>,
    ) -> Result<Value>;
    /// `handle.stop(force)` di un processo avviato con `provider_start`
    fn provider_stop(&self, handle: u64, force: bool);
    /// `ctx.dataDir()`: cartella dei dati dell'estensione su questo computer (creata se manca)
    fn data_dir(&self) -> PathBuf {
        std::env::temp_dir().join("kelbo").join(self.code())
    }
    /// `ctx.require(code) != null`: un'estensione in Rust tra le dipendenze del manifest, attiva
    fn require(&self, _code: &str) -> bool {
        false
    }
    /// Un servizio di un'estensione in Rust (`ctx.require(code)[name](...args)`); gli errori hanno
    /// già il messaggio del catalogo di quell'estensione
    fn service_call(&self, code: &str, _name: &str, _args: &[Value]) -> Result<Value> {
        Err(Error::internal(format!("estensione {code} non attiva")))
    }
    /// `ctx.dir`: cartella dell'estensione (manifest, cataloghi)
    fn dir(&self) -> PathBuf {
        PathBuf::new()
    }
    /// Come configurare un client MCP verso Kelbo (un agente): `{ url, bridge: { command, args,
    /// env } }`, il ponte stdio `kelbo mcp`, che rilegge il token a ogni richiesta (nessun segreto
    /// nella configurazione del client). Kelbo 3.0.0-beta.10
    fn mcp_bridge(&self) -> Result<Value> {
        Err(Error::internal("MCP non disponibile"))
    }
    /// `ctx.vault.state()`: "none" (da creare), "locked" o "unlocked"
    fn vault_state(&self) -> Result<String> {
        Ok("none".into())
    }
    /// `ctx.vault.encrypt(text)`: `{ iv, tag, data }`; vault bloccato o mancante: l'errore 423 del core
    fn vault_encrypt(&self, _plaintext: &str) -> Result<Value> {
        Err(Error::internal("vault non disponibile"))
    }
    /// `ctx.vault.decrypt(box)`
    fn vault_decrypt(&self, _bx: &Value) -> Result<String> {
        Err(Error::internal("vault non disponibile"))
    }
    /// `ctx.vault.isRecord(v)`: il record di un vault (sezione `vault` di un file esportato)
    fn vault_is_record(&self, _v: &Value) -> bool {
        false
    }
    /// `ctx.vault.openForeign(record, password)`: il vault di un file da importare, None se la
    /// password è sbagliata (conta come tentativo fallito). La chiave resta nel core: si usa con
    /// [`Ctx::vault_foreign_decrypt`]
    fn vault_open_foreign(
        &self,
        _record: &Value,
        _password: Option<&Value>,
    ) -> Result<Option<u64>> {
        Ok(None)
    }
    /// `decrypt(box)` del vault aperto con [`Ctx::vault_open_foreign`]
    fn vault_foreign_decrypt(&self, _handle: u64, _bx: &Value) -> Result<String> {
        Err(Error::internal("vault non disponibile"))
    }
    /// Un provider JavaScript usato da Rust (`provider.invoke` di node-host): `request` è
    /// `{ path, args?, handle? }`; risposta `{ ok }`, `{ error }` o `{ missing }` (NODE-HOST.md)
    fn provider_invoke(&self, _capability: &str, _id: &str, _request: Value) -> Result<Value> {
        Err(Error::internal("node-host non è attivo"))
    }
    /// Un oggetto tenuto da node-host con un handle: `op` "next" (generatori) o "drop"
    fn provider_handle(
        &self,
        _capability: &str,
        _id: &str,
        _op: &str,
        _handle: u64,
    ) -> Result<Value> {
        Err(Error::internal("node-host non è attivo"))
    }
    /// L'oggetto di un provider in Rust (`instance.providers[handler]`), da convertire con
    /// `downcast_ref` nel tipo che la capacità stabilisce; None per i provider JavaScript
    fn provider_object(
        &self,
        _capability: &str,
        _id: &str,
    ) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }
}

/// `ctx.vault.isBox(v)`: un valore cifrato dal vault
pub fn is_box(v: &Value) -> bool {
    v.as_object().is_some_and(|m| {
        ["iv", "tag", "data"].iter().all(|k| {
            m.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
    })
}

/// Regole di una sezione di config.json di un'estensione (`instance.config[key]` di Kelbo 2)
#[derive(Clone, Default)]
pub struct Section {
    pub key: String,
    pub empty: Option<Value>,
    pub id_field: Option<String>,
    pub local: Option<bool>,
    /// (valore, config intera dopo la modifica): un errore con `status` 400
    #[allow(clippy::type_complexity)]
    pub validate:
        Option<std::sync::Arc<dyn Fn(&Value, &Map<String, Value>) -> Result<()> + Send + Sync>>,
    pub normalize: Option<std::sync::Arc<dyn Fn(Value) -> Value + Send + Sync>>,
    /// (valore attuale, quello che arriva con l'import)
    #[allow(clippy::type_complexity)]
    pub merge: Option<std::sync::Arc<dyn Fn(Option<&Value>, Value) -> Result<Value> + Send + Sync>>,
}

/// Un servizio offerto alle altre estensioni (`instance.services`): `is_async` se in JavaScript
/// restituisce una Promise
#[derive(Debug, Clone, Copy)]
pub struct Service {
    pub name: &'static str,
    pub is_async: bool,
}

/// Il backend di un'estensione. Un valore per estensione avviata: `shutdown` quando si ferma.
pub trait Extension: Send + Sync {
    /// Nomi dei gestori delle rotte (ogni `backend.routes[].handler` del manifest deve esserci)
    fn handlers(&self) -> &'static [&'static str];
    /// Nomi dei gestori degli strumenti MCP (`mcp.tools[].handler`)
    fn tools(&self) -> &'static [&'static str] {
        &[]
    }
    /// Regole delle sezioni di config dichiarate nel manifest
    fn sections(&self) -> Vec<Section> {
        vec![]
    }
    /// Servizi per le altre estensioni (`ctx.require(code)`)
    fn services(&self) -> &'static [Service] {
        &[]
    }
    /// Ha `running()` (cose in corso che un riavvio fermerebbe)?
    fn has_running(&self) -> bool {
        false
    }
    /// Ha `projectLinks(project)` (dati collegati a un progetto, mostrati prima di rimuoverlo)?
    fn has_project_links(&self) -> bool {
        false
    }
    /// Una rotta: la risposta JSON (200) o un errore
    fn route(&self, handler: &str, req: &Request) -> Result<Value>;
    /// Una rotta con `"stream": true` nel manifest: apre lo stream e torna subito (gli eventi
    /// dopo, da altri thread); un errore prima di tornare è una risposta di errore normale
    fn stream(&self, handler: &str, _req: &Request, _sse: Arc<dyn Sse>) -> Result<()> {
        Err(Error::internal(format!("gestore sconosciuto: {handler}")))
    }
    /// Una rotta di download (`"download": true`): il corpo va scritto in `body`
    fn download(&self, handler: &str, _req: &Request, _body: Arc<dyn Body>) -> Result<()> {
        Err(Error::internal(format!("gestore sconosciuto: {handler}")))
    }
    /// L'oggetto di un provider dichiarato nel manifest (`provides[].handler`)
    /// sempre lo stesso finché l'estensione è caricata: chi lo usa può riconoscerlo dal puntatore
    fn provider_object(&self, _handler: &str) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }
    /// Uno strumento MCP con i suoi argomenti (`{}` se mancano)
    fn tool(&self, handler: &str, _args: &Value) -> Result<Value> {
        Err(Error::internal(format!("strumento sconosciuto: {handler}")))
    }
    /// Un servizio chiamato da un'altra estensione, con gli argomenti della chiamata JavaScript
    fn service(&self, name: &str, _args: &[Value]) -> Result<Value> {
        Err(Error::internal(format!("servizio sconosciuto: {name}")))
    }
    /// `running()`: `[{ key, params }]` con le chiavi nel catalogo dell'estensione
    fn running(&self) -> Vec<Value> {
        vec![]
    }
    /// `projectLinks(project)`: `[{ key, params? }]` con le chiavi nel catalogo dell'estensione
    fn project_links(&self, _project: &Value) -> Vec<Value> {
        vec![]
    }
    /// Un evento di un processo avviato con [`Ctx::provider_start`]. Arriva dal thread che legge
    /// node-host: deve tornare subito e non chiamare node-host (provider_*).
    fn provider_event(&self, _handle: u64, _event: ProviderEvent) {}
    /// `detectTrait(id, cartella)`: l'ultima parola su un tratto del manifest con `"detect": true`
    /// (la cartella ha già i file del tratto)
    fn detect_trait(&self, _id: &str, _dir: &std::path::Path) -> bool {
        false
    }
    /// I provider dichiarati nel manifest serviti come quelli JavaScript, con le chiamate `served_*`
    /// (valori JSON): così un'estensione in un processo a parte li offre attraverso il core.
    /// Chi li usa li vede con `native: false` e li chiama con `provider_call`, `provider_invoke`,
    /// `provider_handle`, `provider_start` e `provider_stop` del [`Ctx`].
    fn serves_providers(&self) -> bool {
        false
    }
    /// `method(...args)` del provider `handler`: Ok(None) se non c'è quel metodo
    fn served_call(&self, _handler: &str, _method: &str, _args: &[Value]) -> Result<Option<Value>> {
        Ok(None)
    }
    /// Come `provider.invoke` di node-host: `request` è `{ path, args?, handle? }`, risposta
    /// `{ ok }`, `{ error }` o `{ missing: true }`; un oggetto tenuto (`handle: true`) è
    /// `{ $handle: n }`, con `n` scelto dall'estensione
    fn served_invoke(&self, _handler: &str, _request: &Value) -> Result<Value> {
        Ok(json!({ "missing": true }))
    }
    /// Un oggetto tenuto con un handle: `op` "next" (`{ done, value }` o `{ error }`) o "drop"
    fn served_handle(&self, _handler: &str, op: &str, _handle: u64) -> Result<Value> {
        Ok(if op == "next" {
            json!({ "done": true, "value": null })
        } else {
            json!(true)
        })
    }
    /// `start(args…, callbacks)` del provider: gli eventi vanno a `events` (anche prima di tornare),
    /// `handle` lo sceglie il core. Restituisce il pid (o null).
    fn served_start(
        &self,
        handler: &str,
        _handle: u64,
        _args: &[Value],
        _events: ProviderEvents,
    ) -> Result<Value> {
        Err(Error::internal(format!("provider {handler} senza start")))
    }
    /// `handle.stop(force)` di un processo avviato con `served_start`
    fn served_stop(&self, _handle: u64, _force: bool) {}
    /// L'estensione si ferma (spenta, ricaricata, Kelbo che esce)
    fn shutdown(&self) {}
    /// Il vault si è bloccato (`vault.register({ lock })`): via i segreti tenuti in memoria
    fn vault_lock(&self) {}
    /// Reset del vault (`vault.register({ reset })`): le sezioni dell'estensione da scrivere
    /// insieme, senza i valori cifrati. `cfg`: la configurazione intera
    fn vault_reset(&self, _cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        Ok(Map::new())
    }
}

/// Validatori condivisi (`ctx.lib.validate` di Kelbo 2): i valori finiscono in argomenti di comandi
pub mod validate {
    use super::Value;
    use regex::Regex;
    use std::sync::LazyLock;

    pub static KEY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
    pub static COLOR_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^#[0-9a-f]{3,8}$").unwrap());
    /// host:porta o [ipv6]:porta
    pub static REMOTE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(\[[0-9a-f:.]+\]|[A-Za-z0-9._-]+):(\d{1,5})$").unwrap());
    /// nome di un pacchetto npm (anche @scope/nome)
    pub static NPM_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(@[a-z0-9][a-z0-9._~-]*/)?[a-z0-9][a-z0-9._~-]*$").unwrap()
    });
    /// host/alias ssh, mai "-" iniziale
    pub static ALIAS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.@][A-Za-z0-9_.@-]*$").unwrap());

    /// `Number.isInteger(n) && n >= 1 && n <= 65535`
    pub fn is_port(v: &Value) -> bool {
        v.as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (1.0..=65535.0).contains(&n))
    }

    /// `typeof v === 'string' && v.trim().length > 0 && v.length <= max`
    pub fn is_text(v: Option<&Value>, max: usize) -> bool {
        match v {
            Some(Value::String(s)) => !s.trim().is_empty() && super::js::length(s) <= max,
            _ => false,
        }
    }
}

/// `ctx.lib.system.hasCommand`: il comando è nel PATH (`which`, `where` su Windows)?
pub fn has_command(cmd: &str) -> bool {
    let finder = if cfg!(windows) { "where" } else { "which" };
    let mut c = std::process::Command::new(finder);
    c.arg(cmd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c.status().is_ok_and(|s| s.success())
}

/// Data e ora come `new Date().toISOString()` (UTC, millisecondi)
pub fn iso_now() -> String {
    iso_from_ms(now_ms())
}

/// Millisecondi di una data ISO (`2026-01-02T03:04:05.678Z`)
pub fn ms_from_iso(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let ms = n(20, 23).unwrap_or(0);
    // giorni dal 1970-01-01 (algoritmo di Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000 + ms)
}

/// Da quanto è attivo un tunnel: `45s`, `12m 03s`, `2h 05m`, `3d 04h`
pub fn uptime_text(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    let (d, h, m, sec) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {sec:02}s")
    } else {
        format!("{sec}s")
    }
}

/// Una dimensione in byte da leggere: `512 B`, `1,5 KB`, `23,4 MB` (la virgola in italiano)
pub fn bytes_text(n: f64, lang: &str) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n.max(0.0), 0);
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let num = if i == 0 || v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    let num = if lang == "it" {
        num.replace('.', ",")
    } else {
        num
    };
    format!("{num} {}", units[i])
}

/// Un istante nell'ora del computer: `14:05:09`, con la data `26/12/26 14:05:09` in italiano e
/// `12/26/26 14:05:09` in inglese
pub fn time_text(ms: i64, lang: &str, with_date: bool) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let time = t.format("%H:%M:%S").to_string();
    if !with_date {
        return time;
    }
    let date = if lang == "it" {
        t.format("%d/%m/%y")
    } else {
        t.format("%m/%d/%y")
    };
    format!("{date} {time}")
}

/// `new Date(ms).toISOString()`
pub fn iso_from_ms(ms: i64) -> String {
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // giorni dal 1970-01-01 → data civile (algoritmo di Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// `Date.now()`
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `crypto.randomUUID()`
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("numeri casuali");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Valori JSON letti come in JavaScript, per tradurre i gestori senza cambiarne il comportamento
pub mod js {
    use super::{Map, Value};

    const ASCII_ORDER: &[&str] = &[
        " ", "_", "-", ",", ";", ":", "!", "?", ".", "'", "\"", "«", "»", "(", ")", "[", "]", "{",
        "}", "@", "*", "/", "\\", "&", "#", "%", "`", "^", "+", "<", "=", ">", "|", "~", "$", "0",
        "1", "2", "3", "4", "5", "6", "7", "8", "9", "aA", "bB", "cC", "dD", "eE", "fF", "gG",
        "hH", "iI", "jJ", "kK", "lL", "mM", "nN", "oO", "pP", "qQ", "rR", "sS", "tT", "uU", "vV",
        "wW", "xX", "yY", "zZ",
    ];

    /// Lettere latine accentate → (lettera base, accento): ICU le ordina con la lettera base, e
    /// a parità di lettere senza accento prima
    const ACCENTED: &[(&str, char)] = &[
        ("àáâãäåāăą", 'a'),
        ("ÀÁÂÃÄÅĀĂĄ", 'A'),
        ("çćĉċč", 'c'),
        ("ÇĆĈĊČ", 'C'),
        ("ďđ", 'd'),
        ("ĎĐ", 'D'),
        ("èéêëēĕėęě", 'e'),
        ("ÈÉÊËĒĔĖĘĚ", 'E'),
        ("ĝğġģ", 'g'),
        ("ĜĞĠĢ", 'G'),
        ("ìíîïĩīĭįı", 'i'),
        ("ÌÍÎÏĨĪĬĮİ", 'I'),
        ("ñńņňŉ", 'n'),
        ("ÑŃŅŇ", 'N'),
        ("òóôõöøōŏő", 'o'),
        ("ÒÓÔÕÖØŌŎŐ", 'O'),
        ("śŝşš", 's'),
        ("ŚŜŞŠ", 'S'),
        ("ţťŧ", 't'),
        ("ŢŤŦ", 'T'),
        ("ùúûüũūŭůűų", 'u'),
        ("ÙÚÛÜŨŪŬŮŰŲ", 'U'),
        ("ýÿŷ", 'y'),
        ("ÝŸŶ", 'Y'),
        ("źżž", 'z'),
        ("ŹŻŽ", 'Z'),
    ];

    /// (lettera base, accento: 0 se non ne ha)
    pub(crate) fn base(c: char) -> (char, u32) {
        if c.is_ascii() {
            return (c, 0);
        }
        for (group, b) in ACCENTED {
            if let Some(i) = group.chars().position(|x| x == c) {
                return (*b, i as u32 + 1);
            }
        }
        (c, 0)
    }

    /// Chiave primaria: dalla tabella per i primi 256 caratteri (ASCII e Latin-1, i più
    /// frequenti), calcolata per gli altri
    fn primary(c: char) -> u32 {
        static LATIN1: std::sync::LazyLock<[u32; 256]> =
            std::sync::LazyLock::new(|| std::array::from_fn(|i| primary_of(char::from(i as u8))));
        match u8::try_from(c) {
            Ok(b) => LATIN1[b as usize],
            Err(_) => primary_of(c),
        }
    }

    pub(crate) fn primary_of(c: char) -> u32 {
        let c = base(c).0;
        for (i, g) in ASCII_ORDER.iter().enumerate() {
            if g.contains(c) {
                return i as u32;
            }
        }
        1000 + c as u32
    }

    /// `a.localeCompare(b)`: prima le lettere senza distinzione di maiuscole e di accenti (con
    /// l'ordine della punteggiatura di ICU), poi senza accento prima che con, poi le minuscole
    /// prima delle maiuscole
    pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
        // confronti lessicografici sugli iteratori: nessuna allocazione
        a.chars()
            .map(primary)
            .cmp(b.chars().map(primary))
            .then_with(|| {
                a.chars()
                    .map(|c| base(c).1)
                    .cmp(b.chars().map(|c| base(c).1))
            })
            .then_with(|| {
                let upper = |c: char| base(c).0.is_ascii_uppercase();
                a.chars().map(upper).cmp(b.chars().map(upper))
            })
    }

    /// `String(n)` di JavaScript (Number::toString): cifre più brevi, notazione esponenziale
    /// sotto 1e-6 e da 1e21 in su ("1e+21")
    pub fn number_to_string(n: f64) -> String {
        if n.is_nan() {
            return "NaN".into();
        }
        if n.is_infinite() {
            return if n > 0.0 {
                "Infinity".into()
            } else {
                "-Infinity".into()
            };
        }
        if n == 0.0 {
            return "0".into();
        }
        let sign = if n < 0.0 { "-" } else { "" };
        // cifre più brevi che rileggono lo stesso numero: "d.ddddde±x"
        let e = format!("{:e}", n.abs());
        let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
        let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
        let k = digits.len() as i64;
        let n_exp = exp.parse::<i64>().unwrap_or(0) + 1; // posizione del punto decimale
        let body = if k <= n_exp && n_exp <= 21 {
            format!("{digits}{}", "0".repeat((n_exp - k) as usize))
        } else if 0 < n_exp && n_exp <= 21 {
            format!(
                "{}.{}",
                &digits[..n_exp as usize],
                &digits[n_exp as usize..]
            )
        } else if -6 < n_exp && n_exp <= 0 {
            format!("0.{}{digits}", "0".repeat((-n_exp) as usize))
        } else {
            let e = n_exp - 1;
            let es = if e >= 0 {
                format!("+{e}")
            } else {
                e.to_string()
            };
            if k == 1 {
                format!("{digits}e{es}")
            } else {
                format!("{}.{}e{es}", &digits[..1], &digits[1..])
            }
        };
        format!("{sign}{body}")
    }

    /// `String(v ?? '')`
    pub fn string(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(b)) => b.to_string(),
            // interi come sono (anche oltre 2^53), decimali come Number#toString
            Some(Value::Number(n)) if n.is_f64() => number_to_string(n.as_f64().unwrap_or(0.0)),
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

    /// `String(v)` con `undefined` per un valore che manca
    /// `s.trim()`: spazi e fine riga Unicode come JavaScript (U+FEFF sì, U+0085 no)
    pub fn trim(s: &str) -> &str {
        s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
    }

    /// `parseInt(v)` (base 10, o 16 con `0x`); None per NaN
    pub fn parse_int(v: Option<&Value>) -> Option<f64> {
        let text = string_or_undefined(v);
        let t = trim(&text);
        let (neg, t) = match t.as_bytes().first() {
            Some(b'-') => (true, &t[1..]),
            Some(b'+') => (false, &t[1..]),
            _ => (false, t),
        };
        let (radix, t) = if t.len() >= 2 && (t.starts_with("0x") || t.starts_with("0X")) {
            (16, &t[2..])
        } else {
            (10, t)
        };
        let digits: String = t.chars().take_while(|c| c.is_digit(radix)).collect();
        if digits.is_empty() {
            return None;
        }
        let n = digits.chars().fold(0f64, |n, c| {
            n * radix as f64 + c.to_digit(radix).unwrap_or(0) as f64
        });
        Some(if neg { -n } else { n })
    }

    pub fn string_or_undefined(v: Option<&Value>) -> String {
        match v {
            None => "undefined".into(),
            Some(Value::Null) => "null".into(),
            other => string(other),
        }
    }

    /// Lunghezza di una stringa JavaScript (unità UTF-16)
    pub fn length(s: &str) -> usize {
        s.encode_utf16().count()
    }

    /// `Number(v)` (NaN come None)
    pub fn number(v: Option<&Value>) -> Option<f64> {
        let n = match v {
            None => return None,
            Some(Value::Null) => 0.0,
            Some(Value::Bool(b)) => f64::from(u8::from(*b)),
            Some(Value::Number(n)) => n.as_f64()?,
            Some(Value::String(s)) => return string_to_number(s),
            Some(Value::Array(a)) => match a.len() {
                0 => 0.0,
                1 => return number(Some(&Value::String(string(Some(&a[0]))))),
                _ => return None,
            },
            Some(Value::Object(_)) => return None,
        };
        Some(n)
    }

    fn string_to_number(s: &str) -> Option<f64> {
        let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if t.is_empty() {
            return Some(0.0);
        }
        for (p, radix) in [
            ("0x", 16),
            ("0X", 16),
            ("0o", 8),
            ("0O", 8),
            ("0b", 2),
            ("0B", 2),
        ] {
            if let Some(d) = t.strip_prefix(p) {
                return u128::from_str_radix(d, radix).ok().map(|n| n as f64);
            }
        }
        match t {
            "Infinity" | "+Infinity" => return Some(f64::INFINITY),
            "-Infinity" => return Some(f64::NEG_INFINITY),
            _ => {}
        }
        if !t
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            return None;
        }
        t.parse::<f64>().ok()
    }

    /// Un numero come lo scrive `JSON.stringify` (interi senza ".0", NaN e infiniti come null)
    pub fn num(n: f64) -> Value {
        if !n.is_finite() {
            Value::Null
        } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
            Value::from(n as i64)
        } else {
            serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
        }
    }

    /// `pick(obj, fields)` di `ctx.lib.config`: i campi presenti, nell'ordine di `fields`
    pub fn pick(obj: &Value, fields: &[&str]) -> Map<String, Value> {
        let mut out = Map::new();
        if let Value::Object(o) = obj {
            for f in fields {
                if let Some(v) = o.get(*f) {
                    out.insert((*f).to_string(), v.clone());
                }
            }
        }
        out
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
    fn dimensioni_da_leggere() {
        assert_eq!(bytes_text(512.0, "it"), "512 B");
        assert_eq!(bytes_text(1536.0, "it"), "1,5 KB");
        assert_eq!(bytes_text(52428800.0, "en"), "50.0 MB");
        assert_eq!(bytes_text(300.0 * 1024.0 * 1024.0, "en"), "300 MB");
    }

    #[test]
    fn ordine_come_localecompare() {
        let mut l = vec![
            "é-accent.sh",
            "e.sh",
            "f.sh",
            "Éa",
            "ea",
            "eb",
            "Upper.sh",
            "_under.sh",
            "a",
            "b",
            "ñ",
            "n",
            "o",
            "zz",
            "Ö",
            "oe",
        ];
        l.sort_by(|a, b| js::locale_compare(a, b));
        // l'ordine di Node (ICU)
        assert_eq!(
            l,
            [
                "_under.sh",
                "a",
                "b",
                "é-accent.sh",
                "e.sh",
                "ea",
                "Éa",
                "eb",
                "f.sh",
                "n",
                "ñ",
                "o",
                "Ö",
                "oe",
                "Upper.sh",
                "zz"
            ]
        );
        // stesso risultato del calcolo senza tabella né iteratori, su tutte le coppie
        let slow = |a: &str, b: &str| {
            let key = |s: &str| {
                let p: Vec<u32> = s.chars().map(js::primary_of).collect();
                let acc: Vec<u32> = s.chars().map(|c| js::base(c).1).collect();
                let up: Vec<bool> = s
                    .chars()
                    .map(|c| js::base(c).0.is_ascii_uppercase())
                    .collect();
                (p, acc, up)
            };
            key(a).cmp(&key(b))
        };
        let words = [
            "",
            "a",
            "A",
            "à",
            "À",
            "ab",
            "aB",
            "«x»",
            "x»",
            "1",
            "10",
            "9",
            "€",
            "ß",
            "Ω",
            "ÿ",
            "Ÿ",
            "é-accent",
            "e-accent",
            "#fff",
            "#FFF",
            "rgb(1, 2, 3)",
            "-x",
            "_x",
            "日本",
        ];
        for a in words {
            for b in words {
                assert_eq!(js::locale_compare(a, b), slow(a, b), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn valori_come_in_javascript() {
        assert_eq!(js::string(None), "");
        assert_eq!(js::trim("\u{feff} a\u{a0}\n"), "a");
        assert_eq!(js::trim("\u{85}a"), "\u{85}a");
        assert_eq!(js::parse_int(Some(&json!("12abc"))), Some(12.0));
        assert_eq!(js::parse_int(Some(&json!(" -0x1A"))), Some(-26.0));
        assert_eq!(js::parse_int(Some(&json!(2.9))), Some(2.0));
        assert_eq!(js::parse_int(Some(&json!(true))), None);
        assert_eq!(js::parse_int(None), None);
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

    #[test]
    fn numeri_date_e_validatori_come_kelbo2() {
        let n = |v: Value| js::number(Some(&v));
        assert_eq!(n(json!(" 12 ")), Some(12.0));
        assert_eq!(n(json!("0x10")), Some(16.0));
        assert_eq!(n(json!("")), Some(0.0));
        assert_eq!(n(json!("abc")), None);
        assert_eq!(n(json!(["7"])), Some(7.0));
        assert_eq!(n(json!(true)), Some(1.0));
        assert_eq!(js::num(3307.0), json!(3307));
        assert_eq!(js::num(1.5), json!(1.5));
        assert_eq!(js::num(f64::NAN), Value::Null);
        assert_eq!(
            Value::Object(js::pick(
                &json!({ "b": 1, "a": null, "z": 2 }),
                &["a", "b", "c"]
            )),
            json!({ "a": null, "b": 1 })
        );
        let d = iso_now();
        assert_eq!((d.len(), &d[10..11], &d[23..]), (24, "T", "Z"));
        let u = random_uuid();
        assert_eq!((u.len(), &u[14..15]), (36, "4"));
        assert!(validate::is_port(&json!(3306.0)) && !validate::is_port(&json!(0)));
        assert!(validate::REMOTE_RE.is_match("[::1]:22") && !validate::ALIAS_RE.is_match("-oX"));
        assert!(!validate::is_text(Some(&json!("  ")), 10));
    }
}
