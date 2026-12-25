// Extended JSON dei documenti, come ejson.js con il pacchetto bson di Node: risultati "relaxed"
// con gli interi a 64 bit sempre come {"$numberLong"}, input letto in modo canonico (interi
// piccoli → Int32, con decimali → Double, oltre i 32 bit → Long), anteprime nella sintassi di
// mongosh.
use base64::Engine;
use kelbo_ext::js;
use mongodb::bson::{
    Binary, Bson, DateTime, Decimal128, Document, JavaScriptCodeWithScope, Regex, Timestamp,
    oid::ObjectId, spec::BinarySubtype,
};

use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::sync::LazyLock;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Debug)]
pub struct EjsonError {
    pub key: &'static str,
    pub params: Value,
}

// ---- date come in JavaScript ----

/// `new Date(ms).toISOString()` (anni oltre 9999 o negativi con sei cifre e segno)
pub fn iso(ms: i64) -> String {
    // civil_from_days: tutto l'intervallo delle date di JavaScript (±8.64e15 ms)
    let days = ms.div_euclid(86_400_000);
    let t = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs())
    };
    format!(
        "{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

const MAX_DATE: f64 = 8.64e15;

/// `Date.parse(s)` per le forme ISO (con o senza ora; senza fuso un'ora è locale)
pub fn date_parse(s: &str) -> Option<f64> {
    use chrono::{Local, Offset, TimeZone};
    let s = s.trim();
    let c = regex_iso().captures(s)?;
    let y = c.name("y")?.as_str();
    if y == "-000000" {
        return None;
    }
    let year: i64 = y.parse().ok()?;
    let num = |n: &str, d: i64| c.name(n).map_or(Some(d), |m| m.as_str().parse().ok());
    let (mo, d) = (num("mo", 1)?, num("d", 1)?);
    let (h, mi, sec) = (num("h", 0)?, num("mi", 0)?, num("s", 0)?);
    let ms: i64 = c.name("ms").map_or(Some(0), |m| {
        format!("{:0<3}", &m.as_str()[..m.as_str().len().min(3)])
            .parse()
            .ok()
    })?;
    // come V8: giorno da 1 a 31 in ogni mese (il 30 febbraio è il 2 marzo), 24:00 a mezzanotte
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || mi > 59 || sec > 59 {
        return None;
    }
    if h > 24 || (h == 24 && (mi, sec, ms) != (0, 0, 0)) {
        return None;
    }
    // giorni dal 1970-01-01 (algoritmo days_from_civil)
    let (yy, mm) = if mo <= 2 {
        (year - 1, mo + 9)
    } else {
        (year, mo - 3)
    };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468 + (d - 1);
    let local = ((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000 + ms;
    let millis = match c.name("z").map(|m| m.as_str()) {
        Some("Z") | Some("z") => local,
        Some(z) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let digits: String = z[1..].chars().filter(char::is_ascii_digit).collect();
            let (oh, om): (i64, i64) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
            if oh > 23 || om > 59 {
                return None;
            }
            local - sign * (oh * 60 + om) * 60_000
        }
        // solo la data: UTC; data e ora senza fuso: ora locale
        None if !c.name("h").is_some() => local,
        None => {
            let offset = Local
                .timestamp_millis_opt(local)
                .earliest()
                .map_or(0, |t| i64::from(t.offset().fix().local_minus_utc()));
            local - offset * 1000
        }
    };
    let v = millis as f64;
    (v.abs() <= MAX_DATE).then_some(v)
}

fn regex_iso() -> &'static regex::Regex {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?P<y>[+-]\d{6}|\d{4})(?:-(?P<mo>\d{2})(?:-(?P<d>\d{2}))?)?(?:[T ](?P<h>\d{2}):(?P<mi>\d{2})(?::(?P<s>\d{2})(?:\.(?P<ms>\d+))?)?(?P<z>Z|z|[+-]\d{2}:?\d{2})?)?$",
        )
        .unwrap()
    });
    &RE
}

// ---- risultati ----

/// Valore BSON → JSON relaxed, con i Long come {"$numberLong"} (`toJson` di ejson.js)
pub fn to_json(v: &Bson) -> Value {
    match v {
        Bson::Double(d) => relaxed_double(*d),
        Bson::Int32(n) => json!(n),
        Bson::Int64(n) => json!({ "$numberLong": n.to_string() }),
        Bson::String(s) | Bson::Symbol(s) => Value::String(s.clone()),
        Bson::Boolean(b) => Value::Bool(*b),
        Bson::Null | Bson::Undefined => Value::Null,
        Bson::Array(a) => Value::Array(a.iter().map(to_json).collect()),
        Bson::Document(d) => doc_json(d),
        Bson::DateTime(d) => {
            let ms = d.timestamp_millis();
            if (0..253_402_318_800_000).contains(&ms) {
                let s = iso(ms);
                let s = if ms % 1000 == 0 {
                    format!("{}Z", &s[..s.len() - 5])
                } else {
                    s
                };
                json!({ "$date": s })
            } else {
                json!({ "$date": { "$numberLong": date_ms(ms) } })
            }
        }
        other => canonical(other),
    }
}

