//! La sezione nativa di Kelbo 3 (ui.json) e il widget. Il colore corrente sta nello stato della
//! sezione come tinta, saturazione e luminosità HSV più la trasparenza (i cursori); qui la
//! matematica che era in `view.js` (formati, contrasto WCAG, sfumature 50–950 in OKLCH, armonie, il
//! colore più vicino che passa AA) e le viste: ogni campione porta anche il suo HSV, così un clic
//! lo sceglie senza chiamare il backend.

use crate::ColorPicker;
use kelbo_ext::{Error, Extension, Request, Result, Value, js, json};
use std::collections::HashMap;
use std::sync::Mutex;

const MAX_RECENT: usize = 18;
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

// ---- matematica (come view.js) ----

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

fn round(v: f64, d: i32) -> f64 {
    let k = 10f64.powi(d);
    (v * k).round() / k
}

const NAMED: [(&str, &str); 30] = [
    ("black", "#000000"),
    ("white", "#ffffff"),
    ("red", "#ff0000"),
    ("green", "#008000"),
    ("blue", "#0000ff"),
    ("yellow", "#ffff00"),
    ("cyan", "#00ffff"),
    ("magenta", "#ff00ff"),
    ("gray", "#808080"),
    ("grey", "#808080"),
    ("orange", "#ffa500"),
    ("purple", "#800080"),
    ("pink", "#ffc0cb"),
    ("brown", "#a52a2a"),
    ("navy", "#000080"),
    ("teal", "#008080"),
    ("olive", "#808000"),
    ("maroon", "#800000"),
    ("lime", "#00ff00"),
    ("silver", "#c0c0c0"),
    ("gold", "#ffd700"),
    ("indigo", "#4b0082"),
    ("violet", "#ee82ee"),
    ("coral", "#ff7f50"),
    ("salmon", "#fa8072"),
    ("tomato", "#ff6347"),
    ("crimson", "#dc143c"),
    ("turquoise", "#40e0d0"),
    ("rebeccapurple", "#663399"),
    ("transparent", "#00000000"),
];

pub fn hex_to_rgb(hex: &str) -> Option<Rgb> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if ![3, 4, 6, 8].contains(&h.len()) || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let h: String = if h.len() <= 4 {
        h.chars().flat_map(|c| [c, c]).collect()
    } else {
        h.to_string()
    };
    let n = |i: usize| {
        u8::from_str_radix(&h[i..i + 2], 16)
            .map(f64::from)
            .unwrap_or(0.0)
    };
    Some(Rgb {
        r: n(0),
        g: n(2),
        b: n(4),
        a: if h.len() == 8 {
            round(n(6) / 255.0, 3)
        } else {
            1.0
        },
    })
}

fn num(t: &str, scale: f64) -> f64 {
    let t = t.trim();
    match t.strip_suffix('%') {
        Some(p) => p
            .trim()
            .parse::<f64>()
            .map(|v| v / 100.0 * scale)
            .unwrap_or(f64::NAN),
        None => leading(t),
    }
}

/// `parseFloat`: la parte numerica iniziale
fn leading(t: &str) -> f64 {
    let end = t
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0)))
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    t[..end].parse().unwrap_or(f64::NAN)
}

fn angle(t: &str) -> f64 {
    let t = t.trim().to_lowercase();
    let v = leading(&t);
    if t.ends_with("turn") {
        v * 360.0
    } else if t.ends_with("grad") {
        v * 0.9
    } else if t.ends_with("rad") {
        v * 180.0 / std::f64::consts::PI
    } else {
        v
    }
}

