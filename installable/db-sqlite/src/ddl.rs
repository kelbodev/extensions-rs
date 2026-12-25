//! SQLite: DDL dal modello del designer e struttura delle tabelle letta con i PRAGMA (`ddl.js`).
//! ALTER TABLE in SQLite sa solo aggiungere, rinominare e togliere colonne e rinominare la
//! tabella: per il resto (tipo, NULL, default, chiavi) la tabella viene ricostruita — nuova
//! tabella, copia dei dati, vecchia tolta, nuova rinominata, indici ricreati — in una transazione
//! con i vincoli delle chiavi esterne sospesi, come raccomanda la documentazione di SQLite.

use kelbo_ext::js;
use kelbo_ext_db_client::engine::Raw;
use kelbo_ext_db_client::jsval::js_stringify;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

/// `DdlError(key, params)`
#[derive(Debug)]
pub struct DdlError {
    pub key: String,
    pub params: Value,
}

pub type Result<T> = std::result::Result<T, DdlError>;

pub fn fail<T>(key: &str, params: Value) -> Result<T> {
    Err(DdlError {
        key: key.to_string(),
        params,
    })
}

/// `String(v)` (undefined e null come in JavaScript)
pub fn jstr(v: Option<&Value>) -> String {
    js::string_or_undefined(v)
}

/// `quoteId(name)`: `"` raddoppiate
pub fn quote_id(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote(v: Option<&Value>) -> String {
    quote_id(&jstr(v))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `literal(v)` di un valore JSON (`{ $buffer }` sono byte)
pub fn literal(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "NULL".into(),
        Some(Value::Bool(b)) => if *b { "1" } else { "0" }.into(),
        Some(Value::Number(_)) => js::string(v),
        Some(o @ Value::Object(_)) => {
            if let Raw::Bytes(b) = kelbo_ext_db_client::jsengine::raw(o.clone()) {
                format!("X'{}'", hex(&b))
            } else {
                format!("'{}'", js_stringify(o).replace('\'', "''"))
            }
        }
        Some(a @ Value::Array(_)) => format!("'{}'", js_stringify(a).replace('\'', "''")),
        Some(Value::String(s)) => format!("'{}'", s.replace('\0', "").replace('\'', "''")),
    }
}

/// `literal(v)` di una cella grezza
pub fn literal_raw(v: &Raw) -> String {
    match v {
        Raw::Bytes(b) => format!("X'{}'", hex(b)),
        Raw::Value(v) => literal(Some(v)),
    }
}

/// `NAME_RE.test(v)`: da 1 a 128 unità UTF-16, senza NUL (il valore come `String(v)`)
fn name_ok_str(s: &str) -> bool {
    let n = js::length(s);
    (1..=128).contains(&n) && !s.contains('\0')
}
fn name_ok(v: Option<&Value>) -> bool {
    name_ok_str(&jstr(v))
}
/// `NAME_RE.test(v || '')`
fn name_or_empty_ok(v: Option<&Value>) -> bool {
    name_ok_str(&js::string_or_empty(v))
}

/// tipi del designer (SQLite guarda solo l'affinità: i nomi restano quelli scritti)
pub const TYPES: &[(&str, &str)] = &[
    ("INTEGER", "int"),
    ("REAL", "float"),
    ("NUMERIC", "decimal"),
    ("TEXT", "plain"),
    ("BLOB", "plain"),
    ("VARCHAR", "length"),
    ("CHAR", "length"),
    ("BOOLEAN", "plain"),
    ("DATE", "plain"),
    ("DATETIME", "plain"),
    ("JSON", "plain"),
];
pub const TYPE_ALIASES: &[(&str, &str)] = &[
    ("INT", "INTEGER"),
    ("DECIMAL", "NUMERIC"),
    ("DOUBLE", "REAL"),
    ("FLOAT", "REAL"),
    ("DOUBLE PRECISION", "REAL"),
    ("BOOL", "BOOLEAN"),
    ("TIMESTAMP", "DATETIME"),
    ("CLOB", "TEXT"),
];
pub const FK_ACTIONS: &[&str] = &[
    "NO ACTION",
    "RESTRICT",
    "CASCADE",
    "SET NULL",
    "SET DEFAULT",
];

pub fn kind_of(t: &str) -> Option<&'static str> {
    TYPES.iter().find(|(n, _)| *n == t).map(|(_, k)| *k)
}

