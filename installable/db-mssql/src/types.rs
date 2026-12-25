//! Tipi di SQL Server: metadati delle colonne, valori come li restituiscono tedious e `mssql`
//! (interi a 64 bit e GUID come testo, decimali e money come numeri, date come `Date` in UTC,
//! `geography`/`geometry` come oggetti), parametri come li dichiara `mssql`.

use crate::codepages::SINGLE_BYTE;
use kelbo_ext::js;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub id: u8,
    pub len: u32,
    pub precision: u8,
    pub scale: u8,
    pub collation: Option<[u8; 5]>,
    pub plp: bool,
    pub udt: Option<String>,
}

/// Un valore letto
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Num(f64),
    Str(String),
    Bool(bool),
    Bytes(Vec<u8>),
    /// `Date` di JavaScript: millisecondi dal 1970 (UTC)
    Date(i64),
    Json(Value),
}

pub fn fixed_len(id: u8) -> u32 {
    match id {
        0x30 | 0x32 => 1,
        0x34 => 2,
        0x38 | 0x3A | 0x3B | 0x7A => 4,
        0x3C | 0x3D | 0x3E | 0x7F => 8,
        _ => 0,
    }
}

/// `type.declaration` del tipo di `mssql` per i metadati della colonna
pub fn type_name(c: &Column) -> &'static str {
    match c.id {
        0x30 => "tinyint",
        0x32 | 0x68 => "bit",
        0x34 => "smallint",
        0x38 => "int",
        0x3A => "smalldatetime",
        0x3B => "real",
        0x3C => "money",
        0x3D => "datetime",
        0x3E => "float",
        0x7A => "smallmoney",
        0x7F => "bigint",
        0x37 | 0x6A => "decimal",
        0x3F | 0x6C => "numeric",
        0x22 => "image",
        0x23 => "text",
        0x24 => "uniqueidentifier",
        0x63 => "ntext",
        0xA5 | 0x25 => "varbinary",
        0xA7 | 0x27 => "varchar",
        0xAD | 0x2D => "binary",
        0xAF | 0x2F => "char",
        0xE7 => "nvarchar",
        0xEF => "nchar",
        0xF1 => "xml",
        0x29 => "time",
        0x28 => "date",
        0x2A => "datetime2",
        0x2B => "datetimeoffset",
        // `DECLARATIONS[udtInfo.typeName]` di mssql: geography e geometry hanno un tipo loro
        0xF0 => match c.udt.as_deref() {
            Some("geography") => "geography",
            Some("geometry") => "geometry",
            _ => "udt",
        },
        0x62 => "variant",
        0x26 => match c.len {
            8 => "bigint",
            4 => "int",
            2 => "smallint",
            _ => "tinyint",
        },
        0x6D => {
            if c.len == 8 {
                "float"
            } else {
                "real"
            }
        }
        0x6E => {
            if c.len == 8 {
                "money"
            } else {
                "smallmoney"
            }
        }
        0x6F => {
            if c.len == 8 {
                "datetime"
            } else {
                "smalldatetime"
            }
        }
        _ => "",
    }
}

pub fn from_ucs2(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&u)
}

const LANG: &[(u32, u16)] = &[
    (1025, 1256),
    (1028, 950),
    (1029, 1250),
    (1030, 1252),
    (1031, 1252),
    (1032, 1253),
    (1033, 1252),
    (1034, 1252),
    (1035, 1252),
    (1036, 1252),
    (1037, 1255),
    (1038, 1250),
    (1039, 1252),
    (1041, 932),
    (1042, 949),
    (1044, 1252),
    (1045, 1250),
    (1047, 1252),
    (1048, 1250),
    (1049, 1251),
    (1050, 1250),
    (1051, 1250),
    (1052, 1250),
    (1054, 874),
    (1055, 1254),
    (1056, 1256),
    (1058, 1251),
    (1060, 1250),
    (1061, 1257),
    (1062, 1257),
    (1063, 1257),
    (1065, 1256),
    (1066, 1258),
    (1068, 1254),
    (1070, 1252),
    (1071, 1251),
    (1079, 1252),
    (1083, 1252),
    (1087, 1251),
    (1090, 1250),
    (1091, 1254),
    (1092, 1251),
    (1106, 1252),
    (1122, 1252),
    (1133, 1251),
    (1146, 1252),
    (1148, 1252),
    (1150, 1252),
    (1152, 1256),
    (1155, 1252),
    (1157, 1251),
    (1164, 1256),
    (2052, 936),
    (2074, 1250),
    (2092, 1251),
    (2107, 1252),
    (2143, 1252),
    (3076, 950),
    (3082, 1252),
    (3098, 1251),
    (5124, 950),
    (5146, 1250),
    (8218, 1251),
];

