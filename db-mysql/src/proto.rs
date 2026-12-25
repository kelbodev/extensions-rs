//! Protocollo client di MySQL/MariaDB (testuale, come mysql2 con `dateStrings`,
//! `supportBigNumbers`, `bigNumberStrings`): connessione, autenticazione
//! (`mysql_native_password`, `caching_sha2_password` con la chiave RSA chiesta al server),
//! COM_QUERY con le righe lette una alla volta. Errori con il messaggio e il codice di mysql2.

use kelbo_ext_db_client::jsval::js_key_order;
use serde_json::{Map, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Errore del database o della rete: `{ message, code }` come `errorInfo` di mysql2
#[derive(Debug, Clone)]
pub struct DbError {
    pub message: String,
    pub code: Option<String>,
    /// La connessione non è più usabile
    pub fatal: bool,
}

impl DbError {
    pub fn new(message: impl Into<String>, code: Option<&str>) -> DbError {
        DbError {
            message: message.into(),
            code: code.map(str::to_string),
            fatal: true,
        }
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

static ERRORS: LazyLock<HashMap<u16, &'static str>> = LazyLock::new(|| {
    include_str!("errors.txt")
        .lines()
        .filter_map(|l| {
            let (n, name) = l.split_once(' ')?;
            Some((n.parse().ok()?, name))
        })
        .collect()
});

/// Nome dell'errore del server (`ER_…`) dal suo numero
pub fn error_code(errno: u16) -> Option<&'static str> {
    ERRORS.get(&errno).copied()
}

const LONG_PASSWORD: u32 = 1;
const FOUND_ROWS: u32 = 2;
const LONG_FLAG: u32 = 4;
const CONNECT_WITH_DB: u32 = 8;
const ODBC: u32 = 64;
const IGNORE_SPACE: u32 = 256;
const PROTOCOL_41: u32 = 512;
const IGNORE_SIGPIPE: u32 = 4096;
const TRANSACTIONS: u32 = 8192;
const RESERVED: u32 = 16384;
const SECURE_CONNECTION: u32 = 32768;
const MULTI_RESULTS: u32 = 1 << 17;
const PLUGIN_AUTH: u32 = 1 << 19;
const PLUGIN_AUTH_LENENC: u32 = 1 << 21;
const SESSION_TRACK: u32 = 1 << 23;
const MORE_RESULTS: u16 = 0x0008;
/// utf8mb4_unicode_ci, il predefinito di mysql2
const CHARSET: u8 = 224;
pub const BINARY_CHARSET: u16 = 63;

/// Parametri di connessione
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: Option<String>,
    pub connect_timeout: Duration,
}

/// Una colonna del risultato
#[derive(Clone, Debug, Default)]
pub struct Field {
    pub schema: String,
    pub table: String,
    pub org_table: String,
    pub name: String,
    pub org_name: String,
    pub charset: u16,
    pub column_type: u8,
    pub flags: u16,
}

/// Esito di un'istruzione senza righe (pacchetto OK)
#[derive(Clone, Debug, Default)]
pub struct OkPacket {
    pub affected_rows: u64,
    pub insert_id: u64,
    pub status: u16,
    pub warnings: u16,
    pub info: String,
}

/// Un valore di una riga come lo dà mysql2
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    /// JSON, geometrie e vettori: oggetti e array (scritti con JSON.stringify)
    Json(Value),
}