pub fn type_map(list: &[(&str, &str)]) -> Map<String, Value> {
    list.iter()
        .map(|(k, v)| ((*k).to_string(), json!(v)))
        .collect()
}

/// `canonical(t)`: `String(t || '').toUpperCase().trim()` e gli alias
pub fn canonical(t: &str) -> String {
    let u = js::trim(&t.to_uppercase()).to_string();
    TYPE_ALIASES
        .iter()
        .find(|(a, _)| *a == u)
        .map_or(u, |(_, c)| (*c).to_string())
}
fn canonical_of(v: Option<&Value>) -> String {
    canonical(&js::string_or_empty(v))
}

fn int(v: Option<&Value>, min: f64, max: f64) -> bool {
    js::number(v).is_some_and(|n| n.fract() == 0.0 && n >= min && n <= max)
}
fn empty(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v == Some(&json!(""))
}
fn number_text(v: Option<&Value>) -> String {
    js::number_to_string(js::number(v).unwrap_or(f64::NAN))
}

/// `{ ...col, ...extra }`
fn with(col: &Value, extra: Value) -> Value {
    let mut m = col.as_object().cloned().unwrap_or_default();
    if let Value::Object(e) = extra {
        m.extend(e);
    }
    Value::Object(m)
}

fn type_sql(c: &Value, col: &Value) -> Result<String> {
    let ty = canonical_of(c.get("type"));
    let Some(kind) = kind_of(&ty) else {
        return fail("type", with(col, json!({ "type": jstr(c.get("type")) })));
    };
    let length = c.get("length");
    if kind == "length" && !empty(length) {
        if !int(length, 1.0, 1e9) {
            return fail("length", col.clone());
        }
        return Ok(format!("{ty}({})", number_text(length)));
    }
    if kind == "decimal" && !empty(length) {
        let s = match c.get("scale") {
            None | Some(Value::Null) => json!(0),
            Some(v) => v.clone(),
        };
        let bigger = js::number(Some(&s))
            .zip(js::number(length))
            .is_some_and(|(s, p)| s > p);
        if !int(length, 1.0, 1000.0) || !int(Some(&s), 0.0, 1000.0) || bigger {
            return fail("precision", col.clone());
        }
        return Ok(format!(
            "{ty}({},{})",
            number_text(length),
            number_text(Some(&s))
        ));
    }
    Ok(ty)
}

fn default_sql(c: &Value, col: &Value) -> Result<String> {
    static PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^\((.*)\)$").unwrap());
    let d = c.get("default");
    let kind = d.and_then(|d| d.get("kind"));
    if !js::truthy(d) || !js::truthy(kind) || kind == Some(&json!("none")) {
        return Ok(String::new());
    }
    let d = d.unwrap();
    let value = || match d.get("value") {
        None | Some(Value::Null) => String::new(),
        v => js::string(v),
    };
    match kind.and_then(Value::as_str) {
        Some("null") => {
            if !js::truthy(c.get("nullable")) {
                return fail("default_null", col.clone());
            }
            Ok(" DEFAULT NULL".into())
        }
        Some("current_timestamp") => Ok(" DEFAULT CURRENT_TIMESTAMP".into()),
        Some("value") => Ok(format!(" DEFAULT {}", literal(Some(&json!(value()))))),
        Some("expression") => {
            let text = jstr(d.get("value"));
            if text.contains(';') {
                return fail("default", col.clone());
            }
            Ok(format!(" DEFAULT ({})", PARENS.replace(&text, "$1")))
        }
        _ => fail("default", col.clone()),
    }
}

