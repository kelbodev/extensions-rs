//! Color picker: palette salvate (sezione colorPalettes di config.json, generali o di un progetto,
//! esportabili) e colori usati nei file di un progetto (CSS, SCSS, template, componenti), con i
//! nomi delle variabili CSS e SCSS che li definiscono. Stesse risposte della versione JavaScript
//! (1.1.0), chiavi JSON nello stesso ordine. La matematica del pannello resta in `view.js`.
#![allow(clippy::result_large_err)]
mod native;
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};

const MAX_PALETTES: usize = 200;
const MAX_COLORS: usize = 64;
const MAX_FILES: usize = 3000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_DEPTH: usize = 12;
const EXTENSIONS: [&str; 17] = [
    ".css", ".scss", ".sass", ".less", ".styl", ".html", ".htm", ".vue", ".svelte", ".astro",
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".json", ".svg",
];
const SKIP_DIRS: [&str; 13] = [
    "node_modules",
    "dist",
    "build",
    "out",
    "coverage",
    ".git",
    ".angular",
    ".next",
    ".nuxt",
    ".svelte-kit",
    "vendor",
    "tmp",
    ".cache",
];

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

// ---- colori nel testo ----

/// `parseFloat` di un testo come `-?[\d.]+…`: la parte numerica iniziale, NaN se manca
fn parse_float(t: &str) -> f64 {
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t),
    };
    let int: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = &rest[int.len()..];
    let frac: String = after
        .strip_prefix('.')
        .map(|f| f.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    if int.is_empty() && frac.is_empty() {
        return f64::NAN;
    }
    let v: f64 = format!("0{int}.{frac}0").parse().unwrap_or(f64::NAN);
    if neg { -v } else { v }
}

/// `Math.round(Math.min(255, Math.max(0, v))).toString(16).padStart(2, '0')` (NaN → "NaN")
fn hex2(v: f64) -> String {
    let c = v.clamp(0.0, 255.0);
    if c.is_nan() {
        return "NaN".into();
    }
    format!("{:02x}", (c + 0.5).floor() as u32)
}

fn to_hex(r: f64, g: f64, b: f64, a: f64) -> String {
    let alpha = if a < 1.0 {
        hex2(a * 255.0)
    } else {
        String::new()
    };
    format!("#{}{}{}{alpha}", hex2(r), hex2(g), hex2(b))
}

fn hex_value(h: &str) -> String {
    let mut x = h[1..].to_lowercase();
    if x.len() <= 4 {
        x = x.chars().flat_map(|c| [c, c]).collect();
    }
    if x.len() == 8 && x.ends_with("ff") {
        format!("#{}", &x[..6])
    } else {
        format!("#{x}")
    }
}

fn pct(t: &str, scale: f64) -> f64 {
    if t.ends_with('%') {
        parse_float(t) / 100.0 * scale
    } else {
        parse_float(t)
    }
}

