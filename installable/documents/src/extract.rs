//! Tipi di documento e testo estratto. L'estrazione dei formati binari (PDF, Office) gira in un
//! processo figlio (`kelbo-documents --extract <tipo> <file> <uscita>`), con un tempo massimo:
//! un PDF malformato che blocca o fa cadere la libreria non tocca l'estensione.
use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};
use std::io::{Cursor, Read};
use std::path::Path;
use std::time::{Duration, Instant};

/// File più grandi non si indicizzano (e non si mostrano)
pub const MAX_FILE: u64 = 100 * 1024 * 1024;
/// Testo estratto tenuto per documento (caratteri), il resto si scarta
pub const MAX_TEXT: usize = 10_000_000;
/// md e txt modificabili fino a questa dimensione
pub const MAX_EDIT: u64 = 5 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(90);

/// Tipo dal nome del file: md, txt, pdf, docx, sheet, slides, image
pub fn kind_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "md" | "markdown" => "md",
        "txt" => "txt",
        "pdf" => "pdf",
        "docx" => "docx",
        "xlsx" | "xlsm" | "xls" | "ods" => "sheet",
        "pptx" => "slides",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => "image",
        _ => return None,
    })
}

pub fn mime_of(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|x| x.1.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
        "xls" => "application/vnd.ms-excel",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "text/plain; charset=utf-8",
    }
}

/// Una parte del documento: la pagina del PDF, il foglio, la slide (o tutto, per gli altri)
pub struct Part {
    pub label: String,
    pub text: String,
}

// ---- testo (md, txt) ----

/// Codifica riconosciuta: "utf-8", "utf-8-bom", "utf-16le", "utf-16be", "windows-1252"
pub fn decode(bytes: &[u8]) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return (String::from_utf8_lossy(rest).into_owned(), "utf-8-bom");
    }
    if bytes.starts_with(&[0xff, 0xfe]) {
        let (s, _, _) = encoding_rs::UTF_16LE.decode(bytes);
        return (s.into_owned(), "utf-16le");
    }
    if bytes.starts_with(&[0xfe, 0xff]) {
        let (s, _, _) = encoding_rs::UTF_16BE.decode(bytes);
        return (s.into_owned(), "utf-16be");
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), "utf-8"),
        Err(_) => {
            let (s, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
            (s.into_owned(), "windows-1252")
        }
    }
}