/// inline_pk: colonna INTEGER PRIMARY KEY AUTOINCREMENT (in SQLite l'autoincremento è solo lì)
pub fn column_sql(c: Option<&Value>, inline_pk: bool) -> Result<String> {
    let Some(c) = c.filter(|c| js::truthy(Some(c))) else {
        return fail("column_name", json!({}));
    };
    if !name_or_empty_ok(c.get("name")) {
        return fail("column_name", json!({}));
    }
    let name = c.get("name");
    let col = json!({ "column": name });
    if js::truthy(c.get("unsigned")) {
        return fail("unsigned", col);
    }
    if js::truthy(c.get("onUpdateCurrentTimestamp")) {
        return fail("on_update", col);
    }
    if js::truthy(c.get("autoIncrement")) {
        if canonical_of(c.get("type")) != "INTEGER" {
            return fail("auto_increment_type", col);
        }
        if !inline_pk {
            return fail("auto_increment_key", col);
        }
        return Ok(format!("{} INTEGER PRIMARY KEY AUTOINCREMENT", quote(name)));
    }
    let ty = type_sql(c, &col)?;
    let null = if js::truthy(c.get("nullable")) {
        ""
    } else {
        " NOT NULL"
    };
    let def = default_sql(c, &col)?;
    Ok(format!("{} {ty}{null}{def}", quote(name)))
}

fn array(v: Option<&Value>) -> Option<&Vec<Value>> {
    v.and_then(Value::as_array)
}

/// `columnList(has)(list, { what, name })`
fn column_list(
    has: &dyn Fn(&Value) -> bool,
    list: Option<&Value>,
    what: &str,
    name: Option<&Value>,
) -> Result<String> {
    match array(list) {
        Some(l) if !l.is_empty() && l.iter().all(has) => Ok(l
            .iter()
            .map(|n| quote(Some(n)))
            .collect::<Vec<_>>()
            .join(", ")),
        _ => {
            let name = if js::truthy(name) {
                name.cloned().unwrap()
            } else {
                json!("")
            };
            fail(&format!("columns_{what}"), json!({ "name": name }))
        }
    }
}

/// `.length` di un valore (array o stringa), None per gli altri
fn len_of(v: Option<&Value>) -> Option<usize> {
    match v {
        Some(Value::Array(a)) => Some(a.len()),
        Some(Value::String(s)) => Some(js::length(s)),
        _ => None,
    }
}

fn fk_sql(fk: &Value, has: &dyn Fn(&Value) -> bool) -> Result<String> {
    let name = fk.get("name");
    if !empty(name) && !name_ok(name) {
        return fail("fk_name", json!({}));
    }
    let ref_cols = array(fk.get("refColumns"));
    if !name_or_empty_ok(fk.get("refTable"))
        || !ref_cols.is_some_and(|l| l.iter().all(|n| name_or_empty_ok(Some(n))))
    {
        return fail("fk_reference", json!({}));
    }
    let or_empty = |v: Option<&Value>| if js::truthy(v) { len_of(v) } else { Some(0) };
    if or_empty(fk.get("refColumns")) != or_empty(fk.get("columns")) {
        return fail("fk_count", json!({}));
    }
    let constraint = if js::truthy(name) {
        format!("CONSTRAINT {} ", quote(name))
    } else {
        String::new()
    };
    let cols = column_list(has, fk.get("columns"), "foreign_key", name)?;
    let refs: Vec<String> = ref_cols.unwrap().iter().map(|n| quote(Some(n))).collect();
    // in SQLite la tabella riferita non ha lo schema davanti (è nello stesso database)
    let mut sql = format!(
        "{constraint}FOREIGN KEY ({cols}) REFERENCES {} ({})",
        quote(fk.get("refTable")),
        refs.join(", ")
    );
    for (k, label) in [("onDelete", "ON DELETE"), ("onUpdate", "ON UPDATE")] {
        let v = fk.get(k);
        if !js::truthy(v) {
            continue;
        }
        let action = jstr(v).to_uppercase();
        if !FK_ACTIONS.contains(&action.as_str()) {
            return fail("fk_action", json!({ "action": jstr(v) }));
        }
        if action != "NO ACTION" {
            sql.push_str(&format!(" {label} {action}"));
        }
    }
    Ok(sql)
}

