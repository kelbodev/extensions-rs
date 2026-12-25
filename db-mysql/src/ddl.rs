//! CREATE TABLE da una definizione strutturata (`ddl.js`). Nessun SQL arriva dal client: tipi,
//! azioni ed engine da elenchi ammessi, identificatori tra backtick, valori escapati.

use crate::escape::escape_string;
use kelbo_ext::js;
use serde_json::{Map, Value, json};

/// Errore di definizione: `errors.ddl_<key>` del catalogo, con i parametri
#[derive(Debug, Clone)]
pub struct DdlError {
    pub key: String,
    pub params: Value,
}

pub type Result<T> = std::result::Result<T, DdlError>;

pub fn fail<T>(key: &str, params: Value) -> Result<T> {
    Err(DdlError {
        key: key.into(),
        params,
    })
}

/// Tipo → quali parametri accetta, nell'ordine del frontend
pub const TYPES: [(&str, &str); 28] = [
    ("TINYINT", "int"),
    ("SMALLINT", "int"),
    ("MEDIUMINT", "int"),
    ("INT", "int"),
    ("BIGINT", "int"),
    ("DECIMAL", "decimal"),
    ("FLOAT", "float"),
    ("DOUBLE", "float"),
    ("CHAR", "length"),
    ("VARCHAR", "length"),
    ("BINARY", "length"),
    ("VARBINARY", "length"),
    ("TEXT", "plain"),
    ("MEDIUMTEXT", "plain"),
    ("LONGTEXT", "plain"),
    ("TINYTEXT", "plain"),
    ("BLOB", "plain"),
    ("MEDIUMBLOB", "plain"),
    ("LONGBLOB", "plain"),
    ("DATE", "plain"),
    ("TIME", "plain"),
    ("YEAR", "plain"),
    ("DATETIME", "temporal"),
    ("TIMESTAMP", "temporal"),
    ("BOOLEAN", "plain"),
    ("JSON", "plain"),
    ("ENUM", "values"),
    ("SET", "values"),
];
pub const FK_ACTIONS: [&str; 4] = ["RESTRICT", "CASCADE", "SET NULL", "NO ACTION"];
pub const ENGINES: [&str; 4] = ["InnoDB", "MyISAM", "MEMORY", "ARCHIVE"];
const NO_DEFAULT: [&str; 8] = [
    "TEXT",
    "MEDIUMTEXT",
    "LONGTEXT",
    "TINYTEXT",
    "BLOB",
    "MEDIUMBLOB",
    "LONGBLOB",
    "JSON",
];

pub fn type_names() -> Vec<&'static str> {
    TYPES.iter().map(|(t, _)| *t).collect()
}

pub fn type_kind(t: &str) -> Option<&'static str> {
    TYPES.iter().find(|(n, _)| *n == t).map(|(_, k)| *k)
}

/// `TYPE_KINDS` come oggetto JSON (per lo schemadiff)
pub fn type_kinds() -> Map<String, Value> {
    TYPES
        .iter()
        .map(|(t, k)| (t.to_string(), json!(k)))
        .collect()
}