/// Nome del tipo di mysql2 dal codice del protocollo
pub fn type_name(code: u8) -> String {
    let name = match code {
        0x00 => "DECIMAL",
        0x01 => "TINY",
        0x02 => "SHORT",
        0x03 => "LONG",
        0x04 => "FLOAT",
        0x05 => "DOUBLE",
        0x06 => "NULL",
        0x07 => "TIMESTAMP",
        0x08 => "LONGLONG",
        0x09 => "INT24",
        0x0a => "DATE",
        0x0b => "TIME",
        0x0c => "DATETIME",
        0x0d => "YEAR",
        0x0e => "NEWDATE",
        0x0f => "VARCHAR",
        0x10 => "BIT",
        0xf2 => "VECTOR",
        0xf5 => "JSON",
        0xf6 => "NEWDECIMAL",
        0xf7 => "ENUM",
        0xf8 => "SET",
        0xf9 => "TINY_BLOB",
        0xfa => "MEDIUM_BLOB",
        0xfb => "LONG_BLOB",
        0xfc => "BLOB",
        0xfd => "VAR_STRING",
        0xfe => "STRING",
        0xff => "GEOMETRY",
        other => return other.to_string(),
    };
    name.into()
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

fn lost() -> DbError {
    DbError::new(
        "Connection lost: The server closed the connection.",
        Some("PROTOCOL_CONNECTION_LOST"),
    )
}

/// Connessione TCP con gli errori di Node (`connect ECONNREFUSED 127.0.0.1:3306`)
fn tcp(host: &str, port: u16, timeout: Duration) -> Result<TcpStream> {
    let deadline = Instant::now() + timeout;
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map(|a| a.collect())
        .unwrap_or_default();
    if addrs.is_empty() {
        return Err(DbError::new(
            format!("getaddrinfo ENOTFOUND {host}"),
            Some("ENOTFOUND"),
        ));
    }
    let mut first: Option<DbError> = None;
    for a in &addrs {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(a, left) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => {
                let code = io_code(&e);
                if code == "ETIMEDOUT" {
                    return Err(DbError::new("connect ETIMEDOUT", Some("ETIMEDOUT")));
                }
                let ip = match a {
                    SocketAddr::V4(v) => format!("{}:{}", v.ip(), v.port()),
                    SocketAddr::V6(v) => format!("{}:{}", v.ip(), v.port()),
                };
                first.get_or_insert(DbError::new(format!("connect {code} {ip}"), Some(code)));
            }
        }
    }
    Err(first.unwrap_or_else(|| DbError::new("connect ETIMEDOUT", Some("ETIMEDOUT"))))
}

fn sha1(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha1::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().to_vec()
}

fn sha256(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().to_vec()
}

fn xor(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b.iter().cycle()).map(|(x, y)| x ^ y).collect()
}

/// Risposta al challenge di un plugin di autenticazione
fn auth_token(plugin: &str, password: &str, scramble: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return vec![];
    }
    let pw = password.as_bytes();
    match plugin {
        "caching_sha2_password" => {
            let s1 = sha256(&[pw]);
            let s2 = sha256(&[&s1]);
            let s3 = sha256(&[&s2, &scramble[..scramble.len().min(20)]]);
            xor(&s1, &s3)
        }
        // mysql_native_password
        _ => {
            let s1 = sha1(&[pw]);
            let s2 = sha1(&[&s1]);
            let s3 = sha1(&[&scramble[..scramble.len().min(20)], &s2]);
            xor(&s1, &s3)
        }
    }
}

/// Password cifrata con la chiave pubblica del server (RSA OAEP con SHA-1)
fn rsa_encrypt(password: &str, scramble: &[u8], pem: &[u8]) -> Result<Vec<u8>> {
    use rsa::pkcs1::DecodeRsaPublicKey;
    use rsa::pkcs8::DecodePublicKey;
    let text = String::from_utf8_lossy(pem);
    let text = text.trim_end_matches('\0');
    let key = rsa::RsaPublicKey::from_public_key_pem(text)
        .or_else(|_| rsa::RsaPublicKey::from_pkcs1_pem(text))
        .map_err(|e| DbError::new(e.to_string(), None))?;
    let mut msg = password.as_bytes().to_vec();
    msg.push(0);
    let data = xor(&msg, &scramble[..scramble.len().min(20)]);
    let mut rng = rand::thread_rng();
    key.encrypt(&mut rng, rsa::Oaep::new::<Sha1>(), &data)
        .map_err(|e| DbError::new(e.to_string(), None))
}

/// Intero a lunghezza variabile del protocollo; None per NULL (0xfb)
fn lenenc(p: &[u8], pos: &mut usize) -> Option<u64> {
    let b = *p.get(*pos)?;
    *pos += 1;
    let n = |k: usize, pos: &mut usize| {
        let mut v = 0u64;
        for i in 0..k {
            v |= u64::from(*p.get(*pos + i).unwrap_or(&0)) << (8 * i);
        }
        *pos += k;
        v
    };
    match b {
        0xfb => None,
        0xfc => Some(n(2, pos)),
        0xfd => Some(n(3, pos)),
        0xfe => Some(n(8, pos)),
        b => Some(u64::from(b)),
    }
}