const SORT: &[(u8, u16)] = &[
    (30, 437),
    (31, 437),
    (32, 437),
    (33, 437),
    (34, 437),
    (40, 850),
    (41, 850),
    (42, 850),
    (43, 850),
    (44, 850),
    (49, 850),
    (51, 1252),
    (52, 1252),
    (53, 1252),
    (54, 1252),
    (55, 850),
    (56, 850),
    (57, 850),
    (58, 850),
    (59, 850),
    (60, 850),
    (61, 850),
    (80, 1250),
    (81, 1250),
    (82, 1250),
    (83, 1250),
    (84, 1250),
    (85, 1250),
    (86, 1250),
    (87, 1250),
    (88, 1250),
    (89, 1250),
    (90, 1250),
    (91, 1250),
    (92, 1250),
    (93, 1250),
    (94, 1250),
    (95, 1250),
    (96, 1250),
    (104, 1251),
    (105, 1251),
    (106, 1251),
    (107, 1251),
    (108, 1251),
    (112, 1253),
    (113, 1253),
    (114, 1253),
    (120, 1253),
    (121, 1253),
    (122, 1253),
    (124, 1253),
    (128, 1254),
    (129, 1254),
    (130, 1254),
    (136, 1255),
    (137, 1255),
    (138, 1255),
    (144, 1256),
    (145, 1256),
    (146, 1256),
    (152, 1257),
    (153, 1257),
    (154, 1257),
    (155, 1257),
    (156, 1257),
    (157, 1257),
    (158, 1257),
    (159, 1257),
    (160, 1257),
    (183, 1252),
    (184, 1252),
    (185, 1252),
    (186, 1252),
];

/// Code page della collation (0 = UTF-8), come `Collation` di tedious
fn codepage(c: &[u8; 5]) -> u16 {
    let flags = ((c[3] & 0x0F) << 4) | ((c[2] & 0xF0) >> 4);
    if flags & 64 != 0 {
        return 0;
    }
    if c[4] != 0 {
        return SORT.iter().find(|(s, _)| *s == c[4]).map_or(0, |x| x.1);
    }
    let lcid = (u32::from(c[2] & 0x0F) << 16) | (u32::from(c[1]) << 8) | u32::from(c[0]);
    LANG.iter()
        .find(|(l, _)| *l == lcid & 0xFFFF)
        .map_or(0, |x| x.1)
}

/// Testo `varchar` nella code page della colonna (iconv-lite in tedious)
fn chars(b: &[u8], collation: Option<&[u8; 5]>) -> String {
    let cp = collation.map_or(0, codepage);
    if let Some((_, high)) = SINGLE_BYTE.iter().find(|(c, _)| *c == cp) {
        return b
            .iter()
            .map(|&x| {
                if x < 0x80 {
                    x as char
                } else {
                    char::from_u32(u32::from(high[(x - 0x80) as usize])).unwrap_or('\u{FFFD}')
                }
            })
            .collect();
    }
    let enc = match cp {
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        _ => return String::from_utf8_lossy(b).into_owned(),
    };
    enc.decode_without_bom_handling(b).0.into_owned()
}

fn rd_u24(b: &[u8]) -> u64 {
    u64::from(b[0]) | u64::from(b[1]) << 8 | u64::from(b[2]) << 16
}

fn uint_le(b: &[u8]) -> u64 {
    b.iter().rev().fold(0u64, |a, &x| a << 8 | u64::from(x))
}

/// `Date.UTC(1900, 0, 1 + days)` e dintorni: giorni dal 1970
const DAYS_1900: i64 = -25567;
const DAY_MS: i64 = 86_400_000;

