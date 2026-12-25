//! Client del protocollo TDS 7.4 di SQL Server, al posto di tedious (attraverso `mssql`):
//! PRELOGIN, TLS 1.2 dentro i pacchetti di PRELOGIN, LOGIN7 con autenticazione SQL, le stesse
//! opzioni di sessione di tedious, query come `sp_executesql` (RPC), transazioni con le
//! richieste del Transaction Manager, annullamento con l'ATTENTION. Messaggi d'errore di
//! connessione come quelli di tedious e Node.js.

use crate::types::{self, Column, Val};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PKT_SQL_BATCH: u8 = 0x01;
const PKT_RPC: u8 = 0x03;
const PKT_ATTENTION: u8 = 0x06;
const PKT_TM: u8 = 0x0E;
const PKT_LOGIN7: u8 = 0x10;
const PKT_PRELOGIN: u8 = 0x12;

const DONE_COUNT: u16 = 0x10;
const DONE_ATTN: u16 = 0x20;

/// Le opzioni di sessione che tedious manda dopo il login (`getInitialSql`)
const INITIAL_SQL: &str = "set ansi_nulls on\nset ansi_null_dflt_on on\nset ansi_padding on\nset ansi_warnings on\nset arithabort on\nset concat_null_yields_null on\nset datefirst 7\nset dateformat mdy\nset implicit_transactions off\nset language us_english\nset numeric_roundabort off\nset quoted_identifier on\nset textsize 2147483647\nset transaction isolation level read committed\nset xact_abort off";

/// Un errore come lo vede `errorInfo`: messaggio e codice (numero del server o codice di tedious)
#[derive(Debug, Clone)]
pub struct TdsError {
    pub message: String,
    pub code: String,
}

impl TdsError {
    fn new(message: impl Into<String>, code: &str) -> Self {
        TdsError {
            message: message.into(),
            code: code.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, TdsError>;

/// Errore del server (token ERROR)
#[derive(Debug, Clone)]
pub struct ServerError {
    pub number: u32,
    pub message: String,
}

impl From<&ServerError> for TdsError {
    fn from(e: &ServerError) -> Self {
        TdsError::new(e.message.clone(), &e.number.to_string())
    }
}

pub struct Options {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub encrypt: bool,
    pub trust_server_certificate: bool,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

// ---- trasporto: TCP, poi eventualmente TLS ----

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(b),
            Stream::Tls(s) => s.read(b),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(b),
            Stream::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// Pacchetti TDS: intestazione di 8 byte, messaggi spezzati alla dimensione negoziata
struct Packets<S> {
    s: S,
    size: usize,
    id: u8,
}

impl<S: Read + Write> Packets<S> {
    fn send(&mut self, ty: u8, payload: &[u8]) -> io::Result<()> {
        let max = self.size - 8;
        let mut chunks: Vec<&[u8]> = payload.chunks(max).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        let n = chunks.len();
        let mut out = Vec::with_capacity(payload.len() + 8 * n);
        for (i, c) in chunks.into_iter().enumerate() {
            self.id = self.id.wrapping_add(1);
            let len = (c.len() + 8) as u16;
            out.extend_from_slice(&[ty, u8::from(i + 1 == n)]);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(&[0, 0, self.id, 0]);
            out.extend_from_slice(c);
        }
        self.s.write_all(&out)?;
        self.s.flush()
    }

    /// Un pacchetto: (ultimo del messaggio, contenuto)
    fn read(&mut self) -> io::Result<(bool, Vec<u8>)> {
        let mut h = [0u8; 8];
        self.s.read_exact(&mut h)?;
        let len = u16::from_be_bytes([h[2], h[3]]) as usize;
        if len < 8 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "pacchetto TDS"));
        }
        let mut b = vec![0u8; len - 8];
        self.s.read_exact(&mut b)?;
        Ok((h[1] & 1 == 1, b))
    }

    fn read_message(&mut self) -> io::Result<Vec<u8>> {
        let mut all = vec![];
        loop {
            let (last, b) = self.read()?;
            all.extend_from_slice(&b);
            if last {
                return Ok(all);
            }
        }
    }
}

/// Il TLS della negoziazione passa dentro pacchetti PRELOGIN
struct Handshake<'a> {
    p: &'a mut Packets<TcpStream>,
    pending: Vec<u8>,
    out: Vec<u8>,
}

impl Read for Handshake<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            let (_, data) = self.p.read()?;
            self.pending = data;
        }
        let n = b.len().min(self.pending.len());
        b[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

impl Write for Handshake<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.out.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.out.is_empty() {
            let out = std::mem::take(&mut self.out);
            self.p.send(PKT_PRELOGIN, &out)?;
        }
        Ok(())
    }
}

