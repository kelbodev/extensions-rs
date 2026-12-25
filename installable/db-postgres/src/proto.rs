//! Un client del protocollo di PostgreSQL (versione 3), senza TLS come la connessione di `pg`
//! nella versione JavaScript: avvio con password in chiaro, MD5 o SCRAM-SHA-256, query semplici
//! (più istruzioni) ed estese (parametri, portali letti a blocchi come `pg-cursor`). I valori
//! arrivano come testo, convertiti poi come `pg-types` (`types.rs`); gli errori hanno i
//! messaggi e i codici di `pg` e di Node.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use md5::Md5;
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Errore come lo dà `pg`: del server (`message`, `detail`, `code` SQLSTATE) o della rete
/// (`code` di Node, `ECONNREFUSED`)
#[derive(Debug, Clone)]
pub struct PgError {
    pub message: String,
    pub detail: Option<String>,
    pub code: Option<String>,
}

impl PgError {
    pub fn new(message: impl Into<String>, code: Option<&str>) -> PgError {
        PgError {
            message: message.into(),
            detail: None,
            code: code.map(str::to_string),
        }
    }
}

pub type Result<T> = std::result::Result<T, PgError>;

/// Una colonna del risultato (RowDescription)
#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub table: u32,
    pub column: i16,
    pub type_oid: u32,
}

/// Un risultato: colonne, righe (valori come testo, None = NULL), comando e righe toccate
#[derive(Debug, Clone, Default)]
pub struct PgResult {
    pub fields: Vec<Field>,
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    /// la prima parola del tag (`INSERT`, `CREATE`…), come `result.command` di pg
    pub command: Option<String>,
    pub row_count: Option<u64>,
}

/// Un parametro: testo (formato 0) o byte (formato 1), come prepareValue di pg
#[derive(Debug, Clone)]
pub enum Param {
    Null,
    Text(String),
    Bytes(Vec<u8>),
}

pub struct Options {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
    /// None: nessun limite (connectionTimeoutMillis 0)
    pub connect_timeout: Option<Duration>,
    /// parametri dell'avvio dopo user e database (application_name, statement_timeout)
    pub startup: Vec<(String, String)>,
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

fn terminated() -> PgError {
    PgError::new("Connection terminated unexpectedly", None)
}

fn timeout_expired() -> PgError {
    PgError::new("timeout expired", None)
}

/// Connessione TCP con gli errori di Node (`connect ECONNREFUSED 127.0.0.1:5432`)
fn tcp(host: &str, port: u16, deadline: Option<Instant>) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map(|a| a.collect())
        .unwrap_or_default();
    if addrs.is_empty() {
        return Err(PgError::new(
            format!("getaddrinfo ENOTFOUND {host}"),
            Some("ENOTFOUND"),
        ));
    }
    let mut first: Option<PgError> = None;
    for a in &addrs {
        let r = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(timeout_expired());
                }
                TcpStream::connect_timeout(a, left)
            }
            None => TcpStream::connect(a),
        };
        match r {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => {
                let code = io_code(&e);
                if code == "ETIMEDOUT" && deadline.is_some() {
                    return Err(timeout_expired());
                }
                let ip = match a {
                    SocketAddr::V4(v) => format!("{}:{}", v.ip(), v.port()),
                    SocketAddr::V6(v) => format!("{}:{}", v.ip(), v.port()),
                };
                first.get_or_insert(PgError::new(format!("connect {code} {ip}"), Some(code)));
            }
        }
    }
    Err(first.unwrap_or_else(timeout_expired))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn md5_hex(parts: &[&[u8]]) -> String {
    let mut h = Md5::new();
    for p in parts {
        h.update(p);
    }
    hex(&h.finalize())
}

fn sha256(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut k = if key.len() > 64 {
        sha256(key)
    } else {
        key.to_vec()
    };
    k.resize(64, 0);
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let inner = sha256(&[ipad, msg.to_vec()].concat());
    sha256(&[opad, inner].concat())
}

fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut u = hmac(password, &[salt, &1u32.to_be_bytes()].concat());
    let mut out = u.clone();
    for _ in 1..iterations {
        u = hmac(password, &u);
        for (o, x) in out.iter_mut().zip(&u) {
            *o ^= x;
        }
    }
    out
}

fn sasl_err(m: &str) -> PgError {
    PgError::new(format!("SASL: {m}"), None)
}

/// Messaggi del client: tipo, lunghezza, corpo
struct Out(Vec<u8>);

impl Out {
    fn new() -> Out {
        Out(Vec::new())
    }
    fn msg(&mut self, kind: u8, body: &[u8]) {
        self.0.push(kind);
        self.0
            .extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        self.0.extend_from_slice(body);
    }
}

fn cstr(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}

/// Un messaggio del server
struct Msg {
    kind: u8,
    body: Vec<u8>,
}

struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.b.get(self.i).copied().unwrap_or(0);
        self.i += 1;
        v
    }
    fn i16(&mut self) -> i16 {
        let v = self
            .b
            .get(self.i..self.i + 2)
            .map_or(0, |s| i16::from_be_bytes([s[0], s[1]]));
        self.i += 2;
        v
    }
    fn i32(&mut self) -> i32 {
        let v = self
            .b
            .get(self.i..self.i + 4)
            .map_or(0, |s| i32::from_be_bytes([s[0], s[1], s[2], s[3]]));
        self.i += 4;
        v
    }
    fn cstr(&mut self) -> String {
        let rest = self.b.get(self.i..).unwrap_or(&[]);
        let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let s = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.i += end + 1;
        s
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let v = self
            .b
            .get(self.i..self.i + n)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        self.i += n;
        v
    }
}

/// ErrorResponse → errore di pg (`message`, `detail`, `code`)
fn error_of(body: &[u8]) -> PgError {
    let mut c = Cursor { b: body, i: 0 };
    let mut e = PgError::new("", None);
    loop {
        let k = c.u8();
        if k == 0 {
            break;
        }
        let v = c.cstr();
        match k {
            b'M' => e.message = v,
            b'D' => e.detail = Some(v),
            b'C' => e.code = Some(v),
            _ => {}
        }
    }
    e
}

fn fields_of(body: &[u8]) -> Vec<Field> {
    let mut c = Cursor { b: body, i: 0 };
    let n = c.i16().max(0) as usize;
    (0..n)
        .map(|_| {
            let name = c.cstr();
            let table = c.i32() as u32;
            let column = c.i16();
            let type_oid = c.i32() as u32;
            c.i16();
            c.i32();
            c.i16();
            Field {
                name,
                table,
                column,
                type_oid,
            }
        })
        .collect()
}

fn row_of(body: &[u8]) -> Vec<Option<Vec<u8>>> {
    let mut c = Cursor { b: body, i: 0 };
    let n = c.i16().max(0) as usize;
    (0..n)
        .map(|_| {
            let len = c.i32();
            if len < 0 {
                None
            } else {
                Some(c.bytes(len as usize))
            }
        })
        .collect()
}

/// CommandComplete: `/^([A-Za-z]+)(?: (\d+))?(?: (\d+))?/` di pg
fn complete(tag: &str, r: &mut PgResult) {
    let word: String = tag
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if word.is_empty() {
        return;
    }
    let nums: Vec<u64> = tag[word.len()..]
        .split(' ')
        .skip(1)
        .take(2)
        .map_while(|p| {
            if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                p.parse().ok()
            } else {
                None
            }
        })
        .collect();
    r.row_count = nums.last().copied();
    r.command = Some(word);
}

/// Una riga: valori come testo, None = NULL
pub type Row = Vec<Option<Vec<u8>>>;