/// "#336699", "rgb(51 102 153 / 50%)", "hsl(210, 50%, 40%)", "oklch(0.5 0.1 250)", "teal"
pub fn parse(input: &str) -> Option<Rgb> {
    let s = input.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some((_, h)) = NAMED.iter().find(|(n, _)| *n == s) {
        return hex_to_rgb(h);
    }
    if s.starts_with('#') {
        return hex_to_rgb(&s);
    }
    if matches!(s.len(), 3 | 6) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex_to_rgb(&s);
    }
    let open = s.find('(')?;
    let func = &s[..open];
    let body = s[open + 1..].strip_suffix(')')?;
    if !["rgb", "rgba", "hsl", "hsla", "oklch", "oklab"].contains(&func) {
        return None;
    }
    let body = body.replace('/', " / ");
    let parts: Vec<&str> = body
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .collect();
    let slash = parts.iter().position(|p| *p == "/");
    let values: Vec<&str> = match slash {
        Some(i) => parts[..i].to_vec(),
        None => parts.iter().take(3).copied().collect(),
    };
    let alpha_text = match slash {
        Some(i) => parts.get(i + 1).copied(),
        None => parts.get(3).copied(),
    };
    if values.len() != 3 {
        return None;
    }
    let a = match alpha_text {
        None => 1.0,
        Some(t) => num(t, 1.0).clamp(0.0, 1.0),
    };
    if a.is_nan() {
        return None;
    }
    let rgb = if func.starts_with("rgb") {
        (
            num(values[0], 255.0),
            num(values[1], 255.0),
            num(values[2], 255.0),
        )
    } else if func.starts_with("hsl") {
        hsl_to_rgb(
            angle(values[0]),
            num(values[1], 100.0),
            num(values[2], 100.0),
        )
    } else if func == "oklch" {
        oklch_to_rgb(num(values[0], 1.0), num(values[1], 0.4), angle(values[2]))
    } else {
        oklab_to_rgb(
            num(values[0], 1.0),
            num(values[1], 0.4),
            num(values[2], 0.4),
        )
    };
    if !(rgb.0.is_finite() && rgb.1.is_finite() && rgb.2.is_finite()) {
        return None;
    }
    let c = |v: f64| v.round().clamp(0.0, 255.0);
    Some(Rgb {
        r: c(rgb.0),
        g: c(rgb.1),
        b: c(rgb.2),
        a: round(a, 3),
    })
}

