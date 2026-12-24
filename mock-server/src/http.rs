//! Il server HTTP/1.1 di un mock, con le regole di `http.createServer` di Node (22) dove si
//! vedono: header ricevuti con le maiuscole e nell'ordine originali (`rawHeaders`), risposta con
//! gli header della rotta nell'ordine dato, poi `Date`, `Connection` (`Keep-Alive: timeout=5`)
//! e il corpo a blocchi (chunked) se la rotta non dà la lunghezza; niente corpo per HEAD, 204 e
//! 304; connessione chiusa per HTTP/1.0 o `Connection: close`; 6 s di attesa tra le richieste.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Header ricevuti oltre questa dimensione: 431 (`--max-http-header-size` di Node)
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// `keepAliveTimeout` (5 s, annunciato in `Keep-Alive`) più il margine di Node (1 s)
const KEEP_ALIVE: Duration = Duration::from_secs(6);
const HEADERS_TIMEOUT: Duration = Duration::from_secs(60);

/// I metodi che il parser di Node accetta (`http.METHODS`)
const METHODS: [&str; 35] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
    "UNSUBSCRIBE",
];

/// `http.STATUS_CODES`
fn reason(code: u16) -> &'static str {
    match code {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a Teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        509 => "Bandwidth Limit Exceeded",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => "unknown",
    }
}

/// Una richiesta ricevuta
pub struct Incoming {
    pub method: String,
    pub target: String,
    /// `rawHeaders` a coppie (testo latin1, come Node)
    pub headers: Vec<(String, String)>,
    /// i primi `keep` byte del corpo
    pub body: Vec<u8>,
    /// dimensione letta del corpo (si smette oltre `max_body`)
    pub size: usize,
    /// corpo oltre `max_body`: la connessione si chiude senza risposta (come Node quando il
    /// gestore smette di leggere)
    pub too_big: bool,
}

/// `req.headers[name]`: i doppioni uniti con ", " (il primo per quelli che Node scarta)
impl Incoming {
    pub fn header(&self, name: &str) -> Option<String> {
        const FIRST: [&str; 18] = [
            "age",
            "authorization",
            "content-length",
            "content-type",
            "etag",
            "expires",
            "from",
            "host",
            "if-modified-since",
            "if-unmodified-since",
            "last-modified",
            "location",
            "max-forwards",
            "proxy-authorization",
            "referer",
            "retry-after",
            "server",
            "user-agent",
        ];
        let mut values = self
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str());
        if FIRST.contains(&name) {
            return values.next().map(str::to_string);
        }
        let all: Vec<&str> = values.collect();
        let sep = if name == "cookie" { "; " } else { ", " };
        (!all.is_empty()).then(|| all.join(sep))
    }
}

/// La risposta del gestore (`writeHead(status, headers)` + `end(body)`)
pub struct Outgoing {
    pub status: u16,
    /// testo dello stato di questo codice (Node lo tiene dal primo `writeHead`)
    pub reason_of: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub type Handler = Arc<dyn Fn(&Incoming) -> Option<Outgoing> + Send + Sync>;

pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    conns: Arc<Mutex<HashMap<u64, TcpStream>>>,
}

/// In ascolto su 127.0.0.1:port; `keep` e `max_body` per il corpo delle richieste
pub fn listen(port: u16, keep: usize, max_body: usize, handler: Handler) -> io::Result<Server> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let stop = Arc::new(AtomicBool::new(false));
    let conns: Arc<Mutex<HashMap<u64, TcpStream>>> = Arc::default();
    let (s, c) = (stop.clone(), conns.clone());
    let next = AtomicU64::new(1);
    let accept = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if s.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let id = next.fetch_add(1, Ordering::SeqCst);
            if let Ok(clone) = stream.try_clone() {
                c.lock().expect("connessioni").insert(id, clone);
            }
            let (h, c) = (handler.clone(), c.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &h, keep, max_body);
                c.lock().expect("connessioni").remove(&id);
            });
        }
    });
    Ok(Server {
        port,
        stop,
        accept: Some(accept),
        conns,
    })
}