fn hsl_to_hex(h: f64, s: f64, l: f64, a: f64) -> String {
    let (s, l) = (s / 100.0, l / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hh = (((h % 360.0) + 360.0) % 360.0) / 60.0;
    let x = c * (1.0 - ((hh % 2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = if hh < 1.0 {
        (c, x, 0.0)
    } else if hh < 2.0 {
        (x, c, 0.0)
    } else if hh < 3.0 {
        (0.0, c, x)
    } else if hh < 4.0 {
        (0.0, x, c)
    } else if hh < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    to_hex((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0, a)
}

static SLASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*/\s*").expect("re"));
static SPLIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s,]+").expect("re"));
static NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?[0-9.]+(%|deg)?$").expect("re"));
static ALPHA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9.]+%?$").expect("re"));
/// `(--x|$x|@x)?(\s*:\s*)?(#hex | rgb()/hsl())`, con `\b` e `\w` ASCII come in JavaScript
static COLOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(--[A-Za-z0-9_-]+|\$[A-Za-z0-9_-]+|@[A-Za-z0-9_-]+)?(\s*:\s*)?(#[0-9a-fA-F]{8}(?-u:\b)|#[0-9a-fA-F]{6}(?-u:\b)|#[0-9a-fA-F]{3,4}(?-u:\b)|(?-u:\b)(?:rgba?|hsla?)\(([^()]*)\))",
    )
    .expect("re")
});

/// rgb()/hsl() → hex, None se non è un colore
fn function_value(func: &str, body: &str) -> Option<String> {
    let body = SLASH_RE.replace(body, " / ");
    let parts: Vec<&str> = SPLIT_RE.split(&body).filter(|p| !p.is_empty()).collect();
    let slash = parts.iter().position(|p| *p == "/");
    let (v, at) = match slash {
        Some(i) => (&parts[..i], parts.get(i + 1).copied()),
        None => (&parts[..parts.len().min(3)], parts.get(3).copied()),
    };
    if v.len() != 3
        || v.iter().any(|x| !NUM_RE.is_match(x))
        || at.is_some_and(|a| !ALPHA_RE.is_match(a))
    {
        return None;
    }
    // come Math.min(1, Math.max(0, x)): NaN resta NaN
    let a = at.map_or(1.0, |a| pct(a, 1.0).clamp(0.0, 1.0));
    if func.starts_with("rgb") {
        return Some(to_hex(
            pct(v[0], 255.0),
            pct(v[1], 255.0),
            pct(v[2], 255.0),
            a,
        ));
    }
    Some(hsl_to_hex(
        parse_float(v[0]),
        parse_float(v[1]),
        parse_float(v[2]),
        a,
    ))
}

#[derive(Debug, PartialEq)]
struct Found {
    hex: String,
    line: usize,
    name: Option<String>,
}

/// Colori di un testo; name: la variabile che lo definisce (--x, $x, @x)
fn colors_in(text: &str) -> Vec<Found> {
    let mut out = vec![];
    for (i, line) in text.split('\n').enumerate() {
        if js::length(line) > 2000 {
            continue; // righe minimizzate: troppo rumore
        }
        for m in COLOR_RE.captures_iter(line) {
            let value = m.get(3).expect("valore");
            let hex = if value.as_str().starts_with('#') {
                // un colore sta dopo ":", "=", "(", ",", virgolette o spazi: non "a#fff" (ancore, id)
                if let Some(prev) = line[..value.start()].chars().next_back()
                    && !(prev.is_whitespace() || ":=(,'\"`>[{".contains(prev))
                {
                    continue;
                }
                // "#123": un numero di issue, non un colore
                let digits = &value.as_str()[1..];
                if digits.len() <= 4 && digits.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                Some(hex_value(value.as_str()))
            } else {
                let v = value.as_str();
                function_value(&v[..v.find('(').unwrap_or(0)].to_lowercase(), &m[4])
            };
            if let Some(hex) = hex {
                let name = match (m.get(1), m.get(2)) {
                    (Some(n), Some(_)) => Some(n.as_str().to_string()),
                    _ => None,
                };
                out.push(Found {
                    hex,
                    line: i + 1,
                    name,
                });
            }
        }
    }
    out
}

// ---- colori di un progetto ----

struct Color {
    hex: String,
    count: usize,
    files: Vec<(String, usize)>,
    names: Vec<String>,
}

struct Scan {
    root: std::path::PathBuf,
    found: Vec<Color>,
    index: HashMap<String, usize>,
    files: usize,
    truncated: bool,
}

impl Scan {
    fn walk(&mut self, dir: &Path, depth: usize) {
        if self.truncated || depth > MAX_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        // come fs.readdirSync: libuv ordina i nomi (byte per byte) su macOS e Linux; su Windows
        // l'ordine è già quello di NTFS
        let mut entries: Vec<_> = entries.flatten().collect();
        if cfg!(unix) {
            entries.sort_by_key(|e| e.file_name());
        }
        for e in entries {
            if self.files >= MAX_FILES {
                self.truncated = true;
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name != ".storybook" {
                continue;
            }
            let full = dir.join(&name);
            let Ok(ft) = e.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    self.walk(&full, depth + 1);
                }
                continue;
            }
            // path.extname: dall'ultimo punto, non quello iniziale
            let ext = match name.rfind('.') {
                Some(i) if i > 0 => name[i..].to_lowercase(),
                _ => String::new(),
            };
            if !ft.is_file()
                || !EXTENSIONS.contains(&ext.as_str())
                || name.ends_with(".min.css")
                || name.ends_with(".min.js")
                || name == "package-lock.json"
            {
                continue;
            }
            match std::fs::metadata(&full) {
                Ok(m) if m.len() <= MAX_FILE_BYTES => {}
                _ => continue,
            }
            let Ok(bytes) = std::fs::read(&full) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            self.files += 1;
            let rel = full
                .strip_prefix(&self.root)
                .unwrap_or(&full)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            for c in colors_in(&text) {
                let i = *self.index.entry(c.hex.clone()).or_insert_with(|| {
                    self.found.push(Color {
                        hex: c.hex.clone(),
                        count: 0,
                        files: vec![],
                        names: vec![],
                    });
                    self.found.len() - 1
                });
                let f = &mut self.found[i];
                f.count += 1;
                if !f.files.iter().any(|(r, _)| *r == rel) {
                    f.files.push((rel.clone(), c.line));
                }
                if let Some(n) = c.name
                    && !f.names.contains(&n)
                {
                    f.names.push(n);
                }
            }
        }
    }
}