/// RGB → HSV: tinta 0–360, saturazione e valore 0–100
pub fn rgb_to_hsv(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (c.r / 255.0, c.g / 255.0, c.b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let mut h = 0.0;
    if d > 0.0 {
        h = if max == r {
            ((g - b) / d) % 6.0
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
    }
    (
        (h * 60.0 + 360.0) % 360.0,
        if max > 0.0 { d / max * 100.0 } else { 0.0 },
        max * 100.0,
    )
}

fn sector(hh: f64, c: f64, x: f64) -> (f64, f64, f64) {
    if hh < 1.0 {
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
    }
}

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let (s, v) = (s.clamp(0.0, 100.0) / 100.0, v.clamp(0.0, 100.0) / 100.0);
    let h = ((h % 360.0) + 360.0) % 360.0;
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = sector(h / 60.0, c, x);
    (
        ((r + m) * 255.0).round(),
        ((g + m) * 255.0).round(),
        ((b + m) * 255.0).round(),
    )
}

fn rgb_to_hsl(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (c.r / 255.0, c.g / 255.0, c.b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) / 2.0;
    let (h, _, _) = rgb_to_hsv(c);
    let s = if d > 0.0 {
        d / (1.0 - (2.0 * l - 1.0).abs()) * 100.0
    } else {
        0.0
    };
    (h, s, l * 100.0)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let (s, l) = (s.clamp(0.0, 100.0) / 100.0, l.clamp(0.0, 100.0) / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hh = (((h % 360.0) + 360.0) % 360.0) / 60.0;
    let x = c * (1.0 - ((hh % 2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = sector(hh, c, x);
    ((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0)
}

fn to_linear(c: f64) -> f64 {
    let v = c / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(v: f64) -> f64 {
    255.0
        * if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
}

fn rgb_to_oklab(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (to_linear(c.r), to_linear(c.g), to_linear(c.b));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    (
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    )
}

fn oklab_to_linear(l: f64, a: f64, b: f64) -> [f64; 3] {
    let ll = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let mm = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let ss = (l - 0.0894841775 * a - 1.291485548 * b).powi(3);
    [
        4.0767416621 * ll - 3.3077115913 * mm + 0.2309699292 * ss,
        -1.2684380046 * ll + 2.6097574011 * mm - 0.3413193965 * ss,
        -0.0041960863 * ll - 0.7034186147 * mm + 1.707614701 * ss,
    ]
}

fn oklab_to_rgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let [r, g, b] =
        oklab_to_linear(l, a, b).map(|v| from_linear(v.clamp(0.0, 1.0)).clamp(0.0, 255.0));
    (r, g, b)
}

fn rgb_to_oklch(c: Rgb) -> (f64, f64, f64) {
    let (l, a, b) = rgb_to_oklab(c);
    let ch = (a * a + b * b).sqrt();
    let h = if ch < 1e-4 {
        0.0
    } else {
        (b.atan2(a).to_degrees() + 360.0) % 360.0
    };
    (l, ch, h)
}

fn lch_lab(l: f64, c: f64, h: f64) -> (f64, f64, f64) {
    let r = h.to_radians();
    (l, c * r.cos(), c * r.sin())
}

fn in_gamut(l: f64, c: f64, h: f64) -> bool {
    let (l, a, b) = lch_lab(l, c, h);
    oklab_to_linear(l, a, b)
        .iter()
        .all(|v| *v >= -1e-4 && *v <= 1.0 + 1e-4)
}

/// OKLCH → RGB riducendo il croma finché il colore entra in sRGB
fn oklch_to_rgb(l: f64, c: f64, h: f64) -> (f64, f64, f64) {
    let mut c = c;
    if !in_gamut(l, c, h) {
        let (mut lo, mut hi) = (0.0, c);
        for _ in 0..24 {
            let mid = (lo + hi) / 2.0;
            if in_gamut(l, mid, h) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        c = lo;
    }
    let (l, a, b) = lch_lab(l, c, h);
    oklab_to_rgb(l, a, b)
}

fn rgb(t: (f64, f64, f64)) -> Rgb {
    Rgb {
        r: t.0.round(),
        g: t.1.round(),
        b: t.2.round(),
        a: 1.0,
    }
}

pub fn hex(c: Rgb) -> String {
    crate::to_hex(c.r, c.g, c.b, c.a)
}

fn opaque(c: Rgb) -> String {
    hex(Rgb { a: 1.0, ..c })
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

fn alpha_part(a: f64) -> String {
    if a < 1.0 {
        format!(" / {}%", fmt_num(round(a * 100.0, 0)))
    } else {
        String::new()
    }
}

pub fn formats(c: Rgb) -> Vec<(&'static str, String)> {
    let (h, s, l) = rgb_to_hsl(c);
    let (ol, oc, oh) = rgb_to_oklch(c);
    vec![
        ("HEX", hex(c)),
        (
            "RGB",
            format!(
                "rgb({} {} {}{})",
                c.r.round(),
                c.g.round(),
                c.b.round(),
                alpha_part(c.a)
            ),
        ),
        (
            "HSL",
            format!(
                "hsl({} {}% {}%{})",
                fmt_num(round(h, 1)),
                fmt_num(round(s, 1)),
                fmt_num(round(l, 1)),
                alpha_part(c.a)
            ),
        ),
        (
            "OKLCH",
            format!(
                "oklch({}% {} {}{})",
                fmt_num(round(ol * 100.0, 1)),
                fmt_num(round(oc, 3)),
                fmt_num(round(oh, 1)),
                alpha_part(c.a)
            ),
        ),
        ("CSS", format!("--color: {};", hex(c))),
    ]
}

fn luminance(c: Rgb) -> f64 {
    0.2126 * to_linear(c.r) + 0.7152 * to_linear(c.g) + 0.0722 * to_linear(c.b)
}

/// Contrasto WCAG 2 (un testo con trasparenza va sopra lo sfondo)
pub fn contrast(fg: Rgb, bg: Rgb) -> f64 {
    let top = if fg.a < 1.0 {
        Rgb {
            r: fg.r * fg.a + bg.r * (1.0 - fg.a),
            g: fg.g * fg.a + bg.g * (1.0 - fg.a),
            b: fg.b * fg.a + bg.b * (1.0 - fg.a),
            a: 1.0,
        }
    } else {
        fg
    };
    let (x, y) = (luminance(top), luminance(bg));
    let (hi, lo) = if x > y { (x, y) } else { (y, x) };
    round((hi + 0.05) / (lo + 0.05), 2)
}

const WHITE: Rgb = Rgb {
    r: 255.0,
    g: 255.0,
    b: 255.0,
    a: 1.0,
};
const BLACK: Rgb = Rgb {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

/// Bianco o nero, il più leggibile sopra un colore
pub fn readable_on(c: Rgb) -> &'static str {
    if contrast(WHITE, c) >= contrast(BLACK, c) {
        "#ffffff"
    } else {
        "#000000"
    }
}

const STEPS: [u32; 11] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 950];
const STEP_L: [f64; 11] = [
    0.971, 0.936, 0.885, 0.808, 0.704, 0.637, 0.577, 0.505, 0.444, 0.396, 0.258,
];
const STEP_C: [f64; 11] = [0.12, 0.25, 0.45, 0.7, 0.92, 1.0, 1.0, 0.92, 0.8, 0.66, 0.48];

/// Scala 50–950 (luce come Tailwind) con tinta e croma del colore, che prende il posto del
/// gradino più vicino
pub fn shades(c: Rgb) -> Vec<(u32, Rgb, bool)> {
    let (l, ch, h) = rgb_to_oklch(c);
    let nearest = (0..STEP_L.len())
        .min_by(|&i, &j| {
            (STEP_L[i] - l)
                .abs()
                .partial_cmp(&(STEP_L[j] - l).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(0);
    STEPS
        .iter()
        .enumerate()
        .map(|(i, &step)| {
            if i == nearest {
                (step, Rgb { a: 1.0, ..c }, true)
            } else {
                (step, rgb(oklch_to_rgb(STEP_L[i], ch * STEP_C[i], h)), false)
            }
        })
        .collect()
}

pub fn harmonies(c: Rgb) -> Vec<(&'static str, Vec<Rgb>)> {
    let (l, ch, h) = rgb_to_oklch(c);
    let base = Rgb { a: 1.0, ..c };
    let rot = |d: f64| rgb(oklch_to_rgb(l, ch, (h + d + 360.0) % 360.0));
    vec![
        ("complementary", vec![base, rot(180.0)]),
        ("analogous", vec![rot(-30.0), base, rot(30.0)]),
        ("triadic", vec![base, rot(120.0), rot(240.0)]),
        ("split", vec![base, rot(150.0), rot(210.0)]),
        ("tetradic", vec![base, rot(90.0), rot(180.0), rot(270.0)]),
    ]
}

/// Il colore più vicino (stessa tinta e croma, luce cambiata) con almeno il contrasto voluto
pub fn fix_contrast(fg: Rgb, bg: Rgb, target: f64) -> Option<Rgb> {
    if contrast(fg, bg) >= target {
        return Some(fg);
    }
    let (l, ch, h) = rgb_to_oklch(fg);
    let darker = luminance(bg) > 0.18;
    for dir in if darker { [-1.0, 1.0] } else { [1.0, -1.0] } {
        let mut x = l;
        while (0.0..=1.0).contains(&x) {
            let c = rgb(oklch_to_rgb(x, ch, h));
            if contrast(c, bg) >= target {
                return Some(c);
            }
            x += dir * 0.005;
        }
    }
    None
}

// ---- viste ----

fn query<'a>(req: &'a Request, k: &str) -> &'a str {
    req.query(k).unwrap_or("")
}

fn qnum(req: &Request, k: &str, d: f64) -> f64 {
    req.query(k)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(d)
}

/// Un campione: colore da mostrare (opaco), testo leggibile sopra e l'HSV per sceglierlo
fn swatch(c: Rgb) -> Value {
    let (h, s, v) = rgb_to_hsv(c);
    json!({ "hex": hex(c), "show": opaque(c), "ink": readable_on(Rgb { a: 1.0, ..c }),
        "h": round(h, 2), "s": round(s, 2), "v": round(v, 2), "a": round(c.a * 100.0, 1) })
}

fn current(req: &Request) -> Rgb {
    let (r, g, b) = hsv_to_rgb(
        qnum(req, "h", 210.0),
        qnum(req, "s", 67.0),
        qnum(req, "v", 60.0),
    );
    Rgb {
        r,
        g,
        b,
        a: round(qnum(req, "a", 100.0).clamp(0.0, 100.0) / 100.0, 3),
    }
}

fn request(params: &[(&str, &str)], body: Value) -> Request {
    Request {
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        query: HashMap::new(),
        body,
        headers: HashMap::new(),
    }
}

fn css_vars(name: &str, colors: &[(String, String)]) -> String {
    let lines: Vec<String> = colors
        .iter()
        .map(|(k, v)| format!("  --{name}-{k}: {v};"))
        .collect();
    format!(":root {{\n{}\n}}", lines.join("\n"))
}

fn slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() { "color".into() } else { s }
}

fn remember(h: &str) {
    let mut r = RECENT.lock().expect("recent");
    r.retain(|x| x != h);
    r.insert(0, h.to_string());
    r.truncate(MAX_RECENT);
}

impl ColorPicker {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeView" => Ok(self.native_view(req)),
            "nativePalettes" => Ok(self.native_palettes()),
            "nativeScan" => self.native_scan(req),
            "nativeWidget" => self.native_widget(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn native_view(&self, req: &Request) -> Value {
        let c = current(req);
        let (h, s, v) = (
            qnum(req, "h", 210.0),
            qnum(req, "s", 67.0),
            qnum(req, "v", 60.0),
        );
        let o = Rgb { a: 1.0, ..c };
        let track = |h: f64, s: f64, v: f64| opaque(rgb(hsv_to_rgb(h, s, v)));
        let formats: Vec<Value> = formats(c)
            .into_iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        let shades = shades(c);
        let shade_rows: Vec<Value> = shades
            .iter()
            .map(|(step, sc, base)| {
                let mut w = swatch(*sc);
                w["step"] = json!(step.to_string());
                w["base"] = json!(base);
                w
            })
            .collect();
        let shades_css = css_vars(
            "color",
            &shades
                .iter()
                .map(|(step, sc, _)| (step.to_string(), hex(*sc)))
                .collect::<Vec<_>>(),
        );
        let harmonies: Vec<Value> = harmonies(c)
            .into_iter()
            .map(|(k, list)| {
                json!({ "title": format!("harmonies.{k}"), "colors": list.into_iter().map(swatch).collect::<Vec<_>>() })
            })
            .collect();
        // contrasto: il colore corrente come testo sopra lo sfondo scelto
        let bg_text = query(req, "bg");
        let bg = parse(bg_text).map(|b| Rgb { a: 1.0, ..b });
        let contrast_view = bg.map(|bg| {
            let ratio = contrast(c, bg);
            let levels: Vec<Value> = [
                ("contrast.aa", 4.5),
                ("contrast.aaa", 7.0),
                ("contrast.aaLarge", 3.0),
                ("contrast.aaaLarge", 4.5),
                ("contrast.ui", 3.0),
            ]
            .iter()
            .map(|(k, min)| {
                let pass = ratio >= *min;
                json!({ "key": k, "pass": pass, "tone": if pass { "success" } else { "danger" },
                    "icon": if pass { "check" } else { "x" } })
            })
            .collect();
            let fix = if ratio >= 4.5 {
                Value::Null
            } else {
                fix_contrast(o, bg, 4.5).map(swatch).unwrap_or(Value::Null)
            };
            json!({ "ratio": format!("{ratio:.2}:1"), "levels": levels, "bg": opaque(bg),
                "bgHsv": swatch(bg), "fix": fix, "hasFix": !fix.is_null() })
        });
        let recent: Vec<Value> = RECENT
            .lock()
            .expect("recent")
            .iter()
            .filter_map(|h| parse(h))
            .map(swatch)
            .collect();
        // il colore scelto tra sfumature e palette: si guarda e si copia, il principale resta
        let pick = parse(query(req, "pick")).map(|p| {
            let mut w = swatch(p);
            w["formats"] = json!(
                self::formats(p)
                    .into_iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect::<Vec<_>>()
            );
            w
        });
        json!({
            "pick": pick.unwrap_or(Value::Null),
            "hex": hex(c), "show": opaque(c), "ink": readable_on(o), "formats": formats,
            "satFrom": track(h, 0.0, v), "satTo": track(h, 100.0, v),
            "valFrom": "#000000", "valTo": track(h, s, 100.0), "alphaTo": opaque(c),
            "alphaFrom": opaque(rgb((
                (c.r + 255.0) / 2.0, (c.g + 255.0) / 2.0, (c.b + 255.0) / 2.0,
            ))),
            "hText": format!("{}°", h.round()), "sText": format!("{}%", s.round()),
            "vText": format!("{}%", v.round()), "aText": format!("{}%", (c.a * 100.0).round()),
            "shades": shade_rows, "shadesCss": shades_css, "harmonies": harmonies,
            "contrast": contrast_view.unwrap_or(Value::Null), "bgInvalid": bg.is_none() && !bg_text.is_empty(),
            "recent": recent, "hasRecent": !recent.is_empty(),
            "shadeColors": shades.iter().map(|(step, sc, _)| json!({ "value": hex(*sc), "name": step.to_string() })).collect::<Vec<_>>(),
        })
    }

    fn native_palettes(&self) -> Value {
        let projects = self.ctx.projects(&[]);
        let all = self.all();
        let label = |id: &str| {
            projects
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.label.clone())
                .unwrap_or_else(|| id.to_string())
        };
        let mut keys: Vec<Option<String>> = vec![None];
        for p in &all {
            if let Some(id) = p["projectId"].as_str()
                && !keys.contains(&Some(id.to_string()))
            {
                keys.push(Some(id.to_string()));
            }
        }
        let groups: Vec<Value> = keys
            .into_iter()
            .filter_map(|key| {
                let list: Vec<Value> = all
                    .iter()
                    .filter(|p| p["projectId"].as_str().map(str::to_string) == key)
                    .map(|p| {
                        let name = js::string_or_empty(p.get("name"));
                        let colors: Vec<(String, String)> = p["colors"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .enumerate()
                            .map(|(i, c)| {
                                let n = js::string_or_empty(c.get("name"));
                                (if n.is_empty() { (i + 1).to_string() } else { slug(&n) }, js::string_or_empty(c.get("value")))
                            })
                            .collect();
                        let swatches: Vec<Value> = p["colors"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .enumerate()
                            .filter_map(|(i, c)| {
                                let mut w = swatch(parse(c["value"].as_str()?)?);
                                w["index"] = json!(i);
                                w["name"] = c.get("name").cloned().unwrap_or(json!(""));
                                Some(w)
                            })
                            .collect();
                        json!({ "id": p["id"], "name": name, "projectId": p["projectId"].as_str().unwrap_or(""),
                            "count": swatches.len(), "colors": swatches, "empty": swatches.is_empty(),
                            "css": css_vars(&slug(&name), &colors) })
                    })
                    .collect();
                if list.is_empty() {
                    return None;
                }
                Some(match &key {
                    Some(id) => json!({ "general": false, "label": label(id), "palettes": list }),
                    None => json!({ "general": true, "label": "", "palettes": list }),
                })
            })
            .collect();
        let options: Vec<Value> = std::iter::once(json!({ "value": "", "label": "—" }))
            .chain(
                projects
                    .iter()
                    .map(|p| json!({ "value": p.id, "label": p.label })),
            )
            .collect();
        let projects: Vec<Value> = projects
            .iter()
            .map(|p| json!({ "value": p.id, "label": p.label }))
            .collect();
        json!({ "groups": groups, "none": all.is_empty(), "options": options, "projects": projects })
    }

    fn native_scan(&self, req: &Request) -> Result<Value> {
        let id = query(req, "project");
        let r = self.route("projectColors", &request(&[("id", id)], json!({})))?;
        let rows: Vec<Value> = r["colors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let mut w = swatch(parse(c["hex"].as_str()?)?);
                w["count"] = c["count"].clone();
                w["names"] = json!(
                    c["names"]
                        .as_array()
                        .map(|n| n
                            .iter()
                            .map(|x| js::string(Some(x)))
                            .collect::<Vec<_>>()
                            .join(" "))
                        .unwrap_or_default()
                );
                let files: Vec<String> = c["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(3)
                    .map(|f| {
                        format!(
                            "{}:{}",
                            js::string(f.get("file")),
                            js::string(f.get("line"))
                        )
                    })
                    .collect();
                w["files"] = json!(files.join("  "));
                Some(w)
            })
            .collect();
        let colors: Vec<Value> = rows
            .iter()
            .take(crate::MAX_COLORS)
            .map(|w| json!({ "value": w["hex"] }))
            .collect();
        Ok(
            json!({ "rows": rows, "total": r["total"], "files": r["files"], "truncated": r["truncated"],
            "has": !rows.is_empty(), "none": rows.is_empty(), "colors": colors }),
        )
    }

    fn native_widget(&self, req: &Request) -> Result<Value> {
        let id = query(req, "project");
        let r = self.route("projectColors", &request(&[("id", id)], json!({})))?;
        let colors: Vec<Value> = r["colors"]
            .as_array()
            .into_iter()
            .flatten()
            .take(24)
            .filter_map(|c| parse(c["hex"].as_str()?).map(swatch))
            .collect();
        let palettes: Vec<Value> = self
            .all()
            .into_iter()
            .filter(|p| p["projectId"] == id)
            .map(|p| {
                let colors: Vec<Value> = p["colors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(24)
                    .filter_map(|c| parse(c["value"].as_str()?).map(swatch))
                    .collect();
                json!({ "name": p["name"], "colors": colors })
            })
            .collect();
        Ok(json!({ "colors": colors, "none": colors.is_empty(), "palettes": palettes }))
    }

    fn palette(&self, id: &str) -> Result<Value> {
        self.all()
            .into_iter()
            .find(|p| p["id"] == id)
            .ok_or_else(|| crate::err(404, "palette_not_found"))
    }

    fn update(&self, p: &Value) -> Result<Value> {
        let id = js::string_or_empty(p.get("id"));
        self.route("updatePalette", &request(&[("id", &id)], p.clone()))
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let reload = json!(["palettes", "widget"]);
        match req.param("op") {
            // un colore scritto (HEX, rgb(), hsl(), oklch(), un nome) → i cursori
            "parse" => {
                let text = js::string_or_empty(b.get("input"));
                let Some(c) = parse(&text) else {
                    return Err(Error::new(400, "color_invalid", json!({ "value": text })));
                };
                let w = swatch(c);
                remember(&hex(Rgb { a: 1.0, ..c }));
                Ok(
                    json!({ "ok": true, "ui": { "set": { "h": w["h"], "s": w["s"], "v": w["v"], "a": w["a"], "input": "" }, "reload": ["view"] } }),
                )
            }
            "remember" => {
                let text = js::string_or_empty(b.get("hex"));
                if let Some(c) = parse(&text) {
                    remember(&hex(Rgb { a: 1.0, ..c }));
                }
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "savePalette" => {
                let id = js::string_or_empty(b.get("id"));
                let body = json!({ "name": b["name"], "projectId": b["projectId"],
                    "colors": if id.is_empty() { b["colors"].as_array().cloned().unwrap_or_default() } else { self.palette(&id)?["colors"].as_array().cloned().unwrap_or_default() } });
                if id.is_empty() {
                    self.route("createPalette", &request(&[], body))?;
                } else {
                    self.route("updatePalette", &request(&[("id", &id)], body))?;
                }
                Ok(
                    json!({ "ok": true, "ui": { "toast": { "text": { "key": "palettes.saved" }, "kind": "success" }, "reload": reload, "close": true } }),
                )
            }
            "deletePalette" => {
                let id = js::string_or_empty(b.get("id"));
                self.route("deletePalette", &request(&[("id", &id)], json!({})))?;
                Ok(json!({ "ok": true, "ui": { "reload": reload } }))
            }
            "addColor" => {
                let id = js::string_or_empty(b.get("id"));
                let mut p = self.palette(&id)?;
                let value = js::string_or_empty(b.get("hex"));
                if let Some(list) = p["colors"].as_array_mut() {
                    list.push(json!({ "value": value }));
                }
                self.update(&p)?;
                Ok(json!({ "ok": true, "ui": { "reload": reload } }))
            }
            "removeColor" => {
                let id = js::string_or_empty(b.get("id"));
                let i = b["index"].as_u64().unwrap_or(u64::MAX) as usize;
                let mut p = self.palette(&id)?;
                if let Some(list) = p["colors"].as_array_mut()
                    && i < list.len()
                {
                    list.remove(i);
                }
                self.update(&p)?;
                Ok(json!({ "ok": true, "ui": { "reload": reload } }))
            }
            _ => Err(crate::err(404, "palette_not_found")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(t: &str) -> String {
        hex(parse(t).unwrap())
    }

    #[test]
    fn lettura_dei_formati_css() {
        for t in [
            "#336699",
            "#369",
            "336699",
            "rgb(51, 102, 153)",
            "rgb(51 102 153)",
            "rgba(51,102,153,1)",
            "hsl(210, 50%, 40%)",
            "hsl(210deg 50% 40%)",
            "hsl(0.5833turn 50% 40%)",
        ] {
            assert_eq!(h(t), "#336699", "{t}");
        }
        assert_eq!(parse("#33669980").unwrap().a, 0.502);
        assert_eq!(parse("transparent").unwrap().a, 0.0);
        for bad in ["", "nope", "#12", "#gggggg", "rgb(1,2)", "hsl(a b c)"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn andata_e_ritorno_contrasto_sfumature() {
        for t in [
            "#000000", "#ffffff", "#336699", "#ff7f50", "#3b82f6", "#00ff00", "#808080",
        ] {
            let c = parse(t).unwrap();
            let (x, y, z) = rgb_to_hsv(c);
            let (r, g, b) = hsv_to_rgb(x, y, z);
            assert_eq!(hex(Rgb { r, g, b, a: 1.0 }), t, "hsv {t}");
            for f in &formats(c)[1..4] {
                assert_eq!(h(&f.1), t, "{}", f.1);
            }
        }
        assert_eq!(
            formats(parse("rgb(51 102 153 / 50%)").unwrap())[1].1,
            "rgb(51 102 153 / 50%)"
        );
        assert_eq!(contrast(parse("#777777").unwrap(), WHITE), 4.48);
        assert_eq!(contrast(WHITE, WHITE), 1.0);
        assert_eq!(readable_on(parse("#000080").unwrap()), "#ffffff");
        assert_eq!(hex(fix_contrast(BLACK, WHITE, 4.5).unwrap()), "#000000");
        assert!(contrast(parse("rgb(0 0 0 / 50%)").unwrap(), WHITE) < 21.0);
        let list = shades(parse("#3b82f6").unwrap());
        let base: Vec<_> = list.iter().filter(|s| s.2).collect();
        assert_eq!(base.len(), 1);
        assert_eq!((base[0].0, hex(base[0].1)), (500, "#3b82f6".to_string()));
        let l: Vec<f64> = list.iter().map(|s| luminance(s.1)).collect();
        assert!(
            l.windows(2).all(|w| w[1] < w[0]),
            "dal più chiaro al più scuro"
        );
    }

    #[test]
    fn colori_letti_e_convertiti() {
        let c = parse("#336699").unwrap();
        assert_eq!(hex(c), "#336699");
        assert_eq!(hex(parse("rgb(51 102 153 / 50%)").unwrap()), "#33669980");
        assert_eq!(hex(parse("hsl(210, 50%, 40%)").unwrap()), "#336699");
        assert_eq!(hex(parse("teal").unwrap()), "#008080");
        assert!(parse("nope").is_none());
        let (h, s, v) = rgb_to_hsv(c);
        let (r, g, b) = hsv_to_rgb(h, s, v);
        assert_eq!((r, g, b), (51.0, 102.0, 153.0));
        assert_eq!(contrast(WHITE, BLACK), 21.0);
        assert_eq!(readable_on(parse("#ffff00").unwrap()), "#000000");
        let sh = shades(c);
        assert_eq!(sh.len(), 11);
        assert!(sh.iter().any(|(_, x, base)| *base && hex(*x) == "#336699"));
        // gli stessi valori di view.js (1.x)
        let all: Vec<String> = sh.iter().map(|(_, x, _)| hex(*x)).collect();
        assert_eq!(
            all.join(" "),
            "#f0f6fd #deecfa #c4dcf6 #9fc4ec #74a4d6 #5b8fc5 #4a7db2 #336699 #2f567e #2a4968 #10253a"
        );
        let tetra: Vec<String> = harmonies(c)[4].1.iter().map(|x| hex(*x)).collect();
        assert_eq!(tetra, ["#336699", "#884b74", "#865815", "#207450"]);
        let fix = fix_contrast(parse("#999999").unwrap(), WHITE, 4.5).unwrap();
        assert_eq!(hex(fix), "#757575");
        assert_eq!(formats(c)[3].1, "oklch(49.9% 0.099 250.4)".to_string());
    }
}
