//! HTTPS come il client di Node: certificati verificati con le CA di Mozilla (quelle che Node
//! include) più quelle di `NODE_EXTRA_CA_CERTS`, SNI solo per i nomi, e gli stessi codici
//! d'errore sui certificati (DEPTH_ZERO_SELF_SIGNED_CERT, CERT_HAS_EXPIRED…).

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use std::net::TcpStream;
use std::sync::{Arc, LazyLock, Mutex};

/// Errore TLS già con il testo di Node ("CODICE: messaggio")
#[derive(Debug)]
pub struct TlsFailure(pub String);

impl std::fmt::Display for TlsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TlsFailure {}

static ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    let mut store = RootCertStore::empty();
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(file) = std::env::var_os("NODE_EXTRA_CA_CERTS")
        && let Ok(iter) = CertificateDer::pem_file_iter(file)
    {
        for c in iter.flatten() {
            let _ = store.add(c);
        }
    }
    Arc::new(store)
});

/// Catena presentata dal server, per dare a un'emittente sconosciuta il nome che le dà Node
#[derive(Debug, Default)]
struct Seen {
    self_signed_leaf: bool,
    intermediates: usize,
    last_self_signed: bool,
}

#[derive(Debug)]
struct Verifier {
    inner: Arc<WebPkiServerVerifier>,
    seen: Mutex<Seen>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        *self.seen.lock().expect("tls") = Seen {
            self_signed_leaf: self_signed(end_entity),
            intermediates: intermediates.len(),
            last_self_signed: intermediates.last().is_some_and(|c| self_signed(c)),
        };
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

// ---- DER minimo: emittente e soggetto del certificato ----

/// (tag, contenuto, resto)
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let first = *b.get(1)? as usize;
    let (len, start) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = start.checked_add(len)?;
    Some((tag, b.get(start..end)?, b.get(end..)?))
}

/// Certificato autofirmato: emittente uguale al soggetto
fn self_signed(cert: &[u8]) -> bool {
    let f = || -> Option<bool> {
        let (_, c, _) = der(cert)?;
        let (_, tbs, _) = der(c)?;
        let mut rest = tbs;
        let (tag, _, r) = der(rest)?;
        if tag == 0xa0 {
            rest = r; // versione
        }
        let (_, _, r) = der(rest)?; // numero di serie
        let (_, _, r) = der(r)?; // algoritmo
        let (_, issuer, r) = der(r)?;
        let (_, _, r) = der(r)?; // validità
        let (_, subject, _) = der(r)?;
        Some(issuer == subject)
    };
    f().unwrap_or(false)
}

fn node_message(e: &Error, seen: &Seen, host: &str) -> String {
    match e {
        Error::InvalidCertificate(c) => match c {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                "CERT_HAS_EXPIRED: certificate has expired".into()
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                "CERT_NOT_YET_VALID: certificate is not yet valid".into()
            }
            CertificateError::NotValidForName => format!(
                "ERR_TLS_CERT_ALTNAME_INVALID: Hostname/IP does not match certificate's altnames: Host: {host}. is not in the cert's altnames: "
            ),
            CertificateError::NotValidForNameContext { presented, .. } => {
                // rustls li scrive come DnsName("x") e IpAddress(1.2.3.4)
                let parsed: Vec<(bool, String)> = presented
                    .iter()
                    .map(|n| {
                        if let Some(d) = n
                            .strip_prefix("DnsName(\"")
                            .and_then(|d| d.strip_suffix("\")"))
                        {
                            (false, d.to_string())
                        } else if let Some(ip) = n
                            .strip_prefix("IpAddress(")
                            .and_then(|d| d.strip_suffix(')'))
                        {
                            (true, ip.to_string())
                        } else {
                            (n.parse::<std::net::IpAddr>().is_ok(), n.clone())
                        }
                    })
                    .collect();
                if host.parse::<std::net::IpAddr>().is_ok() {
                    let ips: Vec<&str> = parsed
                        .iter()
                        .filter(|(ip, _)| *ip)
                        .map(|(_, n)| n.as_str())
                        .collect();
                    format!(
                        "ERR_TLS_CERT_ALTNAME_INVALID: Hostname/IP does not match certificate's altnames: IP: {host} is not in the cert's list: {}",
                        ips.join(", ")
                    )
                } else {
                    let names: Vec<String> = parsed
                        .iter()
                        .map(|(ip, n)| {
                            if *ip {
                                format!("IP Address:{n}")
                            } else {
                                format!("DNS:{n}")
                            }
                        })
                        .collect();
                    format!(
                        "ERR_TLS_CERT_ALTNAME_INVALID: Hostname/IP does not match certificate's altnames: Host: {host}. is not in the cert's altnames: {}",
                        names.join(", ")
                    )
                }
            }
            // CaUsedAsEndEntity e simili: un certificato che non porta a una CA nota
            CertificateError::UnknownIssuer | CertificateError::Other(_) => {
                if seen.intermediates == 0 && seen.self_signed_leaf {
                    "DEPTH_ZERO_SELF_SIGNED_CERT: self-signed certificate".into()
                } else if seen.intermediates == 0 {
                    "UNABLE_TO_VERIFY_LEAF_SIGNATURE: unable to verify the first certificate".into()
                } else if seen.last_self_signed {
                    "SELF_SIGNED_CERT_IN_CHAIN: self-signed certificate in certificate chain".into()
                } else {
                    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY: unable to get local issuer certificate"
                        .into()
                }
            }
            CertificateError::Revoked => "CERT_REVOKED: certificate revoked".into(),
            CertificateError::BadSignature => {
                "CERT_SIGNATURE_FAILURE: certificate signature failure".into()
            }
            other => format!("EPROTO: {other:?}"),
        },
        // un server senza TLS su quella porta
        Error::InvalidMessage(_) => "EPROTO: wrong version number".into(),
        other => format!("EPROTO: {other}"),
    }
}

