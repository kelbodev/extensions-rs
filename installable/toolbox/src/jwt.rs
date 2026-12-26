//! JWT: decodifica, verifica della firma (HS, RS, PS, ES256/384) con il segreto o la chiave
//! pubblica in PEM (SPKI, PKCS#1), OpenSSH o JWK; firma (HS, RS, PS con PEM PKCS#8 o PKCS#1, ES256/384
//! con PEM PKCS#8 o SEC1). La crittografia è di ring; ES512 non c'è (ring non ha P-521).

use crate::codec::{b64_decode, b64url, b64url_decode};
use ring::hmac;
use ring::rand::SystemRandom;
use ring::signature::{self, KeyPair, RsaPublicKeyComponents};
use serde_json::{Map, Value, json};

/// Il nome dell'errore (chiave `errors.<nome>` del catalogo)
pub type Fail = &'static str;

pub struct Decoded {
    pub header: Value,
    pub payload: Value,
    pub signature: String,
    pub signing_input: String,
}

pub fn decode(token: &str) -> Result<Decoded, Fail> {
    let t = token.trim();
    let t = t
        .strip_prefix("Bearer ")
        .or_else(|| t.strip_prefix("bearer "))
        .unwrap_or(t)
        .trim();
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return Err("jwt_parts");
    }
    let json = |p: &str| -> Result<Value, Fail> {
        let bytes = b64url_decode(p).ok_or("jwt_json")?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| "jwt_json")?;
        Ok(v)
    };
    Ok(Decoded {
        header: json(parts[0])?,
        payload: json(parts[1])?,
        signature: parts.get(2).unwrap_or(&"").to_string(),
        signing_input: format!("{}.{}", parts[0], parts[1]),
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Hmac,
    Rsa,
    Pss,
    Ec,
}

fn algorithm(alg: &str) -> Result<(Kind, u16), Fail> {
    let (k, bits) = alg.split_at(alg.len().min(2));
    let bits: u16 = match bits {
        "256" => 256,
        "384" => 384,
        "512" => 512,
        _ => return Err("jwt_alg"),
    };
    let kind = match k {
        "HS" => Kind::Hmac,
        "RS" => Kind::Rsa,
        "PS" => Kind::Pss,
        "ES" if bits != 512 => Kind::Ec,
        _ => return Err("jwt_alg"),
    };
    Ok((kind, bits))
}

// ---- DER ----

/// Un elemento DER: (tag, contenuto, resto)
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let first = *b.get(1)?;
    let (len, head) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 3 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let body = b.get(head..head + len)?;
    Some((tag, body, &b[head + len..]))
}

fn der_len(n: usize) -> Vec<u8> {
    if n < 0x80 {
        vec![n as u8]
    } else if n < 0x100 {
        vec![0x81, n as u8]
    } else if n < 0x10000 {
        vec![0x82, (n >> 8) as u8, n as u8]
    } else {
        vec![0x83, (n >> 16) as u8, (n >> 8) as u8, n as u8]
    }
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body: Vec<u8> = parts.concat();
    let mut out = vec![tag];
    out.extend(der_len(body.len()));
    out.extend(body);
    out
}

const OID_RSA: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
];
const OID_EC: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22];

/// SPKI → (è EC, chiave: PKCS#1 RSAPublicKey o punto EC)
fn spki(b: &[u8]) -> Option<(bool, Vec<u8>)> {
    let (_, seq, _) = tlv(b)?;
    let (_, alg, rest) = tlv(seq)?;
    let ec = alg.starts_with(OID_EC);
    if !ec && !alg.starts_with(OID_RSA) {
        return None;
    }
    let (tag, bits, _) = tlv(rest)?;
    if tag != 0x03 || bits.first() != Some(&0) {
        return None;
    }
    Some((ec, bits[1..].to_vec()))
}

/// PKCS#1 RSAPublicKey → (n, e)
fn rsa_parts(b: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (_, seq, _) = tlv(b)?;
    let (t1, n, rest) = tlv(seq)?;
    let (t2, e, _) = tlv(rest)?;
    if t1 != 0x02 || t2 != 0x02 {
        return None;
    }
    let strip = |x: &[u8]| {
        let i = x
            .iter()
            .position(|b| *b != 0)
            .unwrap_or(x.len().saturating_sub(1));
        x[i..].to_vec()
    };
    Some((strip(n), strip(e)))
}