/// `` `nome` `` con i backtick raddoppiati (String(name))
pub fn quote_id(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub fn quote(v: Option<&Value>) -> String {
    quote_id(&js::string_or_undefined(v))
}

/// `NAME_RE.test(v)`: da 1 a 64 unità UTF-16, senza NUL (v convertito in stringa)
pub fn name_ok(v: Option<&Value>) -> bool {
    let s = js::string_or_undefined(v);
    let n = js::length(&s);
    (1..=64).contains(&n) && !s.contains('\0')
}

/// `NAME_RE.test(v || '')`
pub fn name_or_empty_ok(v: Option<&Value>) -> bool {
    js::truthy(v) && name_ok(v)
}

fn charset_ok(v: Option<&Value>) -> bool {
    let s = js::string_or_undefined(v);
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `Number.isInteger(Number(v)) && Number(v) >= min && Number(v) <= max`
fn int(v: Option<&Value>, min: f64, max: f64) -> bool {
    js::number(v).is_some_and(|n| n.is_finite() && n.fract() == 0.0 && n >= min && n <= max)
}

fn num(v: Option<&Value>) -> String {
    js::string(Some(&js::num(js::number(v).unwrap_or(f64::NAN))))
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k)
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn opt(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

pub fn column_sql(c: &Value) -> Result<String> {
    if !c.is_object() || !name_or_empty_ok(get(c, "name")) {
        return fail("column_name", json!({}));
    }
    let name = get(c, "name");
    let col = || vec![("column", opt(name))];
    let t0 = js::string_or_empty(get(c, "type")).to_uppercase();
    let Some(kind) = type_kind(&t0) else {
        let mut p = col();
        p.push(("type", json!(js::string_or_undefined(get(c, "type")))));
        return fail("type", obj(p));
    };
    let mut t = t0.clone();
    let length = get(c, "length");
    match kind {
        "length" => {
            if !int(
                length,
                1.0,
                if t0.starts_with("VAR") {
                    65535.0
                } else {
                    255.0
                },
            ) {
                return fail("length", obj(col()));
            }
            t += &format!("({})", num(length));
        }
        "decimal" => {
            let ten = json!(10);
            let zero = json!(0);
            let p = length.filter(|v| !v.is_null()).unwrap_or(&ten);
            let s = get(c, "scale").filter(|v| !v.is_null()).unwrap_or(&zero);
            let (pn, sn) = (js::number(Some(p)), js::number(Some(s)));
            if !int(Some(p), 1.0, 65.0) || !int(Some(s), 0.0, 30.0) || sn > pn {
                return fail("precision", obj(col()));
            }
            t += &format!("({},{})", num(Some(p)), num(Some(s)));
        }
        "temporal" if length.is_some_and(|l| !l.is_null() && *l != json!("")) => {
            if !int(length, 0.0, 6.0) {
                return fail("fraction", obj(col()));
            }
            t += &format!("({})", num(length));
        }
        "values" => {
            let values = get(c, "values")
                .and_then(Value::as_array)
                .filter(|l| !l.is_empty());
            let Some(values) = values else {
                return fail("values", obj(col()));
            };
            let list: Vec<String> = values
                .iter()
                .map(|v| escape_string(&js::string_or_undefined(Some(v))))
                .collect();
            t += &format!("({})", list.join(", "));
        }
        _ => {}
    }
    if js::truthy(get(c, "unsigned")) {
        if !["int", "decimal", "float"].contains(&kind) {
            return fail("unsigned", obj(col()));
        }
        t += " UNSIGNED";
    }
    let nullable = js::truthy(get(c, "nullable"));
    let mut sql = format!(
        "{} {t}{}",
        quote(name),
        if nullable { " NULL" } else { " NOT NULL" }
    );
    if js::truthy(get(c, "autoIncrement")) {
        if kind != "int" {
            return fail("auto_increment_type", obj(col()));
        }
        sql += " AUTO_INCREMENT";
    }
    let d = get(c, "default");
    let dkind = d.and_then(|d| d.get("kind"));
    if js::truthy(d) && js::truthy(dkind) && dkind != Some(&json!("none")) {
        if NO_DEFAULT.contains(&t0.as_str()) {
            let mut p = col();
            p.push(("type", json!(t0)));
            return fail("no_default", obj(p));
        }
        match dkind.and_then(Value::as_str) {
            Some("null") => {
                if !nullable {
                    return fail("default_null", obj(col()));
                }
                sql += " DEFAULT NULL";
            }
            Some("current_timestamp") => {
                if kind != "temporal" {
                    return fail("current_timestamp", obj(col()));
                }
                sql += " DEFAULT CURRENT_TIMESTAMP";
            }
            Some("value") => {
                let v = d.and_then(|d| d.get("value")).filter(|v| !v.is_null());
                sql += &format!(
                    " DEFAULT {}",
                    escape_string(&v.map_or(String::new(), |v| js::string(Some(v))))
                );
            }
            _ => return fail("default", obj(col())),
        }
    }
    if js::truthy(get(c, "onUpdateCurrentTimestamp")) {
        if kind != "temporal" {
            return fail("on_update", obj(col()));
        }
        sql += " ON UPDATE CURRENT_TIMESTAMP";
    }
    if js::truthy(get(c, "comment")) {
        sql += &format!(" COMMENT {}", escape_string(&js::string(get(c, "comment"))));
    }
    Ok(sql)
}

/// Elenco di colonne per un indice o una chiave (`has` valida i nomi): `a`, `b`
pub fn column_list(
    has: &dyn Fn(&Value) -> bool,
    list: Option<&Value>,
    what: &str,
    name: Option<&Value>,
) -> Result<String> {
    let ok = list
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty() && l.iter().all(has));
    let Some(list) = ok else {
        let n = if js::truthy(name) {
            opt(name)
        } else {
            json!("")
        };
        return fail(&format!("columns_{what}"), json!({ "name": n }));
    };
    Ok(list
        .iter()
        .map(|x| quote(Some(x)))
        .collect::<Vec<_>>()
        .join(", "))
}

fn present(v: Option<&Value>) -> bool {
    v.is_some_and(|v| !v.is_null()) && v != Some(&json!(""))
}

/// `[UNIQUE] KEY `nome` (`a`, `b`)`
pub fn index_sql(ix: &Value, has: &dyn Fn(&Value) -> bool) -> Result<String> {
    let name = get(ix, "name");
    if present(name) && !name_ok(name) {
        return fail("index_name", json!({}));
    }
    let cols = column_list(has, get(ix, "columns"), "index", name)?;
    let unique = if js::truthy(get(ix, "unique")) {
        "UNIQUE "
    } else {
        ""
    };
    let named = if js::truthy(name) {
        format!("{} ", quote(name))
    } else {
        String::new()
    };
    Ok(format!("{unique}KEY {named}({cols})"))
}

/// `.length` di un valore JavaScript (array o stringa), None per gli altri
fn js_len(v: Option<&Value>) -> Option<usize> {
    match v {
        Some(Value::Array(a)) => Some(a.len()),
        Some(Value::String(s)) => Some(js::length(s)),
        _ => None,
    }
}

/// `CONSTRAINT `nome` FOREIGN KEY (…) REFERENCES `t` (…) ON DELETE … ON UPDATE …`
pub fn fk_sql(fk: &Value, has: &dyn Fn(&Value) -> bool) -> Result<String> {
    let name = get(fk, "name");
    if present(name) && !name_ok(name) {
        return fail("fk_name", json!({}));
    }
    let ref_columns = get(fk, "refColumns").and_then(Value::as_array);
    if !name_or_empty_ok(get(fk, "refTable"))
        || !ref_columns.is_some_and(|l| l.iter().all(|n| name_or_empty_ok(Some(n))))
    {
        return fail("fk_reference", json!({}));
    }
    let or_empty = |v: Option<&Value>| if js::truthy(v) { js_len(v) } else { Some(0) };
    if or_empty(get(fk, "refColumns")) != or_empty(get(fk, "columns")) {
        return fail("fk_count", json!({}));
    }
    let ref_db = if js::truthy(get(fk, "refDatabase")) {
        format!("{}.", quote(get(fk, "refDatabase")))
    } else {
        String::new()
    };
    let cols = column_list(has, get(fk, "columns"), "foreign_key", name)?;
    let refs: Vec<String> = ref_columns
        .unwrap_or(&vec![])
        .iter()
        .map(|x| quote(Some(x)))
        .collect();
    let constraint = if js::truthy(name) {
        format!("CONSTRAINT {} ", quote(name))
    } else {
        String::new()
    };
    let mut sql = format!(
        "{constraint}FOREIGN KEY ({cols}) REFERENCES {ref_db}{} ({})",
        quote(get(fk, "refTable")),
        refs.join(", ")
    );
    for (k, label) in [("onDelete", "ON DELETE"), ("onUpdate", "ON UPDATE")] {
        let v = get(fk, k);
        if !js::truthy(v) {
            continue;
        }
        let action = js::string(v).to_uppercase();
        if !FK_ACTIONS.contains(&action.as_str()) {
            return fail("fk_action", json!({ "action": js::string(v) }));
        }
        sql += &format!(" {label} {action}");
    }
    Ok(sql)
}

/// Opzioni di tabella: ENGINE, charset, collation, commento
pub fn table_options_sql(def: &Value) -> Result<String> {
    let mut options = String::new();
    let engine = get(def, "engine");
    if js::truthy(engine) {
        if !engine
            .and_then(Value::as_str)
            .is_some_and(|e| ENGINES.contains(&e))
        {
            return fail("engine", json!({}));
        }
        options += &format!(" ENGINE={}", js::string(engine));
    }
    let charset = get(def, "charset");
    if js::truthy(charset) {
        if !charset_ok(charset) {
            return fail("charset", json!({}));
        }
        options += &format!(" DEFAULT CHARSET={}", js::string(charset));
    }
    let collation = get(def, "collation");
    if js::truthy(collation) {
        if !charset_ok(collation) {
            return fail("collation", json!({}));
        }
        options += &format!(" COLLATE={}", js::string(collation));
    }
    if js::truthy(get(def, "comment")) {
        options += &format!(
            " COMMENT={}",
            escape_string(&js::string(get(def, "comment")))
        );
    }
    Ok(options)
}

/// Uguaglianza `===` (gli oggetti sono sempre diversi)
pub fn strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Object(_) | Value::Array(_)), _)
        | (_, Some(Value::Object(_) | Value::Array(_))) => false,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

