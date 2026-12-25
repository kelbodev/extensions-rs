//! PostgreSQL: DDL dal modello del designer (`ddl.js`) e istruzioni dalle sue operazioni
//! (`ops.js`). Nessun SQL arriva dal client: tipi e azioni da elenchi ammessi, identificatori tra
//! virgolette, valori come letterali. Indici e commenti in PostgreSQL sono istruzioni a sé
//! (CREATE INDEX, COMMENT ON). Le clausole che stanno in un ALTER TABLE si uniscono finché la
//! tabella non cambia; le colonne non si spostano (PostgreSQL non ha AFTER/FIRST).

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
fn jstr(v: Option<&Value>) -> String {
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

fn text_literal(s: &str) -> String {
    format!("'{}'", s.replace('\0', "").replace('\'', "''"))
}

/// `literal(v)` di un valore JSON (`{ $buffer }` sono byte): stringhe con '' raddoppiati
/// (standard_conforming_strings è attivo dalla 9.1, i \ non sono escape)
pub fn literal(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "NULL".into(),
        Some(Value::Bool(b)) => if *b { "TRUE" } else { "FALSE" }.into(),
        Some(Value::Number(_)) => js::string(v),
        Some(o @ Value::Object(_)) => {
            if let Raw::Bytes(b) = kelbo_ext_db_client::jsengine::raw(o.clone()) {
                format!("'\\x{}'::bytea", hex(&b))
            } else {
                format!("'{}'", js_stringify(o).replace('\'', "''"))
            }
        }
        Some(a @ Value::Array(_)) => format!("'{}'", js_stringify(a).replace('\'', "''")),
        Some(Value::String(s)) => text_literal(s),
    }
}

/// `literal(v)` di una cella grezza
pub fn literal_raw(v: &Raw) -> String {
    match v {
        Raw::Bytes(b) => format!("'\\x{}'::bytea", hex(b)),
        Raw::Value(v) => literal(Some(v)),
    }
}

/// `NAME_RE.test(v)`: da 1 a 63 unità UTF-16, senza NUL (il valore come `String(v)`)
fn name_ok_str(s: &str) -> bool {
    let n = js::length(s);
    (1..=63).contains(&n) && !s.contains('\0')
}
fn name_ok(v: Option<&Value>) -> bool {
    name_ok_str(&jstr(v))
}
/// `NAME_RE.test(v || '')`
fn name_or_empty_ok(v: Option<&Value>) -> bool {
    name_ok_str(&js::string_or_empty(v))
}