fn index_sql(
    schema: &str,
    table: Option<&Value>,
    ix: &Value,
    has: &dyn Fn(&Value) -> bool,
) -> Result<String> {
    let name = ix.get("name");
    if !empty(name) && !name_ok(name) {
        return fail("index_name", json!({}));
    }
    let name = if js::truthy(name) {
        jstr(name)
    } else {
        let cols = match ix.get("columns") {
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| js::string(Some(x)))
                .collect::<Vec<_>>()
                .join("_"),
            v if js::truthy(v) => jstr(v),
            _ => String::new(),
        };
        format!("ix_{}_{cols}", jstr(table))
    };
    let unique = if js::truthy(ix.get("unique")) {
        "UNIQUE "
    } else {
        ""
    };
    let (s, n, t) = (quote_id(schema), quote_id(&name), quote(table));
    let cols = column_list(has, ix.get("columns"), "index", ix.get("name"))?;
    Ok(format!("CREATE {unique}INDEX {s}.{n} ON {t} ({cols})"))
}

/// CREATE TABLE (table_name: nome da usare, per la ricostruzione) e indici
pub fn create_table_statements(
    schema: &str,
    def: Option<&Value>,
    table_name: Option<&Value>,
) -> Result<Vec<String>> {
    let Some(def) = def.filter(|d| js::truthy(Some(d))) else {
        return fail("table_name", json!({}));
    };
    if !name_or_empty_ok(def.get("name")) {
        return fail("table_name", json!({}));
    }
    let table_name = table_name.or(def.get("name"));
    let empty_list = vec![];
    let cols = array(def.get("columns")).unwrap_or(&empty_list);
    if cols.is_empty() {
        return fail("no_columns", json!({}));
    }
    let names: Vec<Value> = cols
        .iter()
        .map(|c| c.get("name").cloned().unwrap_or(Value::Null))
        .collect();
    let distinct = names
        .iter()
        .enumerate()
        .all(|(i, n)| !names[..i].contains(n));
    if !distinct {
        return fail("duplicate_columns", json!({}));
    }
    let has = |n: &Value| names.contains(n);
    let pk = array(def.get("primaryKey")).cloned().unwrap_or_default();
    let ai: Vec<&Value> = cols
        .iter()
        .filter(|c| js::truthy(c.get("autoIncrement")))
        .collect();
    if ai.len() > 1 {
        return fail("auto_increment_many", json!({}));
    }
    if let Some(a) = ai.first()
        && !(pk.len() == 1 && Some(&pk[0]) == a.get("name"))
    {
        return fail("auto_increment_key", json!({}));
    }
    let mut lines = vec![];
    for c in cols {
        lines.push(column_sql(Some(c), js::truthy(c.get("autoIncrement")))?);
    }
    if !pk.is_empty() && ai.is_empty() {
        let list = column_list(&has, def.get("primaryKey"), "primary_key", None)?;
        lines.push(format!("PRIMARY KEY ({list})"));
    }
    if let Some(fks) = array(def.get("foreignKeys")) {
        for fk in fks {
            lines.push(fk_sql(fk, &has)?);
        }
    }
    let mut out = vec![format!(
        "CREATE TABLE {}.{} (\n  {}\n)",
        quote_id(schema),
        quote(table_name),
        lines.join(",\n  ")
    )];
    if let Some(ixs) = array(def.get("indexes")) {
        for ix in ixs {
            out.push(index_sql(schema, def.get("name"), ix, &has)?);
        }
    }
    Ok(out)
}

/// `{ ...def, name }`
fn named(def: Option<&Value>, name: Option<&Value>) -> Value {
    let mut m = def.and_then(Value::as_object).cloned().unwrap_or_default();
    m.insert("name".into(), name.cloned().unwrap_or(Value::Null));
    Value::Object(m)
}