pub fn create_table_sql(db: Option<&Value>, def: &Value) -> Result<String> {
    if !def.is_object() || !name_or_empty_ok(get(def, "name")) {
        return fail("table_name", json!({}));
    }
    let cols: Vec<Value> = get(def, "columns")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if cols.is_empty() {
        return fail("no_columns", json!({}));
    }
    let names: Vec<Option<&Value>> = cols.iter().map(|c| c.get("name")).collect();
    for (i, a) in names.iter().enumerate() {
        if names[..i].iter().any(|b| strict_eq(*a, *b)) {
            return fail("duplicate_columns", json!({}));
        }
    }
    let has = |n: &Value| names.iter().any(|x| strict_eq(*x, Some(n)));
    let mut lines = cols.iter().map(column_sql).collect::<Result<Vec<_>>>()?;
    let pk: Vec<Value> = get(def, "primaryKey")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !pk.is_empty() {
        lines.push(format!(
            "PRIMARY KEY ({})",
            column_list(&has, Some(&Value::Array(pk.clone())), "primary_key", None)?
        ));
    }
    let ai: Vec<&Value> = cols
        .iter()
        .filter(|c| js::truthy(c.get("autoIncrement")))
        .collect();
    if ai.len() > 1 {
        return fail("auto_increment_many", json!({}));
    }
    let indexes: Vec<Value> = get(def, "indexes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(first) = ai.first() {
        let n = first.get("name");
        let in_pk = pk.iter().any(|x| strict_eq(Some(x), n));
        let leads = indexes
            .iter()
            .any(|i| strict_eq(i.get("columns").and_then(|c| c.get(0)), n));
        if !in_pk && !leads {
            return fail("auto_increment_key", json!({}));
        }
    }
    for ix in &indexes {
        lines.push(index_sql(ix, &has)?);
    }
    for fk in get(def, "foreignKeys")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        lines.push(fk_sql(&fk, &has)?);
    }
    Ok(format!(
        "CREATE TABLE {}.{} (\n  {}\n){}",
        quote(db),
        quote(get(def, "name")),
        lines.join(",\n  "),
        table_options_sql(def)?
    ))
}