fn lenenc_bytes<'a>(p: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = lenenc(p, pos)? as usize;
    let start = (*pos).min(p.len());
    let end = (start + len).min(p.len());
    *pos = start + len;
    Some(&p[start..end])
}

fn lenenc_str(p: &[u8], pos: &mut usize) -> String {
    lenenc_bytes(p, pos)
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default()
}

fn put_lenenc(out: &mut Vec<u8>, n: usize) {
    match n {
        0..=250 => out.push(n as u8),
        251..=0xffff => {
            out.push(0xfc);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        0x10000..=0xff_ffff => {
            out.push(0xfd);
            out.extend_from_slice(&(n as u32).to_le_bytes()[..3]);
        }
        _ => {
            out.push(0xfe);
            out.extend_from_slice(&(n as u64).to_le_bytes());
        }
    }
}

fn u16_at(p: &[u8], pos: usize) -> u16 {
    u16::from_le_bytes([*p.get(pos).unwrap_or(&0), *p.get(pos + 1).unwrap_or(&0)])
}

/// Errore da un pacchetto ERR: messaggio e codice (`ER_…`) del server
fn err_packet(p: &[u8]) -> DbError {
    let errno = u16_at(p, 1);
    let mut pos = 3;
    if p.get(pos) == Some(&b'#') {
        pos += 6; // stato SQL
    }
    let message = String::from_utf8_lossy(p.get(pos..).unwrap_or_default()).into_owned();
    DbError {
        message,
        code: error_code(errno).map(str::to_string),
        fatal: false,
    }
}

fn ok_packet(p: &[u8], session_track: bool) -> OkPacket {
    let mut pos = 1;
    let affected_rows = lenenc(p, &mut pos).unwrap_or(0);
    let insert_id = lenenc(p, &mut pos).unwrap_or(0);
    let status = u16_at(p, pos);
    let warnings = u16_at(p, pos + 2);
    pos += 4;
    // con SESSION_TRACK l'info ha la lunghezza davanti (poi gli eventuali cambi di sessione)
    let info = if session_track {
        if pos < p.len() {
            lenenc_str(p, &mut pos)
        } else {
            String::new()
        }
    } else {
        String::from_utf8_lossy(p.get(pos..).unwrap_or_default()).into_owned()
    };
    OkPacket {
        affected_rows,
        insert_id,
        status,
        warnings,
        info,
    }
}

fn is_eof(p: &[u8]) -> bool {
    p.first() == Some(&0xfe) && p.len() < 9
}

fn field_packet(p: &[u8]) -> Field {
    let mut pos = 0;
    let _catalog = lenenc_str(p, &mut pos);
    let schema = lenenc_str(p, &mut pos);
    let table = lenenc_str(p, &mut pos);
    let org_table = lenenc_str(p, &mut pos);
    let name = lenenc_str(p, &mut pos);
    let org_name = lenenc_str(p, &mut pos);
    let _fixed = lenenc(p, &mut pos);
    let charset = u16_at(p, pos);
    let column_type = *p.get(pos + 6).unwrap_or(&0);
    let flags = u16_at(p, pos + 7);
    Field {
        schema,
        table,
        org_table,
        name,
        org_name,
        charset,
        column_type,
        flags,
    }
}

/// JSON.parse di mysql2 con `supportBigNumbers`: gli interi oltre 2^53 restano testo
fn parse_json(text: &str) -> Value {
    fn fix(v: Value, big: bool) -> Value {
        match v {
            Value::Number(n) if big && (n.is_u64() || n.is_i64()) => {
                let f = n.as_f64().unwrap_or(0.0);
                if f.abs() > 9_007_199_254_740_991.0 {
                    Value::String(n.to_string())
                } else {
                    Value::Number(n)
                }
            }
            Value::Number(n) if n.is_u64() || n.is_i64() => {
                // come JSON.parse: un double
                serde_json::Number::from_f64(n.as_f64().unwrap_or(0.0))
                    .map_or(Value::Null, Value::Number)
            }
            Value::Array(a) => Value::Array(a.into_iter().map(|x| fix(x, big)).collect()),
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, x)| (k, fix(x, big)))
                    .collect::<Map<_, _>>(),
            ),
            other => other,
        }
    }
    // reviver solo se nel testo ci sono 16 cifre di fila (jsonBigNumeral)
    let big = text
        .as_bytes()
        .windows(16)
        .any(|w| w.iter().all(u8::is_ascii_digit));
    match serde_json::from_str::<Value>(text) {
        Ok(v) => js_key_order(fix(v, big)),
        Err(_) => Value::String(text.to_string()),
    }
}

