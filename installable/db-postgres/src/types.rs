//! Valori letti come testo e convertiti come `pg-types` 2 nella versione JavaScript: interi e
//! decimali a virgola mobile come numeri, `int8` e `numeric` come testo, `json`/`jsonb` come
//! valori JSON, `bytea` come byte, array come array; date, ore e intervalli restano testo
//! (`typeParser` di engine.js), tranne dentro gli array, dove `pg-types` li converte.

use kelbo_ext::js;
use kelbo_ext_db_client::engine::Raw;
use serde_json::{Map, Value, json};

/// Nome del tipo dal suo OID (`types.builtins` di pg)
pub fn type_name(oid: u32) -> String {
    let name = match oid {
        16 => "BOOL",
        17 => "BYTEA",
        18 => "CHAR",
        20 => "INT8",
        21 => "INT2",
        23 => "INT4",
        24 => "REGPROC",
        25 => "TEXT",
        26 => "OID",
        27 => "TID",
        28 => "XID",
        29 => "CID",
        114 => "JSON",
        142 => "XML",
        194 => "PG_NODE_TREE",
        210 => "SMGR",
        602 => "PATH",
        604 => "POLYGON",
        650 => "CIDR",
        700 => "FLOAT4",
        701 => "FLOAT8",
        702 => "ABSTIME",
        703 => "RELTIME",
        704 => "TINTERVAL",
        718 => "CIRCLE",
        774 => "MACADDR8",
        790 => "MONEY",
        829 => "MACADDR",
        869 => "INET",
        1033 => "ACLITEM",
        1042 => "BPCHAR",
        1043 => "VARCHAR",
        1082 => "DATE",
        1083 => "TIME",
        1114 => "TIMESTAMP",
        1184 => "TIMESTAMPTZ",
        1186 => "INTERVAL",
        1266 => "TIMETZ",
        1560 => "BIT",
        1562 => "VARBIT",
        1700 => "NUMERIC",
        1790 => "REFCURSOR",
        2202 => "REGPROCEDURE",
        2203 => "REGOPER",
        2204 => "REGOPERATOR",
        2205 => "REGCLASS",
        2206 => "REGTYPE",
        2950 => "UUID",
        2970 => "TXID_SNAPSHOT",
        3220 => "PG_LSN",
        3361 => "PG_NDISTINCT",
        3402 => "PG_DEPENDENCIES",
        3614 => "TSVECTOR",
        3615 => "TSQUERY",
        3642 => "GTSVECTOR",
        3734 => "REGCONFIG",
        3769 => "REGDICTIONARY",
        3802 => "JSONB",
        4089 => "REGNAMESPACE",
        4096 => "REGROLE",
        _ => return oid.to_string(),
    };
    name.into()
}

/// `parseInt(s, 10)`: le cifre iniziali (con segno), NaN → null
fn parse_int(s: &str) -> Value {
    let t = js::trim(s);
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1.0, r),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return Value::Null;
    }
    js::num(sign * digits.parse::<f64>().unwrap_or(f64::NAN))
}

/// `parseFloat(s)`: il prefisso numerico più lungo; NaN e Infinity diventano null nel JSON
fn parse_float(s: &str) -> Value {
    let t = js::trim(s);
    for lit in ["Infinity", "+Infinity", "-Infinity"] {
        if t.starts_with(lit) {
            return Value::Null;
        }
    }
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let start_digits = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i > start_digits;
    if i < b.len() && b[i] == b'.' {
        let j = i + 1;
        let mut k = j;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > j || digits {
            digits = digits || k > j;
            i = k;
        }
    }
    if !digits {
        return Value::Null;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut k = i + 1;
        if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
            k += 1;
        }
        let ds = k;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > ds {
            i = k;
        }
    }
    match t[..i].parse::<f64>() {
        Ok(f) => js::num(f),
        Err(_) => Value::Null,
    }
}

fn parse_bool(s: &str) -> Value {
    json!(matches!(
        s,
        "TRUE" | "t" | "true" | "y" | "yes" | "on" | "1"
    ))
}

/// `postgres-bytea`: formato esadecimale (`\x…`) o escape
pub fn parse_bytea(s: &str) -> Vec<u8> {
    if let Some(h) = s.strip_prefix("\\x") {
        return (0..h.len() / 2)
            .filter_map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok())
            .collect();
    }
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            let oct = s.get(i + 1..i + 4).unwrap_or("");
            out.push(u8::from_str_radix(oct, 8).unwrap_or(0));
            i += 4;
        }
    }
    out
}

/// `{x, y}` di un punto `(x,y)`
fn parse_point(s: &str) -> Value {
    if !s.starts_with('(') {
        return Value::Null;
    }
    let inner = &s[1..s.len().saturating_sub(1).max(1)];
    let mut parts = inner.split(',');
    let x = parse_float(parts.next().unwrap_or(""));
    let y = parse_float(parts.next().unwrap_or(""));
    json!({ "x": x, "y": y })
}

