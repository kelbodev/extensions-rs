// Sintassi di mongosh per l'editor (mongosh.js): un'istruzione per volta, letta senza eseguire
// codice. Valori letterali di JavaScript (oggetti con chiavi senza virgolette, stringhe con ' o ",
// espressioni regolari) e i costruttori della shell (ObjectId, ISODate, NumberLong, …).
//
//   show dbs | show collections | use <db>
//   db.<coll>.<metodo>(…)[.<modificatore>(…)…]   db.getCollection("x").…   db["x"].…
//   db.<metodo>(…)                                db.getSiblingDB("y").…
//
// I numeri sono quelli di JavaScript: interi a 32 bit come Int32, gli altri come Double (così li
// scrive il driver di Node); `undefined` resta Bson::Undefined e il driver lo toglie.
use crate::ejson::{self, js_space};
use kelbo_ext::js;
use mongodb::bson::{Binary, Bson, DateTime, Document, oid::ObjectId, spec::BinarySubtype};
use serde_json::{Value, json};

#[derive(Debug)]
pub enum ShellError {
    /// errore del catalogo (400)
    Key(&'static str, Value),
    /// errore del pacchetto bson in un costruttore (500 in JavaScript)
    Bson(String),
}

pub fn err(key: &'static str, params: Value) -> ShellError {
    ShellError::Key(key, params)
}

type R<T> = Result<T, ShellError>;

/// Un numero di JavaScript come lo serializza il driver di Node
pub fn jsnum(n: f64) -> Bson {
    if n.fract() == 0.0
        && !(n == 0.0 && n.is_sign_negative())
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&n)
    {
        Bson::Int32(n as i32)
    } else {
        Bson::Double(n)
    }
}