/// tipo → quali parametri accetta
pub const TYPES: &[(&str, &str)] = &[
    ("SMALLINT", "int"),
    ("INTEGER", "int"),
    ("BIGINT", "int"),
    ("NUMERIC", "decimal"),
    ("REAL", "float"),
    ("DOUBLE PRECISION", "float"),
    ("VARCHAR", "length"),
    ("CHAR", "length"),
    ("TEXT", "plain"),
    ("BYTEA", "plain"),
    ("BOOLEAN", "plain"),
    ("DATE", "plain"),
    ("TIME", "temporal"),
    ("TIMESTAMP", "temporal"),
    ("TIMESTAMPTZ", "temporal"),
    ("INTERVAL", "plain"),
    ("UUID", "plain"),
    ("JSON", "plain"),
    ("JSONB", "plain"),
    ("INET", "plain"),
];
/// nomi equivalenti (anche quelli di information_schema)
pub const TYPE_ALIASES: &[(&str, &str)] = &[
    ("INT", "INTEGER"),
    ("INT4", "INTEGER"),
    ("INT2", "SMALLINT"),
    ("INT8", "BIGINT"),
    ("DECIMAL", "NUMERIC"),
    ("FLOAT4", "REAL"),
    ("FLOAT8", "DOUBLE PRECISION"),
    ("FLOAT", "DOUBLE PRECISION"),
    ("BOOL", "BOOLEAN"),
    ("CHARACTER VARYING", "VARCHAR"),
    ("CHARACTER", "CHAR"),
    ("BPCHAR", "CHAR"),
    ("TIMESTAMP WITHOUT TIME ZONE", "TIMESTAMP"),
    ("TIMESTAMP WITH TIME ZONE", "TIMESTAMPTZ"),
    ("TIME WITHOUT TIME ZONE", "TIME"),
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

/// Tipo con i suoi parametri: VARCHAR(80), NUMERIC(10,2), TIMESTAMPTZ(3)
/// `{ column: c.name }` di JavaScript: un nome assente (undefined) non compare nei parametri
fn column_param(name: Option<&Value>) -> Value {
    match name {
        Some(n) => json!({ "column": n }),
        None => json!({}),
    }
}

pub fn type_sql(c: &Value, col: &Value) -> Result<String> {
    let ty = canonical_of(c.get("type"));
    let Some(kind) = kind_of(&ty) else {
        return fail("type", with(col, json!({ "type": jstr(c.get("type")) })));
    };
    let length = c.get("length");
    if kind == "length" && !empty(length) {
        if !int(length, 1.0, 10_485_760.0) {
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
    if kind == "temporal" && !empty(length) {
        if !int(length, 0.0, 6.0) {
            return fail("fraction", col.clone());
        }
        return Ok(format!("{ty}({})", number_text(length)));
    }
    Ok(ty)
}

pub fn default_sql(c: &Value, col: &Value) -> Result<String> {
    let d = c.get("default");
    let kind = d.and_then(|d| d.get("kind"));
    if !js::truthy(d) || !js::truthy(kind) || kind == Some(&json!("none")) {
        return Ok(String::new());
    }
    let d = d.unwrap();
    let ty = canonical_of(c.get("type"));
    match kind.and_then(Value::as_str) {
        Some("null") => {
            if !js::truthy(c.get("nullable")) {
                return fail("default_null", col.clone());
            }
            Ok(" DEFAULT NULL".into())
        }
        Some("current_timestamp") => {
            if kind_of(&ty) != Some("temporal") && ty != "DATE" {
                return fail("current_timestamp", col.clone());
            }
            Ok(" DEFAULT CURRENT_TIMESTAMP".into())
        }
        Some("value") => {
            let value = match d.get("value") {
                None | Some(Value::Null) => String::new(),
                v => js::string(v),
            };
            Ok(format!(" DEFAULT {}", text_literal(&value)))
        }
        // espressione letta dal database (now(), gen_random_uuid()…): rimessa com'è
        Some("expression") => {
            let text = jstr(d.get("value"));
            if text.contains(';') {
                return fail("default", col.clone());
            }
            Ok(format!(" DEFAULT {text}"))
        }
        _ => fail("default", col.clone()),
    }
}

/// Definizione di una colonna (il commento è a parte: COMMENT ON COLUMN)
pub fn column_sql(c: Option<&Value>) -> Result<String> {
    let Some(c) = c.filter(|c| js::truthy(Some(c))) else {
        return fail("column_name", json!({}));
    };
    if !name_or_empty_ok(c.get("name")) {
        return fail("column_name", json!({}));
    }
    let name = c.get("name");
    let col = column_param(name);
    if js::truthy(c.get("unsigned")) {
        return fail("unsigned", col);
    }
    if js::truthy(c.get("onUpdateCurrentTimestamp")) {
        return fail("on_update", col);
    }
    let mut sql = format!("{} {}", quote(name), type_sql(c, &col)?);
    let ai = js::truthy(c.get("autoIncrement"));
    if ai {
        if kind_of(&canonical_of(c.get("type"))) != Some("int") {
            return fail("auto_increment_type", col);
        }
        sql.push_str(" GENERATED BY DEFAULT AS IDENTITY");
    }
    sql.push_str(if js::truthy(c.get("nullable")) && !ai {
        " NULL"
    } else {
        " NOT NULL"
    });
    if !ai {
        sql.push_str(&default_sql(c, &col)?);
    }
    Ok(sql)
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

/// `s.slice(0, n)` in unità UTF-16
fn slice16(s: &str, n: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for ch in s.chars() {
        count += ch.len_utf16();
        if count > n {
            break;
        }
        out.push(ch);
    }
    out
}

/// `Array.prototype.join('_')`: null e undefined come stringa vuota
fn join(v: &[Value], sep: &str) -> String {
    v.iter()
        .map(|x| match x {
            Value::Null => String::new(),
            Value::Array(a) => join(a, ","),
            other => js::string(Some(other)),
        })
        .collect::<Vec<_>>()
        .join(sep)
}

/// CREATE [UNIQUE] INDEX "nome" ON "schema"."tabella" ("a", "b")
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
            Some(Value::Array(a)) => join(a, "_"),
            Some(v) if js::truthy(Some(v)) => String::new(), // `.join` non c'è: TypeError in JS
            _ => String::new(),
        };
        slice16(&format!("{}_{cols}_idx", jstr(table)), 63)
    };
    let unique = if js::truthy(ix.get("unique")) {
        "UNIQUE "
    } else {
        ""
    };
    let cols = column_list(has, ix.get("columns"), "index", ix.get("name"))?;
    Ok(format!(
        "CREATE {unique}INDEX {} ON {}.{} ({cols})",
        quote_id(&name),
        quote_id(schema),
        quote(table)
    ))
}

/// CONSTRAINT "nome" FOREIGN KEY (…) REFERENCES "schema"."t" (…) ON DELETE … ON UPDATE …
fn fk_sql(schema: &str, fk: &Value, has: &dyn Fn(&Value) -> bool) -> Result<String> {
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
    let ref_db = fk.get("refDatabase").filter(|v| js::truthy(Some(v)));
    let refs: Vec<String> = ref_cols.unwrap().iter().map(|n| quote(Some(n))).collect();
    let mut sql = format!(
        "{constraint}FOREIGN KEY ({cols}) REFERENCES {}.{} ({})",
        ref_db.map_or_else(|| quote_id(schema), |d| quote(Some(d))),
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
        sql.push_str(&format!(" {label} {action}"));
    }
    Ok(sql)
}

fn comment_literal(comment: Option<&Value>) -> String {
    if js::truthy(comment) {
        text_literal(&jstr(comment))
    } else {
        "NULL".into()
    }
}

pub fn comment_on_table(schema: &str, table: Option<&Value>, comment: Option<&Value>) -> String {
    format!(
        "COMMENT ON TABLE {}.{} IS {}",
        quote_id(schema),
        quote(table),
        comment_literal(comment)
    )
}

pub fn comment_on_column(
    schema: &str,
    table: Option<&Value>,
    column: Option<&Value>,
    comment: Option<&Value>,
) -> String {
    format!(
        "COMMENT ON COLUMN {}.{}.{} IS {}",
        quote_id(schema),
        quote(table),
        quote(column),
        comment_literal(comment)
    )
}

/// CREATE TABLE con chiave primaria e chiavi esterne, poi gli indici e i commenti
pub fn create_table_statements(schema: &str, def: Option<&Value>) -> Result<Vec<String>> {
    let Some(def) = def.filter(|d| js::truthy(Some(d))) else {
        return fail("table_name", json!({}));
    };
    if !name_or_empty_ok(def.get("name")) {
        return fail("table_name", json!({}));
    }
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
    let mut lines = vec![];
    for c in cols {
        lines.push(column_sql(Some(c))?);
    }
    if let Some(pk) = array(def.get("primaryKey")).filter(|p| !p.is_empty()) {
        let _ = pk;
        let list = column_list(&has, def.get("primaryKey"), "primary_key", None)?;
        lines.push(format!("PRIMARY KEY ({list})"));
    }
    if cols
        .iter()
        .filter(|c| js::truthy(c.get("autoIncrement")))
        .count()
        > 1
    {
        return fail("auto_increment_many", json!({}));
    }
    if let Some(fks) = array(def.get("foreignKeys")) {
        for fk in fks {
            lines.push(fk_sql(schema, fk, &has)?);
        }
    }
    let table = def.get("name");
    let mut out = vec![format!(
        "CREATE TABLE {}.{} (\n  {}\n)",
        quote_id(schema),
        quote(table),
        lines.join(",\n  ")
    )];
    if let Some(ixs) = array(def.get("indexes")) {
        for ix in ixs {
            out.push(index_sql(schema, table, ix, &has)?);
        }
    }
    if js::truthy(def.get("comment")) {
        out.push(comment_on_table(schema, table, def.get("comment")));
    }
    for c in cols {
        if js::truthy(c.get("comment")) {
            out.push(comment_on_column(
                schema,
                table,
                c.get("name"),
                c.get("comment"),
            ));
        }
    }
    Ok(out)
}

pub fn create_table_sql(schema: &str, def: Option<&Value>) -> Result<String> {
    Ok(create_table_statements(schema, def)?.join(";\n"))
}

/// `{ ...def, name }`
fn named(def: Option<&Value>, name: Option<&Value>) -> Value {
    let mut m = def.and_then(Value::as_object).cloned().unwrap_or_default();
    m.insert("name".into(), name.cloned().unwrap_or(Value::Null));
    Value::Object(m)
}

// ---- operazioni del designer (ops.js) ----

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

fn validate(ops: Option<&Value>) -> Result<&Vec<Value>> {
    let Some(ops) = array(ops).filter(|o| !o.is_empty()) else {
        return fail("no_operations", json!({}));
    };
    if ops.len() > 500 {
        return fail("too_many_operations", json!({}));
    }
    for op in ops {
        let kind = op.get("op");
        let known = kind
            .and_then(Value::as_str)
            .is_some_and(|k| OPS.contains(&k));
        if !js::truthy(Some(op)) || !known {
            return fail("operation", json!({ "op": jstr(kind) }));
        }
        if kind == Some(&json!("raw")) {
            match op.get("sql") {
                Some(Value::String(s)) if !js::trim(s).is_empty() => continue,
                _ => return fail("raw_sql", json!({})),
            }
        }
        name(op.get("table"))?;
    }
    Ok(ops)
}

/// `{ before, clauses, after }` di un'operazione
struct Parts {
    before: Vec<String>,
    clauses: Vec<String>,
    after: Vec<String>,
}

fn one(s: String) -> Parts {
    Parts {
        before: vec![s],
        clauses: vec![],
        after: vec![],
    }
}

fn clause(s: String) -> Parts {
    Parts {
        before: vec![],
        clauses: vec![s],
        after: vec![],
    }
}

/// Una modifica di colonna: rinomina (istruzione a sé), poi tipo, NULL e default nello stesso ALTER
fn modify_column(schema: &str, op: &Value) -> Result<Parts> {
    let empty_obj = json!({});
    let c = op
        .get("column")
        .filter(|c| js::truthy(Some(c)))
        .unwrap_or(&empty_obj);
    let col_name = c.get("name").filter(|n| js::truthy(Some(n)));
    let col = column_param(col_name.or(op.get("name")));
    let mut before = vec![];
    let mut target = op.get("name");
    if let Some(n) = col_name
        && Some(n) != op.get("name")
    {
        before.push(format!(
            "ALTER TABLE {}.{} RENAME COLUMN {} TO {}",
            quote_id(schema),
            name(op.get("table"))?,
            name(op.get("name"))?,
            name(Some(n))?
        ));
        target = Some(n);
    }
    if js::truthy(c.get("unsigned")) {
        return fail("unsigned", col);
    }
    if js::truthy(c.get("onUpdateCurrentTimestamp")) {
        return fail("on_update", col);
    }
    let t = type_sql(c, &col)?;
    let q = name(target)?;
    let mut clauses = vec![
        format!("ALTER COLUMN {q} TYPE {t} USING {q}::{t}"),
        format!(
            "ALTER COLUMN {q} {} NOT NULL",
            if js::truthy(c.get("nullable")) {
                "DROP"
            } else {
                "SET"
            }
        ),
    ];
    if !js::truthy(c.get("autoIncrement")) {
        let d = default_sql(c, &col)?;
        clauses.push(if d.is_empty() {
            format!("ALTER COLUMN {q} DROP DEFAULT")
        } else {
            format!("ALTER COLUMN {q} SET{d}")
        });
    }
    let mut after = vec![];
    if let Some(comment) = c.get("comment") {
        after.push(comment_on_column(
            schema,
            op.get("table"),
            target,
            Some(comment),
        ));
    }
    Ok(Parts {
        before,
        clauses,
        after,
    })
}

fn parts(schema: &str, op: &Value) -> Result<Parts> {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";\s*$").unwrap());
    let any = |_: &Value| true;
    let s = quote_id(schema);
    let tbl = || -> Result<String> { Ok(format!("{s}.{}", name(op.get("table"))?)) };
    let k = op.get("op").and_then(Value::as_str).unwrap_or("");
    Ok(match k {
        "add_column" => {
            let column = op.get("column");
            let mut p = clause(format!("ADD COLUMN {}", column_sql(column)?));
            if let Some(c) = column
                && js::truthy(c.get("comment"))
            {
                p.after.push(comment_on_column(
                    schema,
                    op.get("table"),
                    c.get("name"),
                    c.get("comment"),
                ));
            }
            p
        }
        "modify_column" => modify_column(schema, op)?,
        "rename_column" => one(format!(
            "ALTER TABLE {} RENAME COLUMN {} TO {}",
            tbl()?,
            name(op.get("from"))?,
            name(op.get("to"))?
        )),
        "drop_column" => clause(format!("DROP COLUMN {}", name(op.get("name"))?)),
        "add_index" => {
            let ix = op
                .get("index")
                .filter(|i| js::truthy(Some(i)))
                .cloned()
                .unwrap_or(json!({}));
            one(index_sql(schema, op.get("table"), &ix, &any)?)
        }
        "drop_index" => one(format!("DROP INDEX {s}.{}", name(op.get("name"))?)),
        "add_primary_key" => clause(format!(
            "ADD PRIMARY KEY ({})",
            column_list(&any, op.get("columns"), "primary_key", None)?
        )),
        // nome del vincolo letto dal database, altrimenti quello predefinito di PostgreSQL
        "drop_primary_key" => {
            let n = match op.get("name").filter(|n| js::truthy(Some(n))) {
                Some(n) => n.clone(),
                None => json!(format!("{}_pkey", jstr(op.get("table")))),
            };
            clause(format!("DROP CONSTRAINT {}", name(Some(&n))?))
        }
        "add_fk" => {
            let fk = op
                .get("fk")
                .filter(|f| js::truthy(Some(f)))
                .cloned()
                .unwrap_or(json!({}));
            clause(format!("ADD {}", fk_sql(schema, &fk, &any)?))
        }
        "drop_fk" => clause(format!("DROP CONSTRAINT {}", name(op.get("name"))?)),
        "table_options" => one(comment_on_table(schema, op.get("table"), op.get("comment"))),
        "create_table" => Parts {
            before: create_table_statements(
                schema,
                Some(&named(op.get("definition"), op.get("table"))),
            )?,
            clauses: vec![],
            after: vec![],
        },
        "drop_table" => one(format!("DROP TABLE {}", tbl()?)),
        "rename_table" => one(format!(
            "ALTER TABLE {} RENAME TO {}",
            tbl()?,
            name(op.get("to"))?
        )),
        "raw" => {
            let sql = js::string(op.get("sql"));
            one(SEMI.replace(js::trim(&sql), "").to_string())
        }
        _ => return fail("operation", json!({ "op": jstr(op.get("op")) })),
    })
}