fn parse_circle(s: &str) -> Value {
    let c: Vec<char> = s.chars().collect();
    if c.first() != Some(&'<') && c.get(1) != Some(&'(') {
        return Value::Null;
    }
    let mut point = String::from("(");
    let mut radius = String::new();
    let mut parsed = false;
    for &ch in c.iter().take(c.len().saturating_sub(1)).skip(2) {
        if !parsed {
            point.push(ch);
        }
        if ch == ')' {
            parsed = true;
            continue;
        } else if !parsed {
            continue;
        }
        if ch == ',' {
            continue;
        }
        radius.push(ch);
    }
    let mut p = parse_point(&point);
    if let Value::Object(m) = &mut p {
        m.insert("radius".into(), parse_float(&radius));
    }
    p
}

/// Gli elementi di un array di PostgreSQL (`{a,"b c",NULL,{1,2}}`), anche annidati
fn parse_array(s: &str, item: &dyn Fn(&str) -> Value) -> Value {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    // dimensioni esplicite: [1:2]={…}
    if c.first() == Some(&'[')
        && let Some(eq) = c.iter().position(|&x| x == '=')
    {
        i = eq + 1;
    }
    fn level(c: &[char], i: &mut usize, item: &dyn Fn(&str) -> Value) -> Vec<Value> {
        let mut out = vec![];
        *i += 1; // {
        loop {
            match c.get(*i) {
                None => return out,
                Some('}') => {
                    *i += 1;
                    return out;
                }
                Some(',') => *i += 1,
                Some('{') => out.push(Value::Array(level(c, i, item))),
                Some('"') => {
                    *i += 1;
                    let mut v = String::new();
                    while let Some(&ch) = c.get(*i) {
                        *i += 1;
                        if ch == '\\' {
                            if let Some(&n) = c.get(*i) {
                                v.push(n);
                                *i += 1;
                            }
                        } else if ch == '"' {
                            break;
                        } else {
                            v.push(ch);
                        }
                    }
                    out.push(item(&v));
                }
                Some(_) => {
                    let mut v = String::new();
                    while let Some(&ch) = c.get(*i) {
                        if ch == ',' || ch == '}' {
                            break;
                        }
                        v.push(ch);
                        *i += 1;
                    }
                    if v == "NULL" {
                        out.push(Value::Null);
                    } else {
                        out.push(item(&v));
                    }
                }
            }
        }
    }
    if c.get(i) != Some(&'{') {
        return Value::Array(vec![]);
    }
    Value::Array(level(&c, &mut i, item))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `postgres-date` e poi `JSON.stringify` della data (le ore senza fuso come UTC)
fn parse_date(s: &str) -> Value {
    if s == "infinity" || s == "-infinity" {
        return Value::Null;
    }
    let bc = s.ends_with(" BC");
    let core = s.strip_suffix(" BC").unwrap_or(s);
    let (date, time) = match core.split_once(' ') {
        Some((d, t)) => (d, Some(t)),
        None => (core, None),
    };
    let mut dp = date.splitn(3, '-');
    let (Some(y), Some(m), Some(d)) = (dp.next(), dp.next(), dp.next()) else {
        return Value::Null;
    };
    let (Ok(mut y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<i64>(), d.parse::<i64>()) else {
        return Value::Null;
    };
    if bc {
        y = -(y - 1);
    }
    let mut ms = days_from_civil(y, m, d) as f64 * 86_400_000.0;
    if let Some(t) = time {
        let hms: String = t
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.')
            .collect();
        let zone = &t[hms.len()..];
        let mut p = hms.split(':');
        let h: f64 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        let mi: f64 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        let sec: f64 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        ms += h * 3_600_000.0 + mi * 60_000.0 + (sec * 1000.0).floor();
        if let Some(sign) = zone.chars().next().filter(|c| *c == '+' || *c == '-') {
            let parts: Vec<f64> = zone[1..]
                .split(':')
                .map(|x| x.parse().unwrap_or(0.0))
                .collect();
            let off = parts.first().unwrap_or(&0.0) * 3600.0
                + parts.get(1).unwrap_or(&0.0) * 60.0
                + parts.get(2).unwrap_or(&0.0);
            let sign = if sign == '-' { -1.0 } else { 1.0 };
            ms -= sign * off * 1000.0;
        }
    }
    json!(kelbo_ext::iso_from_ms(ms as i64))
}

/// `postgres-interval` (1.x): solo le parti diverse da zero
fn parse_interval(s: &str) -> Value {
    let mut m = Map::new();
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let unit = words.get(i + 1).copied().unwrap_or("");
        let key = if unit.starts_with("year") {
            Some("years")
        } else if unit.starts_with("mon") {
            Some("months")
        } else if unit.starts_with("day") {
            Some("days")
        } else {
            None
        };
        if let (Some(k), Ok(n)) = (key, w.parse::<i64>()) {
            if n != 0 {
                m.insert(k.into(), json!(n));
            }
            i += 2;
            continue;
        }
        if w.contains(':') {
            let neg = w.starts_with('-');
            let t = w.trim_start_matches(['+', '-']);
            let mut p = t.split(':');
            let h: i64 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let mi: i64 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let sec = p.next().unwrap_or("0");
            let (s, frac) = sec.split_once('.').unwrap_or((sec, ""));
            let s: i64 = s.parse().unwrap_or(0);
            let sign = if neg { -1 } else { 1 };
            for (k, v) in [("hours", h), ("minutes", mi), ("seconds", s)] {
                if v != 0 {
                    m.insert(k.into(), json!(v * sign));
                }
            }
            if !frac.is_empty() {
                let micro: String = format!("{frac:0<6}").chars().take(6).collect();
                let ms = micro.parse::<f64>().unwrap_or(0.0) / 1000.0;
                if ms != 0.0 {
                    m.insert("milliseconds".into(), js::num(ms * sign as f64));
                }
            }
        }
        i += 1;
    }
    Value::Object(m)
}

/// Un Buffer dentro un array, come lo scrive JSON.stringify
fn buffer_json(b: &[u8]) -> Value {
    json!({ "type": "Buffer", "data": b })
}

/// Il valore di una cella dal suo testo
pub fn parse(oid: u32, raw: Option<&[u8]>) -> Raw {
    let Some(raw) = raw else {
        return Raw::Value(Value::Null);
    };
    let s = String::from_utf8_lossy(raw);
    let s = s.as_ref();
    let text = |s: &str| json!(s);
    let v = match oid {
        21 | 23 | 26 => parse_int(s),
        700 | 701 => parse_float(s),
        16 => parse_bool(s),
        17 => return Raw::Bytes(parse_bytea(s)),
        114 | 3802 => serde_json::from_str(s).unwrap_or_else(|_| text(s)),
        600 => parse_point(s),
        718 => parse_circle(s),
        1000 => parse_array(s, &parse_bool),
        1001 => parse_array(s, &|x| buffer_json(&parse_bytea(x))),
        1005 | 1007 | 1028 => parse_array(s, &parse_int),
        1016 => parse_array(s, &|x| json!(js::trim(x))),
        1017 => parse_array(s, &parse_point),
        1021 | 1022 | 1231 => parse_array(s, &parse_float),
        651 | 1014 | 1015 | 1008 | 1009 | 1040 | 1041 | 3907 | 2951 | 791 | 1183 | 1270 => {
            parse_array(s, &text)
        }
        1115 | 1182 | 1185 => parse_array(s, &parse_date),
        1187 => parse_array(s, &parse_interval),
        199 | 3807 => parse_array(s, &|x| serde_json::from_str(x).unwrap_or_else(|_| text(x))),
        // int8, numeric, date, ore e il resto: il testo com'è
        _ => text(s),
    };
    Raw::Value(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(oid: u32, s: &str) -> Value {
        match parse(oid, Some(s.as_bytes())) {
            Raw::Value(v) => v,
            Raw::Bytes(b) => json!(b),
        }
    }

    #[test]
    fn valori_come_pg_types() {
        assert_eq!(v(23, "42"), json!(42));
        assert_eq!(v(20, "9007199254740993"), json!("9007199254740993"));
        assert_eq!(v(1700, "1.50"), json!("1.50"));
        assert_eq!(v(701, "NaN"), Value::Null);
        assert_eq!(v(701, "1.5e+20"), json!(150000000000000000000.0));
        assert_eq!(v(16, "t"), json!(true));
        assert_eq!(v(17, "\\xdeadbeef"), json!([0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(v(3802, "{\"vip\": true}"), json!({ "vip": true }));
        assert_eq!(v(1009, "{a,\"b c\",NULL}"), json!(["a", "b c", null]));
        assert_eq!(v(1007, "{{1,2},{3,4}}"), json!([[1, 2], [3, 4]]));
        assert_eq!(v(600, "(1.5,2)"), json!({ "x": 1.5, "y": 2 }));
        assert_eq!(v(718, "<(1,2),3>"), json!({ "x": 1, "y": 2, "radius": 3 }));
        assert_eq!(
            v(1184, "2026-01-02 03:04:05+01"),
            json!("2026-01-02 03:04:05+01")
        );
        assert_eq!(
            v(1185, "{\"2026-01-02 03:04:05.5+01\"}"),
            json!(["2026-01-02T02:04:05.500Z"])
        );
        assert_eq!(v(1182, "{2026-01-02}"), json!(["2026-01-02T00:00:00.000Z"]));
        assert_eq!(
            v(1187, "{\"1 year 2 mons\",-00:00:01.5}"),
            json!([{ "years": 1, "months": 2 }, { "seconds": -1, "milliseconds": -500 }])
        );
    }
}