/// trustServerCertificate: nessuna verifica del certificato (come `rejectUnauthorized: false`)
#[derive(Debug)]
struct TrustAll(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for TrustAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let _ = (m, c, d);
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let _ = (m, c, d);
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config(trust: bool) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    // tedious: TLS 1.2 al massimo
    let b = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS12])
        .expect("TLS 1.2");
    if trust {
        b.dangerous()
            .with_custom_certificate_verifier(Arc::new(TrustAll(provider)))
            .with_no_client_auth()
    } else {
        let roots = Arc::new(rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        });
        let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(roots, provider)
            .build()
            .expect("verifica dei certificati");
        b.dangerous()
            .with_custom_certificate_verifier(Arc::new(Verify(inner)))
            .with_no_client_auth()
    }
}

/// La verifica di webpki, con i messaggi d'errore di Node.js
#[derive(Debug)]
struct Verify(Arc<rustls::client::WebPkiServerVerifier>);

impl rustls::client::danger::ServerCertVerifier for Verify {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        self.0
            .verify_server_cert(end_entity, intermediates, name, ocsp, now)
            .map_err(|e| match e {
                rustls::Error::InvalidCertificate(c) => rustls::Error::General(node_cert_message(
                    &c,
                    end_entity,
                    intermediates.is_empty(),
                )),
                other => other,
            })
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// Il messaggio di Node.js (OpenSSL) per un certificato rifiutato
fn node_cert_message(e: &rustls::CertificateError, end_entity: &[u8], no_chain: bool) -> String {
    use rustls::CertificateError as C;
    match e {
        C::Expired | C::ExpiredContext { .. } => "certificate has expired".into(),
        C::NotValidYet | C::NotValidYetContext { .. } => "certificate is not yet valid".into(),
        C::NotValidForName | C::NotValidForNameContext { .. } => {
            "Hostname/IP does not match certificate's altnames".into()
        }
        C::Revoked => "certificate revoked".into(),
        // emittente sconosciuto, o un certificato che webpki non legge (X.509 v1)
        _ if no_chain && self_issued(end_entity) => "self-signed certificate".into(),
        _ if no_chain => "unable to verify the first certificate".into(),
        _ => "unable to get local issuer certificate".into(),
    }
}

/// Un elemento DER: (tag, contenuto, resto)
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let first = *b.get(1)? as usize;
    let (len, head) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let len = b
            .get(2..2 + n)?
            .iter()
            .fold(0usize, |a, &x| a << 8 | x as usize);
        (len, 2 + n)
    };
    let body = b.get(head..head.checked_add(len)?)?;
    Some((tag, body, &b[head + len..]))
}

/// Emittente uguale al soggetto (certificato firmato da sé)
fn self_issued(cert: &[u8]) -> bool {
    let parse = || {
        let (_, c, _) = der(cert)?;
        let (_, mut tbs, _) = der(c)?;
        // [0] versione (facoltativa), numero di serie, algoritmo, emittente, validità, soggetto
        if tbs.first() == Some(&0xA0) {
            tbs = der(tbs)?.2;
        }
        let rest = der(tbs)?.2;
        let rest = der(rest)?.2;
        let (_, issuer, rest) = der(rest)?;
        let rest = der(rest)?.2;
        let (_, subject, _) = der(rest)?;
        Some(issuer == subject)
    };
    parse().unwrap_or(false)
}

/// `connect ECONNREFUSED`, `getaddrinfo ENOTFOUND` come in Node.js
fn node_io(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::ConnectionReset => "read ECONNRESET".into(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => "socket hang up".into(),
        _ => e.to_string(),
    }
}

/// tedious: tutti gli indirizzi del nome, uno dopo l'altro
fn tcp(host: &str, port: u16, deadline: Instant) -> std::result::Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => return Err(format!("getaddrinfo ENOTFOUND {host}")),
    };
    if addrs.is_empty() {
        return Err(format!("getaddrinfo ENOTFOUND {host}"));
    }
    for a in addrs {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timeout".into());
        }
        match TcpStream::connect_timeout(&a, left) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err("timeout".into()),
            Err(_) => continue,
        }
    }
    Err("Could not connect (sequence)".into())
}

