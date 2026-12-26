//! Codifiche (Base64, Base64URL, URL, entità HTML, esadecimale, escape Unicode, stringa JSON) e
//! hash (MD5, SHA-1/256/384/512, HMAC), come `view.js` 1.x

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use md5::{Digest, Md5};
use ring::{digest, hmac};

pub const CODECS: [&str; 7] = [
    "base64",
    "base64url",
    "url",
    "html",
    "hex",
    "unicode",
    "json",
];
pub const HASHES: [&str; 5] = ["md5", "sha1", "sha256", "sha384", "sha512"];

pub fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Base64 con o senza `=` finali, spazi ignorati
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let body = clean.trim_end_matches('=');
    if clean.len() - body.len() > 2
        || !body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        || body.len() % 4 == 1
    {
        return None;
    }
    STANDARD_NO_PAD.decode(body).ok()
}

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let clean = s.trim();
    if !clean
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    b64_decode(&clean.replace('-', "+").replace('_', "/"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let clean: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    let clean = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
        .unwrap_or(&clean);
    if clean.len() % 2 != 0 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).ok())
        .collect()
}

/// `encodeURIComponent`
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURIComponent` con `+` come spazio; un `%` sbagliato o byte non UTF-8 → errore
fn url_decode(s: &str) -> Option<String> {
    let b = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn html_encode(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn html_decode(s: &str) -> String {
    let named = |n: &str| -> Option<&str> {
        Some(match n.to_lowercase().as_str() {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            "nbsp" => "\u{a0}",
            "copy" => "©",
            "reg" => "®",
            "euro" => "€",
            "hellip" => "…",
            _ => return None,
        })
    };
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail[1..].find(';').map(|e| e + 1);
        let entity = end.map(|e| &tail[1..e]).filter(|e| {
            !e.is_empty()
                && e.len() <= 12
                && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '#')
        });
        let decoded = entity.and_then(|e| {
            if let Some(n) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X")) {
                u32::from_str_radix(n, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from)
            } else if let Some(n) = e.strip_prefix('#') {
                n.parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from)
            } else {
                named(e).map(str::to_string)
            }
        });
        match (decoded, end) {
            (Some(d), Some(e)) => {
                out.push_str(&d);
                rest = &tail[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn unicode_encode(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if (c as u32) < 128 {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", u));
            }
        }
    }
    out
}

fn unicode_decode(s: &str) -> Option<String> {
    let mut units: Vec<u16> = vec![];
    let mut out = String::new();
    let flush = |units: &mut Vec<u16>, out: &mut String| -> Option<()> {
        if !units.is_empty() {
            out.push_str(&String::from_utf16(units).ok()?);
            units.clear();
        }
        Some(())
    };
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1) == Some(&'u') {
            if chars.get(i + 2) == Some(&'{')
                && let Some(end) = chars[i + 3..].iter().position(|c| *c == '}')
            {
                let h: String = chars[i + 3..i + 3 + end].iter().collect();
                if let Some(c) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                    flush(&mut units, &mut out)?;
                    out.push(c);
                    i += 4 + end;
                    continue;
                }
            }
            let h: String = chars.iter().skip(i + 2).take(4).collect();
            if h.len() == 4
                && let Ok(u) = u16::from_str_radix(&h, 16)
            {
                units.push(u);
                i += 6;
                continue;
            }
        }
        flush(&mut units, &mut out)?;
        out.push(chars[i]);
        i += 1;
    }
    flush(&mut units, &mut out)?;
    Some(out)
}

/// Codifica o decodifica: None se il testo non è valido per la codifica
pub fn run(codec: &str, encode: bool, s: &str) -> Option<String> {
    let utf8 = |b: Vec<u8>| String::from_utf8(b).ok();
    match (codec, encode) {
        ("base64", true) => Some(b64(s.as_bytes())),
        ("base64", false) => b64_decode(s).and_then(utf8),
        ("base64url", true) => Some(b64url(s.as_bytes())),
        ("base64url", false) => b64url_decode(s).and_then(utf8),
        ("url", true) => Some(url_encode(s)),
        ("url", false) => url_decode(s),
        ("html", true) => Some(html_encode(s)),
        ("html", false) => Some(html_decode(s)),
        ("hex", true) => Some(hex(s.as_bytes())),
        ("hex", false) => from_hex(s).and_then(utf8),
        ("unicode", true) => Some(unicode_encode(s)),
        ("unicode", false) => unicode_decode(s),
        ("json", true) => serde_json::to_string(s).ok(),
        ("json", false) => {
            let t = if s.trim().starts_with('"') {
                s.to_string()
            } else {
                format!("\"{s}\"")
            };
            serde_json::from_str::<String>(&t).ok()
        }
        _ => None,
    }
}

/// Hash dei byte, con HMAC se c'è la chiave (non per MD5)
pub fn digest_of(algo: &str, bytes: &[u8], key: Option<&[u8]>) -> Option<Vec<u8>> {
    if algo == "md5" {
        return match key {
            Some(_) => None,
            None => Some(Md5::digest(bytes).to_vec()),
        };
    }
    let (d, h) = match algo {
        "sha1" => (
            &digest::SHA1_FOR_LEGACY_USE_ONLY,
            hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        ),
        "sha256" => (&digest::SHA256, hmac::HMAC_SHA256),
        "sha384" => (&digest::SHA384, hmac::HMAC_SHA384),
        "sha512" => (&digest::SHA512, hmac::HMAC_SHA512),
        _ => return None,
    };
    Some(match key {
        Some(k) => hmac::sign(&hmac::Key::new(h, k), bytes).as_ref().to_vec(),
        None => digest::digest(d, bytes).as_ref().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codifiche_andata_e_ritorno() {
        let text = "Ciao è <b>&\"'</b> 😀 a+b=c/d?";
        for c in CODECS {
            let e = run(c, true, text).unwrap();
            assert_eq!(run(c, false, &e).as_deref(), Some(text), "{c}");
        }
        assert_eq!(run("base64", true, "Kelbo").unwrap(), "S2VsYm8=");
        assert_eq!(run("base64", false, "S2VsYm8").unwrap(), "Kelbo");
        assert_eq!(run("url", true, "a b&c").unwrap(), "a%20b%26c");
        assert_eq!(run("url", false, "a+b").unwrap(), "a b");
        assert!(run("url", false, "%zz").is_none());
        assert_eq!(
            run("html", false, "&lt;&#65;&#x42;&euro;&bogus;").unwrap(),
            "<AB€&bogus;"
        );
        assert_eq!(
            run("unicode", true, "è😀").unwrap(),
            "\\u00e8\\ud83d\\ude00"
        );
        assert_eq!(run("unicode", false, "\\u{1F600}").unwrap(), "😀");
        assert!(run("base64", false, "@@").is_none());
        assert!(run("hex", false, "abc").is_none());
    }

    #[test]
    fn hash_e_hmac() {
        assert_eq!(
            hex(&digest_of("md5", b"abc", None).unwrap()),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            hex(&digest_of("sha256", b"abc", None).unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&digest_of(
                "sha256",
                b"The quick brown fox jumps over the lazy dog",
                Some(b"key")
            )
            .unwrap()),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
        assert!(digest_of("md5", b"abc", Some(b"k")).is_none());
    }
}