/// Chi riceve lo stream: prima le colonne (`Some(fields)`, None), poi le righe (None, `Some(row)`)
pub type StreamSink<'a> = dyn FnMut(Option<&[Field]>, Option<Row>) -> bool + 'a;

pub struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    /// la connessione non si può più usare (rete, protocollo)
    pub broken: bool,
}

impl Conn {
    pub fn connect(o: &Options) -> Result<Conn> {
        let deadline = o.connect_timeout.map(|t| Instant::now() + t);
        let stream = tcp(&o.host, o.port, deadline)?;
        let writer = stream
            .try_clone()
            .map_err(|e| PgError::new(e.to_string(), Some(io_code(&e))))?;
        let mut c = Conn {
            reader: BufReader::new(stream),
            writer,
            broken: false,
        };
        c.startup(o, deadline).inspect_err(|_| c.close())?;
        let _ = c.reader.get_ref().set_read_timeout(None);
        Ok(c)
    }

    pub fn close(&mut self) {
        if !self.broken {
            let mut out = Out::new();
            out.msg(b'X', &[]);
            let _ = self.writer.write_all(&out.0);
        }
        self.broken = true;
        let _ = self.writer.shutdown(std::net::Shutdown::Both);
    }

    fn send(&mut self, out: Out) -> Result<()> {
        if let Err(e) = self.writer.write_all(&out.0) {
            self.broken = true;
            return Err(PgError::new(
                format!("write {}", io_code(&e)),
                Some(io_code(&e)),
            ));
        }
        Ok(())
    }