/// Ricostruzione di una tabella con la struttura nuova; columns: colonne copiate { nuovo: vecchio }
fn rebuild_sql(
    schema: &str,
    table: Option<&Value>,
    def: Option<&Value>,
    columns: &Map<String, Value>,
) -> Result<String> {
    let tmp = json!(format!("_kelbo_new_{}", jstr(table)));
    let def = named(def, table);
    let mut all = create_table_statements(schema, Some(&def), Some(&tmp))?;
    let create = all.remove(0);
    let s = quote_id(schema);
    let (t, n) = (quote(table), quote(Some(&tmp)));
    let mut out = vec![
        "PRAGMA foreign_keys = OFF".to_string(),
        "BEGIN".into(),
        create,
    ];
    if !columns.is_empty() {
        let new: Vec<String> = columns.keys().map(|k| quote_id(k)).collect();
        let old: Vec<String> = columns.values().map(|v| quote(Some(v))).collect();
        out.push(format!(
            "INSERT INTO {s}.{n} ({}) SELECT {} FROM {s}.{t}",
            new.join(", "),
            old.join(", ")
        ));
    }
    out.push(format!("DROP TABLE {s}.{t}"));
    out.push(format!("ALTER TABLE {s}.{n} RENAME TO {t}"));
    out.extend(all);
    out.push(format!("PRAGMA {s}.foreign_key_check({t})"));
    out.push("COMMIT".into());
    out.push("PRAGMA foreign_keys = ON".into());
    Ok(out.join(";\n"))
}

const OPS: &[&str] = &[
    "create_table",
    "drop_table",
    "rename_table",
    "add_column",
    "modify_column",
    "rename_column",
    "drop_column",
    "add_index",
    "drop_index",
    "add_primary_key",
    "drop_primary_key",
    "add_fk",
    "drop_fk",
    "table_options",
    "raw",
    "rebuild_table",
];

fn name(n: Option<&Value>) -> Result<String> {
    if !name_or_empty_ok(n) {
        let s = match n {
            None | Some(Value::Null) => String::new(),
            v => js::string(v),
        };
        return fail("name", json!({ "name": s }));
    }
    Ok(quote(n))
}

/// Istruzioni delle operazioni del designer
pub fn statements(schema: &str, ops: Option<&Value>) -> Result<Vec<String>> {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";\s*$").unwrap());
    let Some(ops) = array(ops).filter(|o| !o.is_empty()) else {
        return fail("no_operations", json!({}));
    };
    if ops.len() > 500 {
        return fail("too_many_operations", json!({}));
    }
    let any = |_: &Value| true;
    let s = quote_id(schema);
    let mut out = vec![];
    for op in ops {
        let kind = op.get("op");
        let k = kind.and_then(Value::as_str).filter(|k| OPS.contains(k));
        let Some(k) = k.filter(|_| js::truthy(Some(op))) else {
            return fail("operation", json!({ "op": jstr(kind) }));
        };
        if k == "raw" {
            match op.get("sql") {
                Some(Value::String(sql)) if !js::trim(sql).is_empty() => {
                    out.push(SEMI.replace(js::trim(sql), "").to_string());
                    continue;
                }
                _ => return fail("raw_sql", json!({})),
            }
        }
        let tbl = format!("{s}.{}", name(op.get("table"))?);
        match k {
            "create_table" => out.extend(create_table_statements(
                schema,
                Some(&named(op.get("definition"), op.get("table"))),
                None,
            )?),
            "drop_table" => out.push(format!("DROP TABLE {tbl}")),
            "rename_table" => out.push(format!(
                "ALTER TABLE {tbl} RENAME TO {}",
                name(op.get("to"))?
            )),
            "add_column" => out.push(format!(
                "ALTER TABLE {tbl} ADD COLUMN {}",
                column_sql(op.get("column"), false)?
            )),
            "rename_column" => out.push(format!(
                "ALTER TABLE {tbl} RENAME COLUMN {} TO {}",
                name(op.get("from"))?,
                name(op.get("to"))?
            )),
            "drop_column" => out.push(format!(
                "ALTER TABLE {tbl} DROP COLUMN {}",
                name(op.get("name"))?
            )),
            "add_index" => {
                let ix = op
                    .get("index")
                    .filter(|i| js::truthy(Some(i)))
                    .cloned()
                    .unwrap_or(json!({}));
                out.push(index_sql(schema, op.get("table"), &ix, &any)?)
            }
            "drop_index" => out.push(format!("DROP INDEX {s}.{}", name(op.get("name"))?)),
            "table_options" => {} // né engine né commenti in SQLite
            "rebuild_table" => {
                let cols = op
                    .get("columns")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                out.push(rebuild_sql(
                    schema,
                    op.get("table"),
                    op.get("definition"),
                    &cols,
                )?)
            }
            // tipo, chiavi: solo con la ricostruzione (diff)
            _ => return fail("rebuild_required", json!({ "op": k })),
        }
    }
    if out.is_empty() {
        return fail("nothing", json!({}));
    }
    Ok(out)
}

