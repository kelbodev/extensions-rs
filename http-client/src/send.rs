//! Invio delle richieste HTTP dal backend (niente limiti CORS): variabili {{nome}} e :nome,
//! timeout, limite sulla dimensione della risposta, nessun redirect seguito. La richiesta esce
//! come quella del client HTTP di Node (stessi header, nello stesso ordine) e gli errori di rete
//! hanno gli stessi codici.

use base64::Engine;
use kelbo_ext::{Map, Value, json};
use regex::Regex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use url::Url;

pub const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024; // testo mostrato
pub const MAX_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024; // risposta binaria salvata come file
pub const DEFAULT_TIMEOUT_MS: u64 = 30000;

static VAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_.-]{0,63})\s*\}\}").unwrap());
// :nome (come nelle rotte Express) solo dopo un carattere che non sia lettera, cifra o ":":
// http://, localhost:3000, user:pass, "chiave":valore, 10:30 e :: restano come sono
static COLON_VAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^A-Za-z0-9_:]):([A-Za-z_][A-Za-z0-9_]{0,63})").unwrap());
static TEXT_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(text/|application/([A-Za-z0-9_.+-]*\+)?(json|xml|javascript|x-www-form-urlencoded|graphql|yaml|x-ndjson))|^$")
        .unwrap()
});

/// Variabili disponibili ({{nome}} e :nome)
pub type Vars = HashMap<String, String>;

/// Errore di invio: chiave del catalogo, parametri, stato HTTP
#[derive(Debug, Clone)]
pub struct SendError {
    pub key: &'static str,
    pub params: Value,
    pub status: u16,
}

impl SendError {
    pub fn new(key: &'static str, params: Value) -> Self {
        SendError {
            key,
            params,
            status: 400,
        }
    }
    pub fn with_status(key: &'static str, params: Value, status: u16) -> Self {
        SendError {
            key,
            params,
            status,
        }
    }
    pub fn to_error(&self) -> kelbo_ext::Error {
        kelbo_ext::Error::new(self.status, self.key, self.params.clone())
    }
}

/// `s.slice(from, to)` in unità UTF-16 (senza spezzare una coppia surrogata)
pub fn slice16(s: &str, from: usize, to: Option<usize>) -> String {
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

/// `JSON.stringify(v).slice(1, -1)`: il valore dentro una stringa JSON
pub fn json_inner(v: &str) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    s[1..s.len() - 1].to_string()
}