/// Il tempo di TIME/DATETIME2/DATETIMEOFFSET in millisecondi interi (tedious tronca)
fn time_ms(b: &[u8], scale: u8) -> i64 {
    let mut v = uint_le(b) as f64;
    for _ in scale..7 {
        v *= 10.0;
    }
    (v / 10000.0).trunc() as i64
}

fn date_days(b: &[u8]) -> i64 {
    rd_u24(b) as i64 - 719_162
}

fn numeric(b: &[u8], scale: u8) -> f64 {
    let sign = if b[0] == 1 { 1.0 } else { -1.0 };
    let d = |i: usize| f64::from(u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]));
    let two32 = 4_294_967_296.0;
    let value = match b.len() {
        5 => d(1),
        9 => two32 * d(5) + d(1),
        13 => d(1) + two32 * d(5) + two32 * two32 * d(9),
        17 => d(1) + two32 * d(5) + two32 * two32 * d(9) + two32 * two32 * two32 * d(13),
        _ => f64::NAN,
    };
    value * sign / 10f64.powi(i32::from(scale))
}

fn money(b: &[u8]) -> f64 {
    if b.len() == 4 {
        return f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) / 10000.0;
    }
    let high = f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let low = f64::from(u32::from_le_bytes([b[4], b[5], b[6], b[7]]));
    (low + 4_294_967_296.0 * high) / 10000.0
}

fn guid(b: &[u8]) -> String {
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut s = String::new();
    for (i, &k) in order.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{:02X}", b[k]));
    }
    s
}

fn datetime(b: &[u8]) -> Val {
    if b.len() == 4 {
        let days = i64::from(u16::from_le_bytes([b[0], b[1]]));
        let minutes = i64::from(u16::from_le_bytes([b[2], b[3]]));
        return Val::Date((DAYS_1900 + days) * DAY_MS + minutes * 60_000);
    }
    let days = i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let t = f64::from(i32::from_le_bytes([b[4], b[5], b[6], b[7]]));
    let ms = (t * (3.0 + 1.0 / 3.0)).round() as i64;
    Val::Date((DAYS_1900 + days) * DAY_MS + ms)
}

/// Il valore di una colonna dai suoi byte (non nullo)
pub fn decode(c: &Column, b: &[u8]) -> Val {
    match c.id {
        0x30 => Val::Num(f64::from(b[0])),
        0x32 | 0x68 => Val::Bool(b[0] != 0),
        0x34 => Val::Num(f64::from(i16::from_le_bytes([b[0], b[1]]))),
        0x38 => Val::Num(f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        0x7F => Val::Str(i64::from_le_bytes(b[..8].try_into().expect("8")).to_string()),
        0x26 => match b.len() {
            1 => Val::Num(f64::from(b[0])),
            2 => Val::Num(f64::from(i16::from_le_bytes([b[0], b[1]]))),
            4 => Val::Num(f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            _ => Val::Str(i64::from_le_bytes(b[..8].try_into().expect("8")).to_string()),
        },
        0x3B => Val::Num(f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        0x3E => Val::Num(f64::from_le_bytes(b[..8].try_into().expect("8"))),
        0x6D => {
            if b.len() == 4 {
                Val::Num(f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])))
            } else {
                Val::Num(f64::from_le_bytes(b[..8].try_into().expect("8")))
            }
        }
        0x3C | 0x7A | 0x6E => Val::Num(money(b)),
        0x3A | 0x3D | 0x6F => datetime(b),
        0x37 | 0x3F | 0x6A | 0x6C => Val::Num(numeric(b, c.scale)),
        0x24 => Val::Str(guid(b)),
        0x28 => Val::Date(date_days(b) * DAY_MS),
        0x29 => Val::Date(time_ms(b, c.scale)),
        0x2A => {
            let n = b.len() - 3;
            Val::Date(date_days(&b[n..]) * DAY_MS + time_ms(&b[..n], c.scale))
        }
        0x2B => {
            let n = b.len() - 5;
            Val::Date(date_days(&b[n..n + 3]) * DAY_MS + time_ms(&b[..n], c.scale))
        }
        0xA7 | 0xAF | 0x23 | 0x27 | 0x2F => Val::Str(chars(b, c.collation.as_ref())),
        0xE7 | 0xEF | 0x63 | 0xF1 => Val::Str(from_ucs2(b)),
        0xF0 => match c.udt.as_deref() {
            Some("geography") => geography(b, false).unwrap_or_else(|| Val::Bytes(b.to_vec())),
            Some("geometry") => geography(b, true).unwrap_or_else(|| Val::Bytes(b.to_vec())),
            _ => Val::Bytes(b.to_vec()),
        },
        _ => Val::Bytes(b.to_vec()),
    }
}