pub fn create_table_sql(schema: &str, def: Option<&Value>) -> Result<String> {
    Ok(create_table_statements(schema, def, None)?.join(";\n"))
}

// ---- struttura dai PRAGMA ----

pub struct Parsed {
    pub ty: String,
    pub length: Option<f64>,
    pub scale: Option<f64>,
}

pub fn parse_type(declared: &str) -> Parsed {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*([A-Za-z ]+?)\s*(?:\(\s*([0-9]+)\s*(?:,\s*([0-9]+)\s*)?\))?\s*$").unwrap()
    });
    let m = RE.captures(declared);
    let g = |i: usize| m.as_ref().and_then(|m| m.get(i)).map(|x| x.as_str());
    let base = g(1)
        .filter(|s| !s.is_empty())
        .or(Some(declared).filter(|s| !s.is_empty()))
        .unwrap_or("TEXT");
    let n = |s: Option<&str>| {
        s.filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<f64>().ok())
    };
    Parsed {
        ty: canonical(base),
        length: n(g(2)),
        scale: n(g(3)),
    }
}

pub fn default_of(raw: &Value) -> Value {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)^'((?:[^']|'')*)'$").unwrap());
    static NUM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[-+]?[0-9]+(\.[0-9]+)?$").unwrap());
    if raw.is_null() {
        return json!({ "kind": "none" });
    }
    let text = js::string(Some(raw));
    let v = js::trim(&text);
    if v.eq_ignore_ascii_case("NULL") {
        return json!({ "kind": "null" });
    }
    if v.eq_ignore_ascii_case("CURRENT_TIMESTAMP") {
        return json!({ "kind": "current_timestamp" });
    }
    if let Some(m) = QUOTED.captures(v) {
        return json!({ "kind": "value", "value": m[1].replace("''", "'") });
    }
    if NUM.is_match(v) {
        return json!({ "kind": "value", "value": v });
    }
    json!({ "kind": "expression", "value": v })
}

/// Righe di una lettura come oggetti
pub type Query<'a> =
    dyn FnMut(&str) -> std::result::Result<Vec<Map<String, Value>>, crate::engine::Fail> + 'a;

fn s(row: &Map<String, Value>, k: &str) -> String {
    js::string(row.get(k))
}

