//! Interfaccia nativa del Coltellino (`ui.json`): i calcoli che `view.js` 1.x faceva nel browser,
//! qui in Rust. Le viste (GET) ricevono il testo nella query e si ricaricano quando cambia; firma e
//! verifica (segreti e chiavi) e i generatori sono `POST /native/:op`.

use crate::{codec, diff, jwt};
use chrono::{DateTime, Local, TimeZone, Utc};
use kelbo_ext::{Error, Request, Result, Value, js, json};
use serde_json::Map;

const MAX_UUIDS: usize = 100;
const MAX_RANDOM: usize = 512;
const MAX_DIFF_CHANGES: usize = 500;
pub const SIGN_ALGS: [&str; 11] = [
    "HS256", "HS384", "HS512", "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256",
    "ES384",
];
const CHARSETS: [(&str, &str); 3] = [
    (
        "alnum",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
    ),
    ("hex", "0123456789abcdef"),
    (
        "symbols",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!#$%&*+-=?@^_~",
    ),
];

fn q<'a>(req: &'a Request, k: &str) -> &'a str {
    req.query.get(k).map(String::as_str).unwrap_or("")
}

fn on(req: &Request, k: &str) -> bool {
    matches!(q(req, k), "true" | "1")
}

fn err(name: &str) -> Value {
    json!({ "code": format!("toolbox.{name}"), "params": {} })
}