struct Pem {
    kind: String,
    bytes: Vec<u8>,
}

fn pem_blocks(text: &str) -> Vec<Pem> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(i) = rest.find("-----BEGIN ") {
        let after = &rest[i + 11..];
        let Some(j) = after.find("-----") else { break };
        let kind = after[..j].to_string();
        let body = &after[j + 5..];
        let end = format!("-----END {kind}-----");
        let Some(k) = body.find(&end) else { break };
        let b64: String = body[..k]
            .lines()
            .filter(|l| !l.contains(':'))
            .collect::<Vec<_>>()
            .concat();
        if let Some(bytes) = b64_decode(&b64) {
            out.push(Pem { kind, bytes });
        }
        rest = &body[k + end.len()..];
    }
    out
}

enum Public {
    Rsa(Vec<u8>, Vec<u8>),
    Ec(Vec<u8>),
}

fn jwk(text: &str) -> Result<Public, Fail> {
    let v: Value = serde_json::from_str(text).map_err(|_| "jwt_key")?;
    let part = |k: &str| v[k].as_str().and_then(b64url_decode).ok_or("jwt_key");
    match v["kty"].as_str() {
        Some("RSA") => Ok(Public::Rsa(part("n")?, part("e")?)),
        Some("EC") => {
            let mut p = vec![4u8];
            p.extend(part("x")?);
            p.extend(part("y")?);
            Ok(Public::Ec(p))
        }
        _ => Err("jwt_key"),
    }
}

/// "ssh-rsa AAAA… commento", "ecdsa-sha2-nistp256 AAAA…"
fn ssh_public(text: &str) -> Option<Result<Public, Fail>> {
    let mut words = text.split_whitespace();
    let kind = words.next()?;
    if kind != "ssh-rsa" && !kind.starts_with("ecdsa-sha2-nistp") {
        return None;
    }
    let buf = b64_decode(words.next()?)?;
    let mut i = 0;
    let mut next = || -> Option<Vec<u8>> {
        let n = u32::from_be_bytes(buf.get(i..i + 4)?.try_into().ok()?) as usize;
        let v = buf.get(i + 4..i + 4 + n)?.to_vec();
        i += 4 + n;
        Some(v)
    };
    let t = next()?;
    if t == b"ssh-rsa" {
        let e = next()?;
        let n = next()?;
        let strip = |x: Vec<u8>| x.into_iter().skip_while(|b| *b == 0).collect::<Vec<u8>>();
        return Some(Ok(Public::Rsa(strip(n), strip(e))));
    }
    let _curve = next()?;
    Some(Ok(Public::Ec(next()?)))
}

fn public_key(text: &str) -> Result<Public, Fail> {
    let t = text.trim();
    if t.starts_with('{') {
        return jwk(t);
    }
    if let Some(k) = ssh_public(t) {
        return k;
    }
    let blocks = pem_blocks(t);
    let Some(b) = blocks
        .iter()
        .find(|b| b.kind == "PUBLIC KEY" || b.kind == "RSA PUBLIC KEY")
    else {
        return Err(if t.contains("PRIVATE KEY") {
            "jwt_need_public"
        } else {
            "jwt_key"
        });
    };
    if b.kind == "RSA PUBLIC KEY" {
        let (n, e) = rsa_parts(&b.bytes).ok_or("jwt_key")?;
        return Ok(Public::Rsa(n, e));
    }
    let (ec, key) = spki(&b.bytes).ok_or("jwt_key")?;
    if ec {
        Ok(Public::Ec(key))
    } else {
        let (n, e) = rsa_parts(&key).ok_or("jwt_key")?;
        Ok(Public::Rsa(n, e))
    }
}

