//! SQL Server: DDL dal modello del designer (`ddl.js`). Identificatori tra [ ], stringhe N'…'.
//! I default sono vincoli con nome (DF_<tabella>_<colonna>) per poterli cambiare; quelli creati
//! altrove si trovano e si tolgono con una ricerca in sys.default_constraints. I commenti sono
//! la proprietà estesa MS_Description. Le colonne non si spostano (niente AFTER/FIRST). Ogni
//! operazione è un'istruzione a sé: in SQL Server ALTER TABLE ne fa una per volta.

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

/// `quoteId(name)`: `]` raddoppiate
pub fn quote_id(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

fn quote(v: Option<&Value>) -> String {
    quote_id(&jstr(v))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn text_literal(s: &str) -> String {
    format!("N'{}'", s.replace('\0', "").replace('\'', "''"))
}

/// `str(v)`: N'…' senza togliere i NUL
fn str_lit(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

/// `literal(v)` di un valore JSON (`{ $buffer }` sono byte)
pub fn literal(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "NULL".into(),
        Some(Value::Bool(b)) => if *b { "1" } else { "0" }.into(),
        Some(Value::Number(_)) => js::string(v),
        Some(o @ Value::Object(_)) => {
            if let Raw::Bytes(b) = kelbo_ext_db_client::jsengine::raw(o.clone()) {
                format!("0x{}", hex(&b))
            } else {
                format!("N'{}'", js_stringify(o).replace('\'', "''"))
            }
        }
        Some(a @ Value::Array(_)) => format!("N'{}'", js_stringify(a).replace('\'', "''")),
        Some(Value::String(s)) => text_literal(s),
    }
}

/// `literal(v)` di una cella grezza
pub fn literal_raw(v: &Raw) -> String {
    match v {
        Raw::Bytes(b) => format!("0x{}", hex(b)),
        Raw::Value(v) => literal(Some(v)),
    }
}

/// `NAME_RE.test(v)`: da 1 a 128 unità UTF-16, senza NUL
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

/// tipo → quali parametri accetta
pub const TYPES: &[(&str, &str)] = &[
    ("TINYINT", "int"),
    ("SMALLINT", "int"),
    ("INT", "int"),
    ("BIGINT", "int"),
    ("DECIMAL", "decimal"),
    ("NUMERIC", "decimal"),
    ("FLOAT", "float"),
    ("REAL", "float"),
    ("MONEY", "plain"),
    ("CHAR", "length"),
    ("VARCHAR", "length"),
    ("NCHAR", "length"),
    ("NVARCHAR", "length"),
    ("BINARY", "length"),
    ("VARBINARY", "length"),
    ("BIT", "plain"),
    ("DATE", "plain"),
    ("TIME", "temporal"),
    ("DATETIME2", "temporal"),
    ("DATETIMEOFFSET", "temporal"),
    ("DATETIME", "plain"),
    ("SMALLDATETIME", "plain"),
    ("UNIQUEIDENTIFIER", "plain"),
    ("XML", "plain"),
];
pub const TYPE_ALIASES: &[(&str, &str)] = &[
    ("INTEGER", "INT"),
    ("DEC", "DECIMAL"),
    ("DOUBLE PRECISION", "FLOAT"),
];
const MAX_OK: &[&str] = &["VARCHAR", "NVARCHAR", "VARBINARY"];
pub const FK_ACTIONS: &[&str] = &["NO ACTION", "CASCADE", "SET NULL", "SET DEFAULT"];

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

/// `{ column: name }`: un nome assente (undefined) non compare nei parametri
fn column_param(name: Option<&Value>) -> Value {
    match name {
        Some(n) => json!({ "column": n }),
        None => json!({}),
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

/// Tipo con i suoi parametri: NVARCHAR(80), NVARCHAR(MAX), DECIMAL(10,2), DATETIME2(3)
pub fn type_sql(c: &Value, col: &Value) -> Result<String> {
    let ty = canonical_of(c.get("type"));
    let Some(kind) = kind_of(&ty) else {
        return fail("type", with(col, json!({ "type": jstr(c.get("type")) })));
    };
    let length = c.get("length");
    if kind == "length" {
        if jstr(length).to_uppercase() == "MAX" && MAX_OK.contains(&ty.as_str()) {
            return Ok(format!("{ty}(MAX)"));
        }
        if empty(length) {
            let n = if ty.starts_with("VAR") || ty.starts_with("NVAR") {
                255
            } else {
                1
            };
            return Ok(format!("{ty}({n})"));
        }
        let max = if ty.starts_with('N') { 4000.0 } else { 8000.0 };
        if !int(length, 1.0, max) {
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
        if !int(length, 1.0, 38.0) || !int(Some(&s), 0.0, 38.0) || bigger {
            return fail("precision", col.clone());
        }
        return Ok(format!(
            "{ty}({},{})",
            number_text(length),
            number_text(Some(&s))
        ));
    }
    if kind == "temporal" && !empty(length) {
        if !int(length, 0.0, 7.0) {
            return fail("fraction", col.clone());
        }
        return Ok(format!("{ty}({})", number_text(length)));
    }
    Ok(ty)
}

/// Espressione del default (senza "DEFAULT"), '' se nessuno
pub fn default_expr(c: &Value, col: &Value) -> Result<String> {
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
            Ok("NULL".into())
        }
        Some("current_timestamp") => {
            if kind_of(&ty) != Some("temporal")
                && !["DATETIME", "SMALLDATETIME", "DATE"].contains(&ty.as_str())
            {
                return fail("current_timestamp", col.clone());
            }
            Ok("CURRENT_TIMESTAMP".into())
        }
        Some("value") => {
            let value = match d.get("value") {
                None | Some(Value::Null) => String::new(),
                v => js::string(v),
            };
            Ok(text_literal(&value))
        }
        Some("expression") => {
            let text = jstr(d.get("value"));
            if text.contains(';') {
                return fail("default", col.clone());
            }
            Ok(text)
        }
        _ => fail("default", col.clone()),
    }
}

fn default_name(table: &str, column: &str) -> String {
    slice16(&format!("DF_{table}_{column}"), 128)
}

/// Colonna in CREATE TABLE / ADD: tipo, IDENTITY, NULL, default con nome
pub fn column_sql(c: Option<&Value>, table: Option<&Value>) -> Result<String> {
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
        sql.push_str(" IDENTITY(1,1)");
    }
    sql.push_str(if js::truthy(c.get("nullable")) && !ai {
        " NULL"
    } else {
        " NOT NULL"
    });
    let d = if ai {
        String::new()
    } else {
        default_expr(c, &col)?
    };
    if !d.is_empty() {
        sql.push_str(&format!(
            " CONSTRAINT {} DEFAULT {d}",
            quote_id(&default_name(&jstr(table), &jstr(name)))
        ));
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
            _ => String::new(),
        };
        slice16(&format!("IX_{}_{cols}", jstr(table)), 128)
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
        let mut action = jstr(v).to_uppercase();
        if action == "RESTRICT" {
            action = "NO ACTION".into(); // in SQL Server è NO ACTION
        }
        if !FK_ACTIONS.contains(&action.as_str()) {
            return fail("fk_action", json!({ "action": jstr(v) }));
        }
        sql.push_str(&format!(" {label} {action}"));
    }
    Ok(sql)
}

/// Commento (MS_Description) di una tabella o di una colonna: aggiunto o aggiornato
fn comment_sql(
    schema: &str,
    table: Option<&Value>,
    column: Option<&Value>,
    comment: Option<&Value>,
) -> String {
    let table_s = jstr(table);
    let col = column
        .filter(|c| js::truthy(Some(c)))
        .map(|c| jstr(Some(c)));
    let level = format!(
        "@level0type = N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}{}",
        str_lit(schema),
        str_lit(&table_s),
        col.as_ref().map_or(String::new(), |c| format!(
            ", @level2type = N'COLUMN', @level2name = {}",
            str_lit(c)
        ))
    );
    let minor = col.as_ref().map_or("0".to_string(), |c| {
        format!("COLUMNPROPERTY(major_id, {}, 'ColumnId')", str_lit(c))
    });
    let wh = format!(
        "major_id = OBJECT_ID({}) AND name = N'MS_Description' AND minor_id = {minor}",
        str_lit(&format!("{}.{}", quote_id(schema), quote_id(&table_s)))
    );
    if !js::truthy(comment) {
        return format!(
            "IF EXISTS (SELECT 1 FROM sys.extended_properties WHERE {wh}) EXEC sp_dropextendedproperty @name = N'MS_Description', {level}"
        );
    }
    let value = str_lit(&jstr(comment));
    format!(
        "IF EXISTS (SELECT 1 FROM sys.extended_properties WHERE {wh}) EXEC sp_updateextendedproperty @name = N'MS_Description', @value = {value}, {level} ELSE EXEC sp_addextendedproperty @name = N'MS_Description', @value = {value}, {level}"
    )
}

/// Toglie il vincolo di default di una colonna, qualunque nome abbia
fn drop_default_sql(schema: &str, table: Option<&Value>, column: &str) -> String {
    let table_s = jstr(table);
    let obj = str_lit(&format!("{}.{}", quote_id(schema), quote_id(&table_s)));
    format!(
        "DECLARE @df sysname = (SELECT name FROM sys.default_constraints WHERE parent_object_id = OBJECT_ID({obj}) AND parent_column_id = COLUMNPROPERTY(OBJECT_ID({obj}), {}, 'ColumnId')); IF @df IS NOT NULL EXEC(N'ALTER TABLE {}.{} DROP CONSTRAINT [' + @df + N']')",
        str_lit(column),
        quote_id(schema).replace('\'', "''"),
        quote_id(&table_s).replace('\'', "''")
    )
}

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
    let table = def.get("name");
    let mut lines = vec![];
    for c in cols {
        lines.push(column_sql(Some(c), table)?);
    }
    if array(def.get("primaryKey")).is_some_and(|p| !p.is_empty()) {
        let list = column_list(&has, def.get("primaryKey"), "primary_key", None)?;
        lines.push(format!(
            "CONSTRAINT {} PRIMARY KEY ({list})",
            quote_id(&slice16(&format!("PK_{}", jstr(table)), 128))
        ));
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
        out.push(comment_sql(schema, table, None, def.get("comment")));
    }
    for c in cols {
        if js::truthy(c.get("comment")) {
            out.push(comment_sql(schema, table, c.get("name"), c.get("comment")));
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

// ---- operazioni del designer → istruzioni ----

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

/// `op.x || {}`
fn or_object(v: Option<&Value>) -> Value {
    match v {
        Some(v) if js::truthy(Some(v)) => v.clone(),
        _ => json!({}),
    }
}

fn op_statements(schema: &str, op: &Value) -> Result<Vec<String>> {
    static SEMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";\s*$").expect("regex"));
    let table = op.get("table");
    let tbl = || -> Result<String> { Ok(format!("{}.{}", quote_id(schema), name(table)?)) };
    let any = |_: &Value| true;
    let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
    Ok(match kind {
        "create_table" => {
            let def = named(op.get("definition"), table);
            return create_table_statements(schema, Some(&def));
        }
        "drop_table" => vec![format!("DROP TABLE {}", tbl()?)],
        "rename_table" => {
            name(op.get("to"))?;
            vec![format!(
                "EXEC sp_rename {}, {}",
                str_lit(&format!("{schema}.{}", jstr(table))),
                str_lit(&jstr(op.get("to")))
            )]
        }
        "add_column" => {
            let t = tbl()?;
            let mut out = vec![format!(
                "ALTER TABLE {t} ADD {}",
                column_sql(op.get("column"), table)?
            )];
            let column = op.get("column");
            if let Some(c) = column.filter(|c| js::truthy(c.get("comment"))) {
                out.push(comment_sql(schema, table, c.get("name"), c.get("comment")));
            }
            out
        }
        "modify_column" => {
            let c = or_object(op.get("column"));
            let col_name = if js::truthy(c.get("name")) {
                c.get("name")
            } else {
                op.get("name")
            };
            let col = column_param(col_name);
            if js::truthy(c.get("unsigned")) {
                return fail("unsigned", col);
            }
            if js::truthy(c.get("onUpdateCurrentTimestamp")) {
                return fail("on_update", col);
            }
            let mut out = vec![];
            let mut target = jstr(op.get("name"));
            if js::truthy(c.get("name")) && c.get("name") != op.get("name") {
                name(c.get("name"))?;
                out.push(format!(
                    "EXEC sp_rename {}, {}, N'COLUMN'",
                    str_lit(&format!(
                        "{schema}.{}.{}",
                        jstr(table),
                        jstr(op.get("name"))
                    )),
                    str_lit(&jstr(c.get("name")))
                ));
                target = jstr(c.get("name"));
            }
            let t = tbl()?;
            let null = if js::truthy(c.get("nullable")) {
                "NULL"
            } else {
                "NOT NULL"
            };
            out.push(format!(
                "ALTER TABLE {t} ALTER COLUMN {} {} {null}",
                quote_id(&target),
                type_sql(&c, &col)?
            ));
            if !js::truthy(c.get("autoIncrement")) {
                out.push(drop_default_sql(schema, table, &target));
                let d = default_expr(&c, &col)?;
                if !d.is_empty() {
                    out.push(format!(
                        "ALTER TABLE {t} ADD CONSTRAINT {} DEFAULT {d} FOR {}",
                        quote_id(&default_name(&jstr(table), &target)),
                        quote_id(&target)
                    ));
                }
            }
            if let Some(comment) = c.get("comment") {
                out.push(comment_sql(
                    schema,
                    table,
                    Some(&json!(target)),
                    Some(comment),
                ));
            }
            out
        }
        "rename_column" => {
            name(op.get("to"))?;
            vec![format!(
                "EXEC sp_rename {}, {}, N'COLUMN'",
                str_lit(&format!(
                    "{schema}.{}.{}",
                    jstr(table),
                    jstr(op.get("from"))
                )),
                str_lit(&jstr(op.get("to")))
            )]
        }
        "drop_column" => {
            let first = drop_default_sql(schema, table, &jstr(op.get("name")));
            vec![
                first,
                format!(
                    "ALTER TABLE {} DROP COLUMN {}",
                    tbl()?,
                    name(op.get("name"))?
                ),
            ]
        }
        "add_index" => vec![index_sql(schema, table, &or_object(op.get("index")), &any)?],
        "drop_index" => {
            let n = name(op.get("name"))?;
            vec![format!("DROP INDEX {n} ON {}", tbl()?)]
        }
        "add_primary_key" => {
            let t = tbl()?;
            vec![format!(
                "ALTER TABLE {t} ADD CONSTRAINT {} PRIMARY KEY ({})",
                quote_id(&slice16(&format!("PK_{}", jstr(table)), 128)),
                column_list(&any, op.get("columns"), "primary_key", None)?
            )]
        }
        "drop_primary_key" => {
            let t = tbl()?;
            let pk = if js::truthy(op.get("name")) {
                op.get("name").cloned().unwrap()
            } else {
                json!(format!("PK_{}", jstr(table)))
            };
            vec![format!(
                "ALTER TABLE {t} DROP CONSTRAINT {}",
                name(Some(&pk))?
            )]
        }
        "add_fk" => {
            let t = tbl()?;
            vec![format!(
                "ALTER TABLE {t} ADD {}",
                fk_sql(schema, &or_object(op.get("fk")), &any)?
            )]
        }
        "drop_fk" => {
            let t = tbl()?;
            vec![format!(
                "ALTER TABLE {t} DROP CONSTRAINT {}",
                name(op.get("name"))?
            )]
        }
        "table_options" => vec![comment_sql(schema, table, None, op.get("comment"))],
        "raw" => {
            let sql = js::string(op.get("sql"));
            vec![SEMI.replace(js::trim(&sql), "").to_string()]
        }
        _ => return fail("operation", json!({ "op": jstr(op.get("op")) })),
    })
}

/// Istruzioni SQL dalle operazioni, nell'ordine
pub fn statements(schema: &str, ops: Option<&Value>) -> Result<Vec<String>> {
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
    let mut out = vec![];
    for op in ops {
        out.extend(op_statements(schema, op)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // tests/unit.test.js della versione JavaScript
    #[test]
    fn ddl_identity_default_commenti() {
        let def = json!({
            "name": "ordini", "comment": "Ordini", "primaryKey": ["id"],
            "columns": [
                { "name": "id", "type": "INT", "autoIncrement": true },
                { "name": "nome", "type": "NVARCHAR", "length": 80, "nullable": false, "default": { "kind": "value", "value": "l'x" } },
                { "name": "note", "type": "NVARCHAR", "length": "MAX", "nullable": true },
                { "name": "creato", "type": "DATETIME2", "length": 3, "nullable": false, "default": { "kind": "current_timestamp" } }
            ],
            "indexes": [{ "name": "IX_nome", "columns": ["nome"], "unique": true }]
        });
        let out = create_table_statements("dbo", Some(&def)).unwrap();
        assert_eq!(
            out[0],
            "CREATE TABLE [dbo].[ordini] (\n  [id] INT IDENTITY(1,1) NOT NULL,\n  [nome] NVARCHAR(80) NOT NULL CONSTRAINT [DF_ordini_nome] DEFAULT N'l''x',\n  [note] NVARCHAR(MAX) NULL,\n  [creato] DATETIME2(3) NOT NULL CONSTRAINT [DF_ordini_creato] DEFAULT CURRENT_TIMESTAMP,\n  CONSTRAINT [PK_ordini] PRIMARY KEY ([id])\n)"
        );
        assert_eq!(
            out[1],
            "CREATE UNIQUE INDEX [IX_nome] ON [dbo].[ordini] ([nome])"
        );
        assert!(
            out[2].contains("sp_addextendedproperty @name = N'MS_Description', @value = N'Ordini'")
        );
        let sql = statements(
            "dbo",
            Some(&json!([{ "op": "modify_column", "table": "ordini", "name": "nome", "column": { "name": "cliente", "type": "NVARCHAR", "length": 120, "nullable": true } }])),
        )
        .unwrap();
        assert_eq!(
            sql[0],
            "EXEC sp_rename N'dbo.ordini.nome', N'cliente', N'COLUMN'"
        );
        assert_eq!(
            sql[1],
            "ALTER TABLE [dbo].[ordini] ALTER COLUMN [cliente] NVARCHAR(120) NULL"
        );
        assert!(sql[2].contains("sys.default_constraints"));
        let e = column_sql(
            Some(&json!({ "name": "a", "type": "INT", "unsigned": true })),
            Some(&json!("t")),
        )
        .unwrap_err();
        assert_eq!(e.key, "unsigned");
        assert_eq!(
            column_sql(
                Some(&json!({ "name": "f", "type": "BIT", "nullable": false, "default": { "kind": "value", "value": "1" } })),
                Some(&json!("t"))
            )
            .unwrap(),
            "[f] BIT NOT NULL CONSTRAINT [DF_t_f] DEFAULT N'1'"
        );
    }
}