/// `sql_variant`: tipo base, proprietà, valore
pub fn variant(b: &[u8]) -> Val {
    if b.len() < 2 {
        return Val::Null;
    }
    let base = b[0];
    let props = b[1] as usize;
    let p = &b[2..(2 + props).min(b.len())];
    let data = &b[(2 + props).min(b.len())..];
    let mut c = Column {
        name: String::new(),
        id: base,
        len: data.len() as u32,
        precision: 0,
        scale: 0,
        collation: None,
        plp: false,
        udt: None,
    };
    match base {
        0x29..=0x2B => c.scale = p.first().copied().unwrap_or(7),
        0x6A | 0x6C => {
            c.precision = p.first().copied().unwrap_or(0);
            c.scale = p.get(1).copied().unwrap_or(0);
        }
        0xA7 | 0xAF if p.len() >= 7 => {
            c.collation = Some(p[2..7].try_into().expect("5"));
        }
        _ => {}
    }
    decode(&c, data)
}

// ---- geography / geometry (udt.js di mssql) ----

struct Cur<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Cur<'_> {
    fn f64(&mut self) -> Option<f64> {
        let v = f64::from_le_bytes(self.b.get(self.pos..self.pos + 8)?.try_into().ok()?);
        self.pos += 8;
        Some(v)
    }
    fn u32(&mut self) -> Option<u32> {
        let v = u32::from_le_bytes(self.b.get(self.pos..self.pos + 4)?.try_into().ok()?);
        self.pos += 4;
        Some(v)
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }
}

fn geography(b: &[u8], geometry: bool) -> Option<Val> {
    let mut c = Cur { b, pos: 0 };
    let srid = c.i32()?;
    if srid == -1 {
        return Some(Val::Null);
    }
    let version = c.u8()?;
    let flags = c.u8()?;
    let (z, m, p, l) = (
        flags & 1 != 0,
        flags & 2 != 0,
        flags & 8 != 0,
        flags & 16 != 0,
    );
    let n_points = if p {
        1
    } else if l {
        2
    } else {
        c.u32()?
    };
    let mut points: Vec<Map<String, Value>> = vec![];
    for _ in 0..n_points {
        let (a, bb) = (c.f64()?, c.f64()?);
        let mut pt = Map::new();
        pt.insert("x".into(), js::num(a));
        pt.insert("y".into(), js::num(bb));
        pt.insert("z".into(), Value::Null);
        pt.insert("m".into(), Value::Null);
        if !geometry {
            pt.insert("lat".into(), js::num(a));
            pt.insert("lng".into(), js::num(bb));
        }
        points.push(pt);
    }
    if z {
        for pt in &mut points {
            pt.insert("z".into(), js::num(c.f64()?));
        }
    }
    if m {
        for pt in &mut points {
            pt.insert("m".into(), js::num(c.f64()?));
        }
    }
    let n_fig = if p || l { 1 } else { c.u32()? };
    let mut figures = vec![];
    if n_fig >= 1 {
        if p || l {
            figures.push(json!({ "attribute": 1, "pointOffset": 0 }));
        } else {
            for _ in 0..n_fig {
                let a = c.u8()?;
                let o = c.i32()?;
                figures.push(json!({ "attribute": a, "pointOffset": o }));
            }
        }
    }
    let n_shapes = if p || l { 1 } else { c.u32()? };
    let mut shapes = vec![];
    if n_shapes >= 1 {
        if p {
            shapes.push(json!({ "parentOffset": -1, "figureOffset": 0, "type": 1 }));
        } else if l {
            shapes.push(json!({ "parentOffset": -1, "figureOffset": 0, "type": 2 }));
        } else {
            for _ in 0..n_shapes {
                let po = c.i32()?;
                let fo = c.i32()?;
                let t = c.u8()?;
                shapes.push(json!({ "parentOffset": po, "figureOffset": fo, "type": t }));
            }
        }
    }
    let mut segments = vec![];
    if version == 2 && c.pos < b.len() {
        let n = c.u32()?;
        for _ in 0..n {
            segments.push(json!({ "type": c.u8()? }));
        }
    }
    Some(Val::Json(json!({
        "srid": srid, "version": version,
        "points": points, "figures": figures, "shapes": shapes, "segments": segments,
    })))
}