/// Verifica: Ok(true/false), Err con il nome dell'errore
pub fn verify(token: &str, key: &str) -> Result<bool, Fail> {
    let d = decode(token)?;
    let alg = d.header["alg"].as_str().unwrap_or("");
    let (kind, bits) = algorithm(alg)?;
    let sig = b64url_decode(&d.signature).ok_or("jwt_verify")?;
    let msg = d.signing_input.as_bytes();
    if kind == Kind::Hmac {
        let h = match bits {
            256 => hmac::HMAC_SHA256,
            384 => hmac::HMAC_SHA384,
            _ => hmac::HMAC_SHA512,
        };
        return Ok(hmac::verify(&hmac::Key::new(h, key.as_bytes()), msg, &sig).is_ok());
    }
    match (kind, public_key(key)?) {
        (Kind::Rsa | Kind::Pss, Public::Rsa(n, e)) => {
            let params: &signature::RsaParameters = match (kind, bits) {
                (Kind::Rsa, 256) => &signature::RSA_PKCS1_2048_8192_SHA256,
                (Kind::Rsa, 384) => &signature::RSA_PKCS1_2048_8192_SHA384,
                (Kind::Rsa, _) => &signature::RSA_PKCS1_2048_8192_SHA512,
                (_, 256) => &signature::RSA_PSS_2048_8192_SHA256,
                (_, 384) => &signature::RSA_PSS_2048_8192_SHA384,
                _ => &signature::RSA_PSS_2048_8192_SHA512,
            };
            Ok(RsaPublicKeyComponents { n: &n, e: &e }
                .verify(params, msg, &sig)
                .is_ok())
        }
        (Kind::Ec, Public::Ec(point)) => {
            let params: &signature::EcdsaVerificationAlgorithm = if bits == 256 {
                &signature::ECDSA_P256_SHA256_FIXED
            } else {
                &signature::ECDSA_P384_SHA384_FIXED
            };
            Ok(signature::UnparsedPublicKey::new(params, &point)
                .verify(msg, &sig)
                .is_ok())
        }
        _ => Err("jwt_key_mismatch"),
    }
}