fn scan(root: &Path, limit: usize) -> Map<String, Value> {
    let mut s = Scan {
        root: root.to_path_buf(),
        found: vec![],
        index: HashMap::new(),
        files: 0,
        truncated: false,
    };
    s.walk(root, 0);
    let total = s.found.len();
    let mut found = s.found;
    found.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| js::locale_compare(&a.hex, &b.hex))
    });
    let colors: Vec<Value> = found
        .into_iter()
        .take(limit)
        .map(|c| {
            let files: Vec<Value> = c
                .files
                .iter()
                .take(8)
                .map(|(file, line)| json!({ "file": file, "line": line }))
                .collect();
            let names: Vec<&String> = c.names.iter().take(6).collect();
            json!({ "hex": c.hex, "count": c.count, "names": names, "files": files, "fileCount": c.files.len() })
        })
        .collect();
    let mut out = Map::new();
    out.insert("files".into(), json!(s.files));
    out.insert("truncated".into(), json!(s.truncated || total > limit));
    out.insert("total".into(), json!(total));
    out.insert("colors".into(), Value::Array(colors));
    out
}

// ---- palette ----

/// Una palette controllata: `{ name, colors, projectId }`; `project` dice se il progetto esiste
/// (None: non si controlla, come per la configurazione importata)
fn check_palette(
    body: &Value,
    project: Option<&dyn Fn(&str) -> bool>,
) -> Result<Map<String, Value>> {
    let empty = Map::new();
    let b = body.as_object().unwrap_or(&empty);
    let name = match b.get("name") {
        Some(Value::String(s)) => js::trim(s).to_string(),
        _ => String::new(),
    };
    if name.is_empty() || js::length(&name) > 80 {
        return Err(err(400, "palette_name"));
    }
    let Some(list) = b
        .get("colors")
        .and_then(Value::as_array)
        .filter(|l| l.len() <= MAX_COLORS)
    else {
        return Err(err(400, "palette_colors"));
    };
    let mut colors = vec![];
    for c in list {
        let raw = c.get("value");
        let value = match raw {
            Some(Value::String(s)) => js::trim(s).to_lowercase(),
            _ => String::new(),
        };
        let ok = matches!(value.len(), 7 | 9)
            && value.starts_with('#')
            && value[1..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !ok {
            return Err(Error::new(
                400,
                "color_invalid",
                json!({ "value": js::string(raw) }),
            ));
        }
        let label = match c.get("name") {
            Some(Value::String(s)) => {
                let mut units = 0;
                js::trim(s)
                    .chars()
                    .take_while(|ch| {
                        units += ch.len_utf16();
                        units <= 60
                    })
                    .collect::<String>()
            }
            _ => String::new(),
        };
        let mut m = Map::new();
        m.insert("value".into(), json!(value));
        if !label.is_empty() {
            m.insert("name".into(), json!(label));
        }
        colors.push(Value::Object(m));
    }
    let mut project_id = Value::Null;
    match b.get("projectId") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(v) => {
            let Some(id) = v.as_str().filter(|s| KEY_RE.is_match(s)) else {
                return Err(Error::new(
                    400,
                    "project_not_found",
                    json!({ "id": js::string(Some(v)) }),
                ));
            };
            if let Some(exists) = project
                && !exists(id)
            {
                return Err(Error::new(404, "project_not_found", json!({ "id": id })));
            }
            project_id = json!(id);
        }
    }
    let mut out = Map::new();
    out.insert("name".into(), json!(name));
    out.insert("colors".into(), Value::Array(colors));
    out.insert("projectId".into(), project_id);
    Ok(out)
}