// ---- parametri ----

/// Un parametro con il tipo che `mssql` sceglie dal valore (`getTypeByValue`)
pub enum Param {
    Null,
    Str(String),
    Int(i32),
    Big(i64),
    Float(f64),
    Bit(bool),
}

impl Param {
    /// Il parametro di un valore JSON, o il messaggio di validazione di tedious
    pub fn from_value(v: &Value) -> Result<Param, String> {
        Ok(match v {
            Value::Null => Param::Null,
            Value::String(s) => Param::Str(s.clone()),
            Value::Bool(b) => Param::Bit(*b),
            Value::Number(_) => {
                let n = js::number(Some(v)).unwrap_or(f64::NAN);
                if n.fract() == 0.0 {
                    if (-2_147_483_648.0..=2_147_483_647.0).contains(&n) {
                        Param::Int(n as i32)
                    } else if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
                        .contains(&n)
                    {
                        Param::Big(n as i64)
                    } else {
                        return Err(
                            "Value must be between -9223372036854775808 and 9223372036854775807, inclusive.".into(),
                        );
                    }
                } else {
                    Param::Float(n)
                }
            }
            _ => return Err("Invalid string.".into()),
        })
    }

    pub fn declaration(&self) -> String {
        match self {
            Param::Null => "nvarchar(1)".into(),
            Param::Str(s) => {
                let n = s.encode_utf16().count().max(1);
                if n <= 4000 {
                    format!("nvarchar({n})")
                } else {
                    "nvarchar(max)".into()
                }
            }
            Param::Int(_) => "int".into(),
            Param::Big(_) => "bigint".into(),
            Param::Float(_) => "float".into(),
            Param::Bit(_) => "bit".into(),
        }
    }

    pub fn write(&self, b: &mut Vec<u8>, name: &str, collation: &[u8; 5]) {
        match self {
            Param::Null => nvarchar_param(b, name, None, collation),
            Param::Str(s) => nvarchar_param(b, name, Some(s), collation),
            Param::Int(i) => {
                head(b, name);
                b.extend_from_slice(&[0x26, 4, 4]);
                b.extend_from_slice(&i.to_le_bytes());
            }
            Param::Big(i) => {
                head(b, name);
                b.extend_from_slice(&[0x26, 8, 8]);
                b.extend_from_slice(&i.to_le_bytes());
            }
            Param::Float(f) => {
                head(b, name);
                b.extend_from_slice(&[0x6D, 8, 8]);
                b.extend_from_slice(&f.to_le_bytes());
            }
            Param::Bit(v) => {
                head(b, name);
                b.extend_from_slice(&[0x68, 1, 1, u8::from(*v)]);
            }
        }
    }
}

fn head(b: &mut Vec<u8>, name: &str) {
    let u: Vec<u16> = name.encode_utf16().collect();
    b.push(u.len() as u8);
    b.extend(u.iter().flat_map(|c| c.to_le_bytes()));
    b.push(0);
}