fn ucs2(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn prelogin(encrypt: bool) -> Vec<u8> {
    // VERSION, ENCRYPTION, INSTOPT, THREADID, MARS, FEDAUTHREQUIRED come tedious
    let opts: [(u8, Vec<u8>); 6] = [
        (0x00, vec![0, 0, 0, 0, 0, 0]),
        (0x01, vec![if encrypt { 0x01 } else { 0x02 }]),
        (0x02, vec![0]),
        (0x03, vec![0, 0, 0, 0]),
        (0x04, vec![0]),
        (0x06, vec![0x01]),
    ];
    let mut head = vec![];
    let mut data = vec![];
    let mut off = (opts.len() * 5 + 1) as u16;
    for (tok, d) in &opts {
        head.push(*tok);
        head.extend_from_slice(&off.to_be_bytes());
        head.extend_from_slice(&(d.len() as u16).to_be_bytes());
        off += d.len() as u16;
        data.extend_from_slice(d);
    }
    head.push(0xFF);
    head.extend(data);
    head
}

/// Il valore ENCRYPTION della risposta al PRELOGIN
fn prelogin_encryption(b: &[u8]) -> u8 {
    let mut i = 0;
    while i + 5 <= b.len() && b[i] != 0xFF {
        let off = u16::from_be_bytes([b[i + 1], b[i + 2]]) as usize;
        if b[i] == 0x01 && off < b.len() {
            return b[off];
        }
        i += 5;
    }
    0x02
}

fn login7(o: &Options) -> Vec<u8> {
    let host = hostname();
    let scramble: Vec<u8> = ucs2(&o.password)
        .into_iter()
        .map(|b| ((b & 0x0f) << 4 | b >> 4) ^ 0xa5)
        .collect();
    // campi variabili nell'ordine dei puntatori: host, utente, password, app, server,
    // estensione, libreria, lingua, database
    let fields: Vec<Vec<u8>> = vec![
        ucs2(&host),
        ucs2(&o.user),
        scramble,
        ucs2("Kelbo"),
        ucs2(&o.host),
        vec![],
        ucs2("Kelbo"),
        ucs2("us_english"),
        ucs2(&o.database),
    ];
    let fixed = 94usize;
    let mut data: Vec<u8> = vec![];
    let mut ptrs: Vec<u8> = vec![];
    let mut ext_ptr_at = 0;
    for (i, f) in fields.iter().enumerate() {
        let off = (fixed + data.len()) as u16;
        ptrs.extend_from_slice(&off.to_le_bytes());
        if i == 5 {
            // estensione: 4 byte con la posizione delle feature
            ptrs.extend_from_slice(&4u16.to_le_bytes());
            ext_ptr_at = data.len();
            data.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            ptrs.extend_from_slice(&((f.len() / 2) as u16).to_le_bytes());
            data.extend_from_slice(f);
        }
    }
    // ClientID (6 byte), SSPI, AtchDBFile, ChangePassword, cbSSPILong
    ptrs.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
    for _ in 0..3 {
        let off = (fixed + data.len()) as u16;
        ptrs.extend_from_slice(&off.to_le_bytes());
        ptrs.extend_from_slice(&0u16.to_le_bytes());
    }
    ptrs.extend_from_slice(&0u32.to_le_bytes());
    // feature: UTF8_SUPPORT, poi il terminatore
    let feat_off = (fixed + data.len()) as u32;
    data[ext_ptr_at..ext_ptr_at + 4].copy_from_slice(&feat_off.to_le_bytes());
    data.extend_from_slice(&[0x0a, 1, 0, 0, 0, 0x01, 0xff]);

    let mut out = vec![];
    let total = (fixed + data.len()) as u32;
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&0x7400_0004u32.to_le_bytes());
    out.extend_from_slice(&4096u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&std::process::id().to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&[0xF0, 0x00, 0x00, 0x18]);
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0x0409u32.to_le_bytes());
    out.extend(ptrs);
    debug_assert_eq!(out.len(), fixed);
    out.extend(data);
    out
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
        })
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "localhost".into())
}

// ---- lettura dei token ----

/// I byte di un messaggio di risposta, letti pacchetto per pacchetto
struct Msg {
    buf: Vec<u8>,
    pos: usize,
    eom: bool,
}

/// Un evento della risposta a una richiesta
pub enum Event {
    Columns(Vec<Column>),
    Row(Vec<Val>),
    /// DONE o DONEINPROC: righe toccate se contate
    Done(Option<u64>),
    Error(ServerError),
}

pub struct Conn {
    p: Packets<Stream>,
    txn: [u8; 8],
    collation: [u8; 5],
    pub broken: bool,
    request_timeout: Duration,
    // risposta in corso
    msg: Option<Msg>,
    columns: Vec<Column>,
    pending_end: bool,
}