/// parseGeometryValue di mysql2: punti `{ x, y }`, linee e poligoni come array
fn parse_geometry(buf: &[u8]) -> Value {
    if buf.is_empty() {
        return Value::Null;
    }
    struct R<'a> {
        b: &'a [u8],
        o: usize,
    }
    impl R<'_> {
        fn u32(&mut self, le: bool) -> u32 {
            let s: [u8; 4] = self.b[self.o..self.o + 4].try_into().unwrap();
            self.o += 4;
            if le {
                u32::from_le_bytes(s)
            } else {
                u32::from_be_bytes(s)
            }
        }
        fn f64(&mut self, le: bool) -> f64 {
            let s: [u8; 8] = self.b[self.o..self.o + 8].try_into().unwrap();
            self.o += 8;
            if le {
                f64::from_le_bytes(s)
            } else {
                f64::from_be_bytes(s)
            }
        }
        fn point(&mut self, le: bool) -> Value {
            let (x, y) = (self.f64(le), self.f64(le));
            let n = |f: f64| serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number);
            let mut m = Map::new();
            m.insert("x".into(), n(x));
            m.insert("y".into(), n(y));
            Value::Object(m)
        }
    }
    enum G {
        Done(Value),
        Open(usize),
        Truncated,
    }
    let mut r = R { b: buf, o: 4 };
    let len = buf.len();
    let parse = |r: &mut R| -> G {
        if r.o + 5 > len {
            return G::Truncated;
        }
        let le = r.b[r.o] != 0;
        r.o += 1;
        let kind = r.u32(le);
        match kind {
            1 => {
                if r.o + 16 > len {
                    return G::Done(Value::Null);
                }
                G::Done(r.point(le))
            }
            2 => {
                if r.o + 4 > len {
                    return G::Done(Value::Null);
                }
                let n = r.u32(le) as usize;
                if n as f64 > (len - r.o) as f64 / 16.0 {
                    return G::Done(Value::Null);
                }
                let mut out = vec![];
                for _ in 0..n {
                    if r.o + 16 > len {
                        break;
                    }
                    out.push(r.point(le));
                }
                G::Done(Value::Array(out))
            }
            3 => {
                if r.o + 4 > len {
                    return G::Done(Value::Null);
                }
                let rings = r.u32(le) as usize;
                if rings as f64 > (len - r.o) as f64 / 4.0 {
                    return G::Done(Value::Null);
                }
                let mut out = vec![];
                for _ in 0..rings {
                    if r.o + 4 > len {
                        break;
                    }
                    let n = r.u32(le) as usize;
                    let mut line = vec![];
                    for _ in 0..n {
                        if r.o + 16 > len {
                            break;
                        }
                        line.push(r.point(le));
                    }
                    out.push(Value::Array(line));
                }
                G::Done(Value::Array(out))
            }
            4..=7 => {
                if r.o + 4 > len {
                    return G::Done(Value::Null);
                }
                let n = r.u32(le) as usize;
                if n as f64 > (len - r.o) as f64 / 9.0 {
                    return G::Done(Value::Null);
                }
                G::Open(n)
            }
            _ => G::Done(Value::Null),
        }
    };
    let mut open: Vec<(Vec<Value>, usize)> = vec![];
    loop {
        let mut g = match parse(&mut r) {
            G::Truncated => return Value::Null,
            G::Open(n) if n > 0 => {
                open.push((vec![], n));
                continue;
            }
            G::Open(_) => Value::Array(vec![]),
            G::Done(v) => v,
        };
        loop {
            let Some(parent) = open.last_mut() else {
                return g;
            };
            parent.0.push(g);
            parent.1 -= 1;
            if parent.1 > 0 {
                break;
            }
            let (items, _) = open.pop().unwrap();
            g = Value::Array(items);
        }
    }
}