/// Un parametro NVarChar come lo scrive tedious (lunghezza del valore, MAX oltre 4000)
pub fn nvarchar_param(b: &mut Vec<u8>, name: &str, v: Option<&str>, collation: &[u8; 5]) {
    head(b, name);
    let data: Vec<u8> = v
        .map(|s| s.encode_utf16().flat_map(u16::to_le_bytes).collect())
        .unwrap_or_default();
    let length = match v {
        Some(s) => s.encode_utf16().count().max(1),
        None => 4000,
    };
    b.push(0xE7);
    if length <= 4000 {
        b.extend_from_slice(&((length * 2) as u16).to_le_bytes());
    } else {
        b.extend_from_slice(&0xFFFFu16.to_le_bytes());
    }
    b.extend_from_slice(collation);
    match v {
        None => b.extend_from_slice(&[0xFF, 0xFF]),
        Some(_) if length <= 4000 => {
            b.extend_from_slice(&(data.len() as u16).to_le_bytes());
            b.extend(data);
        }
        Some(_) => {
            b.extend_from_slice(&[0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
            if !data.is_empty() {
                b.extend_from_slice(&(data.len() as u32).to_le_bytes());
                b.extend(data);
            }
            b.extend_from_slice(&[0, 0, 0, 0]);
        }
    }
}

// ---- presentazione ----

fn civil(ms: i64) -> (i64, i64, i64, i64, i64, i64, i64) {
    let iso = kelbo_ext::iso_from_ms(ms);
    // AAAA-MM-GGTHH:MM:SS.mmmZ
    let n = |a: usize, b: usize| iso[a..b].parse::<i64>().unwrap_or(0);
    let k = iso.len();
    (
        iso[..k - 20].parse().unwrap_or(0),
        n(k - 19, k - 17),
        n(k - 16, k - 14),
        n(k - 13, k - 11),
        n(k - 10, k - 8),
        n(k - 7, k - 5),
        n(k - 4, k - 1),
    )
}

/// `dateText` di engine.js: data, ora o data e ora, millisecondi solo se ci sono
pub fn date_text(ms: i64, type_name: &str) -> String {
    let (y, mo, d, h, mi, s, milli) = civil(ms);
    let date = format!("{y}-{mo:02}-{d:02}");
    let mut time = format!("{h:02}:{mi:02}:{s:02}");
    if milli != 0 {
        time.push_str(&format!(".{milli:03}"));
    }
    match type_name {
        "date" => date,
        "time" => time,
        _ => format!("{date} {time}"),
    }
}

/// Il valore come oggetto JavaScript in JSON (righe dei metadati)
pub fn plain(v: &Val) -> Value {
    match v {
        Val::Null => Value::Null,
        Val::Num(n) => js::num(*n),
        Val::Str(s) => Value::String(s.clone()),
        Val::Bool(b) => Value::Bool(*b),
        Val::Bytes(b) => json!({ "type": "Buffer", "data": b }),
        Val::Date(ms) => Value::String(kelbo_ext::iso_from_ms(*ms)),
        Val::Json(j) => j.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valori_come_tedious() {
        let col = |id: u8, scale: u8| Column {
            name: String::new(),
            id,
            len: 0,
            precision: 0,
            scale,
            collation: None,
            plp: false,
            udt: None,
        };
        // DECIMAL(10,2) 1234.56 = 123456
        let mut d = vec![1];
        d.extend_from_slice(&123_456u32.to_le_bytes());
        assert_eq!(decode(&col(0x6A, 2), &d), Val::Num(1234.56));
        // DATETIME 2026-01-02 03:04:05.003 (1 / 300 s)
        let days = 46_022i32;
        let ticks: i32 = (3 * 3600 + 4 * 60 + 5) * 300 + 1;
        let mut b = days.to_le_bytes().to_vec();
        b.extend_from_slice(&ticks.to_le_bytes());
        let Val::Date(ms) = decode(&col(0x3D, 0), &b) else {
            panic!()
        };
        assert_eq!(date_text(ms, "datetime"), "2026-01-02 03:04:05.003");
        assert_eq!(date_text(0, "date"), "1970-01-01");
        assert_eq!(date_text(1500, "time"), "00:00:01.500");
        assert_eq!(
            guid(&[
                0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]),
            "00112233-4455-6677-8899-AABBCCDDEEFF"
        );
        // Latin1_General_CI_AS: 0x409, cp1252
        assert_eq!(
            chars(&[0x80, b'a'], Some(&[0x09, 0x04, 0xd0, 0x00, 0x34])),
            "€a"
        );
        assert_eq!(Param::from_value(&json!(3)).unwrap().declaration(), "int");
        assert_eq!(
            Param::from_value(&json!(3_000_000_000u64))
                .unwrap()
                .declaration(),
            "bigint"
        );
        assert_eq!(
            Param::from_value(&json!(1.5)).unwrap().declaration(),
            "float"
        );
        assert_eq!(
            Param::from_value(&json!("")).unwrap().declaration(),
            "nvarchar(1)"
        );
        assert!(Param::from_value(&json!([1])).is_err());
    }
}