/// Il modello del designer: `{ tables }` (tables: solo queste, di default tutte quelle dello schema)
pub fn introspect(
    q: &mut Query,
    schema: &str,
    tables: Option<&[String]>,
) -> std::result::Result<Value, crate::engine::Fail> {
    static AUTOINC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)AUTOINCREMENT(?-u:\b)").unwrap());
    let sch = quote_id(schema);
    let list = q(&format!(
        "SELECT name, sql FROM {sch}.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
    ))?;
    let mut result = Map::new();
    for t in list {
        let tname = s(&t, "name");
        if tables.is_some_and(|l| !l.contains(&tname)) {
            continue;
        }
        let lit = literal(Some(&json!(tname)));
        let cols: Vec<Map<String, Value>> = q(&format!("PRAGMA {sch}.table_xinfo({lit})"))?
            .into_iter()
            .filter(|c| !js::truthy(c.get("hidden")))
            .collect();
        let mut pk_cols: Vec<&Map<String, Value>> =
            cols.iter().filter(|c| js::truthy(c.get("pk"))).collect();
        pk_cols.sort_by(|a, b| {
            let n = |c: &Map<String, Value>| js::number(c.get("pk")).unwrap_or(0.0);
            n(a).partial_cmp(&n(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let pk: Vec<Value> = pk_cols
            .iter()
            .map(|c| c.get("name").cloned().unwrap_or(Value::Null))
            .collect();
        let autoinc = AUTOINC.is_match(&js::string_or_empty(t.get("sql")));
        let mut columns = vec![];
        for c in &cols {
            let declared = js::string_or_empty(c.get("type"));
            let p = parse_type(&declared);
            let kind = kind_of(&p.ty);
            let decl_or_blob = if declared.is_empty() {
                "BLOB".to_string()
            } else {
                declared.clone()
            };
            let mut col = Map::new();
            col.insert("name".into(), c.get("name").cloned().unwrap_or(Value::Null));
            col.insert(
                "type".into(),
                json!(if kind.is_some() {
                    p.ty.clone()
                } else {
                    decl_or_blob.clone()
                }),
            );
            if kind == Some("length")
                && let Some(l) = p.length.filter(|l| *l != 0.0)
            {
                col.insert("length".into(), js::num(l));
            }
            if kind == Some("decimal")
                && let Some(l) = p.length.filter(|l| *l != 0.0)
            {
                col.insert("length".into(), js::num(l));
                col.insert("scale".into(), js::num(p.scale.unwrap_or(0.0)));
            }
            let is_ai = autoinc && pk.len() == 1 && Some(&pk[0]) == c.get("name");
            col.insert(
                "nullable".into(),
                json!(!js::truthy(c.get("notnull")) && !is_ai),
            );
            col.insert(
                "default".into(),
                default_of(c.get("dflt_value").unwrap_or(&Value::Null)),
            );
            if is_ai {
                col.insert("autoIncrement".into(), json!(true));
            }
            if kind.is_none() {
                col.insert("unsupported".into(), json!(decl_or_blob));
            }
            columns.push(Value::Object(col));
        }
        let mut indexes = vec![];
        for ix in q(&format!("PRAGMA {sch}.index_list({lit})"))? {
            if ix.get("origin") == Some(&json!("pk")) {
                continue;
            }
            let ilit = literal(Some(&json!(s(&ix, "name"))));
            let mut info = q(&format!("PRAGMA {sch}.index_info({ilit})"))?;
            info.sort_by(|a, b| {
                let n = |c: &Map<String, Value>| js::number(c.get("seqno")).unwrap_or(0.0);
                n(a).partial_cmp(&n(b)).unwrap_or(std::cmp::Ordering::Equal)
            });
            let cols: Vec<Value> = info
                .iter()
                .map(|x| x.get("name").cloned().unwrap_or(Value::Null))
                .collect();
            let mut i = Map::new();
            i.insert(
                "name".into(),
                ix.get("name").cloned().unwrap_or(Value::Null),
            );
            i.insert("columns".into(), Value::Array(cols));
            i.insert("unique".into(), json!(js::truthy(ix.get("unique"))));
            if ix.get("origin") == Some(&json!("u")) {
                i.insert("constraint".into(), json!(true));
            }
            indexes.push(Value::Object(i));
        }
        let mut fks: Vec<(String, Value)> = vec![];
        for f in q(&format!("PRAGMA {sch}.foreign_key_list({lit})"))? {
            let id = s(&f, "id");
            if !fks.iter().any(|(k, _)| *k == id) {
                fks.push((
                    id.clone(),
                    json!({
                        "name": format!("fk_{tname}_{id}"),
                        "columns": [],
                        "refTable": f.get("table").cloned().unwrap_or(Value::Null),
                        "refColumns": [],
                        "onDelete": f.get("on_delete").cloned().unwrap_or(Value::Null),
                        "onUpdate": f.get("on_update").cloned().unwrap_or(Value::Null),
                    }),
                ));
            }
            let entry = &mut fks.iter_mut().find(|(k, _)| *k == id).unwrap().1;
            entry["columns"]
                .as_array_mut()
                .unwrap()
                .push(f.get("from").cloned().unwrap_or(Value::Null));
            entry["refColumns"]
                .as_array_mut()
                .unwrap()
                .push(f.get("to").cloned().unwrap_or(Value::Null));
        }
        result.insert(
            tname,
            json!({
                "columns": columns,
                "primaryKey": pk,
                "indexes": indexes,
                "foreignKeys": fks.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
            }),
        );
    }
    Ok(json!({ "tables": result }))
}