pub struct Tls {
    conn: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    verifier: Arc<Verifier>,
    host: String,
}

fn failure(e: &std::io::Error, verifier: &Verifier, host: &str) -> std::io::Error {
    if let Some(te) = e.get_ref().and_then(|x| x.downcast_ref::<Error>()) {
        let seen = verifier.seen.lock().expect("tls");
        return std::io::Error::other(TlsFailure(node_message(te, &seen, host)));
    }
    std::io::Error::new(e.kind(), e.to_string())
}

impl std::io::Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.conn.read(buf) {
            // chiusura senza close_notify: per HTTP vale come fine dei dati
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
            r => r.map_err(|e| failure(&e, &self.verifier, &self.host)),
        }
    }
}

impl std::io::Write for Tls {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.conn
            .write(buf)
            .map_err(|e| failure(&e, &self.verifier, &self.host))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.conn
            .flush()
            .map_err(|e| failure(&e, &self.verifier, &self.host))
    }
}

/// Connessione TLS sopra il socket già aperto
pub fn connect(
    tcp: TcpStream,
    host: Option<url::Host<&str>>,
) -> Result<Tls, crate::send::SendError> {
    let net = |m: String| {
        crate::send::SendError::with_status("network", kelbo_ext::json!({ "error": m }), 502)
    };
    let (name, label) = match host {
        Some(url::Host::Domain(d)) => (
            ServerName::try_from(d.to_string())
                .map_err(|e| net(format!("ERR_INVALID_ARG_VALUE: {e}")))?,
            d.to_string(),
        ),
        Some(url::Host::Ipv4(ip)) => (
            ServerName::IpAddress(std::net::IpAddr::V4(ip).into()),
            ip.to_string(),
        ),
        Some(url::Host::Ipv6(ip)) => (
            ServerName::IpAddress(std::net::IpAddr::V6(ip).into()),
            ip.to_string(),
        ),
        None => return Err(net("ERR_INVALID_URL: host mancante".into())),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let inner = WebPkiServerVerifier::builder_with_provider(ROOTS.clone(), provider.clone())
        .build()
        .map_err(|e| net(format!("EPROTO: {e}")))?;
    let verifier = Arc::new(Verifier {
        inner,
        seen: Mutex::default(),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| net(format!("EPROTO: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let conn = rustls::ClientConnection::new(Arc::new(config), name)
        .map_err(|e| net(format!("EPROTO: {e}")))?;
    let mut tls = Tls {
        conn: rustls::StreamOwned::new(conn, tcp),
        verifier,
        host: label,
    };
    // handshake subito: gli errori di certificato prima di mandare la richiesta
    while tls.conn.conn.is_handshaking() {
        if let Err(e) = tls.conn.conn.complete_io(&mut tls.conn.sock) {
            let e = failure(&e, &tls.verifier, &tls.host);
            let msg = match e.get_ref().and_then(|x| x.downcast_ref::<TlsFailure>()) {
                Some(t) => t.0.clone(),
                None if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    "ECONNRESET: Client network socket disconnected before secure TLS connection was established".into()
                }
                None => format!("EPROTO: {e}"),
            };
            return Err(net(msg));
        }
    }
    Ok(tls)
}