/// `encodeURIComponent`
pub fn encode_uri_component(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

const JSON_WORDS: [&str; 3] = ["true", "false", "null"]; // "ok":true nel JSON compatto non è una variabile

/// {{nome}} e :nome → valore; encode: trasformazione del valore (JSON, form…). {{nome}}
/// sconosciuto → errore; :nome sconosciuto resta com'è (può essere testo qualsiasi)
pub fn fill_with(
    text: &str,
    vars: &Vars,
    encode: &dyn Fn(&str) -> String,
) -> Result<String, SendError> {
    let mut out = String::new();
    let mut last = 0;
    for c in VAR_RE.captures_iter(text) {
        let m = c.get(0).expect("match");
        let Some(v) = vars.get(&c[1]) else {
            return Err(SendError::new("variable_unknown", json!({ "name": &c[1] })));
        };
        out.push_str(&text[last..m.start()]);
        out.push_str(&encode(v));
        last = m.end();
    }
    out.push_str(&text[last..]);
    let replaced = COLON_VAR_RE.replace_all(&out, |c: &regex::Captures| match vars.get(&c[2]) {
        Some(v) if !JSON_WORDS.contains(&&c[2]) => format!("{}{}", &c[1], encode(v)),
        _ => c[0].to_string(),
    });
    Ok(replaced.into_owned())
}

pub fn fill(text: &str, vars: &Vars) -> Result<String, SendError> {
    fill_with(text, vars, &|v| v.to_string())
}

/// `String.prototype.trim()` (spazi di JavaScript)
pub fn js_trim(s: &str) -> &str {
    kelbo_ext::js::trim(s)
}

/// Un parametro della query o un header: { name, value, enabled? }
#[derive(Debug, Clone)]
pub struct Pair {
    pub name: String,
    pub value: String,
    pub enabled: bool,
}

impl Pair {
    pub fn from_value(v: &Value) -> Pair {
        Pair {
            name: kelbo_ext::js::string_or_empty(v.get("name")),
            value: kelbo_ext::js::string_or_empty(v.get("value")),
            enabled: v.get("enabled") != Some(&Value::Bool(false)),
        }
    }
}

/// URL completo: variabili, poi i parametri della query (abilitati) codificati
pub fn build_url(url: &str, query: &[Pair], vars: &Vars) -> Result<Url, SendError> {
    let filled = js_trim(&fill(url, vars)?).to_string();
    let Ok(mut u) = Url::parse(&filled) else {
        return Err(SendError::new("url_invalid", json!({ "url": filled })));
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(SendError::new("url_protocol", json!({ "url": filled })));
    }
    // segmento del percorso ancora :nome (parametro di una rotta Express senza variabile)
    for seg in u.path().split('/') {
        if let Some(name) = seg.strip_prefix(':') {
            let mut ch = name.chars();
            if ch
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(SendError::new("param_unknown", json!({ "name": name })));
            }
        }
    }
    let mut added = vec![];
    for q in query {
        if !q.enabled || q.name.is_empty() {
            continue;
        }
        added.push((fill(&q.name, vars)?, fill(&q.value, vars)?));
    }
    if !added.is_empty() {
        // come URLSearchParams.append: la query viene riletta e riscritta tutta
        let mut pairs: Vec<(String, String)> = u.query_pairs().into_owned().collect();
        pairs.extend(added);
        u.set_query(None);
        u.query_pairs_mut().extend_pairs(pairs);
    }
    Ok(u)
}

/// `Object.keys(headers).some(h => h.toLowerCase() === name.toLowerCase())`
pub fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(h, _)| h.eq_ignore_ascii_case(name))
}

/// `headers[name] = value` di un oggetto JavaScript: stesso nome (esatto) sostituito al suo posto
pub fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    match headers.iter_mut().find(|(h, _)| h == name) {
        Some(h) => h.1 = value,
        None => headers.push((name.to_string(), value)),
    }
}

pub struct Req {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub struct Opts {
    pub timeout_ms: u64,
    pub max_bytes: usize,
    pub max_binary_bytes: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_bytes: MAX_RESPONSE_BYTES,
            max_binary_bytes: 0,
        }
    }
}

/// Risposta: { status, statusText, headers, ms, size, truncated, binary, json, body } e, per le
/// risposte binarie entro maxBinaryBytes, { base64, fileName }
pub struct Res {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub ms: f64,
    pub size: usize,
    pub truncated: bool,
    pub binary: bool,
    pub json: bool,
    pub body: Option<String>,
    pub file: Option<(String, String)>,
}

impl Res {
    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("status".into(), json!(self.status));
        m.insert("statusText".into(), json!(self.status_text));
        m.insert(
            "headers".into(),
            Value::Array(self.headers.iter().map(|(k, v)| json!([k, v])).collect()),
        );
        m.insert("ms".into(), kelbo_ext::js::num(self.ms));
        m.insert("size".into(), json!(self.size));
        m.insert("truncated".into(), json!(self.truncated));
        m.insert("binary".into(), json!(self.binary));
        m.insert("json".into(), json!(self.json));
        m.insert(
            "body".into(),
            self.body.as_ref().map(|b| json!(b)).unwrap_or(Value::Null),
        );
        if let Some((b64, name)) = &self.file {
            m.insert("base64".into(), json!(b64));
            m.insert("fileName".into(), json!(name));
        }
        m
    }
}

// metodi senza corpo per i quali Node non manda Content-Length: 0
fn no_default_body(method: &str) -> bool {
    matches!(
        method,
        "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE" | "CONNECT"
    )
}