/// Firma header (voci in più: kid, typ…) e payload; alg è quello scelto
pub fn sign(
    header: &Map<String, Value>,
    payload: &Value,
    alg: &str,
    key: &str,
) -> Result<String, Fail> {
    let (kind, bits) = algorithm(alg)?;
    let mut h = Map::new();
    h.insert("alg".into(), json!(alg));
    h.insert("typ".into(), json!("JWT"));
    for (k, v) in header {
        if k != "alg" {
            h.insert(k.clone(), v.clone());
        }
    }
    let input = format!(
        "{}.{}",
        b64url(serde_json::to_string(&h).unwrap_or_default().as_bytes()),
        b64url(
            serde_json::to_string(payload)
                .unwrap_or_default()
                .as_bytes()
        )
    );
    let rng = SystemRandom::new();
    let sig: Vec<u8> = match kind {
        Kind::Hmac => {
            let a = match bits {
                256 => hmac::HMAC_SHA256,
                384 => hmac::HMAC_SHA384,
                _ => hmac::HMAC_SHA512,
            };
            hmac::sign(&hmac::Key::new(a, key.as_bytes()), input.as_bytes())
                .as_ref()
                .to_vec()
        }
        Kind::Rsa | Kind::Pss => {
            let t = key.trim();
            if t.contains("ENCRYPTED") {
                return Err("jwt_key_encrypted");
            }
            let blocks = pem_blocks(t);
            let pair = if let Some(b) = blocks.iter().find(|b| b.kind == "PRIVATE KEY") {
                signature::RsaKeyPair::from_pkcs8(&b.bytes).map_err(|_| "jwt_key_mismatch")?
            } else if let Some(b) = blocks.iter().find(|b| b.kind == "RSA PRIVATE KEY") {
                signature::RsaKeyPair::from_der(&b.bytes).map_err(|_| "jwt_key_mismatch")?
            } else if blocks.iter().any(|b| b.kind == "EC PRIVATE KEY") {
                return Err("jwt_key_mismatch");
            } else {
                return Err("jwt_private_key");
            };
            let enc: &dyn signature::RsaEncoding = match (kind, bits) {
                (Kind::Rsa, 256) => &signature::RSA_PKCS1_SHA256,
                (Kind::Rsa, 384) => &signature::RSA_PKCS1_SHA384,
                (Kind::Rsa, _) => &signature::RSA_PKCS1_SHA512,
                (_, 256) => &signature::RSA_PSS_SHA256,
                (_, 384) => &signature::RSA_PSS_SHA384,
                _ => &signature::RSA_PSS_SHA512,
            };
            let mut out = vec![0u8; pair.public().modulus_len()];
            pair.sign(enc, &rng, input.as_bytes(), &mut out)
                .map_err(|_| "jwt_sign")?;
            out
        }
        Kind::Ec => {
            let t = key.trim();
            if t.contains("ENCRYPTED") {
                return Err("jwt_key_encrypted");
            }
            let (alg, oid) = if bits == 256 {
                (&signature::ECDSA_P256_SHA256_FIXED_SIGNING, OID_P256)
            } else {
                (&signature::ECDSA_P384_SHA384_FIXED_SIGNING, OID_P384)
            };
            let blocks = pem_blocks(t);
            let pkcs8 = if let Some(b) = blocks.iter().find(|b| b.kind == "PRIVATE KEY") {
                b.bytes.clone()
            } else if let Some(b) = blocks.iter().find(|b| b.kind == "EC PRIVATE KEY") {
                // SEC1 → PKCS#8
                der(
                    0x30,
                    &[
                        &[0x02, 0x01, 0x00],
                        &der(0x30, &[OID_EC, oid]),
                        &der(0x04, &[&b.bytes]),
                    ],
                )
            } else if blocks.iter().any(|b| b.kind == "RSA PRIVATE KEY") {
                return Err("jwt_key_mismatch");
            } else {
                return Err("jwt_private_key");
            };
            let pair = signature::EcdsaKeyPair::from_pkcs8(alg, &pkcs8, &rng)
                .map_err(|_| "jwt_key_mismatch")?;
            let _ = pair.public_key();
            pair.sign(&rng, input.as_bytes())
                .map_err(|_| "jwt_sign")?
                .as_ref()
                .to_vec()
        }
    };
    Ok(format!("{input}.{}", b64url(&sig)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hs256_firmato_e_verificato() {
        // il token di esempio di jwt.io
        let t = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let d = decode(&format!("Bearer {t}")).unwrap();
        assert_eq!(d.payload["name"], "John Doe");
        assert_eq!(verify(t, "your-256-bit-secret"), Ok(true));
        assert_eq!(verify(t, "altro"), Ok(false));
        let s = sign(&Map::new(), &json!({ "sub": "x" }), "HS384", "k").unwrap();
        assert_eq!(decode(&s).unwrap().header["alg"], "HS384");
        assert_eq!(verify(&s, "k"), Ok(true));
        assert_eq!(decode("a.b.c.d").err(), Some("jwt_parts"));
        assert_eq!(
            sign(&Map::new(), &json!({}), "ES512", "k").err(),
            Some("jwt_alg")
        );
        assert_eq!(decode("e30.!!").err(), Some("jwt_json"));
    }

    fn pem(kind: &str, der: &[u8]) -> String {
        format!(
            "-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n",
            crate::codec::b64(der)
        )
    }

    /// Chiavi generate qui (nessuna chiave nel repository): ES256 in PKCS#8, la pubblica in SPKI
    /// e in OpenSSH; RSA e gli altri formati nei test JavaScript con le chiavi di Node
    #[test]
    fn es256_con_chiavi_generate() {
        let rng = SystemRandom::new();
        let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let pair = signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let spki = der(
            0x30,
            &[&der(0x30, &[OID_EC, OID_P256]), &der(0x03, &[&[0], &point])],
        );
        let blob: Vec<u8> = [&b"ecdsa-sha2-nistp256"[..], b"nistp256", &point]
            .iter()
            .flat_map(|p| [(p.len() as u32).to_be_bytes().to_vec(), p.to_vec()].concat())
            .collect();
        let ssh = format!("ecdsa-sha2-nistp256 {} prova", crate::codec::b64(&blob));
        let mut kid = Map::new();
        kid.insert("kid".into(), json!("k1"));
        let t = sign(
            &kid,
            &json!({ "sub": "kelbo" }),
            "ES256",
            &pem("PRIVATE KEY", pkcs8.as_ref()),
        )
        .unwrap();
        assert_eq!(decode(&t).unwrap().header["kid"], "k1");
        assert_eq!(verify(&t, &pem("PUBLIC KEY", &spki)), Ok(true));
        assert_eq!(verify(&t, &ssh), Ok(true));
        let mut bad = t.clone();
        bad.insert(t.find('.').unwrap() + 2, 'x');
        assert_ne!(verify(&bad, &ssh), Ok(true));
        assert_eq!(
            sign(
                &kid,
                &json!({}),
                "RS256",
                &pem("PRIVATE KEY", pkcs8.as_ref())
            )
            .err(),
            Some("jwt_key_mismatch")
        );
        assert_eq!(
            verify(&t, &pem("PRIVATE KEY", pkcs8.as_ref())).err(),
            Some("jwt_need_public")
        );
        assert_eq!(
            sign(&kid, &json!({}), "RS256", "niente").err(),
            Some("jwt_private_key")
        );
    }
}
