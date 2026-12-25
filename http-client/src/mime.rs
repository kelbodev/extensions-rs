//! Tipi MIME ↔ estensioni dei file: nome del file scaricato da una risposta binaria e
//! Content-Type dei file inviati (corpo "file" e campi file dei form multipart)

use regex::Regex;
use std::sync::LazyLock;

const TYPES: [(&str, &str); 38] = [
    ("json", "application/json"),
    ("pdf", "application/pdf"),
    ("zip", "application/zip"),
    ("gz", "application/gzip"),
    ("tar", "application/x-tar"),
    ("7z", "application/x-7z-compressed"),
    ("xml", "application/xml"),
    ("csv", "text/csv"),
    ("txt", "text/plain"),
    ("html", "text/html"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
    ("ico", "image/x-icon"),
    ("bmp", "image/bmp"),
    ("tif", "image/tiff"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("mov", "video/quicktime"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("xls", "application/vnd.ms-excel"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("doc", "application/msword"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("rtf", "application/rtf"),
    ("epub", "application/epub+zip"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("wasm", "application/wasm"),
    ("bin", "application/octet-stream"),
];
/// Tipo → estensione in più (`Object.assign(EXT_OF, …)` di Kelbo 2)
const MORE_EXT: [(&str, &str); 5] = [
    ("jpg", "image/jpg"),
    ("zip", "application/x-zip-compressed"),
    ("gz", "application/x-gzip"),
    ("xml", "text/xml"),
    ("pdf", "application/x-pdf"),
];

fn alias(ext: &str) -> &str {
    match ext {
        "jpeg" => "jpg",
        "htm" => "html",
        "tiff" => "tif",
        "yml" => "yaml",
        e => e,
    }
}

/// `path.extname(name)`: dall'ultimo punto del nome (non iniziale), punto compreso
pub fn extname(name: &str) -> &str {
    let base = name
        .rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or(name);
    match base.rfind('.') {
        Some(0) | None => "",
        Some(i) => &base[i..],
    }
}

/// Content-Type di un file dal nome (application/octet-stream se sconosciuto)
pub fn type_of_file(name: &str) -> &'static str {
    let ext = extname(name).get(1..).unwrap_or("").to_lowercase();
    let ext = alias(&ext);
    TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, t)| *t)
        .unwrap_or("application/octet-stream")
}

fn ext_of(t: &str) -> Option<&'static str> {
    // l'ultima voce con quel tipo vince (Object.fromEntries, poi Object.assign)
    TYPES
        .iter()
        .chain(MORE_EXT.iter())
        .filter(|(_, ty)| *ty == t)
        .map(|(e, _)| *e)
        .next_back()
}

/// Nome sicuro per il download: niente cartelle, caratteri di controllo o riservati
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['\\', '/']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || c == '\u{7f}' || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.');
    crate::send::slice16(trimmed, 0, Some(200))
}

static STAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"filename\*\s*=\s*(?:UTF-8|utf-8)?'[^']*'([^;]+)").unwrap());
static QUOTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"filename\s*=\s*"([^"]*)""#).unwrap());
static PLAIN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"filename\s*=\s*([^;]+)").unwrap());
static TYPE_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z]+/(?:x-)?([a-z0-9]{1,8})$").unwrap());

/// `decodeURIComponent`: None se la codifica non è valida
pub fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Nome del file di una risposta: Content-Disposition (filename* o filename), altrimenti
/// "response.<estensione del Content-Type>" (response.bin se il tipo è sconosciuto)
pub fn file_name_of(headers: &[(String, String)]) -> String {
    let get = |n: &str| {
        headers
            .iter()
            .find(|(k, _)| k.to_lowercase() == n)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
            .unwrap_or("")
    };
    let disposition = get("content-disposition");
    let mut name: Option<String> = None;
    if let Some(c) = STAR_RE.captures(disposition) {
        let raw = c[1].trim();
        let raw = raw.strip_prefix('"').unwrap_or(raw);
        let raw = raw.strip_suffix('"').unwrap_or(raw);
        name = decode_uri_component(raw).filter(|n| !n.is_empty());
    }
    if name.is_none() {
        name = QUOTED_RE
            .captures(disposition)
            .map(|c| c[1].to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| {
                PLAIN_RE
                    .captures(disposition)
                    .map(|c| c[1].trim().to_string())
                    .filter(|n| !n.is_empty())
            });
    }
    let name = name.map(|n| safe_name(&n)).unwrap_or_default();
    if !name.is_empty() {
        return name;
    }
    let t = get("content-type")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let ext = ext_of(&t)
        .map(str::to_string)
        .or_else(|| TYPE_EXT_RE.captures(&t).map(|c| c[1].to_string()))
        .unwrap_or_else(|| "bin".into());
    format!("response.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tipi_e_nomi() {
        assert_eq!(type_of_file("a/b.JPEG"), "image/jpeg");
        assert_eq!(type_of_file(".bashrc"), "application/octet-stream");
        assert_eq!(type_of_file("x.yml"), "application/octet-stream");
        let h = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        assert_eq!(
            file_name_of(&h("Content-Type", "image/jpg")),
            "response.jpg"
        );
        assert_eq!(
            file_name_of(&h("Content-Type", "application/x-foo")),
            "response.foo"
        );
        assert_eq!(
            file_name_of(&h(
                "content-disposition",
                "attachment; filename*=UTF-8''r%C3%A9.txt"
            )),
            "ré.txt"
        );
        assert_eq!(
            file_name_of(&h(
                "Content-Disposition",
                r#"attachment; filename="../a:b.txt""#
            )),
            "a_b.txt"
        );
        assert_eq!(
            file_name_of(&h("Content-Disposition", "attachment; filename=..x")),
            "x"
        );
        assert_eq!(file_name_of(&[]), "response.bin");
    }
}