pub fn doc_json(d: &Document) -> Value {
    Value::Object(d.iter().map(|(k, v)| (k.clone(), to_json(v))).collect())
}

fn relaxed_double(d: f64) -> Value {
    if d.is_finite() && d.fract() == 0.0 && d.abs() >= 9_007_199_254_740_992.0 && d.abs() < 1e21 {
        // intero oltre 2^53: le cifre di JSON.stringify (1152921504606847000), finché stanno in
        // un intero a 64 bit
        let text = js::number_to_string(d);
        match serde_json::from_str::<serde_json::Number>(&text) {
            Ok(n) if !n.is_f64() => Value::Number(n),
            _ => js::num(d),
        }
    } else if d.is_finite() {
        js::num(d)
    } else {
        json!({ "$numberDouble": js::number_to_string(d) })
    }
}

static DEC_STRING_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(\+|-)?([0-9]+|([0-9]*\.[0-9]*))?(E|e)?([-+])?([0-9]+)?$").unwrap()
});
static DEC_INF_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)^(\+|-)?(Infinity|inf)$").unwrap());
static DEC_NAN_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)^(\+|-)?NaN$").unwrap());
static DEC_EXP_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^([-+])?([0-9]+)?$").unwrap());

/// `Decimal128.fromString` di js-bson: stessi input accettati, stessi messaggi di errore; il
/// valore (cifre ed esponente come li calcola js-bson) è poi codificato dal crate bson
pub fn decimal(repr: &str) -> std::result::Result<Decimal128, String> {
    const MAX_DIGITS: usize = 34;
    const EXPONENT_MAX: f64 = 6111.0;
    const EXPONENT_MIN: f64 = -6176.0;
    let plain = || format!("{repr} not a valid Decimal128 string");
    let invalid = |m: &str| format!("\"{repr}\" is not a valid Decimal128 string - {m}");
    let build = |s: &str| Decimal128::from_str(s).map_err(|_| plain());
    if js::length(repr) >= 7000 {
        return Err(plain());
    }
    let string_match = DEC_STRING_RE.captures(repr);
    if (string_match.is_none() && !DEC_INF_RE.is_match(repr) && !DEC_NAN_RE.is_match(repr))
        || repr.is_empty()
    {
        return Err(plain());
    }
    if let Some(m) = &string_match {
        let (unsigned, e, sign, num) = (m.get(2), m.get(4), m.get(5), m.get(6));
        if e.is_some() && num.is_none() {
            return Err(invalid("missing exponent power"));
        }
        if e.is_some() && unsigned.is_none() {
            return Err(invalid("missing exponent base"));
        }
        if e.is_none() && (sign.is_some() || num.is_some()) {
            return Err(invalid("missing e before exponent"));
        }
    }
    let r: Vec<char> = repr.chars().collect();
    let at = |i: usize| r.get(i).copied();
    let digit = |i: usize| at(i).is_some_and(|c| c.is_ascii_digit());
    let mut index = 0usize;
    let (mut saw_sign, mut negative) = (false, false);
    if matches!(at(0), Some('+' | '-')) {
        saw_sign = true;
        negative = at(0) == Some('-');
        index = 1;
    }
    let nan = || build("NaN");
    if !digit(index) && at(index) != Some('.') {
        match at(index) {
            Some('i' | 'I') => return build(if negative { "-Infinity" } else { "Infinity" }),
            Some('N') => return nan(),
            _ => {}
        }
    }
    let (mut saw_radix, mut found_non_zero) = (false, false);
    let (mut n_digits_read, mut n_digits, mut radix_position, mut first_non_zero) =
        (0usize, 0usize, 0f64, 0usize);
    let mut digits: Vec<u32> = vec![0];
    let mut n_digits_stored = 0usize;
    while digit(index) || at(index) == Some('.') {
        if at(index) == Some('.') {
            if saw_radix {
                return Err(invalid("contains multiple periods"));
            }
            saw_radix = true;
            index += 1;
            continue;
        }
        if n_digits_stored < MAX_DIGITS && (at(index) != Some('0') || found_non_zero) {
            if !found_non_zero {
                first_non_zero = n_digits_read;
            }
            found_non_zero = true;
            let d = at(index).and_then(|c| c.to_digit(10)).unwrap_or(0);
            if n_digits_stored < digits.len() {
                digits[n_digits_stored] = d;
            } else {
                digits.push(d);
            }
            n_digits_stored += 1;
        }
        if found_non_zero {
            n_digits += 1;
        }
        if saw_radix {
            radix_position += 1.0;
        }
        n_digits_read += 1;
        index += 1;
    }
    if saw_radix && n_digits_read == 0 {
        return Err(plain());
    }
    let mut exponent = 0f64;
    if matches!(at(index), Some('e' | 'E')) {
        index += 1;
        let rest: String = r[index.min(r.len())..].iter().collect();
        let Some(m) = DEC_EXP_RE.captures(&rest) else {
            return nan();
        };
        if m.get(2).is_none() {
            return nan();
        }
        let whole = m.get(0).map_or("", |x| x.as_str());
        exponent = js::parse_int(Some(&Value::String(whole.to_string()))).unwrap_or(f64::NAN);
        index += whole.chars().count();
    }
    if at(index).is_some() {
        return nan();
    }
    let (mut last_digit, mut significant_digits): (isize, usize);
    if n_digits_stored == 0 {
        digits[0] = 0;
        n_digits = 1;
        n_digits_stored = 1;
        significant_digits = 0;
        last_digit = 0;
    } else {
        last_digit = n_digits_stored as isize - 1;
        significant_digits = n_digits;
        if significant_digits != 1 {
            while significant_digits > 0
                && at(first_non_zero + significant_digits - 1
                    + usize::from(saw_sign)
                    + usize::from(saw_radix))
                    == Some('0')
            {
                significant_digits -= 1;
            }
        }
    }
    if exponent <= radix_position && radix_position > exponent + 16384.0 {
        exponent = EXPONENT_MIN;
    } else {
        exponent -= radix_position;
    }
    while exponent > EXPONENT_MAX {
        last_digit += 1;
        if last_digit >= MAX_DIGITS as isize {
            if significant_digits == 0 {
                exponent = EXPONENT_MAX;
                break;
            }
            return Err(invalid("overflow"));
        }
        exponent -= 1.0;
    }
    while exponent < EXPONENT_MIN || n_digits_stored < n_digits {
        if last_digit == 0 {
            if significant_digits == 0 {
                exponent = EXPONENT_MIN;
                break;
            }
            return Err(invalid("exponent underflow"));
        }
        if n_digits_stored < n_digits {
            let i = (n_digits + usize::from(saw_sign) + usize::from(saw_radix)).checked_sub(1);
            if i.and_then(at) != Some('0') && significant_digits != 0 {
                return Err(invalid("inexact rounding"));
            }
            n_digits -= 1;
        } else {
            if digits.get(last_digit as usize).copied().unwrap_or(0) != 0 {
                return Err(invalid("inexact rounding"));
            }
            last_digit -= 1;
        }
        if exponent < EXPONENT_MAX {
            exponent += 1.0;
        } else {
            return Err(invalid("overflow"));
        }
    }
    if last_digit + 1 < significant_digits as isize {
        let first = first_non_zero + usize::from(saw_radix) + usize::from(saw_sign);
        // parseInt di un carattere che non è una cifra: NaN, diverso da 0
        if at(first + (last_digit + 1) as usize) != Some('0') {
            return Err(invalid("inexact rounding"));
        }
    }
    // cifre ed esponente calcolati: il valore che js-bson codifica
    let coefficient: String = if significant_digits == 0 {
        "0".into()
    } else {
        // le cifre aggiunte per riportare l'esponente nei limiti sono zeri
        (0..(last_digit + 1).max(0) as usize)
            .map(|i| digits.get(i).copied().unwrap_or(0))
            .map(|d| char::from_digit(d, 10).unwrap_or('0'))
            .collect()
    };
    let sign = if negative { "-" } else { "" };
    build(&format!("{sign}{coefficient}E{exponent}"))
}