/// `Number(v)` di un valore della shell (NaN se non è un numero)
pub fn to_number(v: Option<&Bson>) -> f64 {
    match v {
        None | Some(Bson::Undefined) => f64::NAN,
        Some(Bson::Null) => 0.0,
        Some(Bson::Boolean(b)) => f64::from(u8::from(*b)),
        Some(Bson::Int32(n)) => f64::from(*n),
        Some(Bson::Double(d)) => *d,
        Some(Bson::Int64(n)) => *n as f64,
        Some(Bson::String(s)) => js::number(Some(&Value::String(s.clone()))).unwrap_or(f64::NAN),
        Some(Bson::DateTime(d)) => d.timestamp_millis() as f64,
        Some(Bson::Array(a)) if a.is_empty() => 0.0,
        Some(Bson::Array(a)) if a.len() == 1 => {
            to_number(Some(&Bson::String(ejson::bson_string(&a[0]))))
        }
        Some(Bson::Decimal128(d)) => {
            js::number(Some(&Value::String(d.to_string()))).unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// `typeof v === 'number'`
pub fn is_number(v: Option<&Bson>) -> bool {
    matches!(v, Some(Bson::Int32(_)) | Some(Bson::Double(_)))
}

// ---- valori ----

fn str_arg(v: Option<&Bson>, what: &str) -> R<String> {
    match v {
        Some(Bson::String(s)) => Ok(s.clone()),
        _ => Err(err("shell_argument", json!({ "what": what }))),
    }
}

// `String(num(v, what))`: numero o testo
fn num_text(v: Option<&Bson>, default: Bson, what: &str) -> R<String> {
    let v = match v {
        None | Some(Bson::Undefined) | Some(Bson::Null) => default,
        Some(x) => x.clone(),
    };
    match v {
        Bson::Int32(n) => Ok(n.to_string()),
        Bson::Double(d) => Ok(js::number_to_string(d)),
        Bson::String(s) => Ok(s),
        _ => Err(err("shell_argument", json!({ "what": what }))),
    }
}

fn date(a: &[Bson]) -> R<Bson> {
    let Some(first) = a.first() else {
        return Ok(Bson::DateTime(DateTime::now()));
    };
    let ms = match first {
        Bson::String(s) => ejson::date_parse(s),
        Bson::DateTime(d) => Some(d.timestamp_millis() as f64),
        Bson::Undefined => None,
        other => Some(to_number(Some(other)))
            .filter(|n| n.is_finite())
            .map(f64::trunc),
    }
    .filter(|n| n.abs() <= 8.64e15);
    match ms {
        Some(ms) => Ok(Bson::DateTime(DateTime::from_millis(ms as i64))),
        None => Err(err("shell_argument", json!({ "what": "ISODate" }))),
    }
}

fn construct(name: &str, a: &[Bson]) -> R<Bson> {
    let bson = |e: String| ShellError::Bson(e);
    Ok(match name {
        "ObjectId" => {
            if a.is_empty() {
                Bson::ObjectId(ObjectId::new())
            } else {
                let s = str_arg(a.first(), "ObjectId")?;
                Bson::ObjectId(
                    ObjectId::parse_str(&s)
                        .ok()
                        .filter(|_| s.len() == 24)
                        .ok_or_else(|| {
                            bson("input must be a 24 character hex string, 12 byte Uint8Array, or an integer".into())
                        })?,
                )
            }
        }
        "ISODate" | "Date" => date(a)?,
        "NumberLong" | "Long" => {
            let s = num_text(a.first(), Bson::Int32(0), name)?;
            Bson::Int64(ejson::long_from_string(&s))
        }
        "NumberInt" | "Int32" => {
            let s = num_text(a.first(), Bson::Int32(0), name)?;
            let n = js::number(Some(&Value::String(s))).unwrap_or(f64::NAN);
            Bson::Int32(ejson::to_int32(n))
        }
        "Double" => {
            let s = num_text(a.first(), Bson::Int32(0), name)?;
            Bson::Double(js::number(Some(&Value::String(s))).unwrap_or(f64::NAN))
        }
        "NumberDecimal" | "Decimal128" => {
            let s = num_text(a.first(), Bson::String("0".into()), name)?;
            Bson::Decimal128(crate::ejson::decimal(&s).map_err(bson)?)
        }
        "UUID" => {
            let bytes = if a.is_empty() {
                let mut b = [0u8; 16];
                rand::Rng::fill(&mut rand::thread_rng(), &mut b);
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                b.to_vec()
            } else {
                let s = str_arg(a.first(), "UUID")?;
                ejson::uuid_bytes(&s).ok_or_else(|| bson(ejson::uuid_error()))?
            };
            Bson::Binary(Binary {
                subtype: BinarySubtype::Uuid,
                bytes,
            })
        }
        "Timestamp" => {
            let n = |i: usize| match a.get(i) {
                None | Some(Bson::Undefined) | Some(Bson::Null) => 0.0,
                v => to_number(v),
            };
            ejson::make_timestamp(n(0), n(1)).map_err(bson)?
        }
        "BinData" => {
            let data = str_arg(a.get(1), "BinData")?;
            let sub = to_number(a.first());
            let sub = if sub.is_finite() {
                (sub as i64) as u8
            } else {
                0
            };
            Bson::Binary(Binary {
                subtype: BinarySubtype::from(sub),
                bytes: ejson::base64_lenient(&data),
            })
        }
        "MinKey" => Bson::MinKey,
        "MaxKey" => Bson::MaxKey,
        "RegExp" => {
            let p = str_arg(a.first(), "RegExp")?;
            let o = match a.get(1) {
                None | Some(Bson::Undefined) => String::new(),
                v => str_arg(v, "RegExp")?,
            };
            ejson::bson_regex(&p, &o).map_err(bson)?
        }
        _ => unreachable!(),
    })
}

const CONSTRUCTORS: &[&str] = &[
    "ObjectId",
    "ISODate",
    "Date",
    "NumberLong",
    "Long",
    "NumberInt",
    "Int32",
    "Double",
    "NumberDecimal",
    "Decimal128",
    "UUID",
    "Timestamp",
    "BinData",
    "MinKey",
    "MaxKey",
    "RegExp",
];

/// Lettore a cursore sul testo; gli errori riportano la posizione (riga e colonna, in unità
/// UTF-16 come in JavaScript)
pub struct Reader {
    src: Vec<char>,
    i: usize,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

impl Reader {
    pub fn new(src: &str) -> Self {
        Reader {
            src: src.chars().collect(),
            i: 0,
        }
    }

    fn at(&self, i: usize) -> Option<char> {
        self.src.get(i).copied()
    }

    fn starts(&self, at: usize, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, c)| self.at(at + k) == Some(c))
    }

    pub fn fail_at(&self, key: &'static str, at: usize) -> ShellError {
        let u16len = |cs: &[char]| cs.iter().map(|c| c.len_utf16()).sum::<usize>();
        let at = at.min(self.src.len());
        let before = &self.src[..at];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let column = match before.iter().rposition(|c| *c == '\n') {
            Some(nl) => u16len(&before[nl + 1..]) + 1,
            None => u16len(before) + 1,
        };
        let mut near = String::new();
        let mut units = 0;
        for c in &self.src[at..] {
            if units + c.len_utf16() > 20 {
                break;
            }
            units += c.len_utf16();
            near.push(*c);
        }
        let near = near.split('\n').next().unwrap_or("").to_string();
        let near = if near.is_empty() {
            "…".to_string()
        } else {
            near
        };
        err(key, json!({ "line": line, "column": column, "near": near }))
    }

    pub fn fail(&self) -> ShellError {
        self.fail_at("shell_syntax", self.i)
    }

    fn ws(&mut self) -> R<()> {
        loop {
            while self.at(self.i).is_some_and(js_space) {
                self.i += 1;
            }
            if self.starts(self.i, "//") {
                while self.at(self.i).is_some_and(|c| c != '\n') {
                    self.i += 1;
                }
                continue;
            }
            if self.starts(self.i, "/*") {
                let end = (self.i + 2..self.src.len()).find(|k| self.starts(*k, "*/"));
                match end {
                    Some(e) => self.i = e + 2,
                    None => return Err(self.fail()),
                }
                continue;
            }
            return Ok(());
        }
    }

    pub fn peek(&mut self) -> R<Option<char>> {
        self.ws()?;
        Ok(self.at(self.i))
    }

    pub fn eat(&mut self, ch: char) -> R<bool> {
        if self.peek()? == Some(ch) {
            self.i += 1;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn expect(&mut self, ch: char) -> R<()> {
        if !self.eat(ch)? {
            return Err(self.fail());
        }
        Ok(())
    }

    pub fn ident(&mut self) -> R<Option<String>> {
        self.ws()?;
        match self.at(self.i) {
            Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
            _ => return Ok(None),
        }
        let start = self.i;
        while self.at(self.i).is_some_and(is_word) {
            self.i += 1;
        }
        Ok(Some(self.src[start..self.i].iter().collect()))
    }

    fn hex_run(&self, from: usize, max: usize) -> usize {
        (0..max)
            .take_while(|k| self.at(from + k).is_some_and(|c| c.is_ascii_hexdigit()))
            .count()
    }

    pub fn string(&mut self) -> R<String> {
        let q = self.src[self.i];
        self.i += 1;
        let mut units: Vec<u16> = vec![];
        let push = |units: &mut Vec<u16>, c: char| {
            let mut b = [0u16; 2];
            units.extend_from_slice(c.encode_utf16(&mut b));
        };
        while self.i < self.src.len() && self.src[self.i] != q {
            let c = self.src[self.i];
            if c == '\n' {
                return Err(self.fail());
            }
            if c == '\\' {
                self.i += 1;
                let Some(c) = self.at(self.i) else {
                    units.extend("undefined".encode_utf16());
                    self.i += 1;
                    continue;
                };
                if c == 'u' {
                    let from = self.i + 1;
                    let (code, len) = if self.at(from) == Some('{') {
                        let n = self.hex_run(from + 1, 7);
                        if (1..=6).contains(&n) && self.at(from + 1 + n) == Some('}') {
                            let h: String = self.src[from + 1..from + 1 + n].iter().collect();
                            (u32::from_str_radix(&h, 16).unwrap_or(0), n + 2)
                        } else {
                            return Err(self.fail());
                        }
                    } else if self.hex_run(from, 4) == 4 {
                        let h: String = self.src[from..from + 4].iter().collect();
                        (u32::from_str_radix(&h, 16).unwrap_or(0), 4)
                    } else {
                        return Err(self.fail());
                    };
                    if code > 0x10ffff {
                        return Err(ShellError::Bson(format!("Invalid code point {code}")));
                    }
                    if code > 0xffff {
                        push(&mut units, char::from_u32(code).unwrap_or('\u{fffd}'));
                    } else {
                        units.push(code as u16);
                    }
                    self.i += len + 1;
                    continue;
                }
                if c == 'x' {
                    if self.hex_run(self.i + 1, 2) != 2 {
                        return Err(self.fail());
                    }
                    let h: String = self.src[self.i + 1..self.i + 3].iter().collect();
                    units.push(u16::from_str_radix(&h, 16).unwrap_or(0));
                    self.i += 3;
                    continue;
                }
                if c == '\n' {
                    self.i += 1;
                    continue;
                }
                let m = match c {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    '0' => '\0',
                    other => other,
                };
                push(&mut units, m);
                self.i += 1;
                continue;
            }
            push(&mut units, c);
            self.i += 1;
        }
        if self.at(self.i) != Some(q) {
            return Err(self.fail());
        }
        self.i += 1;
        // coppie di surrogati ricomposte; quelli isolati (impossibili in Rust) diventano U+FFFD
        Ok(String::from_utf16_lossy(&units))
    }

    fn number(&mut self) -> R<f64> {
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"^-?(?:0[xX][0-9a-fA-F]+|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)",
            )
            .unwrap()
        });
        let rest: String = self.src[self.i..].iter().take(400).collect();
        let Some(m) = RE.find(&rest) else {
            return Err(self.fail());
        };
        let text = m.as_str();
        self.i += text.chars().count();
        Ok(if text.starts_with("-0x") || text.starts_with("-0X") {
            f64::NAN
        } else {
            js::number(Some(&Value::String(text.to_string()))).unwrap_or(f64::NAN)
        })
    }

    fn regex(&mut self) -> R<Bson> {
        let start = self.i;
        self.i += 1;
        let mut pattern = String::new();
        let mut in_class = false;
        while self.i < self.src.len() {
            let c = self.src[self.i];
            if c == '\n' {
                return Err(self.fail_at("shell_syntax", start));
            }
            if c == '\\' {
                pattern.push(c);
                match self.at(self.i + 1) {
                    Some(n) => pattern.push(n),
                    None => pattern.push_str("undefined"),
                }
                self.i += 2;
                continue;
            }
            if c == '[' {
                in_class = true;
            } else if c == ']' {
                in_class = false;
            } else if c == '/' && !in_class {
                break;
            }
            pattern.push(c);
            self.i += 1;
        }
        if self.at(self.i) != Some('/') {
            return Err(self.fail_at("shell_syntax", start));
        }
        self.i += 1;
        let mut flags = String::new();
        while let Some(c) = self.at(self.i).filter(char::is_ascii_lowercase) {
            flags.push(c);
            self.i += 1;
        }
        if flags.chars().any(|c| !"imsxlugy".contains(c)) {
            return Err(self.fail_at("shell_syntax", start));
        }
        let mut o: Vec<char> = flags.chars().filter(|c| !"gyu".contains(*c)).collect();
        o.sort_unstable();
        ejson::bson_regex(&pattern, &o.into_iter().collect::<String>()).map_err(ShellError::Bson)
    }

    pub fn args(&mut self) -> R<Vec<Bson>> {
        self.expect('(')?;
        let mut list = vec![];
        if self.eat(')')? {
            return Ok(list);
        }
        loop {
            if self.peek()? == Some(')') {
                break; // virgola finale
            }
            list.push(self.value()?);
            if !self.eat(',')? {
                break;
            }
        }
        self.expect(')')?;
        Ok(list)
    }

    pub fn value(&mut self) -> R<Bson> {
        let Some(c) = self.peek()? else {
            return Err(self.fail_at("shell_incomplete", self.i));
        };
        if c == '{' {
            self.i += 1;
            let mut obj = Document::new();
            while !self.eat('}')? {
                let k = self.peek()?;
                let key = match k {
                    Some('"') | Some('\'') => self.string()?,
                    Some(k) if k.is_ascii_digit() || k == '-' => {
                        js::number_to_string(self.number()?)
                    }
                    _ => match self.ident()? {
                        Some(k) => k,
                        None => return Err(self.fail()),
                    },
                };
                // l'ultimo vince, in fondo come in JavaScript
                obj.remove(&key);
                self.expect(':')?;
                let v = self.value()?;
                obj.insert(key, v);
                if !self.eat(',')? {
                    self.expect('}')?;
                    break;
                }
            }
            return Ok(Bson::Document(obj));
        }
        if c == '[' {
            self.i += 1;
            let mut arr = vec![];
            while !self.eat(']')? {
                arr.push(self.value()?);
                if !self.eat(',')? {
                    self.expect(']')?;
                    break;
                }
            }
            return Ok(Bson::Array(arr));
        }
        if c == '"' || c == '\'' {
            return Ok(Bson::String(self.string()?));
        }
        if c == '/' {
            return self.regex();
        }
        if c == '-' {
            let mut k = self.i + 1;
            while self.at(k).is_some_and(js_space) {
                k += 1;
            }
            if self.starts(k, "Infinity") {
                self.i += 1;
                self.ident()?;
                return Ok(Bson::Double(f64::NEG_INFINITY));
            }
        }
        if c.is_ascii_digit() || c == '.' || c == '-' {
            return Ok(jsnum(self.number()?));
        }
        let start = self.i;
        let Some(mut name) = self.ident()? else {
            return Err(self.fail());
        };
        if name == "new" {
            match self.ident()? {
                Some(n) if CONSTRUCTORS.contains(&n.as_str()) => name = n,
                _ => return Err(self.fail_at("shell_unknown_value", start)),
            }
        }
        match name.as_str() {
            "true" => return Ok(Bson::Boolean(true)),
            "false" => return Ok(Bson::Boolean(false)),
            "null" => return Ok(Bson::Null),
            "undefined" => return Ok(Bson::Undefined),
            "Infinity" => return Ok(Bson::Double(f64::INFINITY)),
            "NaN" => return Ok(Bson::Double(f64::NAN)),
            _ => {}
        }
        if CONSTRUCTORS.contains(&name.as_str()) && self.peek()? == Some('(') {
            let a = self.args()?;
            return construct(&name, &a);
        }
        Err(self.fail_at("shell_unknown_value", start))
    }

    pub fn done(&mut self) -> R<bool> {
        self.ws()?;
        while self.eat(';')? {
            self.ws()?;
        }
        Ok(self.i >= self.src.len())
    }
}

/// Valore singolo in sintassi della shell (`parseValue`)
#[cfg(test)]
pub fn parse_value(src: &str) -> R<Bson> {
    let mut r = Reader::new(src);
    let v = r.value()?;
    if !r.done()? {
        return Err(r.fail());
    }
    Ok(v)
}

// ---- istruzioni ----

pub struct Info {
    pub read: bool,
    pub cursor: bool,
    pub dangerous: bool,
}

const fn info(read: bool, cursor: bool, dangerous: bool) -> Info {
    Info {
        read,
        cursor,
        dangerous,
    }
}

pub fn collection_method(name: &str) -> Option<Info> {
    Some(match name {
        "find" | "aggregate" => info(true, true, false),
        "findOne"
        | "countDocuments"
        | "estimatedDocumentCount"
        | "count"
        | "distinct"
        | "getIndexes"
        | "indexes"
        | "stats" => info(true, false, false),
        "insertOne" | "insertMany" | "updateOne" | "updateMany" | "replaceOne"
        | "findOneAndUpdate" | "findOneAndReplace" | "bulkWrite" | "createIndex"
        | "createIndexes" => info(false, false, false),
        "deleteOne" | "deleteMany" | "findOneAndDelete" | "dropIndex" | "dropIndexes" | "drop"
        | "renameCollection" => info(false, false, true),
        _ => return None,
    })
}

const CURSOR_MODIFIERS: &[&str] = &[
    "sort",
    "limit",
    "skip",
    "projection",
    "project",
    "hint",
    "collation",
    "maxTimeMS",
    "batchSize",
    "pretty",
    "toArray",
    "count",
    "itcount",
    "size",
    "explain",
    "comment",
    "allowDiskUse",
];

fn db_method(name: &str) -> Option<Info> {
    Some(match name {
        "getCollectionNames" | "getCollectionInfos" | "stats" | "version" | "getName" => {
            info(true, false, false)
        }
        "runCommand" | "adminCommand" | "createCollection" | "createView" => {
            info(false, false, false)
        }
        "dropDatabase" => info(false, false, true),
        _ => return None,
    })
}

/// Comandi di runCommand che leggono soltanto (gli altri vanno confermati)
const READ_COMMANDS: &[&str] = &[
    "ping",
    "buildinfo",
    "serverstatus",
    "dbstats",
    "collstats",
    "liststats",
    "listcollections",
    "listindexes",
    "listdatabases",
    "count",
    "distinct",
    "find",
    "aggregate",
    "explain",
    "hostinfo",
    "connectionstatus",
    "hello",
    "ismaster",
    "getparameter",
    "getcmdlineopts",
    "replsetgetstatus",
    "validate",
    "datasize",
    "currentop",
    "top",
    "getlog",
    "usersinfo",
    "rolesinfo",
];

/// La pipeline finisce con $out o $merge (scrive)?
pub fn writes_pipeline(p: Option<&Bson>) -> bool {
    let Some(Bson::Array(p)) = p else {
        return false;
    };
    match p.last() {
        Some(Bson::Document(d)) => d
            .keys()
            .next()
            .is_some_and(|k| k == "$out" || k == "$merge"),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Show,
    Use,
    Db,
    Collection,
}

#[derive(Debug, Clone)]
pub struct Statement {
    pub kind: Kind,
    /// show: "databases" o "collections"
    pub what: &'static str,
    pub database: Option<String>,
    pub collection: Option<String>,
    pub method: String,
    pub args: Vec<Bson>,
    pub chain: Vec<(String, Vec<Bson>)>,
    pub read: bool,
    pub dangerous: bool,
}

impl Statement {
    fn new(kind: Kind) -> Self {
        Statement {
            kind,
            what: "",
            database: None,
            collection: None,
            method: String::new(),
            args: vec![],
            chain: vec![],
            read: true,
            dangerous: false,
        }
    }

    /// `stmt.args[i]`, None anche per `undefined`
    pub fn arg(&self, i: usize) -> Option<&Bson> {
        self.args.get(i).filter(|v| !matches!(v, Bson::Undefined))
    }
}

struct Segment {
    name: String,
    args: Option<Vec<Bson>>,
}

fn simple_re() -> &'static regex::Regex {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let s = r"\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
        regex::Regex::new(&format!(r"(?i)^(show|use)[{s}]+([^{s};]+)[{s}]*;?[{s}]*$")).unwrap()
    });
    &RE
}