impl Conn {
    pub fn connect(o: &Options) -> Result<Conn> {
        let target = format!("{}:{}", o.host, o.port);
        let deadline = Instant::now() + o.connect_timeout;
        let timeout_err = || {
            TdsError::new(
                format!(
                    "Failed to connect to {target} in {}ms",
                    o.connect_timeout.as_millis()
                ),
                "ETIMEOUT",
            )
        };
        let sock =
            |m: String| TdsError::new(format!("Failed to connect to {target} - {m}"), "ESOCKET");
        let s = match tcp(&o.host, o.port, deadline) {
            Ok(s) => s,
            Err(m) if m == "timeout" => return Err(timeout_err()),
            Err(m) => return Err(sock(m)),
        };
        let io_err = |e: io::Error| {
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) {
                timeout_err()
            } else {
                sock(node_io(&e))
            }
        };
        let left = || {
            let d = deadline.saturating_duration_since(Instant::now());
            Some(d.max(Duration::from_millis(1)))
        };
        let _ = s.set_read_timeout(left());
        let _ = s.set_write_timeout(left());
        let mut p = Packets {
            s,
            size: 4096,
            id: 0,
        };
        p.send(PKT_PRELOGIN, &prelogin(o.encrypt)).map_err(io_err)?;
        let resp = p.read_message().map_err(io_err)?;
        let enc = prelogin_encryption(&resp);
        let stream = if enc == 0x01 || enc == 0x03 {
            if !o.encrypt {
                return Err(TdsError::new(
                    "Server requires encryption, set 'encrypt' config option to true.",
                    "EENCRYPT",
                ));
            }
            let name = ServerName::try_from(o.host.clone())
                .map_err(|_| sock(format!("invalid server name {}", o.host)))?;
            let mut tls = rustls::ClientConnection::new(
                Arc::new(tls_config(o.trust_server_certificate)),
                name,
            )
            .map_err(|e| sock(e.to_string()))?;
            {
                let mut hs = Handshake {
                    p: &mut p,
                    pending: vec![],
                    out: vec![],
                };
                while tls.is_handshaking() {
                    if let Err(e) = tls.complete_io(&mut hs) {
                        if let Some(te) =
                            e.get_ref().and_then(|x| x.downcast_ref::<rustls::Error>())
                        {
                            let m = match te {
                                rustls::Error::General(m) => m.clone(),
                                other => other.to_string(),
                            };
                            return Err(sock(m));
                        }
                        return Err(io_err(e));
                    }
                    hs.flush().map_err(io_err)?;
                }
            }
            Stream::Tls(Box::new(rustls::StreamOwned::new(tls, p.s)))
        } else {
            Stream::Plain(p.s)
        };
        let mut c = Conn {
            p: Packets {
                s: stream,
                size: 4096,
                id: p.id,
            },
            txn: [0; 8],
            collation: [0; 5],
            broken: false,
            request_timeout: o.request_timeout,
            msg: None,
            columns: vec![],
            pending_end: false,
        };
        c.p.send(PKT_LOGIN7, &login7(o)).map_err(io_err)?;
        let mut logged = false;
        let mut last_error: Option<String> = None;
        c.msg = Some(Msg {
            buf: vec![],
            pos: 0,
            eom: false,
        });
        // il login segue la scadenza della connessione, non requestTimeout
        c.pending_end = true;
        loop {
            match c.token() {
                Ok(Some(Tok::LoginAck)) => logged = true,
                Ok(Some(Tok::Error(e))) => last_error = Some(e.message),
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(Fail::Io(e)) => return Err(io_err(e)),
                Err(Fail::Proto(m)) => return Err(sock(m)),
            }
        }
        if !logged {
            return Err(TdsError::new(
                last_error.unwrap_or_else(|| "Login failed.".into()),
                "ELOGIN",
            ));
        }
        let _ = c.p.s.tcp().set_read_timeout(None);
        let _ = c.p.s.tcp().set_write_timeout(None);
        // opzioni di sessione di tedious
        c.batch_all(INITIAL_SQL).map_err(|e| TdsError {
            message: format!("Failed to connect to {target} - {}", e.message),
            code: "ESOCKET".into(),
        })?;
        Ok(c)
    }

    fn headers(&self) -> Vec<u8> {
        // ALL_HEADERS: descrittore della transazione, una richiesta in corso
        let mut h = vec![];
        h.extend_from_slice(&22u32.to_le_bytes());
        h.extend_from_slice(&18u32.to_le_bytes());
        h.extend_from_slice(&2u16.to_le_bytes());
        h.extend_from_slice(&self.txn);
        h.extend_from_slice(&1u32.to_le_bytes());
        h
    }

    fn send(&mut self, ty: u8, payload: &[u8]) -> Result<()> {
        if self.broken {
            return Err(TdsError::new("Connection is closed.", "ECONNCLOSED"));
        }
        self.drain()?;
        if let Err(e) = self.p.send(ty, payload) {
            self.broken = true;
            return Err(TdsError::new(
                format!("Connection lost - {}", node_io(&e)),
                "ESOCKET",
            ));
        }
        self.msg = Some(Msg {
            buf: vec![],
            pos: 0,
            eom: false,
        });
        self.columns.clear();
        self.pending_end = false;
        Ok(())
    }

    /// Un SQL batch, letto fino in fondo (errori: l'ultimo)
    pub fn batch_all(&mut self, sql: &str) -> Result<()> {
        let mut payload = self.headers();
        payload.extend(ucs2(sql));
        self.send(PKT_SQL_BATCH, &payload)?;
        let mut err = None;
        while let Some(ev) = self.next()? {
            if let Event::Error(e) = ev {
                err = Some(e);
            }
        }
        match err {
            Some(e) => Err((&e).into()),
            None => Ok(()),
        }
    }

    /// `sp_executesql` con i parametri `@p1…` (come `execSql` di tedious)
    pub fn execute_sql(&mut self, sql: &str, params: &[types::Param]) -> Result<()> {
        let mut b = self.headers();
        b.extend_from_slice(&[0xFF, 0xFF, 10, 0, 0, 0]);
        types::nvarchar_param(&mut b, "@statement", Some(sql), &self.collation);
        if !params.is_empty() {
            let decl: Vec<String> = params
                .iter()
                .enumerate()
                .map(|(i, p)| format!("@p{} {}", i + 1, p.declaration()))
                .collect();
            types::nvarchar_param(&mut b, "@params", Some(&decl.join(", ")), &self.collation);
            for (i, p) in params.iter().enumerate() {
                p.write(&mut b, &format!("@p{}", i + 1), &self.collation);
            }
        }
        self.send(PKT_RPC, &b)
    }

    /// Transaction Manager: inizio (READ COMMITTED), conferma, annullamento
    pub fn begin(&mut self) -> Result<()> {
        let mut b = self.headers();
        b.extend_from_slice(&5u16.to_le_bytes());
        b.push(0x02);
        b.push(0);
        self.tm(&b)
    }
    pub fn commit(&mut self) -> Result<()> {
        let mut b = self.headers();
        b.extend_from_slice(&7u16.to_le_bytes());
        b.extend_from_slice(&[0, 0]);
        self.tm(&b)
    }
    pub fn rollback(&mut self) -> Result<()> {
        let mut b = self.headers();
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&[0, 0]);
        self.tm(&b)
    }
    fn tm(&mut self, payload: &[u8]) -> Result<()> {
        self.send(PKT_TM, payload)?;
        let mut err = None;
        while let Some(ev) = self.next()? {
            if let Event::Error(e) = ev {
                err = Some(e);
            }
        }
        match err {
            Some(e) => Err((&e).into()),
            None => Ok(()),
        }
    }

    /// Il prossimo evento della risposta in corso, None alla fine
    pub fn next(&mut self) -> Result<Option<Event>> {
        loop {
            match self.token() {
                Ok(Some(Tok::Columns(c))) => {
                    self.columns = c.clone();
                    return Ok(Some(Event::Columns(c)));
                }
                Ok(Some(Tok::Row(r))) => return Ok(Some(Event::Row(r))),
                Ok(Some(Tok::Done {
                    status,
                    count,
                    proc,
                })) => {
                    if !proc {
                        let n = (status & DONE_COUNT != 0).then_some(count);
                        return Ok(Some(Event::Done(n)));
                    }
                }
                Ok(Some(Tok::Error(e))) => return Ok(Some(Event::Error(e))),
                Ok(Some(_)) => {}
                Ok(None) => {
                    self.msg = None;
                    return Ok(None);
                }
                Err(Fail::Io(e)) => {
                    self.broken = true;
                    self.msg = None;
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) {
                        return Err(self.timed_out());
                    }
                    return Err(TdsError::new(
                        format!("Connection lost - {}", node_io(&e)),
                        "ESOCKET",
                    ));
                }
                Err(Fail::Proto(m)) => {
                    self.broken = true;
                    self.msg = None;
                    return Err(TdsError::new(m, "EREQUEST"));
                }
            }
        }
    }

    /// requestTimeout: nessuna risposta in tempo, la richiesta si annulla
    fn timed_out(&mut self) -> TdsError {
        let err = TdsError::new(
            format!(
                "Timeout: Request failed to complete in {}ms",
                self.request_timeout.as_millis()
            ),
            "ETIMEOUT",
        );
        self.broken = false;
        self.pending_end = true;
        let _ = self
            .p
            .s
            .tcp()
            .set_read_timeout(Some(Duration::from_secs(5)));
        if self.attention().is_err() {
            self.broken = true;
        }
        err
    }

    /// Annulla la richiesta in corso (ATTENTION) e scarta il resto della risposta
    pub fn cancel(&mut self) -> Result<()> {
        if self.msg.is_none() {
            return Ok(());
        }
        let _ = self
            .p
            .s
            .tcp()
            .set_read_timeout(Some(Duration::from_secs(5)));
        self.pending_end = true;
        let r = self.attention();
        let _ = self.p.s.tcp().set_read_timeout(None);
        if r.is_err() {
            self.broken = true;
        }
        r
    }

    fn attention(&mut self) -> Result<()> {
        let lost =
            |e: io::Error| TdsError::new(format!("Connection lost - {}", node_io(&e)), "ESOCKET");
        self.p.send(PKT_ATTENTION, &[]).map_err(lost)?;
        if self.msg.is_none() {
            self.msg = Some(Msg {
                buf: vec![],
                pos: 0,
                eom: false,
            });
        }
        loop {
            match self.token() {
                Ok(Some(Tok::Done { status, .. })) if status & DONE_ATTN != 0 => {
                    // il resto del messaggio dell'attention
                    while let Ok(Some(_)) = self.token() {}
                    self.msg = None;
                    return Ok(());
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    // risposta finita prima dell'attention: la conferma arriva in un nuovo messaggio
                    self.msg = Some(Msg {
                        buf: vec![],
                        pos: 0,
                        eom: false,
                    });
                }
                Err(Fail::Io(e)) => return Err(lost(e)),
                Err(Fail::Proto(m)) => return Err(TdsError::new(m, "ESOCKET")),
            }
        }
    }

    /// Legge fino in fondo una risposta lasciata a metà
    fn drain(&mut self) -> Result<()> {
        while self.msg.is_some() {
            self.next()?;
        }
        Ok(())
    }

    // -- token --

    fn fill(&mut self, n: usize) -> std::result::Result<(), Fail> {
        loop {
            let m = self
                .msg
                .as_mut()
                .ok_or(Fail::Proto("nessuna risposta".into()))?;
            if m.buf.len() - m.pos >= n {
                return Ok(());
            }
            if m.eom {
                return Err(Fail::Proto("risposta TDS troncata".into()));
            }
            m.buf.drain(..m.pos);
            m.pos = 0;
            // requestTimeout di tedious: fino al primo pacchetto della risposta
            let waiting_first = !self.pending_end;
            if waiting_first {
                let _ = self.p.s.tcp().set_read_timeout(Some(self.request_timeout));
            }
            let (last, data) = self.p.read().map_err(Fail::Io)?;
            if waiting_first {
                let _ = self.p.s.tcp().set_read_timeout(None);
                self.pending_end = true;
            }
            let m = self.msg.as_mut().expect("risposta");
            m.buf.extend_from_slice(&data);
            m.eom = last;
        }
    }

    fn at_end(&mut self) -> std::result::Result<bool, Fail> {
        loop {
            let m = self
                .msg
                .as_ref()
                .ok_or(Fail::Proto("nessuna risposta".into()))?;
            if m.pos < m.buf.len() {
                return Ok(false);
            }
            if m.eom {
                return Ok(true);
            }
            self.fill(1)?;
        }
    }

    fn take(&mut self, n: usize) -> std::result::Result<Vec<u8>, Fail> {
        self.fill(n)?;
        let m = self.msg.as_mut().expect("risposta");
        let v = m.buf[m.pos..m.pos + n].to_vec();
        m.pos += n;
        Ok(v)
    }
    fn u8(&mut self) -> std::result::Result<u8, Fail> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> std::result::Result<u16, Fail> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> std::result::Result<u32, Fail> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> std::result::Result<u64, Fail> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().expect("8 byte")))
    }
    fn b_varchar(&mut self) -> std::result::Result<String, Fail> {
        let n = self.u8()? as usize;
        Ok(types::from_ucs2(&self.take(n * 2)?))
    }
    fn us_varchar(&mut self) -> std::result::Result<String, Fail> {
        let n = self.u16()? as usize;
        Ok(types::from_ucs2(&self.take(n * 2)?))
    }

    fn token(&mut self) -> std::result::Result<Option<Tok>, Fail> {
        if self.msg.is_none() {
            return Ok(None);
        }
        if self.at_end()? {
            return Ok(None);
        }
        let t = self.u8()?;
        Ok(Some(match t {
            0x81 => Tok::Columns(self.colmetadata()?),
            0xD1 => {
                let cols = self.columns.clone();
                let mut row = Vec::with_capacity(cols.len());
                for c in &cols {
                    row.push(self.value(c)?);
                }
                Tok::Row(row)
            }
            0xD2 => {
                let cols = self.columns.clone();
                let bitmap = self.take(cols.len().div_ceil(8))?;
                let mut row = Vec::with_capacity(cols.len());
                for (i, c) in cols.iter().enumerate() {
                    if bitmap[i / 8] >> (i % 8) & 1 == 1 {
                        row.push(Val::Null);
                    } else {
                        row.push(self.value(c)?);
                    }
                }
                Tok::Row(row)
            }
            0xFD..=0xFF => {
                let status = self.u16()?;
                let _cmd = self.u16()?;
                let count = self.u64()?;
                Tok::Done {
                    status,
                    count,
                    proc: t == 0xFE,
                }
            }
            0xAA | 0xAB => {
                let len = self.u16()? as usize;
                let b = self.take(len)?;
                let number = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let mlen = u16::from_le_bytes([b[6], b[7]]) as usize;
                let message = types::from_ucs2(&b[8..8 + mlen * 2]);
                if t == 0xAA {
                    Tok::Error(ServerError { number, message })
                } else {
                    Tok::Other
                }
            }
            0xE3 => {
                let len = self.u16()? as usize;
                let b = self.take(len)?;
                self.envchange(&b);
                Tok::Other
            }
            0xAD => {
                let len = self.u16()? as usize;
                self.take(len)?;
                Tok::LoginAck
            }
            0xAE => {
                loop {
                    let id = self.u8()?;
                    if id == 0xFF {
                        break;
                    }
                    let len = self.u32()? as usize;
                    self.take(len)?;
                }
                Tok::Other
            }
            0x79 => {
                self.u32()?;
                Tok::Other
            }
            0xA9 | 0xA4 | 0xA5 | 0xED | 0xEE => {
                let len = if t == 0xEE {
                    self.u32()? as usize
                } else {
                    self.u16()? as usize
                };
                self.take(len)?;
                Tok::Other
            }
            0xAC => {
                // RETURNVALUE: ordinale, nome, stato, user type, flag, tipo, valore
                self.u16()?;
                self.b_varchar()?;
                self.u8()?;
                self.u32()?;
                self.u16()?;
                let c = self.type_info(String::new())?;
                self.value(&c)?;
                Tok::Other
            }
            other => return Err(Fail::Proto(format!("token TDS sconosciuto 0x{other:02x}"))),
        }))
    }

    fn envchange(&mut self, b: &[u8]) {
        let Some(&ty) = b.first() else { return };
        match ty {
            // dimensione dei pacchetti
            4 => {
                if let Some(&n) = b.get(1) {
                    let s = types::from_ucs2(&b[2..(2 + n as usize * 2).min(b.len())]);
                    if let Ok(size) = s.parse::<usize>() {
                        self.p.size = size.max(512);
                    }
                }
            }
            // collation del database
            7 => {
                if b.get(1) == Some(&5) && b.len() >= 7 {
                    self.collation.copy_from_slice(&b[2..7]);
                }
            }
            // inizio transazione: il nuovo descrittore
            8 => {
                if b.get(1) == Some(&8) && b.len() >= 10 {
                    self.txn.copy_from_slice(&b[2..10]);
                }
            }
            // fine transazione
            9 | 10 | 17 => self.txn = [0; 8],
            _ => {}
        }
    }

    fn colmetadata(&mut self) -> std::result::Result<Vec<Column>, Fail> {
        let n = self.u16()?;
        if n == 0xFFFF {
            return Ok(vec![]);
        }
        let mut cols = Vec::with_capacity(n as usize);
        for _ in 0..n {
            self.u32()?;
            self.u16()?;
            let mut c = self.type_info(String::new())?;
            if matches!(c.id, 0x22 | 0x23 | 0x63) {
                let parts = self.u8()?;
                for _ in 0..parts {
                    self.us_varchar()?;
                }
            }
            c.name = self.b_varchar()?;
            cols.push(c);
        }
        Ok(cols)
    }

    fn type_info(&mut self, name: String) -> std::result::Result<Column, Fail> {
        let id = self.u8()?;
        let mut c = Column {
            name,
            id,
            len: 0,
            precision: 0,
            scale: 0,
            collation: None,
            plp: false,
            udt: None,
        };
        match id {
            0x1F | 0x30 | 0x32 | 0x34 | 0x38 | 0x3A | 0x3B | 0x3C | 0x3D | 0x3E | 0x7A | 0x7F => {
                c.len = types::fixed_len(id);
            }
            0x24 | 0x26 | 0x68 | 0x6D | 0x6E | 0x6F | 0x25 | 0x27 | 0x2D | 0x2F => {
                c.len = self.u8()? as u32;
                if matches!(id, 0x27 | 0x2F) {
                    c.collation = Some(self.take(5)?.try_into().expect("5"));
                }
            }
            0x37 | 0x3F | 0x6A | 0x6C => {
                c.len = self.u8()? as u32;
                c.precision = self.u8()?;
                c.scale = self.u8()?;
            }
            0x28 => {}
            0x29..=0x2B => c.scale = self.u8()?,
            0xA5 | 0xA7 | 0xAD | 0xAF | 0xE7 | 0xEF => {
                c.len = self.u16()? as u32;
                c.plp = c.len == 0xFFFF;
                if matches!(id, 0xA7 | 0xAF | 0xE7 | 0xEF) {
                    c.collation = Some(self.take(5)?.try_into().expect("5"));
                }
            }
            0x22 | 0x23 | 0x63 | 0x62 => {
                c.len = self.u32()?;
                if matches!(id, 0x23 | 0x63) {
                    c.collation = Some(self.take(5)?.try_into().expect("5"));
                }
            }
            0xF1 => {
                c.plp = true;
                if self.u8()? == 1 {
                    self.b_varchar()?;
                    self.b_varchar()?;
                    self.us_varchar()?;
                }
            }
            0xF0 => {
                c.len = self.u16()? as u32;
                c.plp = true;
                self.b_varchar()?;
                self.b_varchar()?;
                c.udt = Some(self.b_varchar()?);
                self.us_varchar()?;
            }
            other => return Err(Fail::Proto(format!("tipo TDS sconosciuto 0x{other:02x}"))),
        }
        Ok(c)
    }

    fn plp(&mut self) -> std::result::Result<Option<Vec<u8>>, Fail> {
        let total = self.u64()?;
        if total == u64::MAX {
            return Ok(None);
        }
        let mut out = vec![];
        loop {
            let n = self.u32()? as usize;
            if n == 0 {
                break;
            }
            out.extend(self.take(n)?);
        }
        Ok(Some(out))
    }

    fn value(&mut self, c: &Column) -> std::result::Result<Val, Fail> {
        if c.plp {
            return Ok(match self.plp()? {
                None => Val::Null,
                Some(b) => types::decode(c, &b),
            });
        }
        let data = match c.id {
            0x1F => return Ok(Val::Null),
            0x30 | 0x32 | 0x34 | 0x38 | 0x3A | 0x3B | 0x3C | 0x3D | 0x3E | 0x7A | 0x7F => {
                self.take(c.len as usize)?
            }
            0x24 | 0x26 | 0x68 | 0x6D | 0x6E | 0x6F | 0x37 | 0x3F | 0x6A | 0x6C | 0x28 | 0x29
            | 0x2A | 0x2B | 0x25 | 0x27 | 0x2D | 0x2F => {
                let n = self.u8()? as usize;
                if n == 0 {
                    return Ok(Val::Null);
                }
                self.take(n)?
            }
            0xA5 | 0xA7 | 0xAD | 0xAF | 0xE7 | 0xEF => {
                let n = self.u16()?;
                if n == 0xFFFF {
                    return Ok(Val::Null);
                }
                self.take(n as usize)?
            }
            0x22 | 0x23 | 0x63 => {
                let p = self.u8()? as usize;
                if p == 0 {
                    return Ok(Val::Null);
                }
                self.take(p + 8)?;
                let n = self.u32()? as usize;
                self.take(n)?
            }
            0x62 => {
                let n = self.u32()? as usize;
                if n == 0 {
                    return Ok(Val::Null);
                }
                return Ok(types::variant(&self.take(n)?));
            }
            other => return Err(Fail::Proto(format!("tipo TDS sconosciuto 0x{other:02x}"))),
        };
        Ok(types::decode(c, &data))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let _ = self.p.s.tcp().shutdown(std::net::Shutdown::Both);
    }
}