/// Valore di una cella del protocollo testuale, convertito come mysql2
pub fn decode(f: &Field, raw: Option<&[u8]>) -> Cell {
    let Some(raw) = raw else { return Cell::Null };
    let text = || String::from_utf8_lossy(raw).into_owned();
    match f.column_type {
        0x01 | 0x02 | 0x03 | 0x09 | 0x0d => {
            // parseIntNoBigCheck
            if raw.is_empty() {
                return Cell::Num(0.0);
            }
            let (mut sign, mut i) = (1.0, 0);
            if raw[0] == b'-' {
                sign = -1.0;
                i = 1;
            }
            if raw.get(i) == Some(&b'+') {
                i += 1;
            }
            let mut n = 0f64;
            for b in &raw[i..] {
                n = n * 10.0 + (f64::from(*b) - 48.0);
            }
            Cell::Num(n * sign)
        }
        0x08 | 0x00 | 0xf6 | 0x0a | 0x07 | 0x0c | 0x0b => Cell::Str(text()),
        0x04 | 0x05 => {
            if raw.is_empty() {
                return Cell::Num(0.0);
            }
            Cell::Num(text().trim().parse::<f64>().unwrap_or(f64::NAN))
        }
        0x06 => Cell::Null,
        0xff => match parse_geometry(raw) {
            Value::Null => Cell::Null,
            v => Cell::Json(v),
        },
        0xf2 => {
            let list = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| {
                    let f = f32::from_le_bytes(*c) as f64;
                    serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
                })
                .collect();
            Cell::Json(Value::Array(list))
        }
        0xf5 => match parse_json(&text()) {
            v @ (Value::Object(_) | Value::Array(_)) => Cell::Json(v),
            Value::String(s) => Cell::Str(s),
            Value::Number(n) => Cell::Num(n.as_f64().unwrap_or(0.0)),
            Value::Bool(b) => Cell::Json(Value::Bool(b)),
            Value::Null => Cell::Null,
        },
        _ if f.charset == BINARY_CHARSET => Cell::Bytes(raw.to_vec()),
        _ => Cell::Str(text()),
    }
}

/// Colonne, righe e OK di una query letta fino alla fine
pub type QueryAll = (Vec<Field>, Vec<Vec<Cell>>, Option<OkPacket>);

/// Un evento della lettura di un risultato
#[derive(Debug)]
pub enum Event {
    Fields(Vec<Field>),
    Row(Vec<Cell>),
    Ok(OkPacket),
}

/// Una connessione al server
pub struct Conn {
    stream: TcpStream,
    seq: u8,
    pub broken: bool,
    /// Lettura di un risultato in corso
    reading: Option<Reading>,
    pub server_version: String,
    flags: u32,
}

#[derive(Debug)]
struct Reading {
    fields: Vec<Field>,
    state: ReadState,
    deadline: Option<Instant>,
}

#[derive(Debug, PartialEq)]
enum ReadState {
    Start,
    Rows,
    Done,
}

impl Conn {
    pub fn connect(o: &Options) -> Result<Conn> {
        let stream = tcp(&o.host, o.port, o.connect_timeout)?;
        let deadline = Instant::now() + o.connect_timeout;
        let mut c = Conn {
            stream,
            seq: 0,
            broken: false,
            reading: None,
            server_version: String::new(),
            flags: 0,
        };
        c.handshake(o, deadline).inspect_err(|_| c.close())?;
        let _ = c.stream.set_read_timeout(None);
        Ok(c)
    }