/// `String.prototype.trim`
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// Testo → istruzione. database: quello attivo nell'editor (usato da "db")
pub fn parse(text: &str, database: Option<&str>) -> R<Statement> {
    let src = js_trim(text);
    if src.is_empty() {
        return Err(err("shell_empty", json!({})));
    }
    if let Some(c) = simple_re().captures(src) {
        let (verb, arg) = (&c[1], &c[2]);
        if verb.eq_ignore_ascii_case("use") {
            let mut s = Statement::new(Kind::Use);
            s.database = Some(arg.to_string());
            return Ok(s);
        }
        let what = arg.to_lowercase();
        let mut s = Statement::new(Kind::Show);
        if what == "dbs" || what == "databases" {
            s.what = "databases";
            return Ok(s);
        }
        if what == "collections" || what == "tables" {
            s.what = "collections";
            s.database = database.map(str::to_string);
            return Ok(s);
        }
        return Err(err(
            "shell_unsupported",
            json!({ "method": format!("show {arg}") }),
        ));
    }

    let mut r = Reader::new(src);
    if r.ident()?.as_deref() != Some("db") {
        return Err(r.fail_at("shell_start", r.i));
    }
    let mut db = database.map(str::to_string);
    let mut segments: Vec<Segment> = vec![];
    loop {
        if r.eat('.')? {
            let Some(name) = r.ident()? else {
                return Err(r.fail());
            };
            let args = if r.peek()? == Some('(') {
                Some(r.args()?)
            } else {
                None
            };
            segments.push(Segment { name, args });
        } else if r.peek()? == Some('[') {
            r.expect('[')?;
            let q = r.peek()?;
            if q != Some('"') && q != Some('\'') {
                return Err(r.fail());
            }
            let name = r.string()?;
            r.expect(']')?;
            segments.push(Segment { name, args: None });
        } else {
            break;
        }
    }
    if !r.done()? {
        return Err(r.fail());
    }
    let mut segments = std::collections::VecDeque::from(segments);

    // db.getSiblingDB("x")
    while segments
        .front()
        .is_some_and(|s| s.args.is_some() && s.name == "getSiblingDB")
    {
        let s = segments.pop_front().unwrap();
        db = Some(str_arg(
            s.args.as_ref().and_then(|a| a.first()),
            "getSiblingDB",
        )?);
    }
    if segments.is_empty() {
        return Err(err("shell_incomplete", json!({})));
    }
    let Some(db) = db.filter(|d| !d.is_empty()) else {
        return Err(err("shell_no_database", json!({})));
    };

    // metodo del database
    if segments[0].args.is_some() && segments[0].name != "getCollection" {
        let s = segments.pop_front().unwrap();
        let Some(inf) = db_method(&s.name) else {
            return Err(err(
                "shell_unsupported",
                json!({ "method": format!("db.{}()", s.name) }),
            ));
        };
        if let Some(next) = segments.front() {
            return Err(err(
                "shell_unsupported",
                json!({ "method": format!(".{}", next.name) }),
            ));
        }
        let args = s.args.unwrap_or_default();
        let mut read = inf.read;
        if s.name == "runCommand" || s.name == "adminCommand" {
            let first = match args.first() {
                Some(Bson::Document(d)) => d.keys().next().map(|k| k.to_lowercase()),
                Some(Bson::Null)
                | Some(Bson::Undefined)
                | None
                | Some(Bson::Array(_))
                | Some(Bson::Boolean(_))
                | Some(Bson::String(_))
                | Some(Bson::Int32(_))
                | Some(Bson::Double(_)) => {
                    return Err(err("shell_argument", json!({ "what": s.name })));
                }
                Some(_) => None,
            };
            let pipeline = match args.first() {
                Some(Bson::Document(d)) => d.get("pipeline"),
                _ => None,
            };
            read = first.as_deref().is_some_and(|f| READ_COMMANDS.contains(&f))
                && !(first.as_deref() == Some("aggregate") && writes_pipeline(pipeline));
        }
        let mut st = Statement::new(Kind::Db);
        st.database = Some(if s.name == "adminCommand" {
            "admin".into()
        } else {
            db
        });
        st.method = s.name;
        st.args = args;
        st.read = read;
        st.dangerous = inf.dangerous;
        return Ok(st);
    }

    // collezione: db.a.b (nome con punti), db.getCollection("x"), db["x"]
    let collection = if segments[0].args.is_some() {
        let s = segments.pop_front().unwrap();
        str_arg(s.args.as_ref().and_then(|a| a.first()), "getCollection")?
    } else {
        let mut parts = vec![];
        while segments.front().is_some_and(|s| s.args.is_none()) {
            parts.push(segments.pop_front().unwrap().name);
        }
        parts.join(".")
    };
    // il primo segmento ora è il metodo
    let Some(m) = segments.pop_front().filter(|m| m.args.is_some()) else {
        return Err(err("shell_incomplete", json!({})));
    };
    let Some(inf) = collection_method(&m.name) else {
        return Err(err(
            "shell_unsupported",
            json!({ "method": format!(".{}()", m.name) }),
        ));
    };
    let mut chain = vec![];
    for s in segments {
        let Some(args) = s.args else {
            return Err(err(
                "shell_unsupported",
                json!({ "method": format!(".{}", s.name) }),
            ));
        };
        if !inf.cursor || !CURSOR_MODIFIERS.contains(&s.name.as_str()) {
            return Err(err(
                "shell_unsupported",
                json!({ "method": format!(".{}()", s.name) }),
            ));
        }
        chain.push((s.name, args));
    }
    let args = m.args.unwrap_or_default();
    let mut read = inf.read;
    if m.name == "aggregate" && writes_pipeline(args.first()) {
        read = false;
    }
    let mut st = Statement::new(Kind::Collection);
    st.database = Some(db);
    st.collection = Some(collection);
    st.method = m.name;
    st.args = args;
    st.chain = chain;
    st.read = read;
    st.dangerous = inf.dangerous;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(e: ShellError) -> &'static str {
        match e {
            ShellError::Key(k, _) => k,
            ShellError::Bson(m) => panic!("{m}"),
        }
    }

    #[test]
    fn values() {
        let v = parse_value(
            r#"{ name: 'it\'s', "a-b": [1, -2.5e3, true, null,], _id: ObjectId("65a1b2c3d4e5f60718293a4b"),
    at: ISODate("2026-01-02T03:04:05Z"), d: new Date('2026-01-01'), n: NumberLong("9007199254740993"), i: NumberInt(7),
    x: NumberDecimal("1.10"), re: /^a\/b[/]c/i, u: UUID("123e4567-e89b-12d3-a456-426614174000"), // commento
    t: Timestamp(5, 2), /* blocco */ m: MinKey() }"#,
        )
        .unwrap();
        let v = v.as_document().unwrap();
        assert_eq!(v.get_str("name").unwrap(), "it's");
        assert_eq!(
            v.get("a-b"),
            Some(&Bson::Array(vec![
                Bson::Int32(1),
                Bson::Int32(-2500),
                Bson::Boolean(true),
                Bson::Null
            ]))
        );
        assert_eq!(
            v.get_object_id("_id").unwrap().to_hex(),
            "65a1b2c3d4e5f60718293a4b"
        );
        assert_eq!(
            crate::ejson::iso(v.get_datetime("at").unwrap().timestamp_millis()),
            "2026-01-02T03:04:05.000Z"
        );
        assert!(matches!(v.get("d"), Some(Bson::DateTime(_))));
        assert_eq!(v.get("n"), Some(&Bson::Int64(9_007_199_254_740_993)));
        assert_eq!(v.get("i"), Some(&Bson::Int32(7)));
        let Some(Bson::Decimal128(x)) = v.get("x") else {
            panic!()
        };
        assert_eq!(x.to_string(), "1.10");
        let Some(Bson::RegularExpression(re)) = v.get("re") else {
            panic!()
        };
        assert_eq!(
            (re.pattern.as_str(), re.options.as_str()),
            (r"^a\/b[/]c", "i")
        );
        assert!(matches!(v.get("u"), Some(Bson::Binary(_))));
        assert!(matches!(v.get("t"), Some(Bson::Timestamp(_))));
        assert_eq!(v.get("m"), Some(&Bson::MinKey));
    }

    #[test]
    fn statements() {
        let s = parse(
            "db.users.find({ age: { $gte: 18 } }, { name: 1 }).sort({ name: -1 }).limit(5);",
            Some("app"),
        )
        .unwrap();
        assert_eq!(
            (
                s.kind.clone(),
                s.database.as_deref(),
                s.collection.as_deref(),
                s.method.as_str(),
                s.read
            ),
            (Kind::Collection, Some("app"), Some("users"), "find", true)
        );
        assert_eq!(
            s.chain.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            ["sort", "limit"]
        );
        let s = parse(
            r#"db.getSiblingDB("logs").getCollection("a.b").aggregate([{ $match: {} }])"#,
            Some("app"),
        )
        .unwrap();
        assert_eq!(
            (s.database.as_deref(), s.collection.as_deref(), s.read),
            (Some("logs"), Some("a.b"), true)
        );
        assert!(
            !parse(
                r#"db.x.aggregate([{ $match: {} }, { $out: "y" }])"#,
                Some("app")
            )
            .unwrap()
            .read
        );
        assert!(
            !parse(
                r#"db.x.aggregate([{ $merge: { into: "y" } }])"#,
                Some("app")
            )
            .unwrap()
            .read
        );
        assert_eq!(
            parse("db.foo.bar.countDocuments()", Some("app"))
                .unwrap()
                .collection
                .as_deref(),
            Some("foo.bar")
        );
        assert_eq!(
            parse(r#"db["my coll"].find()"#, Some("app"))
                .unwrap()
                .collection
                .as_deref(),
            Some("my coll")
        );
        let s = parse("db.users.deleteMany({ old: true })", Some("app")).unwrap();
        assert_eq!((s.read, s.dangerous), (false, true));
        for m in [
            "insertOne({})",
            "updateMany({}, { $set: { a: 1 } })",
            "createIndex({ a: 1 })",
            "drop()",
            "bulkWrite([])",
        ] {
            assert!(
                !parse(&format!("db.x.{m}"), Some("app")).unwrap().read,
                "{m}"
            );
        }
        assert!(
            parse("db.runCommand({ ping: 1 })", Some("app"))
                .unwrap()
                .read
        );
        assert!(
            !parse("db.runCommand({ dropDatabase: 1 })", Some("app"))
                .unwrap()
                .read
        );
        assert_eq!(
            parse("db.adminCommand({ listDatabases: 1 })", Some("app"))
                .unwrap()
                .database
                .as_deref(),
            Some("admin")
        );
        let s = parse("db.dropDatabase()", Some("app")).unwrap();
        assert_eq!(
            (s.kind, s.method.as_str(), s.read, s.dangerous),
            (Kind::Db, "dropDatabase", false, true)
        );
        assert_eq!(parse("show dbs", None).unwrap().what, "databases");
        let s = parse("show collections", Some("app")).unwrap();
        assert_eq!(
            (s.what, s.database.as_deref()),
            ("collections", Some("app"))
        );
        let s = parse("use other;", None).unwrap();
        assert_eq!((s.kind, s.database.as_deref()), (Kind::Use, Some("other")));
    }

    #[test]
    fn errors() {
        let e = |code: &str, k: &str| {
            assert_eq!(key(parse(code, Some("app")).unwrap_err()), k, "{code}")
        };
        e("db.x.find({ a: })", "shell_syntax");
        e("db.x.find({ a: 1 }", "shell_syntax");
        e("db.x.find() db.y.find()", "shell_syntax");
        e("db.x.find({ a: foo })", "shell_unknown_value");
        e(
            "db.x.find({ $where: function () { return true } })",
            "shell_unknown_value",
        );
        e("db.x.eval()", "shell_unsupported");
        e("db.x.find().forEach(printjson)", "shell_unknown_value");
        e("db.x.find().forEach()", "shell_unsupported");
        e("db.x.insertOne({}).limit(1)", "shell_unsupported");
        e("db.x", "shell_incomplete");
        e("const a = 1", "shell_start");
        e("show users", "shell_unsupported");
        assert_eq!(
            key(parse("db.x.find()", None).unwrap_err()),
            "shell_no_database"
        );
        let ShellError::Key(_, p) = parse("db.x.find({\n  a: ,\n})", Some("app")).unwrap_err()
        else {
            panic!()
        };
        assert_eq!(
            (p["line"].as_u64(), p["column"].as_u64()),
            (Some(2), Some(6))
        );
        let ShellError::Key(_, p) = parse("const a = 1", Some("app")).unwrap_err() else {
            panic!()
        };
        assert_eq!(p, json!({ "line": 1, "column": 6, "near": " a = 1" }));
    }
}