/// Testo da salvare nella codifica del file; None se qualche carattere non vi è rappresentabile
pub fn encode(text: &str, encoding: &str) -> Option<Vec<u8>> {
    Some(match encoding {
        "utf-8-bom" => [&[0xef, 0xbb, 0xbf][..], text.as_bytes()].concat(),
        "utf-16le" | "utf-16be" => {
            let le = encoding == "utf-16le";
            let mut out = if le {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            for u in text.encode_utf16() {
                out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            out
        }
        "windows-1252" => {
            let (b, _, lost) = encoding_rs::WINDOWS_1252.encode(text);
            if lost {
                return None;
            }
            b.into_owned()
        }
        _ => text.as_bytes().to_vec(),
    })
}

/// Fine riga prevalente del testo: "crlf" o "lf"
pub fn line_ending(text: &str) -> &'static str {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    if crlf > lf { "crlf" } else { "lf" }
}

// ---- Office (zip + XML) ----

fn zip_entry(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let mut f = archive.by_name(name).ok()?;
    // un XML enorme in un archivio piccolo (bomba zip): si legge al massimo questo
    let mut out = vec![];
    f.by_ref()
        .take(200 * 1024 * 1024)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// Testo di un XML di Office: `t` (w:t, a:t) con le interruzioni di paragrafo, riga e tabulazione
fn office_text(xml: &[u8]) -> String {
    let mut r = Reader::from_reader(xml);
    let mut out = String::new();
    let mut in_text = false;
    let mut buf = vec![];
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                in_text = e.local_name().as_ref() == b"t";
            }
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"tab" => out.push('\t'),
                b"br" | b"cr" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Text(t)) if in_text => {
                if let Ok(s) = t.unescape() {
                    out.push_str(&s);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => out.push('\n'),
                b"tc" => out.push('\t'),
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn docx(bytes: &[u8]) -> Result<Vec<Part>, String> {
    let mut a = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "unreadable".to_string())?;
    let xml = zip_entry(&mut a, "word/document.xml").ok_or("unreadable")?;
    Ok(vec![Part {
        label: String::new(),
        text: office_text(&xml),
    }])
}

fn pptx(bytes: &[u8]) -> Result<Vec<Part>, String> {
    let mut a = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "unreadable".to_string())?;
    let mut slides: Vec<(u32, String)> = a
        .file_names()
        .filter_map(|n| {
            let num = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
            Some((num.parse().ok()?, n.to_string()))
        })
        .collect();
    slides.sort();
    let mut parts = vec![];
    for (n, name) in slides {
        let xml = zip_entry(&mut a, &name).unwrap_or_default();
        parts.push(Part {
            label: format!("slide:{n}"),
            text: office_text(&xml),
        });
    }
    Ok(parts)
}

fn sheet(bytes: &[u8]) -> Result<Vec<Part>, String> {
    use calamine::{Data, Reader as _};
    let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
        .map_err(|_| "unreadable".to_string())?;
    let mut parts = vec![];
    for name in wb.sheet_names() {
        let Ok(range) = wb.worksheet_range(&name) else {
            continue;
        };
        let mut text = String::new();
        for row in range.rows() {
            let cells: Vec<String> = row
                .iter()
                .map(|c| match c {
                    Data::Empty => String::new(),
                    Data::String(s) => s.replace(['\t', '\n'], " "),
                    other => other.to_string(),
                })
                .collect();
            if cells.iter().any(|c| !c.is_empty()) {
                text.push_str(cells.join("\t").trim_end());
            }
            text.push('\n');
            if text.len() > MAX_TEXT {
                break;
            }
        }
        parts.push(Part {
            label: format!("sheet:{name}"),
            text,
        });
    }
    Ok(parts)
}

fn pdf(bytes: &[u8]) -> Result<Vec<Part>, String> {
    let pages = pdf_extract::extract_text_from_mem_by_pages(bytes).map_err(|e| {
        if format!("{e:?}").to_lowercase().contains("encrypt") {
            "encrypted".to_string()
        } else {
            "unreadable".to_string()
        }
    })?;
    Ok(pages
        .into_iter()
        .enumerate()
        .map(|(i, text)| Part {
            label: format!("page:{}", i + 1),
            text,
        })
        .collect())
}

/// Estrazione nel processo stesso (usata dal processo figlio e per md/txt)
pub fn extract_here(kind: &str, bytes: &[u8]) -> Result<Vec<Part>, String> {
    match kind {
        "md" | "txt" => Ok(vec![Part {
            label: String::new(),
            text: decode(bytes).0,
        }]),
        "docx" => docx(bytes),
        "slides" => pptx(bytes),
        "sheet" => sheet(bytes),
        "pdf" => pdf(bytes),
        // nessun testo senza OCR: si trovano per nome e percorso
        "image" => Ok(vec![]),
        _ => Err("unsupported".into()),
    }
}

/// Punto d'ingresso del processo figlio: scrive `{ parts }` o `{ error }` nel file d'uscita
pub fn child_main(kind: &str, src: &Path, out: &Path) -> i32 {
    let res = std::fs::read(src)
        .map_err(|_| "unreadable".to_string())
        .and_then(|b| extract_here(kind, &b));
    let v = match res {
        Ok(parts) => {
            json!({ "parts": parts.iter().map(|p| json!({ "label": p.label, "text": p.text })).collect::<Vec<_>>() })
        }
        Err(e) => json!({ "error": e }),
    };
    match std::fs::write(out, v.to_string()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// Testo del file: md/txt qui, gli altri nel processo figlio. Errori: "unreadable", "encrypted",
/// "timeout", "failed" (il processo è caduto)
pub fn extract(kind: &str, path: &Path, tmp_dir: &Path) -> Result<Vec<Part>, String> {
    if kind == "image" {
        return Ok(vec![]);
    }
    let mut parts = if kind == "md" || kind == "txt" {
        let bytes = std::fs::read(path).map_err(|_| "unreadable".to_string())?;
        extract_here(kind, &bytes)?
    } else {
        run_child(kind, path, tmp_dir)?
    };
    // testo oltre il limite scartato, parti vuote in fondo comprese
    let mut total = 0;
    for p in parts.iter_mut() {
        if total >= MAX_TEXT {
            p.text.clear();
            continue;
        }
        if total + p.text.len() > MAX_TEXT {
            let mut cut = MAX_TEXT - total;
            while !p.text.is_char_boundary(cut) {
                cut -= 1;
            }
            p.text.truncate(cut);
        }
        total += p.text.len();
    }
    Ok(parts)
}

fn run_child(kind: &str, path: &Path, tmp_dir: &Path) -> Result<Vec<Part>, String> {
    let exe = std::env::current_exe().map_err(|_| "failed".to_string())?;
    std::fs::create_dir_all(tmp_dir).map_err(|_| "failed".to_string())?;
    let out = tmp_dir.join(format!("extract-{}.json", kelbo_ext::random_uuid()));
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--extract")
        .arg(kind)
        .arg(path)
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|_| "failed".to_string())?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let read = std::fs::read_to_string(&out);
    let _ = std::fs::remove_file(&out);
    let Some(status) = status else {
        return Err("timeout".into());
    };
    let v: Value = match (status.success(), read) {
        (true, Ok(s)) => serde_json::from_str(&s).map_err(|_| "failed".to_string())?,
        _ => return Err("failed".into()),
    };
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    Ok(v["parts"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| Part {
                    label: p["label"].as_str().unwrap_or_default().to_string(),
                    text: p["text"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codifiche() {
        assert_eq!(decode("perché".as_bytes()), ("perché".into(), "utf-8"));
        assert_eq!(decode(&[0x70, 0xe8]), ("pè".into(), "windows-1252"));
        assert_eq!(decode(&[0xef, 0xbb, 0xbf, b'a']), ("a".into(), "utf-8-bom"));
        for enc in ["utf-8", "utf-8-bom", "utf-16le", "utf-16be", "windows-1252"] {
            let b = encode("città\r\n€", enc).unwrap();
            assert_eq!(decode(&b), ("città\r\n€".into(), enc), "{enc}");
        }
        assert!(encode("日本", "windows-1252").is_none());
        assert_eq!(line_ending("a\r\nb\r\nc\n"), "crlf");
        assert_eq!(line_ending("a\nb"), "lf");
        assert_eq!(kind_of("Report.DOCX"), Some("docx"));
        assert_eq!(kind_of("a.doc"), None);
        assert_eq!(kind_of("Schema.SVG"), Some("image"));
        assert_eq!(kind_of("noext"), None);
    }

    #[test]
    fn xml_di_office() {
        let xml = br#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>Ciao</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> mondo &amp; c</w:t></w:r></w:p><w:p><w:r><w:t>riga 2</w:t><w:br/><w:t>3</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(office_text(xml), "Ciao\t mondo & c\nriga 2\n3\n");
    }
}