fn new_id() -> String {
    kelbo_ext::random_uuid().replace('-', "")[..12].to_string()
}

struct ColorPicker {
    ctx: Arc<dyn Ctx>,
}

impl ColorPicker {
    fn all(&self) -> Vec<Value> {
        let v = self.ctx.config_get("colorPalettes");
        match v.get("palettes") {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        }
    }
    fn save(&self, palettes: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("colorPalettes".into(), json!({ "palettes": palettes }));
        self.ctx.config_update(m)
    }
    fn check(&self, body: &Value) -> Result<Map<String, Value>> {
        let exists = |id: &str| self.ctx.project(id).is_some();
        check_palette(body, Some(&exists))
    }
    fn with_id(id: Value, p: Map<String, Value>) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), id);
        m.extend(p);
        Value::Object(m)
    }
    fn project_or_404(&self, id: Option<&Value>) -> Result<kelbo_ext::Project> {
        id.and_then(Value::as_str)
            .and_then(|id| self.ctx.project(id))
            .ok_or_else(|| {
                Error::new(
                    404,
                    "project_not_found",
                    json!({ "id": js::string_or_undefined(id) }),
                )
            })
    }
}

impl Extension for ColorPicker {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listPalettes",
            "createPalette",
            "updatePalette",
            "deletePalette",
            "projectColors",
            "nativeView",
            "nativePalettes",
            "nativeScan",
            "nativeWidget",
            "nativeOp",
        ]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["palettes", "projectColors"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "colorPalettes".into(),
            empty: Some(json!({ "palettes": [] })),
            validate: Some(Arc::new(|value, _| {
                let bad = || err(400, "palettes_invalid");
                let Some(list) = value
                    .get("palettes")
                    .and_then(Value::as_array)
                    .filter(|l| value.is_object() && l.len() <= MAX_PALETTES)
                else {
                    return Err(bad());
                };
                let mut ids = HashSet::new();
                for p in list {
                    let ok = p.get("id").and_then(Value::as_str).is_some_and(|id| {
                        (8..=32).contains(&id.len())
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                            && ids.insert(id.to_string())
                    });
                    if !ok || check_palette(p, None).is_err() {
                        return Err(bad());
                    }
                }
                Ok(())
            })),
            // import in unione: le palette nuove si aggiungono, quelle con lo stesso id restano
            merge: Some(Arc::new(|current, incoming| {
                let list = |v: Option<&Value>| -> Vec<Value> {
                    match v.and_then(|v| v.get("palettes")) {
                        Some(Value::Array(a)) => a.clone(),
                        _ => vec![],
                    }
                };
                let mut palettes = list(current);
                let have: HashSet<String> = palettes.iter().map(|p| p["id"].to_string()).collect();
                palettes.extend(
                    list(Some(&incoming))
                        .into_iter()
                        .filter(|p| !have.contains(&p["id"].to_string())),
                );
                palettes.truncate(MAX_PALETTES);
                Ok(json!({ "palettes": palettes }))
            })),
            ..Default::default()
        }]
    }

    fn has_project_links(&self) -> bool {
        true
    }
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = project.get("id").cloned();
        let n = self
            .all()
            .iter()
            .filter(|p| p.get("projectId") == id.as_ref())
            .count();
        if n > 0 {
            vec![json!({ "key": "links.palettes", "params": { "count": n } })]
        } else {
            vec![]
        }
    }

    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        match handler {
            "palettes" => {
                let project = args.get("project");
                let list: Vec<Value> = self
                    .all()
                    .into_iter()
                    .filter(|p| {
                        !js::truthy(project)
                            || p.get("projectId") == project
                            || !js::truthy(p.get("projectId"))
                    })
                    .collect();
                Ok(json!({ "palettes": list }))
            }
            "projectColors" => {
                let p = self.project_or_404(args.get("project"))?;
                let limit = match args.get("limit") {
                    None => 100.0,
                    l => js::parse_int(l).filter(|n| *n != 0.0).unwrap_or(100.0),
                };
                let limit = limit.clamp(1.0, 300.0) as usize;
                let mut out = Map::new();
                out.insert("project".into(), json!(p.id));
                out.extend(scan(&p.path, limit));
                Ok(Value::Object(out))
            }
            _ => Err(Error::internal(format!("strumento sconosciuto: {handler}"))),
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let id = req.param("id");
        match handler {
            "listPalettes" => Ok(json!({ "palettes": self.all() })),
            "createPalette" => {
                let mut list = self.all();
                if list.len() >= MAX_PALETTES {
                    return Err(Error::new(
                        400,
                        "too_many_palettes",
                        json!({ "max": MAX_PALETTES }),
                    ));
                }
                let palette = Self::with_id(json!(new_id()), self.check(&req.body)?);
                list.push(palette.clone());
                self.save(list)?;
                Ok(palette)
            }
            "updatePalette" => {
                let mut list = self.all();
                let Some(i) = list
                    .iter()
                    .position(|p| p.get("id").and_then(Value::as_str) == Some(id))
                else {
                    return Err(err(404, "palette_not_found"));
                };
                let palette = Self::with_id(
                    list[i].get("id").cloned().unwrap_or(Value::Null),
                    self.check(&req.body)?,
                );
                list[i] = palette.clone();
                self.save(list)?;
                Ok(palette)
            }
            "deletePalette" => {
                let list = self.all();
                let mine = |p: &Value| p.get("id").and_then(Value::as_str) == Some(id);
                if !list.iter().any(mine) {
                    return Err(err(404, "palette_not_found"));
                }
                self.save(list.into_iter().filter(|p| !mine(p)).collect())?;
                Ok(json!({ "ok": true }))
            }
            "projectColors" => {
                let p = self.project_or_404(Some(&json!(id)))?;
                Ok(Value::Object(scan(&p.path, 300)))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(ColorPicker { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(hex: &str, line: usize, name: Option<&str>) -> Found {
        Found {
            hex: hex.into(),
            line,
            name: name.map(String::from),
        }
    }

    #[test]
    fn colori_nel_testo() {
        // hex, rgb, hsl, nomi delle variabili; niente ancore e numeri
        let text = "--brand: #3b82f6;\n$x:#FFF; @y: rgba(0, 0, 0, .5);\n<a href=\"#top\">fix #123</a> id=\"a#abc\" c:#33669980";
        assert_eq!(
            colors_in(text),
            [
                found("#3b82f6", 1, Some("--brand")),
                found("#ffffff", 2, Some("$x")),
                found("#00000080", 2, Some("@y")),
                found("#33669980", 3, None),
            ]
        );
        assert_eq!(
            colors_in("a { color: hsl(210, 50%, 40%); b: rgb(255 255 255 / 50%); c: #abcf }"),
            [
                found("#336699", 1, None),
                found("#ffffff80", 1, None),
                found("#aabbcc", 1, None),
            ]
        );
        // come JavaScript anche nei casi strani: parseFloat('.') è NaN
        assert_eq!(colors_in("x: rgb(. 1 2)")[0].hex, "#NaN0102");
        assert!(colors_in("rgb(1 2)").is_empty());
        assert!(colors_in(&format!("{}#fff", " ".repeat(2000))).is_empty());
    }

    #[test]
    fn palette_controllate() {
        let p = check_palette(
            &json!({ "name": " Brand ", "colors": [{ "value": " #3B82F6 ", "name": "primary" }, { "value": "#ffffff80" }] }),
            None,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&p).unwrap(),
            r##"{"name":"Brand","colors":[{"value":"#3b82f6","name":"primary"},{"value":"#ffffff80"}],"projectId":null}"##
        );
        let e = check_palette(
            &json!({ "name": "x", "colors": [{ "value": "red; }" }] }),
            None,
        )
        .unwrap_err();
        assert_eq!(e.name, "color_invalid");
        let e =
            check_palette(&json!({ "name": "x", "colors": [], "projectId": 7 }), None).unwrap_err();
        assert_eq!((e.status, e.name.as_str()), (400, "project_not_found"));
    }
}