/// Istruzioni SQL dalle operazioni, nell'ordine
pub fn statements(schema: &str, ops: Option<&Value>) -> Result<Vec<String>> {
    let ops = validate(ops)?;
    let mut out: Vec<String> = vec![];
    // (tabella, clausole, istruzioni dopo)
    let mut alter: Option<(Value, Vec<String>, Vec<String>)> = None;
    let flush = |alter: &mut Option<(Value, Vec<String>, Vec<String>)>, out: &mut Vec<String>| {
        if let Some((table, clauses, after)) = alter.take() {
            if !clauses.is_empty() {
                out.push(format!(
                    "ALTER TABLE {}.{}\n  {}",
                    quote_id(schema),
                    quote(Some(&table)),
                    clauses.join(",\n  ")
                ));
            }
            out.extend(after);
        }
    };
    for op in ops {
        let p = parts(schema, op)?;
        let table = op.get("table").cloned().unwrap_or(Value::Null);
        let other = alter
            .as_ref()
            .is_some_and(|(t, _, _)| *t != table || js::truthy(op.get("newStatement")));
        if !p.before.is_empty() || p.clauses.is_empty() || other {
            flush(&mut alter, &mut out);
        }
        out.extend(p.before);
        if !p.clauses.is_empty() {
            let a = alter.get_or_insert_with(|| (table, vec![], vec![]));
            a.1.extend(p.clauses);
            a.2.extend(p.after);
        } else {
            out.extend(p.after);
        }
    }
    flush(&mut alter, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // tests/unit.test.js della versione JavaScript
    #[test]
    fn ddl_di_una_tabella() {
        let def = json!({
            "name": "ordini", "comment": "Ordini",
            "columns": [
                { "name": "id", "type": "INTEGER", "autoIncrement": true },
                { "name": "codice", "type": "VARCHAR", "length": 20, "nullable": false, "default": { "kind": "value", "value": "x'y" } },
                { "name": "totale", "type": "NUMERIC", "length": 10, "scale": 2, "nullable": true, "comment": "in euro" },
                { "name": "creato", "type": "TIMESTAMPTZ", "default": { "kind": "current_timestamp" } },
            ],
            "primaryKey": ["id"],
            "indexes": [{ "columns": ["codice"], "unique": true }],
            "foreignKeys": [{ "name": "fk_c", "columns": ["codice"], "refTable": "clienti", "refColumns": ["codice"], "onDelete": "cascade" }],
        });
        assert_eq!(
            create_table_statements("public", Some(&def)).unwrap(),
            vec![
                "CREATE TABLE \"public\".\"ordini\" (\n  \"id\" INTEGER GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \"codice\" VARCHAR(20) NOT NULL DEFAULT 'x''y',\n  \"totale\" NUMERIC(10,2) NULL,\n  \"creato\" TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,\n  PRIMARY KEY (\"id\"),\n  CONSTRAINT \"fk_c\" FOREIGN KEY (\"codice\") REFERENCES \"public\".\"clienti\" (\"codice\") ON DELETE CASCADE\n)",
                "CREATE UNIQUE INDEX \"ordini_codice_idx\" ON \"public\".\"ordini\" (\"codice\")",
                "COMMENT ON TABLE \"public\".\"ordini\" IS 'Ordini'",
                "COMMENT ON COLUMN \"public\".\"ordini\".\"totale\" IS 'in euro'",
            ]
        );
        let err = |d: Value| create_table_statements("public", Some(&d)).unwrap_err().key;
        assert_eq!(
            err(json!({ "name": "t", "columns": [{ "name": "a", "type": "GEOMETRY" }] })),
            "type"
        );
        assert_eq!(
            err(
                json!({ "name": "t", "columns": [{ "name": "a", "type": "TEXT", "unsigned": true }] })
            ),
            "unsigned"
        );
        assert_eq!(
            err(json!({ "name": "x".repeat(64), "columns": [{ "name": "a", "type": "TEXT" }] })),
            "table_name"
        );
    }

    #[test]
    fn ddl_identity_indici_commenti() {
        let def = json!({
            "name": "ordini", "comment": "Ordini",
            "columns": [
                { "name": "id", "type": "INT", "autoIncrement": true },
                { "name": "cliente", "type": "VARCHAR", "length": 80, "nullable": false, "comment": "Nome dell'utente" },
                { "name": "totale", "type": "NUMERIC", "length": 10, "scale": 2, "nullable": false, "default": { "kind": "value", "value": "0" } },
                { "name": "creato", "type": "TIMESTAMPTZ", "nullable": false, "default": { "kind": "current_timestamp" } },
                { "name": "uid", "type": "UUID", "nullable": true, "default": { "kind": "expression", "value": "gen_random_uuid()" } },
            ],
            "primaryKey": ["id"], "indexes": [{ "name": "ix_cliente", "columns": ["cliente"] }],
            "foreignKeys": [{ "name": "fk_c", "columns": ["cliente"], "refTable": "clienti", "refColumns": ["nome"], "onDelete": "CASCADE" }],
        });
        let st = create_table_statements("app", Some(&def)).unwrap();
        assert_eq!(
            st[0],
            "CREATE TABLE \"app\".\"ordini\" (\n  \"id\" INTEGER GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \"cliente\" VARCHAR(80) NOT NULL,\n  \"totale\" NUMERIC(10,2) NOT NULL DEFAULT '0',\n  \"creato\" TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,\n  \"uid\" UUID NULL DEFAULT gen_random_uuid(),\n  PRIMARY KEY (\"id\"),\n  CONSTRAINT \"fk_c\" FOREIGN KEY (\"cliente\") REFERENCES \"app\".\"clienti\" (\"nome\") ON DELETE CASCADE\n)"
        );
        assert_eq!(
            st[1..],
            [
                "CREATE INDEX \"ix_cliente\" ON \"app\".\"ordini\" (\"cliente\")",
                "COMMENT ON TABLE \"app\".\"ordini\" IS 'Ordini'",
                "COMMENT ON COLUMN \"app\".\"ordini\".\"cliente\" IS 'Nome dell''utente'",
            ]
        );
        let err = |c: Value| column_sql(Some(&c)).unwrap_err().key;
        assert_eq!(
            err(json!({ "name": "a", "type": "INT", "unsigned": true })),
            "unsigned"
        );
        assert_eq!(err(json!({ "name": "a", "type": "TINYINT" })), "type");
        assert_eq!(
            err(json!({ "name": "a", "type": "TIMESTAMP", "onUpdateCurrentTimestamp": true })),
            "on_update"
        );
    }

    #[test]
    fn alter_uniti_rinomine_e_indici_a_parte() {
        let ops = json!([
            { "op": "modify_column", "table": "t", "name": "old", "column": { "name": "nuovo", "type": "VARCHAR", "length": 120, "nullable": true } },
            { "op": "add_column", "table": "t", "column": { "name": "note", "type": "TEXT", "nullable": true, "comment": "x" } },
            { "op": "add_index", "table": "t", "index": { "name": "ix", "columns": ["nuovo"], "unique": true } },
            { "op": "drop_fk", "table": "t", "name": "fk_old" },
        ]);
        assert_eq!(
            statements("app", Some(&ops)).unwrap(),
            vec![
                "ALTER TABLE \"app\".\"t\" RENAME COLUMN \"old\" TO \"nuovo\"",
                "ALTER TABLE \"app\".\"t\"\n  ALTER COLUMN \"nuovo\" TYPE VARCHAR(120) USING \"nuovo\"::VARCHAR(120),\n  ALTER COLUMN \"nuovo\" DROP NOT NULL,\n  ALTER COLUMN \"nuovo\" DROP DEFAULT,\n  ADD COLUMN \"note\" TEXT NULL",
                "COMMENT ON COLUMN \"app\".\"t\".\"note\" IS 'x'",
                "CREATE UNIQUE INDEX \"ix\" ON \"app\".\"t\" (\"nuovo\")",
                "ALTER TABLE \"app\".\"t\"\n  DROP CONSTRAINT \"fk_old\"",
            ]
        );
    }

    #[test]
    fn operazioni_del_designer() {
        let ops = json!([
            { "op": "add_column", "table": "t", "column": { "name": "b", "type": "TEXT", "nullable": true, "comment": "nota" } },
            { "op": "modify_column", "table": "t", "name": "a", "column": { "name": "a2", "type": "BIGINT", "nullable": false, "default": { "kind": "value", "value": 0 } } },
            { "op": "drop_primary_key", "table": "t" },
            { "op": "add_index", "table": "t", "index": { "name": "ix", "columns": ["b"] } },
            { "op": "rename_table", "table": "t", "to": "u" },
        ]);
        assert_eq!(
            statements("public", Some(&ops)).unwrap(),
            vec![
                "ALTER TABLE \"public\".\"t\"\n  ADD COLUMN \"b\" TEXT NULL",
                "COMMENT ON COLUMN \"public\".\"t\".\"b\" IS 'nota'",
                "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"a\" TO \"a2\"",
                "ALTER TABLE \"public\".\"t\"\n  ALTER COLUMN \"a2\" TYPE BIGINT USING \"a2\"::BIGINT,\n  ALTER COLUMN \"a2\" SET NOT NULL,\n  ALTER COLUMN \"a2\" SET DEFAULT '0',\n  DROP CONSTRAINT \"t_pkey\"",
                "CREATE INDEX \"ix\" ON \"public\".\"t\" (\"b\")",
                "ALTER TABLE \"public\".\"t\" RENAME TO \"u\"",
            ]
        );
        let err = |o: Value| statements("public", Some(&o)).unwrap_err().key;
        assert_eq!(err(json!([])), "no_operations");
        assert_eq!(err(json!([{ "op": "boh", "table": "t" }])), "operation");
        assert_eq!(err(json!([{ "op": "raw", "sql": " " }])), "raw_sql");
    }
}