/// Una data non valida di JavaScript (`new Date(NaN)`): fuori dall'intervallo delle date di JS,
/// mandata al server come 0 (Long.fromNumber(NaN)) e mostrata come `{"$numberLong": "NaN"}`
pub const INVALID_DATE: i64 = i64::MIN;

fn date_ms(ms: i64) -> String {
    if ms == INVALID_DATE {
        "NaN".into()
    } else {
        ms.to_string()
    }
}

/// Contiene una data non valida? (l'anteprima della shell fallisce: `toISOString()`)
pub fn has_invalid_date(v: &Bson) -> bool {
    match v {
        Bson::DateTime(d) => d.timestamp_millis() == INVALID_DATE,
        Bson::Document(d) => d.values().any(has_invalid_date),
        Bson::Array(a) => a.iter().any(has_invalid_date),
        _ => false,
    }
}

/// `EJSON.serialize(v, { relaxed: false })`
pub fn canonical(v: &Bson) -> Value {
    match v {
        Bson::Double(d) => {
            let s = if *d == 0.0 && d.is_sign_negative() {
                "-0.0".to_string()
            } else if d.is_finite() && d.fract() == 0.0 && d.abs() < 1e21 {
                format!("{d:.1}")
            } else {
                js::number_to_string(*d)
            };
            json!({ "$numberDouble": s })
        }
        Bson::Int32(n) => json!({ "$numberInt": n.to_string() }),
        Bson::Int64(n) => json!({ "$numberLong": n.to_string() }),
        Bson::String(s) => Value::String(s.clone()),
        Bson::Boolean(b) => Value::Bool(*b),
        Bson::Null | Bson::Undefined => Value::Null,
        Bson::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        Bson::Document(d) => {
            Value::Object(d.iter().map(|(k, v)| (k.clone(), canonical(v))).collect())
        }
        Bson::DateTime(d) => {
            json!({ "$date": { "$numberLong": date_ms(d.timestamp_millis()) } })
        }
        Bson::ObjectId(o) => json!({ "$oid": o.to_hex() }),
        Bson::Decimal128(d) => json!({ "$numberDecimal": d.to_string() }),
        Bson::Binary(b) => json!({ "$binary": {
            "base64": B64.encode(&b.bytes),
            "subType": format!("{:02x}", u8::from(b.subtype)),
        } }),
        Bson::RegularExpression(r) => {
            json!({ "$regularExpression": { "pattern": r.pattern, "options": r.options } })
        }
        Bson::Timestamp(t) => json!({ "$timestamp": { "t": t.time, "i": t.increment } }),
        Bson::MinKey => json!({ "$minKey": 1 }),
        Bson::MaxKey => json!({ "$maxKey": 1 }),
        Bson::Symbol(s) => json!({ "$symbol": s }),
        Bson::JavaScriptCode(c) => json!({ "$code": c }),
        Bson::JavaScriptCodeWithScope(c) => {
            json!({ "$code": c.code, "$scope": canonical(&Bson::Document(c.scope.clone())) })
        }
        other => other.clone().into_relaxed_extjson(),
    }
}