impl Server {
    /// `server.close()` e via le connessioni aperte (keep-alive dei browser): la porta si
    /// libera subito
    pub fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // sveglia accept(): il thread vede stop e chiude il listener
        let _ = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_secs(1),
        );
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
        for (_, s) in self.conns.lock().expect("connessioni").drain() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Conn {
    /// Altri byte nel buffer; false a connessione chiusa o scaduta
    fn fill(&mut self) -> bool {
        let mut tmp = [0u8; 16384];
        match self.stream.read(&mut tmp) {
            Ok(0) | Err(_) => false,
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                true
            }
        }
    }

    /// Una riga (senza CRLF) dal buffer
    fn line(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let l = self.buf[..i].to_vec();
                self.buf.drain(..i + 2);
                return Some(l);
            }
            if self.buf.len() > MAX_HEADER_BYTES || !self.fill() {
                return None;
            }
        }
    }

    /// `n` byte del corpo: i primi in `body` fino a `keep`; false se la connessione cade
    fn take(&mut self, mut n: usize, body: &mut Vec<u8>, keep: usize) -> bool {
        while n > 0 {
            if self.buf.is_empty() && !self.fill() {
                return false;
            }
            let k = n.min(self.buf.len());
            let room = keep.saturating_sub(body.len()).min(k);
            body.extend_from_slice(&self.buf[..room]);
            self.buf.drain(..k);
            n -= k;
        }
        true
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

fn write_simple(stream: &mut TcpStream, status: &str) {
    let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").as_bytes());
    let _ = stream.flush();
}

fn serve(stream: TcpStream, handler: &Handler, keep: usize, max_body: usize) -> io::Result<()> {
    let mut c = Conn {
        stream,
        buf: Vec::new(),
    };
    loop {
        // tra una richiesta e l'altra al massimo 5 s (keepAliveTimeout)
        c.stream.set_read_timeout(Some(KEEP_ALIVE))?;
        let head_len = loop {
            if !c.buf.is_empty() {
                c.stream.set_read_timeout(Some(HEADERS_TIMEOUT))?;
            }
            let mut headers = [httparse::EMPTY_HEADER; 256];
            let mut req = httparse::Request::new(&mut headers);
            match req.parse(&c.buf) {
                Ok(httparse::Status::Complete(n)) => break n,
                Ok(httparse::Status::Partial) => {
                    if c.buf.len() > MAX_HEADER_BYTES {
                        write_simple(&mut c.stream, "431 Request Header Fields Too Large");
                        return Ok(());
                    }
                    if !c.fill() {
                        return Ok(());
                    }
                }
                Err(httparse::Error::TooManyHeaders) => {
                    write_simple(&mut c.stream, "431 Request Header Fields Too Large");
                    return Ok(());
                }
                Err(_) => {
                    write_simple(&mut c.stream, "400 Bad Request");
                    return Ok(());
                }
            }
        };
        let mut headers = [httparse::EMPTY_HEADER; 256];
        let mut req = httparse::Request::new(&mut headers);
        let _ = req.parse(&c.buf);
        let method = req.method.unwrap_or("").to_string();
        let target = req.path.unwrap_or("/").to_string();
        let version = req.version.unwrap_or(1);
        let raw: Vec<(String, String)> = req
            .headers
            .iter()
            .map(|h| {
                let v = latin1(h.value);
                (h.name.to_string(), v.trim_matches([' ', '\t']).to_string())
            })
            .collect();
        c.buf.drain(..head_len);
        if !METHODS.contains(&method.as_str()) {
            write_simple(&mut c.stream, "400 Bad Request");
            return Ok(());
        }
        if method == "CONNECT" {
            // nessun gestore di "connect": Node chiude la connessione
            return Ok(());
        }
        let mut inc = Incoming {
            method,
            target,
            headers: raw,
            body: Vec::new(),
            size: 0,
            too_big: false,
        };
        let te = inc
            .header("transfer-encoding")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let chunked = te
            .split(',')
            .next_back()
            .is_some_and(|t| t.trim() == "chunked");
        let length = inc.header("content-length");
        let has_body = chunked || length.as_deref().is_some_and(|l| l != "0");
        if has_body
            && inc
                .header("expect")
                .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
        {
            c.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut body = Vec::new();
        if chunked {
            loop {
                let Some(line) = c.line() else { return Ok(()) };
                let hex = latin1(&line);
                let hex = hex.split(';').next().unwrap_or("").trim();
                let Ok(n) = usize::from_str_radix(hex, 16) else {
                    write_simple(&mut c.stream, "400 Bad Request");
                    return Ok(());
                };
                if n == 0 {
                    // trailer fino alla riga vuota
                    loop {
                        match c.line() {
                            Some(l) if l.is_empty() => break,
                            Some(_) => {}
                            None => return Ok(()),
                        }
                    }
                    break;
                }
                inc.size += n;
                if inc.size > max_body {
                    inc.too_big = true;
                    break;
                }
                if !c.take(n, &mut body, keep) || c.line().is_none() {
                    return Ok(());
                }
            }
        } else if let Some(l) = &length {
            let Ok(n) = l.trim().parse::<usize>() else {
                write_simple(&mut c.stream, "400 Bad Request");
                return Ok(());
            };
            let read = n.min(max_body + 1);
            inc.size = read;
            if !c.take(read, &mut body, keep) {
                return Ok(());
            }
            inc.too_big = n > max_body;
        }
        inc.body = body;
        let conn_header = inc
            .header("connection")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut keep_alive = version == 1 && !conn_header.split(',').any(|t| t.trim() == "close");
        let Some(out) = handler(&inc) else {
            return Ok(());
        };
        if inc.too_big {
            return Ok(());
        }
        keep_alive =
            write_response(&mut c.stream, &inc.method, version, keep_alive, &out)? && keep_alive;
        if !keep_alive {
            let _ = c.stream.shutdown(Shutdown::Both);
            return Ok(());
        }
    }
}

/// La risposta come la scrive Node; false se la connessione va chiusa dopo
fn write_response(
    stream: &mut TcpStream,
    method: &str,
    version: u8,
    keep_alive: bool,
    out: &Outgoing,
) -> io::Result<bool> {
    let mut keep_alive = keep_alive;
    let mut head: Vec<u8> =
        format!("HTTP/1.1 {} {}\r\n", out.status, reason(out.reason_of)).into_bytes();
    let has = |n: &str| out.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    for (k, v) in &out.headers {
        head.extend_from_slice(k.as_bytes());
        head.extend_from_slice(b": ");
        head.extend(v.chars().map(|c| c as u32 as u8));
        head.extend_from_slice(b"\r\n");
        if k.eq_ignore_ascii_case("connection") && v.to_ascii_lowercase().contains("close") {
            keep_alive = false;
        }
    }
    if !has("date") {
        head.extend_from_slice(
            format!(
                "Date: {}\r\n",
                httpdate::fmt_http_date(std::time::SystemTime::now())
            )
            .as_bytes(),
        );
    }
    let with_body = method != "HEAD" && !matches!(out.status, 100..=199 | 204 | 304);
    let fixed = has("content-length") || has("transfer-encoding");
    // HTTP/1.0 senza lunghezza: la fine del corpo è la chiusura
    if version == 0 {
        keep_alive = false;
    }
    if !has("connection") {
        head.extend_from_slice(if keep_alive {
            b"Connection: keep-alive\r\nKeep-Alive: timeout=5\r\n" as &[u8]
        } else {
            b"Connection: close\r\n"
        });
    }
    let chunked = with_body && !fixed && version == 1;
    if chunked {
        head.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
    }
    head.extend_from_slice(b"\r\n");
    if with_body {
        let b = out.body.as_bytes();
        if chunked {
            if !b.is_empty() {
                head.extend_from_slice(format!("{:x}\r\n", b.len()).as_bytes());
                head.extend_from_slice(b);
                head.extend_from_slice(b"\r\n");
            }
            head.extend_from_slice(b"0\r\n\r\n");
        } else {
            head.extend_from_slice(b);
        }
    }
    stream.write_all(&head)?;
    stream.flush()?;
    Ok(keep_alive)
}
