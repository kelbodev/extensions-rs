//! Immagini delle note: ognuna in un file della cartella dati dell'estensione (`images/<id>.img`),
//! cifrato con AES-256-GCM e una chiave casuale sua. La chiave sta nella nota, cioè nella
//! bacheca cifrata con la master password: senza vault sbloccato le immagini non si leggono, e al
//! cambio della password (il core ri-cifra le bacheche) i file restano validi così come sono.
//! Nella nota: `images: [{ id, type, key }]`; alla pagina vanno solo `id` e `type`.
use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use kelbo_ext::wire::{base64, base64_decode};
use kelbo_ext::{Error, Map, Result, Value, json};
use std::path::Path;

/// Al massimo 8 MiB per immagine (in base64 ~11 MiB, sotto il limite di 16 MiB delle richieste)
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAGIC: &[u8; 4] = b"KNI1";
const TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

fn is_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn key_of(entry: &Value) -> Option<[u8; 32]> {
    let k = base64_decode(entry.get("key")?.as_str()?)?;
    k.try_into().ok()
}

/// Voci valide di `images` (le altre si scartano)
pub fn parse_list(v: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(a)) = v else {
        return vec![];
    };
    a.iter()
        .filter(|e| {
            e.get("id").and_then(Value::as_str).is_some_and(is_id)
                && e.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| TYPES.contains(&t))
                && key_of(e).is_some()
        })
        .map(|e| json!({ "id": e["id"], "type": e["type"], "key": e["key"] }))
        .take(super::MAX_IMAGES)
        .collect()
}

/// Le note come le vede la pagina: le immagini senza la chiave
pub fn public_notes(notes: &[Map<String, Value>]) -> Vec<Value> {
    notes
        .iter()
        .map(|n| {
            let mut n = n.clone();
            if let Some(Value::Array(list)) = n.get_mut("images") {
                for e in list.iter_mut() {
                    if let Value::Object(m) = e {
                        m.remove("key");
                    }
                }
            }
            Value::Object(n)
        })
        .collect()
}

pub fn ids(note: &Map<String, Value>) -> Vec<String> {
    match note.get("images") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|e| e.get("id").and_then(Value::as_str).map(String::from))
            .collect(),
        _ => vec![],
    }
}

pub fn find<'a>(note: &'a Map<String, Value>, id: &str) -> Option<&'a Value> {
    match note.get("images") {
        Some(Value::Array(a)) => a
            .iter()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(id)),
        _ => None,
    }
}

/// `{ data }` in base64 → byte, con i limiti di dimensione
pub fn decode(body: &Value) -> Result<Vec<u8>> {
    let s = body
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| err(400, "image_required"))?;
    if s.len() > MAX_BYTES.div_ceil(3) * 4 + 4 {
        return Err(Error::new(
            413,
            "image_too_large",
            json!({ "max": MAX_BYTES / 1024 / 1024 }),
        ));
    }
    let bytes = base64_decode(s).ok_or_else(|| err(400, "image_invalid"))?;
    if bytes.is_empty() {
        return Err(err(400, "image_required"));
    }
    if bytes.len() > MAX_BYTES {
        return Err(Error::new(
            413,
            "image_too_large",
            json!({ "max": MAX_BYTES / 1024 / 1024 }),
        ));
    }
    Ok(bytes)
}

/// Tipo dai primi byte: solo formati raster che il browser mostra (niente SVG, che ha script)
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn file(dir: &Path, id: &str) -> std::path::PathBuf {
    dir.join(format!("{id}.img"))
}

/// Cifra e salva; restituisce la voce da mettere nella nota
pub fn store(dir: &Path, kind: &str, bytes: &[u8]) -> Result<Map<String, Value>> {
    let id = kelbo_ext::random_uuid().replace('-', "");
    let key = Aes256Gcm::generate_key(OsRng);
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ct = Aes256Gcm::new(&key)
        .encrypt(
            &nonce,
            Payload {
                msg: bytes,
                aad: id.as_bytes(),
            },
        )
        .map_err(|_| Error::internal("cifratura dell'immagine"))?;
    std::fs::create_dir_all(dir)?;
    let mut out = Vec::with_capacity(MAGIC.len() + nonce.len() + ct.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    let path = file(dir, &id);
    let tmp = dir.join(format!("{id}.tmp"));
    std::fs::write(&tmp, &out)?;
    std::fs::rename(&tmp, &path)?;
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("type".into(), json!(kind));
    m.insert("key".into(), json!(base64(key.as_slice())));
    Ok(m)
}

/// Legge e decifra: `{ id, type, data }` (base64)
pub fn load(dir: &Path, entry: &Value) -> Result<Value> {
    let id = entry["id"]
        .as_str()
        .filter(|i| is_id(i))
        .unwrap_or_default();
    let key = key_of(entry).ok_or_else(|| err(500, "image_unreadable"))?;
    let raw = match std::fs::read(file(dir, id)) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(err(404, "image_missing"));
        }
        Err(e) => return Err(e.into()),
    };
    if raw.len() < MAGIC.len() + 12 + 16 || &raw[..4] != MAGIC {
        return Err(err(500, "image_unreadable"));
    }
    let nonce = Nonce::from_slice(&raw[4..16]);
    let plain = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
        .decrypt(
            nonce,
            Payload {
                msg: &raw[16..],
                aad: id.as_bytes(),
            },
        )
        .map_err(|_| err(500, "image_unreadable"))?;
    Ok(json!({ "id": id, "type": entry["type"], "data": base64(&plain) }))
}

/// Toglie il file (se c'è); solo id validi, quindi sempre dentro la cartella
pub fn remove(dir: &Path, id: &str) {
    if is_id(id) {
        let _ = std::fs::remove_file(file(dir, id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cifrate_e_rilette() {
        let dir = std::env::temp_dir().join(format!("kelbo-notes-img-{}", std::process::id()));
        let png = [
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..],
            b"resto",
        ]
        .concat();
        assert_eq!(sniff(&png), Some("image/png"));
        assert_eq!(sniff(b"<svg onload=x>"), None);
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        let e = Value::Object(store(&dir, "image/png", &png).unwrap());
        let id = e["id"].as_str().unwrap();
        // sul disco non c'è il contenuto in chiaro
        let raw = std::fs::read(file(&dir, id)).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"resto"));
        let back = load(&dir, &e).unwrap();
        assert_eq!(base64_decode(back["data"].as_str().unwrap()).unwrap(), png);
        // altra chiave o file scambiato: illeggibile
        let mut other = e.clone();
        other["key"] = json!(base64(&[7u8; 32]));
        assert_eq!(load(&dir, &other).unwrap_err().name, "image_unreadable");
        assert_eq!(
            parse_list(Some(
                &json!([e, { "id": "../x", "type": "image/png", "key": "" }])
            ))
            .len(),
            1
        );
        remove(&dir, id);
        assert_eq!(load(&dir, &e).unwrap_err().name, "image_missing");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