// ---- input dell'utente ----

fn fail(e: impl Into<String>) -> String {
    e.into()
}

/// Testo o oggetto dell'utente → valore BSON (`parse` di ejson.js). what: nome del campo
pub fn parse(input: Option<&Value>, what: &str, object: bool) -> Result<Bson, EjsonError> {
    let empty = match input {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if empty {
        return Ok(if object {
            Bson::Document(Document::new())
        } else {
            Bson::Null
        });
    }
    let invalid = |error: String| EjsonError {
        key: "json_invalid",
        params: json!({ "what": what, "error": error }),
    };
    let value = match input {
        Some(Value::String(s)) => {
            let v: Value = serde_json::from_str(s).map_err(|e| invalid(json_error(&e)))?;
            from_canonical(&v)
        }
        Some(v) => from_canonical(v),
        None => unreachable!(),
    }
    .map_err(invalid)?;
    if object && !matches!(value, Bson::Document(_)) {
        return Err(EjsonError {
            key: "json_not_object",
            params: json!({ "what": what }),
        });
    }
    Ok(value)
}

// messaggio dell'errore di serde senza "at line … column …" (diverso da JSON.parse comunque)
fn json_error(e: &serde_json::Error) -> String {
    let s = e.to_string();
    match s.rfind(" at line ") {
        Some(p) => format!("{} (line {} column {})", &s[..p], e.line(), e.column()),
        None => s,
    }
}

/// `EJSON.deserialize(v, { relaxed: false })`: i valori interni prima (come il reviver di
/// JSON.parse), poi l'oggetto
pub fn from_canonical(v: &Value) -> Result<Bson, String> {
    Ok(match v {
        Value::Null => Bson::Null,
        Value::Bool(b) => Bson::Boolean(*b),
        Value::String(s) => Bson::String(s.clone()),
        Value::Number(n) => number(n.as_f64().unwrap_or(0.0)),
        Value::Array(a) => Bson::Array(a.iter().map(from_canonical).collect::<Result<_, _>>()?),
        Value::Object(o) => {
            let mut d = Document::new();
            for (k, x) in o {
                if k.contains('\0') {
                    return Err(format!(
                        "BSON Document field names cannot contain null bytes, found: {}",
                        serde_json::to_string(k).unwrap_or_default()
                    ));
                }
                d.insert(k.clone(), from_canonical(x)?);
            }
            object(d, o)?
        }
    })
}

/// Un numero di JSON letto in modo canonico
fn number(n: f64) -> Bson {
    if n.fract() == 0.0 && !(n == 0.0 && n.is_sign_negative()) {
        if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&n) {
            return Bson::Int32(n as i32);
        }
        if (-9.223_372_036_854_776e18..=9.223_372_036_854_776e18).contains(&n) {
            return Bson::Int64(n as i64);
        }
    }
    Bson::Double(n)
}

fn is_set(v: Option<&Bson>) -> bool {
    !matches!(v, None | Some(Bson::Null) | Some(Bson::Undefined))
}

/// Verità di JavaScript di un valore letto: gli oggetti BSON (Int32, Long…) sono sempre veri
pub fn truthy(v: Option<&Bson>) -> bool {
    match v {
        None | Some(Bson::Null) | Some(Bson::Undefined) => false,
        Some(Bson::Boolean(b)) => *b,
        Some(Bson::String(s)) => !s.is_empty(),
        _ => true,
    }
}