enum Tok {
    Columns(Vec<Column>),
    Row(Vec<Val>),
    Done { status: u16, count: u64, proc: bool },
    Error(ServerError),
    LoginAck,
    Other,
}

enum Fail {
    Io(io::Error),
    Proto(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prelogin_e_login7() {
        let p = prelogin(true);
        assert_eq!(&p[..5], &[0x00, 0, 31, 0, 6]);
        assert_eq!(prelogin_encryption(&p), 0x01);
        assert_eq!(prelogin_encryption(&prelogin(false)), 0x02);
        let o = Options {
            host: "h".into(),
            port: 1433,
            user: "sa".into(),
            password: "ab".into(),
            database: "master".into(),
            encrypt: false,
            trust_server_certificate: false,
            connect_timeout: Duration::from_secs(1),
            request_timeout: Duration::from_secs(1),
        };
        let l = login7(&o);
        assert_eq!(
            u32::from_le_bytes(l[..4].try_into().unwrap()) as usize,
            l.len()
        );
        // password "a" = 0x61 0x00 → nibble scambiati e XOR 0xA5
        let off = u16::from_le_bytes([l[44], l[45]]) as usize;
        assert_eq!(l[off], (0x16) ^ 0xa5);
        assert_eq!(l[off + 1], 0xa5);
    }
}