    fn read(&mut self, deadline: Option<Instant>) -> Result<Msg> {
        if let Some(d) = deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.broken = true;
                return Err(timeout_expired());
            }
            let _ = self.reader.get_ref().set_read_timeout(Some(left));
        }
        let mut head = [0u8; 5];
        self.read_exact(&mut head, deadline)?;
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut body = vec![0u8; len.saturating_sub(4)];
        self.read_exact(&mut body, deadline)?;
        Ok(Msg {
            kind: head[0],
            body,
        })
    }

    fn read_exact(&mut self, buf: &mut [u8], deadline: Option<Instant>) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.reader.read(&mut buf[done..]) {
                Ok(0) => {
                    self.broken = true;
                    return Err(terminated());
                }
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e)
                    if deadline.is_some()
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                {
                    self.broken = true;
                    return Err(timeout_expired());
                }
                Err(e) => {
                    self.broken = true;
                    let code = io_code(&e);
                    return Err(PgError::new(format!("read {code}"), Some(code)));
                }
            }
        }
        Ok(())
    }

    fn startup(&mut self, o: &Options, deadline: Option<Instant>) -> Result<()> {
        let mut body = 196608u32.to_be_bytes().to_vec();
        cstr(&mut body, "user");
        cstr(&mut body, &o.user);
        cstr(&mut body, "database");
        cstr(&mut body, &o.database);
        for (k, v) in &o.startup {
            cstr(&mut body, k);
            cstr(&mut body, v);
        }
        body.push(0);
        let mut first = ((body.len() + 4) as u32).to_be_bytes().to_vec();
        first.extend(body);
        self.send(Out(first))?;
        let mut scram: Option<(String, String)> = None; // (nonce del client, client-first-bare)
        let mut server_sig: Option<Vec<u8>> = None;
        loop {
            let m = self.read(deadline)?;
            match m.kind {
                b'R' => {
                    let mut c = Cursor { b: &m.body, i: 0 };
                    match c.i32() {
                        0 => {}
                        3 => {
                            let pw = self.password(o, false)?;
                            let mut b = vec![];
                            cstr(&mut b, &pw);
                            let mut out = Out::new();
                            out.msg(b'p', &b);
                            self.send(out)?;
                        }
                        5 => {
                            let salt = c.bytes(4);
                            let pw = self.password(o, false)?;
                            let inner = md5_hex(&[pw.as_bytes(), o.user.as_bytes()]);
                            let h = format!("md5{}", md5_hex(&[inner.as_bytes(), &salt]));
                            let mut b = vec![];
                            cstr(&mut b, &h);
                            let mut out = Out::new();
                            out.msg(b'p', &b);
                            self.send(out)?;
                        }
                        10 => {
                            let mut mechs = vec![];
                            loop {
                                let s = c.cstr();
                                if s.is_empty() {
                                    break;
                                }
                                mechs.push(s);
                            }
                            if !mechs.iter().any(|m| m == "SCRAM-SHA-256") {
                                return Err(sasl_err(
                                    "Only mechanism(s) SCRAM-SHA-256 are supported",
                                ));
                            }
                            let mut raw = [0u8; 18];
                            getrandom::fill(&mut raw)
                                .map_err(|e| PgError::new(e.to_string(), None))?;
                            let nonce = B64.encode(raw);
                            let bare = format!("n=*,r={nonce}");
                            let msg = format!("n,,{bare}");
                            let mut b = vec![];
                            cstr(&mut b, "SCRAM-SHA-256");
                            b.extend_from_slice(&(msg.len() as i32).to_be_bytes());
                            b.extend_from_slice(msg.as_bytes());
                            let mut out = Out::new();
                            out.msg(b'p', &b);
                            self.send(out)?;
                            scram = Some((nonce, bare));
                        }
                        11 => {
                            let Some((nonce, bare)) = scram.clone() else {
                                return Err(sasl_err("Last message was not SASLInitialResponse"));
                            };
                            let pw = self.password(o, true)?;
                            let data = String::from_utf8_lossy(&m.body[4..]).into_owned();
                            let attr = |k: &str| {
                                data.split(',')
                                    .find_map(|p| p.strip_prefix(&format!("{k}=")))
                                    .map(str::to_string)
                            };
                            let r = attr("r").ok_or_else(|| {
                                sasl_err("SCRAM-SERVER-FIRST-MESSAGE: nonce missing")
                            })?;
                            if !r.starts_with(&nonce) {
                                return Err(sasl_err(
                                    "SCRAM-SERVER-FIRST-MESSAGE: server nonce does not start with client nonce",
                                ));
                            }
                            let salt =
                                attr("s").and_then(|s| B64.decode(s).ok()).ok_or_else(|| {
                                    sasl_err("SCRAM-SERVER-FIRST-MESSAGE: salt missing")
                                })?;
                            let iterations: u32 =
                                attr("i").and_then(|i| i.parse().ok()).ok_or_else(|| {
                                    sasl_err("SCRAM-SERVER-FIRST-MESSAGE: iteration missing")
                                })?;
                            let salted = pbkdf2(pw.as_bytes(), &salt, iterations);
                            let client_key = hmac(&salted, b"Client Key");
                            let stored = sha256(&client_key);
                            let without_proof = format!("c=biws,r={r}");
                            let auth = format!("{bare},{data},{without_proof}");
                            let sig = hmac(&stored, auth.as_bytes());
                            let proof: Vec<u8> =
                                client_key.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
                            let server_key = hmac(&salted, b"Server Key");
                            server_sig = Some(hmac(&server_key, auth.as_bytes()));
                            let msg = format!("{without_proof},p={}", B64.encode(proof));
                            let mut out = Out::new();
                            out.msg(b'p', msg.as_bytes());
                            self.send(out)?;
                        }
                        12 => {
                            let data = String::from_utf8_lossy(&m.body[4..]).into_owned();
                            let v = data
                                .split(',')
                                .find_map(|p| p.strip_prefix("v="))
                                .and_then(|v| B64.decode(v).ok());
                            if v.is_none() || v != server_sig {
                                return Err(sasl_err(
                                    "SCRAM-SERVER-FINAL-MESSAGE: server signature does not match",
                                ));
                            }
                        }
                        other => {
                            return Err(PgError::new(
                                format!("Unknown authenticationOk message type {other}"),
                                None,
                            ));
                        }
                    }
                }
                b'E' => return Err(error_of(&m.body)),
                b'Z' => return Ok(()),
                _ => {} // ParameterStatus, BackendKeyData, NoticeResponse
            }
        }
    }

    fn password(&self, o: &Options, sasl: bool) -> Result<String> {
        match &o.password {
            None => Err(sasl_err(
                "SCRAM-SERVER-FIRST-MESSAGE: client password must be a string",
            )),
            Some(p) if p.is_empty() && sasl => Err(sasl_err(
                "SCRAM-SERVER-FIRST-MESSAGE: client password must be a non-empty string",
            )),
            Some(p) => Ok(p.clone()),
        }
    }

    /// Fino a ReadyForQuery: i risultati e il primo errore
    fn collect(&mut self, results: &mut Vec<PgResult>) -> Result<()> {
        let mut cur = PgResult::default();
        let mut error: Option<PgError> = None;
        loop {
            let m = self.read(None)?;
            match m.kind {
                b'T' => cur.fields = fields_of(&m.body),
                b'D' => cur.rows.push(row_of(&m.body)),
                b'C' => {
                    let mut c = Cursor { b: &m.body, i: 0 };
                    complete(&c.cstr(), &mut cur);
                    results.push(std::mem::take(&mut cur));
                }
                b'I' => results.push(std::mem::take(&mut cur)),
                b's' => results.push(std::mem::take(&mut cur)),
                b'E' => {
                    error.get_or_insert(error_of(&m.body));
                }
                b'Z' => break,
                _ => {} // ParseComplete, BindComplete, NoData, Notice, ParameterStatus
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Query semplice: uno o più risultati
    pub fn simple(&mut self, sql: &str) -> Result<Vec<PgResult>> {
        let mut b = vec![];
        cstr(&mut b, sql);
        let mut out = Out::new();
        out.msg(b'Q', &b);
        self.send(out)?;
        let mut results = vec![];
        self.collect(&mut results)?;
        Ok(results)
    }

    fn parse_bind(out: &mut Out, sql: &str, params: &[Param]) {
        let mut p = vec![0u8]; // istruzione senza nome
        cstr(&mut p, sql);
        p.extend_from_slice(&0i16.to_be_bytes());
        out.msg(b'P', &p);
        let mut b = vec![0u8, 0u8]; // portale e istruzione senza nome
        b.extend_from_slice(&(params.len() as i16).to_be_bytes());
        for p in params {
            let f: i16 = if matches!(p, Param::Bytes(_)) { 1 } else { 0 };
            b.extend_from_slice(&f.to_be_bytes());
        }
        b.extend_from_slice(&(params.len() as i16).to_be_bytes());
        for p in params {
            match p {
                Param::Null => b.extend_from_slice(&(-1i32).to_be_bytes()),
                Param::Text(s) => {
                    b.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    b.extend_from_slice(s.as_bytes());
                }
                Param::Bytes(v) => {
                    b.extend_from_slice(&(v.len() as i32).to_be_bytes());
                    b.extend_from_slice(v);
                }
            }
        }
        b.extend_from_slice(&0i16.to_be_bytes()); // risultati come testo
        out.msg(b'B', &b);
        out.msg(b'D', b"P\0");
    }

    fn execute_msg(out: &mut Out, rows: i32) {
        let mut e = vec![0u8];
        e.extend_from_slice(&rows.to_be_bytes());
        out.msg(b'E', &e);
    }

    /// Query estesa con parametri, tutte le righe
    pub fn extended(&mut self, sql: &str, params: &[Param]) -> Result<PgResult> {
        let mut out = Out::new();
        Self::parse_bind(&mut out, sql, params);
        Self::execute_msg(&mut out, 0);
        out.msg(b'S', &[]);
        self.send(out)?;
        let mut results = vec![];
        self.collect(&mut results)?;
        Ok(results.pop().unwrap_or_default())
    }

    /// Le prime `rows` righe di un portale (pg-cursor: un read e poi close)
    pub fn first_rows(&mut self, sql: &str, rows: i32) -> Result<PgResult> {
        let mut out = Out::new();
        Self::parse_bind(&mut out, sql, &[]);
        Self::execute_msg(&mut out, rows);
        out.msg(b'C', b"P\0");
        out.msg(b'S', &[]);
        self.send(out)?;
        let mut cur = PgResult::default();
        let mut error: Option<PgError> = None;
        loop {
            let m = self.read(None)?;
            match m.kind {
                b'T' => cur.fields = fields_of(&m.body),
                b'D' => cur.rows.push(row_of(&m.body)),
                b'C' => {
                    let mut c = Cursor { b: &m.body, i: 0 };
                    complete(&c.cstr(), &mut cur);
                }
                b'E' => {
                    error.get_or_insert(error_of(&m.body));
                }
                b'Z' => break,
                _ => {}
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(cur),
        }
    }

    /// Un portale letto a blocchi di `batch` righe (l'export): `sink` riceve prima le colonne,
    /// poi ogni riga; false = basta
    pub fn stream(
        &mut self,
        sql: &str,
        params: &[Param],
        batch: i32,
        sink: &mut StreamSink,
    ) -> Result<()> {
        let mut out = Out::new();
        Self::parse_bind(&mut out, sql, params);
        Self::execute_msg(&mut out, batch);
        out.msg(b'H', &[]);
        self.send(out)?;
        let mut fields: Vec<Field> = vec![];
        let mut announced = false;
        let mut stop = false;
        let mut error: Option<PgError> = None;
        loop {
            let m = self.read(None)?;
            match m.kind {
                b'T' => fields = fields_of(&m.body),
                b'n' => {}
                b'D' => {
                    if !announced {
                        announced = true;
                        stop = !sink(Some(&fields), None);
                    }
                    if !stop && !sink(None, Some(row_of(&m.body))) {
                        stop = true;
                    }
                }
                b's' => {
                    if !announced {
                        announced = true;
                        stop = !sink(Some(&fields), None);
                    }
                    let mut out = Out::new();
                    if stop {
                        out.msg(b'C', b"P\0");
                        out.msg(b'S', &[]);
                    } else {
                        Self::execute_msg(&mut out, batch);
                        out.msg(b'H', &[]);
                    }
                    self.send(out)?;
                }
                b'C' | b'I' => {
                    if !announced {
                        announced = true;
                        sink(Some(&fields), None);
                    }
                    let mut out = Out::new();
                    out.msg(b'S', &[]);
                    self.send(out)?;
                }
                b'E' => {
                    error.get_or_insert(error_of(&m.body));
                    let mut out = Out::new();
                    out.msg(b'S', &[]);
                    self.send(out)?;
                }
                b'Z' => break,
                _ => {}
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_come_pg() {
        let t = |s: &str| {
            let mut r = PgResult::default();
            complete(s, &mut r);
            (r.command, r.row_count)
        };
        assert_eq!(t("INSERT 0 3"), (Some("INSERT".into()), Some(3)));
        assert_eq!(t("UPDATE 2"), (Some("UPDATE".into()), Some(2)));
        assert_eq!(t("CREATE TABLE"), (Some("CREATE".into()), None));
        assert_eq!(t("SELECT 0"), (Some("SELECT".into()), Some(0)));
    }

    #[test]
    fn scram_rfc7677() {
        // l'esempio di RFC 7677 (SCRAM-SHA-256)
        let salt = B64.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let salted = pbkdf2(b"pencil", &salt, 4096);
        let client_key = hmac(&salted, b"Client Key");
        let stored = sha256(&client_key);
        let auth = "n=user,r=rOprNGfwEbeRWgbNEkqO,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let sig = hmac(&stored, auth.as_bytes());
        let proof: Vec<u8> = client_key.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        assert_eq!(
            B64.encode(proof),
            "dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
    }
}