fn object(d: Document, raw: &Map<String, Value>) -> Result<Bson, String> {
    if truthy(d.get("$undefined")) {
        return Ok(Bson::Null);
    }
    let keys: Vec<&String> = d
        .keys()
        .filter(|k| k.starts_with('$') && is_set(d.get(k.as_str())))
        .collect();
    for k in keys {
        let v = &d[k.as_str()];
        let r = match k.as_str() {
            "$oid" => match v {
                Bson::String(s) if s.len() == 24 => ObjectId::parse_str(s).ok(),
                _ => None,
            }
            .map(Bson::ObjectId)
            .ok_or_else(|| {
                fail("input must be a 24 character hex string, 12 byte Uint8Array, or an integer")
            }),
            "$binary" | "$uuid" => binary(&d, raw),
            "$symbol" => Ok(Bson::Symbol(bson_string(v))),
            "$numberInt" => {
                let n = js::number(Some(&Value::String(bson_string(v)))).unwrap_or(f64::NAN);
                Ok(Bson::Int32(to_int32(n)))
            }
            "$numberDecimal" => decimal(&bson_string(v)).map(Bson::Decimal128),
            "$numberDouble" => Ok(Bson::Double(parse_float(&bson_string(v)))),
            "$numberLong" => long(&bson_string(v)).map(Bson::Int64),
            "$minKey" => Ok(Bson::MinKey),
            "$maxKey" => Ok(Bson::MaxKey),
            "$regex" | "$regularExpression" => regex(&d, raw),
            "$timestamp" => timestamp(v),
            _ => continue,
        };
        return r;
    }
    if is_set(d.get("$date")) {
        let ms = match &d["$date"] {
            // data non valida (Invalid Date): accettata, come in js-bson
            Bson::String(s) => date_parse(s).unwrap_or(f64::NAN),
            Bson::Int64(n) => *n as f64,
            Bson::Boolean(_) => return Err(fail("Unrecognized type for EJSON date: boolean")),
            _ => return Err(fail("Unrecognized type for EJSON date: object")),
        };
        if ms.is_nan() || ms.abs() > 8.64e15 {
            return Ok(Bson::DateTime(DateTime::from_millis(INVALID_DATE)));
        }
        return Ok(Bson::DateTime(DateTime::from_millis(ms as i64)));
    }
    if is_set(d.get("$code")) {
        let code = bson_string(&d["$code"]);
        return Ok(match d.get("$scope") {
            Some(Bson::Document(scope)) => Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope {
                code,
                scope: scope.clone(),
            }),
            _ => Bson::JavaScriptCode(code),
        });
    }
    Ok(Bson::Document(d))
}

pub fn bson_string(v: &Bson) -> String {
    match v {
        Bson::String(s) | Bson::Symbol(s) => s.clone(),
        Bson::Int32(n) => n.to_string(),
        Bson::Int64(n) => n.to_string(),
        Bson::Double(d) => js::number_to_string(*d),
        Bson::Boolean(b) => b.to_string(),
        Bson::Null => "null".into(),
        Bson::Undefined => "undefined".into(),
        _ => "[object Object]".into(),
    }
}

/// `x | 0` di JavaScript
pub fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    (m as u32) as i32
}

/// `parseFloat(s)`: il numero più lungo all'inizio del testo, NaN se non c'è
pub fn parse_float(s: &str) -> f64 {
    let t = s.trim_start_matches(js_space);
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[+-]?(Infinity|(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?)").unwrap()
    });
    match RE.find(t) {
        Some(m) => {
            let x = m.as_str();
            if x.ends_with("Infinity") {
                if x.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }
            } else {
                x.parse().unwrap_or(f64::NAN)
            }
        }
        None => f64::NAN,
    }
}

/// Spazio di `\s` in JavaScript
pub fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn long(s: &str) -> Result<i64, String> {
    if s.chars().count() > 20 {
        return Err(fail("$numberLong string is too long"));
    }
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(\+|-)?(\d+|(\d*\.\d*))?(E|e)?([-+])?(\d+)?$").unwrap()
    });
    if !RE.is_match(s) {
        return Err(format!(
            "$numberLong string \"{s}\" is in an invalid format"
        ));
    }
    Ok(long_from_string(s))
}

/// `Long.fromString(s)`: cifre decimali, con il segno; oltre 64 bit si ricomincia (modulo 2^64)
pub fn long_from_string(s: &str) -> i64 {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    let mut n: u64 = 0;
    for c in digits.bytes() {
        n = n.wrapping_mul(10).wrapping_add(u64::from(c - b'0'));
    }
    let n = n as i64;
    if neg { n.wrapping_neg() } else { n }
}

fn binary(d: &Document, raw: &Map<String, Value>) -> Result<Bson, String> {
    let bad = || {
        format!(
            "Unexpected Binary Extended JSON format {}",
            serde_json::to_string(raw).unwrap_or_default()
        )
    };
    let (sub, data) = if let Some(b) = d.get("$binary") {
        match b {
            Bson::Document(b) => {
                let sub = match b.get("subType") {
                    Some(Bson::String(s)) if !s.is_empty() => parse_hex_prefix(s),
                    _ => 0,
                };
                let data = match b.get("base64") {
                    Some(Bson::String(s)) => base64_lenient(s),
                    _ => return Err(bad()),
                };
                (sub, data)
            }
            _ => return Err(bad()),
        }
    } else {
        let s = d.get("$uuid").map(bson_string).unwrap_or_default();
        (4, uuid_bytes(&s).ok_or_else(uuid_error)?)
    };
    if sub == 4 && data.len() != 16 {
        return Err(uuid_error());
    }
    Ok(Bson::Binary(Binary {
        subtype: BinarySubtype::from(sub),
        bytes: data,
    }))
}

fn parse_hex_prefix(s: &str) -> u8 {
    let h: String = s.chars().take_while(char::is_ascii_hexdigit).collect();
    u32::from_str_radix(&h, 16).map_or(0, |n| n as u8)
}