/// Esegue la richiesta (nessun redirect, timeout su tutto)
pub fn execute(req: Req, opts: Opts) -> Result<Res, SendError> {
    let started = Instant::now();
    let timeout = Duration::from_millis(opts.timeout_ms);
    let (tx, rx) = std::sync::mpsc::channel();
    let deadline = started + timeout;
    let timeout_ms = opts.timeout_ms;
    std::thread::spawn(move || {
        let _ = tx.send(run(req, &opts, started, deadline));
    });
    match rx.recv_timeout(timeout) {
        Ok(r) => r,
        Err(_) => Err(SendError::with_status(
            "timeout",
            json!({ "seconds": (timeout_ms as f64 / 1000.0).round() as u64 }),
            504,
        )),
    }
}

fn network(error: String) -> SendError {
    SendError::with_status("network", json!({ "error": error }), 502)
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, SendError> {
    let addrs: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => vec![],
    };
    if addrs.is_empty() {
        return Err(network(format!("ENOTFOUND: getaddrinfo ENOTFOUND {host}")));
    }
    let mut first: Option<SendError> = None;
    for a in &addrs {
        let left = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        match TcpStream::connect_timeout(a, left) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => {
                let ip = match a {
                    SocketAddr::V4(v) => format!("{}:{}", v.ip(), v.port()),
                    SocketAddr::V6(v) => format!("{}:{}", v.ip(), v.port()),
                };
                let code = io_code(&e);
                let syscall = format!("{code}: connect {code} {ip}");
                first.get_or_insert(network(syscall));
            }
        }
    }
    Err(first.expect("errore"))
}

fn io_code(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => "ECONNREFUSED",
        ConnectionReset => "ECONNRESET",
        ConnectionAborted => "ECONNABORTED",
        TimedOut | WouldBlock => "ETIMEDOUT",
        HostUnreachable => "EHOSTUNREACH",
        NetworkUnreachable => "ENETUNREACH",
        AddrNotAvailable => "EADDRNOTAVAIL",
        PermissionDenied => "EACCES",
        BrokenPipe => "EPIPE",
        _ => "EIO",
    }
}

fn run(req: Req, opts: &Opts, started: Instant, deadline: Instant) -> Result<Res, SendError> {
    let url = &req.url;
    let https = url.scheme() == "https";
    let host = match url.host() {
        Some(url::Host::Ipv6(ip)) => ip.to_string(),
        Some(h) => h.to_string(),
        None => String::new(),
    };
    let port = url
        .port_or_known_default()
        .unwrap_or(if https { 443 } else { 80 });
    let tcp = connect(&host, port, deadline)?;
    let left = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    let _ = tcp.set_read_timeout(Some(left));
    let _ = tcp.set_write_timeout(Some(left));
    let mut stream: Box<dyn Stream> = if https {
        Box::new(crate::tls::connect(tcp, url.host())?)
    } else {
        Box::new(tcp)
    };

    // header come li manda Node: quelli dati, Host, Connection, Content-Length: 0
    let mut headers = req.headers.clone();
    let has_body = req.body_present();
    let body = req.body.unwrap_or_default();
    if has_body && !has_header(&headers, "content-length") {
        headers.push(("Content-Length".into(), body.len().to_string()));
    }
    if !has_header(&headers, "host") {
        let h = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or("")),
            None => url.host_str().unwrap_or("").to_string(),
        };
        headers.push(("Host".into(), h));
    }
    if !has_header(&headers, "connection") {
        headers.push(("Connection".into(), "keep-alive".into()));
    }
    if !has_body
        && !no_default_body(&req.method)
        && !has_header(&headers, "content-length")
        && !has_header(&headers, "transfer-encoding")
    {
        headers.push(("Content-Length".into(), "0".into()));
    }
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let mut head = format!("{} {target} HTTP/1.1\r\n", req.method);
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(&body);
    stream
        .write_all(&out)
        .and_then(|_| stream.flush())
        .map_err(|e| io_error(&e))?;
    read_response(&mut stream, &req.method, opts, started)
}

impl Req {
    fn body_present(&self) -> bool {
        self.body.is_some()
    }
}