    fn timeout_until(&self, deadline: Option<Instant>) -> Result<()> {
        let left = match deadline {
            None => None,
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(DbError::new(
                        "Query inactivity timeout",
                        Some("PROTOCOL_SEQUENCE_TIMEOUT"),
                    ));
                }
                Some(left)
            }
        };
        let _ = self.stream.set_read_timeout(left);
        Ok(())
    }

    fn read_packet(&mut self, deadline: Option<Instant>) -> Result<Vec<u8>> {
        let mut out = vec![];
        loop {
            self.timeout_until(deadline)?;
            let mut head = [0u8; 4];
            self.read_exact(&mut head, deadline)?;
            let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
            self.seq = head[3].wrapping_add(1);
            let start = out.len();
            out.resize(start + len, 0);
            self.read_exact(&mut out[start..], deadline)?;
            if len < 0xff_ffff {
                return Ok(out);
            }
        }
    }

    fn read_exact(&mut self, buf: &mut [u8], deadline: Option<Instant>) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.stream.read(&mut buf[done..]) {
                Ok(0) => {
                    self.broken = true;
                    return Err(lost());
                }
                Ok(n) => done += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    self.broken = true;
                    let timeout = DbError::new(
                        "Query inactivity timeout",
                        Some("PROTOCOL_SEQUENCE_TIMEOUT"),
                    );
                    if deadline.is_some() {
                        return Err(timeout);
                    }
                    return Err(DbError::new("connect ETIMEDOUT", Some("ETIMEDOUT")));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.broken = true;
                    let code = io_code(&e);
                    return Err(DbError::new(format!("read {code}"), Some(code)));
                }
            }
        }
        Ok(())
    }

    fn write_packet(&mut self, payload: &[u8]) -> Result<()> {
        let mut rest = payload;
        loop {
            let n = rest.len().min(0xff_ffff);
            let mut out = Vec::with_capacity(n + 4);
            out.extend_from_slice(&(n as u32).to_le_bytes()[..3]);
            out.push(self.seq);
            out.extend_from_slice(&rest[..n]);
            self.seq = self.seq.wrapping_add(1);
            if let Err(e) = self.stream.write_all(&out) {
                self.broken = true;
                let code = io_code(&e);
                return Err(DbError::new(format!("write {code}"), Some(code)));
            }
            rest = &rest[n..];
            if n < 0xff_ffff {
                return Ok(());
            }
        }
    }

    fn handshake(&mut self, o: &Options, deadline: Instant) -> Result<()> {
        let p = self.read_packet(Some(deadline)).map_err(|e| {
            if e.code.as_deref() == Some("PROTOCOL_SEQUENCE_TIMEOUT") {
                DbError::new("connect ETIMEDOUT", Some("ETIMEDOUT"))
            } else {
                e
            }
        })?;
        if p.first() == Some(&0xff) {
            let mut e = err_packet(&p);
            e.fatal = true;
            return Err(e);
        }
        let mut pos = 1;
        let nul = p[pos..].iter().position(|b| *b == 0).unwrap_or(0);
        self.server_version = String::from_utf8_lossy(&p[pos..pos + nul]).into_owned();
        pos += nul + 1 + 4; // versione, id della connessione
        let mut scramble = p.get(pos..pos + 8).unwrap_or_default().to_vec();
        pos += 9;
        let caps_low = u16_at(&p, pos);
        pos += 2 + 1 + 2; // capacità, charset, stato
        let caps_high = u16_at(&p, pos);
        pos += 2;
        let server_caps = u32::from(caps_low) | (u32::from(caps_high) << 16);
        let auth_len = *p.get(pos).unwrap_or(&0) as usize;
        pos += 1 + 10;
        let part2 = auth_len.saturating_sub(8).max(13);
        if let Some(b) = p.get(pos..(pos + part2).min(p.len())) {
            scramble.extend_from_slice(b.strip_suffix(&[0]).unwrap_or(b));
        }
        pos += part2;
        let mut plugin = p
            .get(pos..)
            .map(|b| {
                String::from_utf8_lossy(b.split(|x| *x == 0).next().unwrap_or_default())
                    .into_owned()
            })
            .unwrap_or_default();
        if plugin.is_empty() {
            plugin = "mysql_native_password".into();
        }
        let wanted = LONG_PASSWORD
            | FOUND_ROWS
            | LONG_FLAG
            | CONNECT_WITH_DB
            | ODBC
            | IGNORE_SPACE
            | PROTOCOL_41
            | IGNORE_SIGPIPE
            | TRANSACTIONS
            | RESERVED
            | SECURE_CONNECTION
            | MULTI_RESULTS
            | SESSION_TRACK
            | PLUGIN_AUTH
            | PLUGIN_AUTH_LENENC;
        let flags = wanted & (server_caps | CONNECT_WITH_DB);
        self.flags = flags;
        let token = auth_token(&plugin, &o.password, &scramble);
        let mut out = vec![];
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(CHARSET);
        out.extend_from_slice(&[0u8; 23]);
        out.extend_from_slice(o.user.as_bytes());
        out.push(0);
        if flags & PLUGIN_AUTH_LENENC != 0 {
            put_lenenc(&mut out, token.len());
        } else {
            out.push(token.len() as u8);
        }
        out.extend_from_slice(&token);
        out.extend_from_slice(o.database.as_deref().unwrap_or("").as_bytes());
        out.push(0);
        if flags & PLUGIN_AUTH != 0 {
            out.extend_from_slice(plugin.as_bytes());
            out.push(0);
        }
        self.write_packet(&out)?;
        // risposte del server: OK, ERR, cambio di plugin, dati in più (caching_sha2)
        let mut waiting_key = false;
        loop {
            let p = self.read_packet(Some(deadline))?;
            match p.first() {
                Some(0x00) => return Ok(()),
                Some(0xff) => {
                    let mut e = err_packet(&p);
                    e.fatal = true;
                    return Err(e);
                }
                Some(0xfe) => {
                    let rest = &p[1..];
                    let nul = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
                    plugin = String::from_utf8_lossy(&rest[..nul]).into_owned();
                    let data = rest.get(nul + 1..).unwrap_or_default();
                    scramble = data.strip_suffix(&[0]).unwrap_or(data).to_vec();
                    let token = auth_token(&plugin, &o.password, &scramble);
                    self.write_packet(&token)?;
                }
                Some(0x01) => {
                    let data = &p[1..];
                    if waiting_key {
                        let enc = rsa_encrypt(&o.password, &scramble, data)?;
                        self.write_packet(&enc)?;
                        waiting_key = false;
                    } else if data == [3] {
                        // fast auth: segue l'OK
                    } else if data == [4] {
                        waiting_key = true;
                        self.write_packet(&[2])?;
                    } else {
                        return Err(DbError::new(
                            "Invalid AuthMoreData packet received by caching_sha2_password plugin in STATE_TOKEN_SENT state.",
                            None,
                        ));
                    }
                }
                _ => {
                    return Err(DbError::new(
                        "Unexpected packet during handshake phase",
                        None,
                    ));
                }
            }
        }
    }

    /// Invia una query; poi `next` dà gli eventi fino a None
    pub fn send_query(&mut self, sql: &str, timeout: Option<Duration>) -> Result<()> {
        if self.broken {
            return Err(DbError::new(
                "Can't add new command when connection is in closed state",
                None,
            ));
        }
        if self.reading.is_some() {
            self.drain()?;
        }
        self.seq = 0;
        let mut out = vec![0x03];
        out.extend_from_slice(sql.as_bytes());
        self.write_packet(&out)?;
        self.reading = Some(Reading {
            fields: vec![],
            state: ReadState::Start,
            deadline: timeout.map(|t| Instant::now() + t),
        });
        Ok(())
    }

    /// Prossimo evento del risultato in corso (None alla fine)
    pub fn next_event(&mut self) -> Result<Option<Event>> {
        let Some(mut r) = self.reading.take() else {
            return Ok(None);
        };
        let out = self.step(&mut r);
        match &out {
            Ok(Some(_)) => self.reading = Some(r),
            Ok(None) => {}
            Err(e) => {
                // un errore del server chiude il risultato, uno di rete la connessione
                if e.fatal {
                    self.broken = true;
                }
            }
        }
        out
    }

    fn step(&mut self, r: &mut Reading) -> Result<Option<Event>> {
        loop {
            match r.state {
                ReadState::Done => return Ok(None),
                ReadState::Start => {
                    let p = self.read_packet(r.deadline)?;
                    match p.first() {
                        Some(0x00) => {
                            let ok = ok_packet(&p, self.flags & SESSION_TRACK != 0);
                            r.state = if ok.status & MORE_RESULTS != 0 {
                                ReadState::Start
                            } else {
                                ReadState::Done
                            };
                            return Ok(Some(Event::Ok(ok)));
                        }
                        Some(0xff) => {
                            r.state = ReadState::Done;
                            return Err(err_packet(&p));
                        }
                        Some(0xfb) => {
                            r.state = ReadState::Done;
                            // il file non viene mandato: pacchetto vuoto
                            self.write_packet(&[])?;
                            let p = self.read_packet(r.deadline)?;
                            if p.first() == Some(&0xff) {
                                return Err(err_packet(&p));
                            }
                            return Ok(Some(Event::Ok(ok_packet(
                                &p,
                                self.flags & SESSION_TRACK != 0,
                            ))));
                        }
                        _ => {
                            let mut pos = 0;
                            let n = lenenc(&p, &mut pos).unwrap_or(0) as usize;
                            let mut fields = Vec::with_capacity(n);
                            for _ in 0..n {
                                fields.push(field_packet(&self.read_packet(r.deadline)?));
                            }
                            let eof = self.read_packet(r.deadline)?;
                            if !is_eof(&eof) {
                                self.broken = true;
                                return Err(lost());
                            }
                            r.fields = fields.clone();
                            r.state = ReadState::Rows;
                            return Ok(Some(Event::Fields(fields)));
                        }
                    }
                }
                ReadState::Rows => {
                    let p = self.read_packet(r.deadline)?;
                    if is_eof(&p) {
                        let status = u16_at(&p, 3);
                        r.state = if status & MORE_RESULTS != 0 {
                            ReadState::Start
                        } else {
                            ReadState::Done
                        };
                        continue;
                    }
                    if p.first() == Some(&0xff) {
                        r.state = ReadState::Done;
                        return Err(err_packet(&p));
                    }
                    let mut pos = 0;
                    let row = r
                        .fields
                        .iter()
                        .map(|f| {
                            if p.get(pos) == Some(&0xfb) {
                                pos += 1;
                                Cell::Null
                            } else {
                                decode(f, lenenc_bytes(&p, &mut pos))
                            }
                        })
                        .collect();
                    return Ok(Some(Event::Row(row)));
                }
            }
        }
    }

    /// Legge e scarta il resto del risultato in corso
    pub fn drain(&mut self) -> Result<()> {
        loop {
            match self.next_event() {
                Ok(Some(_)) => {}
                Ok(None) => return Ok(()),
                Err(e) if !e.fatal && self.reading.is_none() => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }

    /// Una query fino alla fine: righe del primo risultato (o l'OK)
    pub fn query_all(&mut self, sql: &str, timeout: Option<Duration>) -> Result<QueryAll> {
        self.send_query(sql, timeout)?;
        let (mut fields, mut rows, mut ok) = (None, vec![], None);
        while let Some(ev) = self.next_event()? {
            match ev {
                Event::Fields(f) => {
                    if fields.is_none() {
                        fields = Some(f);
                    }
                }
                Event::Row(r) => rows.push(r),
                Event::Ok(o) => {
                    if ok.is_none() {
                        ok = Some(o);
                    }
                }
            }
        }
        Ok((fields.unwrap_or_default(), rows, ok))
    }

    /// Chiude il socket (la connessione non si riusa)
    pub fn close(&mut self) {
        self.broken = true;
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// COM_QUIT e chiusura
    pub fn quit(&mut self) {
        if !self.broken && self.reading.is_none() {
            self.seq = 0;
            let _ = self.write_packet(&[0x01]);
        }
        self.close();
    }

    /// La connessione ferma nel pool è ancora aperta (il server non l'ha chiusa, es. wait_timeout)
    pub fn alive(&mut self) -> bool {
        if self.broken || self.reading.is_some() {
            return false;
        }
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut b = [0u8; 1];
        let out = match self.stream.peek(&mut b) {
            Ok(0) => false,
            Ok(_) => false, // dati inattesi: meglio una connessione nuova
            Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
        };
        let _ = self.stream.set_nonblocking(false);
        out
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.quit();
    }
}