pub fn uuid_error() -> String {
    "Argument passed in UUID constructor must be a UUID, a 16 byte Buffer or a 32/36 character hex string (dashes excluded/included, format: xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx).".into()
}

/// UUID come testo esadecimale (32 cifre, o 36 con i trattini)
pub fn uuid_bytes(s: &str) -> Option<Vec<u8>> {
    let hex = if s.len() == 36 {
        let b = s.as_bytes();
        if [8, 13, 18, 23].iter().any(|i| b[*i] != b'-') {
            return None;
        }
        s.replace('-', "")
    } else if s.len() == 32 {
        s.to_string()
    } else {
        return None;
    };
    hex::decode(hex).ok()
}

/// `Buffer.from(s, 'base64')`: caratteri estranei ignorati, anche la forma "url", fino al primo "="
pub fn base64_lenient(s: &str) -> Vec<u8> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let mut clean: String = s
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            '-' => Some('+'),
            '_' => Some('/'),
            c if c.is_ascii_alphanumeric() || c == '+' || c == '/' => Some(c),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(clean).unwrap_or_default()
}

fn regex(d: &Document, raw: &Map<String, Value>) -> Result<Bson, String> {
    if let Some(Bson::String(p)) = d.get("$regex") {
        let opts = match d.get("$options") {
            Some(o) if truthy(Some(o)) => bson_string(o),
            _ => String::new(),
        };
        return bson_regex(p, &opts);
    }
    if let Some(r) = d.get("$regularExpression") {
        let (p, o) = match r {
            Bson::Document(r) => (r.get("pattern"), r.get("options")),
            _ => (None, None),
        };
        let p = p
            .map(bson_string)
            .ok_or_else(|| fail("Cannot read pattern"))?;
        let o = o
            .filter(|o| truthy(Some(o)))
            .map(bson_string)
            .unwrap_or_default();
        return bson_regex(&p, &o);
    }
    Err(format!(
        "Unexpected BSONRegExp EJSON object form: {}",
        serde_json::to_string(raw).unwrap_or_default()
    ))
}

/// `new BSONRegExp(pattern, options)`: opzioni in ordine alfabetico, solo quelle di MongoDB
pub fn bson_regex(pattern: &str, options: &str) -> Result<Bson, String> {
    let mut o: Vec<char> = options.chars().collect();
    o.sort_unstable();
    let options: String = o.into_iter().collect();
    if pattern.contains('\0') {
        return Err(format!(
            "BSON Regex patterns cannot contain null bytes, found: {}",
            serde_json::to_string(pattern).unwrap_or_default()
        ));
    }
    if let Some(c) = options.chars().find(|c| !"imxlsu".contains(*c)) {
        return Err(format!(
            "The regular expression option [{c}] is not supported"
        ));
    }
    Ok(Bson::RegularExpression(Regex {
        pattern: pattern.to_string(),
        options,
    }))
}

fn as_number(v: Option<&Bson>) -> Option<f64> {
    match v {
        Some(Bson::Int32(n)) => Some(f64::from(*n)),
        Some(Bson::Double(d)) => Some(*d),
        Some(Bson::Int64(n)) => Some(*n as f64),
        _ => None,
    }
}

fn timestamp(v: &Bson) -> Result<Bson, String> {
    let Bson::Document(t) = v else {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide t as a number",
        ));
    };
    let (Some(tt), Some(ii)) = (as_number(t.get("t")), as_number(t.get("i"))) else {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide t as a number",
        ));
    };
    make_timestamp(tt, ii)
}

pub fn make_timestamp(t: f64, i: f64) -> Result<Bson, String> {
    if t < 0.0 || t.is_nan() {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide a positive t",
        ));
    }
    if i < 0.0 || i.is_nan() {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide a positive i",
        ));
    }
    if t > 4_294_967_295.0 {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide t equal or less than uint32 max",
        ));
    }
    if i > 4_294_967_295.0 {
        return Err(fail(
            "Timestamp constructed from { t, i } must provide i equal or less than uint32 max",
        ));
    }
    Ok(Bson::Timestamp(Timestamp {
        time: t as u32,
        increment: i as u32,
    }))
}

// ---- anteprime nella sintassi di mongosh ----

fn key_re() -> &'static regex::Regex {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*$").unwrap());
    &RE
}

/// Documento con $ref e $id: un DBRef per il pacchetto bson
pub fn is_dbref(d: &Document) -> bool {
    matches!(d.get("$ref"), Some(Bson::String(_)))
        && is_set(d.get("$id"))
        && matches!(d.get("$db"), None | Some(Bson::String(_)))
}