/// Distanza da adesso, leggibile in ogni lingua: "+2h 5m", "−3d 4h"
fn relative(ms: i64) -> String {
    let d = ms - Utc::now().timestamp_millis();
    let sign = if d < 0 { "−" } else { "+" };
    let s = d.unsigned_abs() / 1000;
    let (days, h, m, sec) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    let t = if days > 0 {
        format!("{days}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    };
    format!("{sign}{t}")
}

fn at(ms: i64) -> Option<(DateTime<Utc>, DateTime<Local>)> {
    let u = Utc.timestamp_millis_opt(ms).single()?;
    Some((u, u.with_timezone(&Local)))
}

fn iso(u: DateTime<Utc>) -> String {
    u.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// "1731500000" (s), "1731500000000" (ms), data ISO o RFC 2822 → millisecondi
fn parse_time(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<f64>()
        && n.is_finite()
    {
        return Some(if n.abs() < 1e11 {
            (n * 1000.0).round() as i64
        } else {
            n.round() as i64
        });
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(t) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = DateTime::parse_from_rfc2822(t) {
        return Some(d.timestamp_millis());
    }
    for f in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(t, f) {
            return Local
                .from_local_datetime(&d)
                .single()
                .map(|d| d.timestamp_millis());
        }
    }
    chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp_millis())
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("numeri casuali");
    b
}

/// UUID v7: millisecondi Unix nei primi 48 bit, poi casuale
fn uuid7() -> String {
    let mut b = random_bytes(16);
    let ms = Utc::now().timestamp_millis() as u64;
    for (i, x) in b.iter_mut().take(6).enumerate() {
        *x = (ms >> (8 * (5 - i))) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = codec::hex(&b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// Casuale senza distorsione (scarta i byte oltre il multiplo più grande della lunghezza)
fn random_string(length: usize, charset: &str) -> String {
    let chars: Vec<char> = CHARSETS
        .iter()
        .find(|(k, _)| *k == charset)
        .unwrap_or(&CHARSETS[0])
        .1
        .chars()
        .collect();
    let limit = 256 - (256 % chars.len());
    let mut out = String::new();
    while out.chars().count() < length {
        for v in random_bytes(length * 2) {
            if (v as usize) < limit {
                out.push(chars[v as usize % chars.len()]);
            }
            if out.chars().count() >= length {
                break;
            }
        }
    }
    out
}

fn number(v: Option<&Value>, d: usize, max: usize) -> usize {
    let n = match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(d as f64),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(d as f64),
        _ => d as f64,
    };
    (n.max(1.0) as usize).min(max)
}

pub fn jwt_view(req: &Request) -> Value {
    let token = q(req, "token");
    if token.trim().is_empty() {
        return json!({ "empty": true });
    }
    let d = match jwt::decode(token) {
        Ok(d) => d,
        Err(e) => return json!({ "error": err(e) }),
    };
    let alg = d.header["alg"].as_str().unwrap_or("?").to_string();
    let now = Utc::now().timestamp() as f64;
    let n = |k: &str| d.payload[k].as_f64();
    let times: Vec<Value> = ["exp", "iat", "nbf"]
        .iter()
        .filter_map(|k| {
            let ms = (n(k)? * 1000.0) as i64;
            let (u, l) = at(ms)?;
            Some(json!({ "name": k, "iso": iso(u), "local": l.format("%Y-%m-%d %H:%M:%S %:z").to_string(), "rel": relative(ms) }))
        })
        .collect();
    let expired = n("exp").is_some_and(|e| e < now);
    json!({
        "ok": true, "alg": alg, "hmac": alg.starts_with("HS"),
        "header": diff::pretty(&d.header, "2"), "payload": diff::pretty(&d.payload, "2"),
        "times": times,
        "expired": expired, "valid": n("exp").is_some() && !expired,
        "notYet": n("nbf").is_some_and(|v| v > now),
    })
}

pub fn json_view(req: &Request) -> Value {
    let text = q(req, "text");
    if text.trim().is_empty() {
        return json!({ "empty": true });
    }
    let action = q(req, "action");
    if action == "escape" {
        let out = serde_json::to_string(text).unwrap_or_default();
        return json!({ "ok": true, "text": out, "size": out.chars().count(), "type": "" });
    }
    let v = match diff::parse(text) {
        Ok(v) => v,
        Err(e) => {
            // la riga dell'errore con ^ sotto la colonna
            let line = text.lines().nth(e.line.saturating_sub(1)).unwrap_or("");
            let chars: Vec<char> = line.chars().collect();
            let from = e.col.saturating_sub(60);
            let to = (e.col + 40).min(chars.len());
            let snippet = format!(
                "{}\n{}^",
                chars[from.min(to)..to].iter().collect::<String>(),
                " ".repeat(e.col.saturating_sub(1 + from))
            );
            return json!({ "error": { "code": "toolbox.json_error_at", "params": { "line": e.line, "col": e.col, "message": e.message } }, "snippet": snippet });
        }
    };
    let v = if on(req, "sort") {
        diff::sort_keys(v)
    } else {
        v
    };
    if action == "unescape" {
        let Value::String(s) = v else {
            return json!({ "error": { "code": "toolbox.json_not_string", "params": {} } });
        };
        return json!({ "ok": true, "text": s, "size": s.chars().count(), "type": "" });
    }
    let out = if action == "minify" {
        v.to_string()
    } else {
        diff::pretty(&v, q(req, "indent"))
    };
    json!({ "ok": true, "text": out,
        "size": out.chars().count(), "type": diff::type_of(&v) })
}

pub fn diff_view(req: &Request) -> Value {
    let (mut left, mut right) = (q(req, "left").to_string(), q(req, "right").to_string());
    if left.is_empty() && right.is_empty() {
        return json!({ "empty": true });
    }
    let mut changes = vec![];
    if q(req, "mode") == "json" {
        let side = |t: &str, k: &str| -> std::result::Result<Value, Value> {
            let t = if t.trim().is_empty() { "null" } else { t };
            diff::parse(t).map(diff::sort_keys).map_err(|e| {
                json!({ "code": format!("toolbox.{k}"), "params": {
                    "line": e.line, "col": e.col, "message": e.message } })
            })
        };
        let a = match side(&left, "diff_left_invalid") {
            Ok(v) => v,
            Err(e) => return json!({ "error": e }),
        };
        let b = match side(&right, "diff_right_invalid") {
            Ok(v) => v,
            Err(e) => return json!({ "error": e }),
        };
        diff::diff_json(&a, &b, "$", &mut changes);
        changes.truncate(MAX_DIFF_CHANGES);
        for c in &mut changes {
            let k = c["kind"].as_str().unwrap_or("").to_string();
            c["label"] = json!(k);
            c["tone"] = json!(match k.as_str() {
                "added" => "success",
                "removed" => "danger",
                _ => "warning",
            });
        }
        left = diff::pretty(&a, "2");
        right = diff::pretty(&b, "2");
    }
    let Some(d) = diff::diff_text(&left, &right, on(req, "ws"), on(req, "case")) else {
        return json!({ "error": { "code": "toolbox.diff_too_large", "params": {} } });
    };
    let same = d.added == 0 && d.removed == 0;
    // righe uguali lontane dai cambiamenti piegate (3 di contesto), da 4 righe in su
    let all = on(req, "all") || same;
    let mut show: Vec<bool> = vec![all; d.rows.len()];
    if !all {
        for (i, r) in d.rows.iter().enumerate() {
            if r.kind != "eq" {
                let to = (i + 3).min(d.rows.len() - 1);
                show[i.saturating_sub(3)..=to]
                    .iter_mut()
                    .for_each(|s| *s = true);
            }
        }
        let mut i = 0;
        while i < show.len() {
            if show[i] {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < show.len() && !show[j] {
                j += 1;
            }
            if j - i < 4 {
                show[i..j].iter_mut().for_each(|s| *s = true);
            }
            i = j;
        }
    }
    let mut rows = vec![];
    let mut hidden = 0usize;
    let fold = |n: usize, rows: &mut Vec<Value>| {
        rows.push(json!({ "fold": true, "hidden": n }));
    };
    for (r, s) in d.rows.iter().zip(&show) {
        if !s {
            hidden += 1;
            continue;
        }
        if hidden > 0 {
            fold(hidden, &mut rows);
            hidden = 0;
        }
        let (sign, tone) = match r.kind {
            "rem" => ("−", "danger"),
            "ins" => ("+", "success"),
            _ => (" ", ""),
        };
        rows.push(
            json!({ "fold": false, "kind": r.kind, "sign": sign, "tone": tone,
            "ln": r.ln.map(|n| n.to_string()).unwrap_or_default(),
            "rn": r.rn.map(|n| n.to_string()).unwrap_or_default(), "text": r.text }),
        );
    }
    if hidden > 0 {
        fold(hidden, &mut rows);
    }
    json!({ "ok": true, "same": same, "added": format!("+{}", d.added), "removed": format!("−{}", d.removed),
        "rows": rows, "changes": changes, "hasChanges": !changes.is_empty(), "folded": !all })
}

pub fn codec_view(req: &Request) -> Value {
    let (c, text) = (q(req, "codec"), q(req, "text"));
    let c = if codec::CODECS.contains(&c) {
        c
    } else {
        "base64"
    };
    let encode = q(req, "direction") != "decode";
    let other = if encode { "decode" } else { "encode" };
    if text.is_empty() {
        return json!({ "empty": true, "other": other });
    }
    match codec::run(c, encode, text) {
        Some(out) => json!({ "ok": true, "out": out, "other": other }),
        None => {
            json!({ "error": { "code": "toolbox.codec_invalid", "params": {} }, "other": other })
        }
    }
}

pub fn hash_view(req: &Request) -> Value {
    let (text, key) = (q(req, "text"), q(req, "key"));
    let key = (!key.is_empty()).then_some(key.as_bytes());
    let b64 = q(req, "format") == "base64";
    let rows: Vec<Value> = codec::HASHES
        .iter()
        .map(|h| {
            let name = if key.is_some() && *h != "md5" {
                format!("HMAC-{}", h.to_uppercase())
            } else {
                h.to_uppercase()
            };
            match codec::digest_of(h, text.as_bytes(), key) {
                Some(d) => {
                    json!({ "name": name, "value": if b64 { codec::b64(&d) } else { codec::hex(&d) }, "ok": true })
                }
                None => json!({ "name": name, "value": "", "ok": false }),
            }
        })
        .collect();
    json!({ "rows": rows })
}

pub fn time_view(req: &Request) -> Value {
    let t = q(req, "t");
    let now = Utc::now();
    let placeholder = format!("{} · {}", now.timestamp(), iso(now));
    if t.trim().is_empty() {
        return json!({ "empty": true, "placeholder": placeholder });
    }
    let Some((ms, (u, l))) = parse_time(t).and_then(|ms| Some((ms, at(ms)?))) else {
        return json!({ "invalid": true, "placeholder": placeholder });
    };
    let rows = json!([
        { "name": "gen.iso", "value": iso(u) },
        { "name": "gen.local", "value": l.format("%Y-%m-%d %H:%M:%S %:z").to_string() },
        { "name": "gen.seconds", "value": ms.div_euclid(1000).to_string() },
        { "name": "gen.millis", "value": ms.to_string() },
        { "name": "gen.relative", "value": relative(ms) },
    ]);
    json!({ "ok": true, "rows": rows, "placeholder": placeholder })
}

pub fn op(req: &Request) -> Result<Value> {
    let b = &req.body;
    let s = |k: &str| js::string_or_empty(b.get(k));
    let fail = |name: &str, params: Value| Err(Error::new(400, name, params));
    match req.param("op") {
        "verify" => {
            let token = s("token");
            match jwt::verify(&token, &s("key")) {
                Ok(ok) => Ok(
                    json!({ "ok": true, "ui": { "set": { "jwtVerify": { "token": token, "key": s("key"), "ok": ok } } } }),
                ),
                Err(e) => fail(e, json!({})),
            }
        }
        "sign" => {
            let header = match diff::parse(if s("header").trim().is_empty() {
                "{}"
            } else {
                b["header"].as_str().unwrap_or("{}")
            }) {
                Ok(Value::Object(m)) => m,
                Ok(_) => Map::new(),
                Err(e) => return fail("jwt_header_json", json!({ "error": e.message })),
            };
            let payload = match diff::parse(&s("payload")) {
                Ok(v) => v,
                Err(_) => return fail("json_invalid", json!({})),
            };
            let alg = s("alg");
            if !SIGN_ALGS.contains(&alg.as_str()) {
                return fail("jwt_alg", json!({}));
            }
            match jwt::sign(&header, &payload, &alg, &s("key")) {
                Ok(token) => Ok(
                    json!({ "ok": true, "ui": { "set": { "jwt": token, "jwtSource": "" },
                    "toast": { "text": { "key": "jwt.signed", "params": { "alg": alg } }, "kind": "success" } } }),
                ),
                Err(e) => fail(e, json!({})),
            }
        }
        "uuids" => {
            let n = number(b.get("count"), 5, MAX_UUIDS);
            let v7 = s("version") == "7";
            let list: Vec<String> = (0..n)
                .map(|_| {
                    if v7 {
                        uuid7()
                    } else {
                        kelbo_ext::random_uuid()
                    }
                })
                .collect();
            Ok(json!({ "ok": true, "ui": { "set": { "uuids": list.join("\n") } } }))
        }
        "random" => {
            let n = number(b.get("length"), 32, MAX_RANDOM);
            Ok(json!({ "ok": true, "ui": { "set": { "rand": random_string(n, &s("charset")) } } }))
        }
        "now" => Ok(
            json!({ "ok": true, "ui": { "set": { "timeIn": Utc::now().timestamp().to_string() } } }),
        ),
        _ => Err(Error::new(404, "not_found", json!({}))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generatori_e_tempi() {
        let u = uuid7();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "7");
        let r = random_string(40, "hex");
        assert_eq!(r.len(), 40);
        assert!(r.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(parse_time("1731500000"), Some(1731500000000));
        assert_eq!(parse_time("1731500000000"), Some(1731500000000));
        assert_eq!(parse_time("2024-11-13T12:13:20Z"), Some(1731500000000));
        assert_eq!(parse_time("2024-11-13"), Some(1731456000000));
        assert_eq!(parse_time("ieri"), None);
        assert_eq!(number(Some(&json!("500")), 5, 100), 100);
        assert_eq!(number(Some(&json!(0)), 5, 100), 1);
    }
}