fn io_error(e: &std::io::Error) -> SendError {
    if let Some(t) = e
        .get_ref()
        .and_then(|x| x.downcast_ref::<crate::tls::TlsFailure>())
    {
        return network(t.0.clone());
    }
    match e.kind() {
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset => {
            network("ECONNRESET: socket hang up".into())
        }
        _ => network(format!("{}: {e}", io_code(e))),
    }
}

/// Legge dallo stream finché la funzione dice basta: buffer con quanto letto
fn fill_until(
    s: &mut dyn Stream,
    buf: &mut Vec<u8>,
    done: &dyn Fn(&[u8]) -> bool,
) -> Result<bool, SendError> {
    let mut chunk = [0u8; 16384];
    while !done(buf) {
        match s.read(&mut chunk) {
            Ok(0) => return Ok(false),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    Ok(true)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

struct Collector {
    keep: usize,
    chunks: Vec<u8>,
    size: usize,
    truncated: bool,
    stop: bool,
}

impl Collector {
    fn push(&mut self, data: &[u8]) {
        self.size += data.len();
        let kept = self.chunks.len();
        if kept < self.keep {
            let part = &data[..data.len().min(self.keep - kept)];
            self.chunks.extend_from_slice(part);
            if part.len() < data.len() {
                self.truncated = true;
            }
        } else {
            self.truncated = true;
        }
        // risposta enorme: non serve leggerla tutta
        if self.size > self.keep.saturating_mul(4) {
            self.truncated = true;
            self.stop = true;
        }
    }
}

fn read_response(
    s: &mut dyn Stream,
    method: &str,
    opts: &Opts,
    started: Instant,
) -> Result<Res, SendError> {
    let mut buf = vec![];
    // risposte 1xx (100 Continue…) saltate
    let (status, status_text, headers, rest) = loop {
        let complete = fill_until(s, &mut buf, &|b| {
            find(b, b"\r\n\r\n").is_some() || find(b, b"\n\n").is_some()
        })?;
        if !complete {
            return Err(network("ECONNRESET: socket hang up".into()));
        }
        let mut hdrs = [httparse::EMPTY_HEADER; 256];
        let mut r = httparse::Response::new(&mut hdrs);
        let n = match r.parse(&buf) {
            Ok(httparse::Status::Complete(n)) => n,
            Ok(httparse::Status::Partial) => {
                return Err(network(
                    "HPE_HEADER_OVERFLOW: Parse Error: Header overflow".into(),
                ));
            }
            Err(httparse::Error::Version) => {
                return Err(network(
                    "HPE_INVALID_CONSTANT: Parse Error: Expected HTTP/, RTSP/ or ICE/".into(),
                ));
            }
            Err(httparse::Error::TooManyHeaders) => {
                return Err(network(
                    "HPE_HEADER_OVERFLOW: Parse Error: Header overflow".into(),
                ));
            }
            Err(e) => {
                return Err(network(format!(
                    "HPE_INVALID_HEADER_TOKEN: Parse Error: {e}"
                )));
            }
        };
        let code = r.code.unwrap_or(0);
        let reason = r.reason.unwrap_or("").to_string();
        let list: Vec<(String, String)> = r
            .headers
            .iter()
            .map(|h| {
                (
                    h.name.to_string(),
                    String::from_utf8_lossy(h.value).trim().to_string(),
                )
            })
            .collect();
        let rest = buf[n..].to_vec();
        if (100..200).contains(&code) && code != 101 {
            buf = rest;
            continue;
        }
        break (code, reason, list, rest);
    };
    let get = |n: &str| {
        headers
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    };
    let keep = opts.max_bytes.max(opts.max_binary_bytes);
    let mut col = Collector {
        keep,
        chunks: vec![],
        size: 0,
        truncated: false,
        stop: false,
    };
    let no_body = method == "HEAD" || status == 204 || status == 304;
    if !no_body {
        let chunked =
            get("transfer-encoding").is_some_and(|t| t.to_lowercase().contains("chunked"));
        let length = get("content-length").and_then(|l| l.trim().parse::<usize>().ok());
        if chunked {
            read_chunked(s, rest, &mut col)?;
        } else if let Some(len) = length {
            let mut got = rest;
            got.truncate(len);
            let mut read = got.len();
            col.push(&got);
            let mut chunk = vec![0u8; 65536];
            while read < len && !col.stop {
                match s.read(&mut chunk) {
                    Ok(0) => return Err(network("aborted".into())),
                    Ok(n) => {
                        let n = n.min(len - read);
                        read += n;
                        col.push(&chunk[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(io_error(&e)),
                }
            }
        } else {
            col.push(&rest);
            let mut chunk = vec![0u8; 65536];
            while !col.stop {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => col.push(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(io_error(&e)),
                }
            }
        }
    }
    let mut data = col.chunks;
    let mut truncated = col.truncated;
    let t = get("content-type").unwrap_or_default();
    let t = t.split(';').next().unwrap_or("").trim().to_string();
    let binary = !TEXT_TYPE_RE.is_match(&t) || (t.is_empty() && data.contains(&0));
    if !binary && data.len() > opts.max_bytes {
        data.truncate(opts.max_bytes);
        truncated = true;
    }
    let text = (!binary).then(|| String::from_utf8_lossy(&data).into_owned());
    let file = (binary && opts.max_binary_bytes > 0 && !truncated && !data.is_empty()).then(|| {
        (
            base64::engine::general_purpose::STANDARD.encode(&data),
            crate::mime::file_name_of(&headers),
        )
    });
    let json = text.as_ref().is_some_and(|tx| {
        t.to_lowercase().contains("json") && serde_json::from_str::<Value>(tx).is_ok()
    });
    Ok(Res {
        status,
        status_text: status_text.clone(),
        headers,
        ms: started.elapsed().as_nanos() as f64 / 1e6,
        size: col.size,
        truncated,
        binary,
        json,
        body: text,
        file,
    })
}

fn read_chunked(s: &mut dyn Stream, rest: Vec<u8>, col: &mut Collector) -> Result<(), SendError> {
    let mut buf = rest;
    loop {
        if col.stop {
            return Ok(());
        }
        if !fill_until(s, &mut buf, &|b| find(b, b"\r\n").is_some())? {
            return Err(network("aborted".into()));
        }
        let i = find(&buf, b"\r\n").expect("riga");
        let line = String::from_utf8_lossy(&buf[..i]).to_string();
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(
            |_| {
                network(
                    "HPE_INVALID_CHUNK_SIZE: Parse Error: Invalid character in chunk size".into(),
                )
            },
        )?;
        buf.drain(..i + 2);
        if size == 0 {
            return Ok(());
        }
        let need = size + 2;
        if !fill_until(s, &mut buf, &|b| b.len() >= need)? {
            return Err(network("aborted".into()));
        }
        col.push(&buf[..size]);
        buf.drain(..need);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vars {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn variabili() {
        let v = vars(&[("id", "7"), ("baseUrl", "http://h:3000"), ("true", "x")]);
        assert_eq!(
            fill("{{baseUrl}}/u/:id?x=10:30", &v).unwrap(),
            "http://h:3000/u/7?x=10:30"
        );
        assert_eq!(
            fill(r#"{"ok":true,"id"::id}"#, &v).unwrap(),
            r#"{"ok":true,"id"::id}"#
        );
        assert_eq!(fill(r#"{"a": :id}"#, &v).unwrap(), r#"{"a": 7}"#);
        assert_eq!(fill("{{ nope }}", &v).unwrap_err().key, "variable_unknown");
        assert_eq!(json_inner("a\"b\n\u{1}"), "a\\\"b\\n\\u0001");
        assert_eq!(encode_uri_component("a b&c/é"), "a%20b%26c%2F%C3%A9");
    }

    // i casi di tests/vars.test.js della versione JavaScript
    #[test]
    fn variabili_come_express() {
        let v = vars(&[
            ("baseUrl", "http://localhost:3000"),
            ("id", "42"),
            ("user", "ada"),
            ("true", "X"),
            ("site_id", "15"),
        ]);
        assert_eq!(
            fill("{{baseUrl}}/users/:id", &v).unwrap(),
            "http://localhost:3000/users/42"
        );
        assert_eq!(
            fill("/a/:id/b?x=:id&y={{ id }}", &v).unwrap(),
            "/a/42/b?x=42&y=42"
        );
        assert_eq!(
            fill(r#"{"id": :id, "site": :site_id, "u": ":user"}"#, &v).unwrap(),
            r#"{"id": 42, "site": 15, "u": "ada"}"#
        );
        assert_eq!(fill("Bearer :user", &v).unwrap(), "Bearer ada");
        assert_eq!(fill(":id", &v).unwrap(), "42");
        let q = vars(&[("user", "a\"b")]);
        assert_eq!(
            fill_with(r#"{"q": ":user"}"#, &q, &json_inner).unwrap(),
            r#"{"q": "a\"b"}"#
        );
        for text in [
            "http://localhost:3000",
            "user:pass",
            "10:30",
            "a::id",
            "x:id",
            "\"ok\":true",
            ":missing",
            "C:\\temp",
        ] {
            assert_eq!(fill(text, &v).unwrap(), text, "{text}");
        }
        let e = fill("{{nope}}", &v).unwrap_err();
        assert_eq!(
            (e.key, e.params["name"].as_str()),
            ("variable_unknown", Some("nope"))
        );
        let by = [Pair {
            name: "by".into(),
            value: ":user".into(),
            enabled: true,
        }];
        assert_eq!(
            build_url("{{baseUrl}}/users/:id/posts", &by, &v)
                .unwrap()
                .as_str(),
            "http://localhost:3000/users/42/posts?by=ada"
        );
        let e = build_url("{{baseUrl}}/users/:userId", &[], &v).unwrap_err();
        assert_eq!(
            (e.key, e.params["name"].as_str()),
            ("param_unknown", Some("userId"))
        );
        assert_eq!(
            build_url("{{baseUrl}}/time/10:30", &[], &v).unwrap().path(),
            "/time/10:30"
        );
        assert_eq!(
            build_url("{{baseUrl}}/a:b", &[], &v).unwrap().path(),
            "/a:b"
        );
    }

    #[test]
    fn url() {
        let v = vars(&[("id", "7")]);
        let q = |n: &str, val: &str| Pair {
            name: n.into(),
            value: val.into(),
            enabled: true,
        };
        let u = build_url(" http://h/a/:id?x=%7e&y=a b", &[q("z", "1 2&")], &v).unwrap();
        assert_eq!(u.as_str(), "http://h/a/7?x=%7E&y=a+b&z=1+2%26");
        assert_eq!(
            build_url("http://h/a/:nope", &[], &v).unwrap_err().key,
            "param_unknown"
        );
        assert_eq!(
            build_url("ftp://h/", &[], &v).unwrap_err().key,
            "url_protocol"
        );
        assert_eq!(build_url("nope", &[], &v).unwrap_err().key, "url_invalid");
        assert_eq!(
            build_url("http://h/?a=%7e", &[], &v).unwrap().as_str(),
            "http://h/?a=%7e"
        );
        let ab = [q("a", "b")];
        assert_eq!(
            build_url("http://h/?", &[], &v).unwrap().as_str(),
            "http://h/?"
        );
        assert_eq!(
            build_url("http://h/#f", &ab, &v).unwrap().as_str(),
            "http://h/?a=b#f"
        );
        assert_eq!(
            build_url("http://h/?#f", &ab, &v).unwrap().as_str(),
            "http://h/?a=b#f"
        );
        assert_eq!(
            build_url("HTTP://User:p@Ex.com:80/%7e/./a/../b c?q=é#x y", &[], &v)
                .unwrap()
                .as_str(),
            "http://User:p@ex.com/%7e/b%20c?q=%C3%A9#x%20y"
        );
        assert_eq!(
            build_url("http://h?a&b=&c=%zz", &[q("é", "*~")], &v)
                .unwrap()
                .as_str(),
            "http://h/?a=&b=&c=%25zz&%C3%A9=*%7E"
        );
    }
}