/// `shell(v, indent)` di ejson.js. promoted: valori letti dal driver, dove Int32 e Double sono
/// numeri di JavaScript (NaN e infiniti scritti da JSON.stringify come null)
pub fn shell(v: &Bson, indent: &str, promoted: bool) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    match v {
        Bson::Null => "null".into(),
        Bson::Undefined => "undefined".into(),
        Bson::DateTime(d) => format!("ISODate({})", q(&iso(d.timestamp_millis()))),
        Bson::ObjectId(o) => format!("ObjectId({})", q(&o.to_hex())),
        Bson::Decimal128(d) => format!("NumberDecimal({})", q(&d.to_string())),
        Bson::Int64(n) => format!("NumberLong({})", q(&n.to_string())),
        Bson::Binary(b) => {
            if u8::from(b.subtype) == 4 && b.bytes.len() == 16 {
                let h = hex::encode(&b.bytes);
                let id = format!(
                    "{}-{}-{}-{}-{}",
                    &h[..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..]
                );
                format!("UUID({})", q(&id))
            } else {
                format!(
                    "BinData({}, {})",
                    u8::from(b.subtype),
                    q(&B64.encode(&b.bytes))
                )
            }
        }
        Bson::RegularExpression(r) => format!("/{}/{}", r.pattern, r.options),
        Bson::Timestamp(t) => format!("Timestamp({}, {})", t.time, t.increment),
        Bson::MinKey => "MinKey()".into(),
        Bson::MaxKey => "MaxKey()".into(),
        Bson::Int32(n) => n.to_string(),
        Bson::Double(d) if promoted && !d.is_finite() => "null".into(),
        Bson::Double(d) => js::number_to_string(*d),
        Bson::Array(a) if a.is_empty() => "[]".into(),
        Bson::Array(a) => format!(
            "[ {} ]",
            a.iter()
                .map(|x| shell(x, indent, promoted))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Bson::Document(d) if is_dbref(d) => serde_json::to_string(&doc_json(d)).unwrap_or_default(),
        Bson::Document(d) if d.is_empty() => "{}".into(),
        Bson::Document(d) => {
            let inner = format!("{indent}  ");
            let lines: Vec<String> = d
                .iter()
                .map(|(k, x)| {
                    let key = if key_re().is_match(k) {
                        k.clone()
                    } else {
                        q(k)
                    };
                    format!("{inner}{key}: {}", shell(x, &inner, promoted))
                })
                .collect();
            format!("{{\n{}\n{indent}}}", lines.join(",\n"))
        }
        Bson::String(s) => q(s),
        Bson::Symbol(s) if promoted => q(s),
        Bson::Boolean(b) => b.to_string(),
        other => serde_json::to_string(&to_json(other)).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str, object: bool) -> Result<Bson, EjsonError> {
        parse(Some(&json!(s)), "x", object)
    }

    #[test]
    fn parse_empty_types_errors() {
        assert_eq!(
            parse(Some(&json!("")), "filter", true).unwrap(),
            Bson::Document(Document::new())
        );
        assert_eq!(
            parse(None, "filter", true).unwrap(),
            Bson::Document(Document::new())
        );
        let f = p(
            r#"{"_id": {"$oid": "65a1b2c3d4e5f60718293a4b"}, "at": {"$date": "2026-01-02T03:04:05Z"}}"#,
            true,
        )
        .unwrap();
        let Bson::Document(f) = f else { panic!() };
        assert!(matches!(f.get("_id"), Some(Bson::ObjectId(_))));
        assert!(matches!(f.get("at"), Some(Bson::DateTime(_))));
        let n = parse(
            Some(&json!({ "n": { "$numberLong": "9007199254740993" } })),
            "doc",
            true,
        )
        .unwrap();
        assert_eq!(
            n.as_document().unwrap().get("n"),
            Some(&Bson::Int64(9_007_199_254_740_993))
        );
        let e = p("{nope", true).unwrap_err();
        assert_eq!(
            (e.key, e.params["what"].as_str()),
            ("json_invalid", Some("x"))
        );
        assert_eq!(p("[1,2]", true).unwrap_err().key, "json_not_object");
        assert_eq!(
            p("[1,2]", false).unwrap(),
            Bson::Array(vec![Bson::Int32(1), Bson::Int32(2)])
        );
        assert_eq!(p(r#""abc""#, false).unwrap(), Bson::String("abc".into()));
    }

    #[test]
    fn longs_kept() {
        let doc = mongodb::bson::doc! { "a": 42_i64, "b": 9_007_199_254_740_993_i64, "c": [-9_007_199_254_740_995_i64], "n": 7 };
        let j = doc_json(&doc);
        assert_eq!(
            j,
            json!({ "a": { "$numberLong": "42" }, "b": { "$numberLong": "9007199254740993" }, "c": [{ "$numberLong": "-9007199254740995" }], "n": 7 })
        );
        let back = p(&j.to_string(), true).unwrap();
        let back = back.as_document().unwrap();
        assert_eq!(back.get("a"), Some(&Bson::Int64(42)));
        assert_eq!(back.get("n"), Some(&Bson::Int32(7)));
        let y = p(r#"{"x": 1.5, "y": 3000000000}"#, true).unwrap();
        assert_eq!(
            y.as_document().unwrap().get("y"),
            Some(&Bson::Int64(3_000_000_000))
        );
        let id = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
        let d = mongodb::bson::doc! { "_id": id, "d": DateTime::from_millis(1_767_323_045_000), "x": Decimal128::from_str("1.10").unwrap() };
        assert_eq!(
            doc_json(&d),
            json!({ "_id": { "$oid": "65a1b2c3d4e5f60718293a4b" }, "d": { "$date": "2026-01-02T03:04:05Z" }, "x": { "$numberDecimal": "1.10" } })
        );
    }

    #[test]
    fn shell_syntax() {
        let v = p(
            r#"{"_id": {"$oid": "65a1b2c3d4e5f60718293a4b"}, "n": 1, "tags": ["a"], "sub": {"at": {"$date": "2026-01-02T03:04:05Z"}}}"#,
            true,
        )
        .unwrap();
        assert_eq!(
            shell(&v, "", false),
            "{\n  _id: ObjectId(\"65a1b2c3d4e5f60718293a4b\"),\n  n: 1,\n  tags: [ \"a\" ],\n  sub: {\n    at: ISODate(\"2026-01-02T03:04:05.000Z\")\n  }\n}"
        );
        assert_eq!(
            shell(&p(r#"{"a-b": null}"#, true).unwrap(), "", false),
            "{\n  \"a-b\": null\n}"
        );
    }

    #[test]
    fn canonical_numbers() {
        let v = canonical(&Bson::Array(vec![
            Bson::Double(2.0),
            Bson::Double(1e21),
            Bson::Double(-0.0),
            Bson::Double(1.5),
            Bson::Double(f64::NAN),
        ]));
        assert_eq!(
            v,
            json!([{ "$numberDouble": "2.0" }, { "$numberDouble": "1e+21" }, { "$numberDouble": "-0.0" }, { "$numberDouble": "1.5" }, { "$numberDouble": "NaN" }])
        );
        assert_eq!(to_json(&Bson::Double(-0.0)), json!(0));
        assert_eq!(
            to_json(&Bson::Double(f64::NAN)),
            json!({ "$numberDouble": "NaN" })
        );
    }

    #[test]
    fn iso_like_to_iso_string() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (-1, "1969-12-31T23:59:59.999Z"),
            (8_640_000_000_000_000, "+275760-09-13T00:00:00.000Z"),
            (-8_640_000_000_000_000, "-271821-04-20T00:00:00.000Z"),
            (-62_198_755_200_000, "-000001-01-01T00:00:00.000Z"),
            (253_402_300_800_000, "+010000-01-01T00:00:00.000Z"),
            (1_767_323_045_123, "2026-01-02T03:04:05.123Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
        ] {
            assert_eq!(iso(ms), text);
        }
    }

    #[test]
    fn dates_like_v8() {
        // valori di Date.parse di Node
        for (text, ms) in [
            ("2026-02-30T00:00:00Z", Some(1772409600000.0)),
            ("2026-04-31", Some(1777593600000.0)),
            ("2026-13-01", None),
            ("2026-01-00", None),
            ("2026-01-01T24:00:00Z", Some(1767312000000.0)),
            ("2026-01-01T24:00:01Z", None),
            ("2026-01-01T23:60:00Z", None),
            ("+275760-09-13T00:00:00Z", Some(8640000000000000.0)),
            ("-271821-04-20T00:00:00Z", Some(-8640000000000000.0)),
            ("-271821-04-19T23:59:59.999Z", None),
            ("+275760-09-13T00:00:00+01:00", Some(8639999996400000.0)),
            ("-000000-01-01T00:00:00Z", None),
            ("0000-01-01T00:00:00Z", Some(-62167219200000.0)),
            ("+002026-01-01T00:00:00Z", Some(1767225600000.0)),
            ("2026-01-02T03:04:05.123456Z", Some(1767323045123.0)),
            ("2026-01-02T03:04:05-05:30", Some(1767342845000.0)),
            ("2026-01-02T03:04Z", Some(1767323040000.0)),
            ("2026", Some(1767225600000.0)),
            ("2026-07", Some(1782864000000.0)),
            ("1969-12-31T23:59:59.999Z", Some(-1.0)),
            ("2026-01-02T03:04:05+24:00", None),
        ] {
            assert_eq!(date_parse(text), ms, "{text}");
        }
    }

    #[test]
    fn dates_and_regex() {
        assert_eq!(
            date_parse("2026-01-02T03:04:05Z"),
            Some(1_767_323_045_000.0)
        );
        assert_eq!(date_parse("2026-01-01"), Some(1_767_225_600_000.0));
        assert_eq!(
            date_parse("2026-01-02T03:04:05.5+01:00"),
            Some(1_767_319_445_500.0)
        );
        assert_eq!(date_parse("nope"), None);
        assert_eq!(iso(253_402_300_800_000), "+010000-01-01T00:00:00.000Z");
        let r = p(r#"{"a":{"$regex":"x","$options":"mi"}}"#, true).unwrap();
        assert_eq!(
            r.as_document().unwrap().get("a"),
            Some(&Bson::RegularExpression(Regex {
                pattern: "x".into(),
                options: "im".into()
            }))
        );
        assert!(
            p(
                r#"{"b": {"$binary": {"base64": "AAEC", "subType": "04"}}}"#,
                true
            )
            .is_err()
        );
        assert_eq!(base64_lenient("AAEC"), vec![0, 1, 2]);
        assert_eq!(base64_lenient("AAE="), vec![0, 1]);
    }
}
