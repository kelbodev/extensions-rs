//! Confronto tra due strutture di tabelle e analisi delle operazioni di schema, comuni a tutti i
//! motori (`schemadiff.js`). Le istruzioni SQL le scrive il motore; qui solo il modello:
//! operazioni, avvisi, nome della migration.

use crate::jsval::{JsMap, js_cmp, put, sorted_keys, strict_eq, string, stringify};
use kelbo_ext::js;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Opzioni di `schemaDiff(options)` (`fkAction` predefinito: '' e NO ACTION = RESTRICT)
#[derive(Clone, Debug)]
pub struct Options {
    pub type_kinds: Map<String, Value>,
    pub positions: bool,
    pub type_aliases: Map<String, Value>,
    /// Forma canonica di un'azione ON DELETE/UPDATE (`fkAction`)
    pub fk_action: fn(Option<&Value>) -> String,
}

/// `fkAction` predefinito: '' e NO ACTION = RESTRICT (equivalenti in InnoDB)
pub fn restrict_fk_action(a: Option<&Value>) -> String {
    let v = js::string_or_empty(a).to_uppercase();
    if v.is_empty() || v == "NO ACTION" {
        "RESTRICT".into()
    } else {
        v
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            type_kinds: Map::new(),
            positions: true,
            type_aliases: Map::new(),
            fk_action: restrict_fk_action,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SchemaDiff {
    o: Options,
}

fn get<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(|v| v.get(k))
}

/// `v || fallback` per valori JSON
fn or<'a>(v: Option<&'a Value>, fallback: &'a Value) -> &'a Value {
    if js::truthy(v) { v.unwrap() } else { fallback }
}

/// `.length` di un valore (array o stringa)
fn length(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.len(),
        Value::String(s) => js::length(s),
        _ => 0,
    }
}

/// `slug(s)`: minuscole, a-z0-9 e "_", al massimo 40 caratteri
pub fn slug(v: Option<&Value>) -> String {
    static NON: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").unwrap());
    let s = match v {
        None | Some(Value::Null) => String::new(),
        other => js::string(other),
    };
    let lower = s.to_lowercase();
    let out = NON.replace_all(&lower, "_");
    out.trim_matches('_').chars().take(40).collect()
}

fn array_values(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

impl SchemaDiff {
    pub fn new(o: Options) -> SchemaDiff {
        SchemaDiff { o }
    }

    fn canonical_type(&self, t: Option<&Value>) -> String {
        let u = js::string_or_empty(t).to_uppercase();
        match self.o.type_aliases.get(&u) {
            Some(a) if js::truthy(Some(a)) => js::string(Some(a)),
            _ => u,
        }
    }

    /// Operazioni che possono perdere dati: `{ index, key, params }` per ogni avviso
    pub fn destructive(&self, ops: &[Value], before: Option<&Value>) -> Vec<Value> {
        static RAW: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)(?-u:\b)DROP(?-u:\b)|(?-u:\b)MODIFY(?-u:\b)|(?-u:\b)CHANGE(?-u:\b)|(?-u:\b)TRUNCATE(?-u:\b)").unwrap()
        });
        let mut warnings = vec![];
        let mut renamed: HashMap<String, Value> = HashMap::new();
        for (index, op) in ops.iter().enumerate() {
            let mut w = |key: &str, extra: Vec<(&str, Option<Value>)>| {
                let mut params = Map::new();
                put(&mut params, "table", op.get("table").cloned());
                for (k, v) in extra {
                    put(&mut params, k, v);
                }
                warnings.push(json!({ "index": index, "key": key, "params": params }));
            };
            let table = op.get("table");
            match op.get("op").and_then(Value::as_str) {
                Some("drop_table") => w("drop_table", vec![]),
                Some("drop_column") => w("drop_column", vec![("column", op.get("name").cloned())]),
                Some("modify_column") => {
                    let name = op.get("name");
                    let key = format!("{}.{}", string(table), string(name));
                    let from = renamed
                        .get(&key)
                        .filter(|v| js::truthy(Some(v)))
                        .cloned()
                        .or_else(|| name.cloned());
                    let columns = get(get(get(before, "tables"), &string(table)), "columns")
                        .and_then(Value::as_array);
                    let old = columns
                        .and_then(|l| l.iter().find(|c| strict_eq(c.get("name"), from.as_ref())));
                    let next = op.get("column");
                    if old.is_none_or(|old| self.narrows(old, next)) {
                        w("modify_column", vec![("column", name.cloned())]);
                    }
                    let new_name = get(next, "name");
                    if js::truthy(new_name) && !strict_eq(new_name, name) {
                        renamed.insert(
                            format!("{}.{}", string(table), string(new_name)),
                            from.unwrap_or(Value::Null),
                        );
                    }
                }
                Some("drop_primary_key") => w("drop_primary_key", vec![]),
                Some("raw") if RAW.is_match(&string(op.get("sql"))) => w("raw", vec![]),
                _ => {}
            }
        }
        warnings
    }

    /// Una modifica di colonna che può troncare o rifiutare dati esistenti
    pub fn narrows(&self, old: &Value, next: Option<&Value>) -> bool {
        if !js::truthy(next) {
            return true;
        }
        let next = next.unwrap();
        if self.canonical_type(old.get("type")) != self.canonical_type(next.get("type")) {
            return true;
        }
        // (v === '' || v == null ? null : Number(v)): None = null, NaN = Some(NaN)
        let num = |v: Option<&Value>| match v {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            other => Some(js::number(other).unwrap_or(f64::NAN)),
        };
        if let (Some(a), Some(b)) = (num(next.get("length")), num(old.get("length")))
            && a < b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (num(next.get("scale")), num(old.get("scale")))
            && a < b
        {
            return true;
        }
        if js::truthy(old.get("nullable")) && !js::truthy(next.get("nullable")) {
            return true;
        }
        if js::truthy(old.get("unsigned")) != js::truthy(next.get("unsigned")) {
            return true;
        }
        if let Some(values) = old.get("values").and_then(Value::as_array) {
            let next_values = next.get("values");
            let includes = |v: &Value| match next_values {
                Some(Value::Array(l)) => l.iter().any(|x| strict_eq(Some(x), Some(v))),
                Some(Value::String(s)) if !s.is_empty() => s.contains(&js::string(Some(v))),
                _ => false,
            };
            if values.iter().any(|v| !includes(v)) {
                return true;
            }
        }
        false
    }

    /// `{ table, operation }` per NNN_<table>_<operation>.sql
    pub fn propose_name(&self, ops: &[Value]) -> Value {
        let mut tables: Vec<&Value> = vec![];
        for o in ops {
            if let Some(t) = o.get("table").filter(|t| js::truthy(Some(t)))
                && !tables.iter().any(|x| strict_eq(Some(x), Some(t)))
            {
                tables.push(t);
            }
        }
        let schema = json!("schema");
        let table = tables.first().copied().unwrap_or(&schema);
        if ops.len() == 1 {
            let o = &ops[0];
            let s = |k: &str| slug(o.get(k));
            let col_name = get(o.get("column"), "name");
            let op = match o.get("op").and_then(Value::as_str) {
                Some("create_table") => "create".into(),
                Some("drop_table") => "drop".into(),
                Some("rename_table") => "rename".into(),
                Some("add_column") => format!("add_{}", slug(col_name)),
                Some("drop_column") => format!("drop_{}", s("name")),
                Some("modify_column") => {
                    if js::truthy(col_name) && !strict_eq(col_name, o.get("name")) {
                        format!("rename_{}", s("name"))
                    } else {
                        format!("modify_{}", s("name"))
                    }
                }
                Some("rename_column") => format!("rename_{}", s("from")),
                Some("add_index") => {
                    let index = o.get("index");
                    if js::truthy(get(index, "name")) {
                        format!("add_index_{}", slug(get(index, "name")))
                    } else {
                        let cols = or(get(index, "columns"), &json!([])).clone();
                        let joined = match &cols {
                            Value::Array(l) => l
                                .iter()
                                .map(|x| match x {
                                    Value::Null => String::new(),
                                    x => js::string(Some(x)),
                                })
                                .collect::<Vec<_>>()
                                .join("_"),
                            other => js::string(Some(other)),
                        };
                        format!("add_index_{}", slug(Some(&Value::String(joined))))
                    }
                }
                Some("drop_index") => format!("drop_index_{}", s("name")),
                Some("add_primary_key") => "add_primary_key".into(),
                Some("drop_primary_key") => "drop_primary_key".into(),
                Some("add_fk") => {
                    let fk_name = get(o.get("fk"), "name");
                    if js::truthy(fk_name) {
                        format!("add_fk_{}", slug(fk_name))
                    } else {
                        "add_fk".into()
                    }
                }
                Some("drop_fk") => format!("drop_fk_{}", s("name")),
                Some("table_options") => "options".into(),
                Some("raw") => js::string(Some(or(o.get("operation"), &json!("alter")))),
                _ => "alter".into(),
            };
            let op = if op.is_empty() {
                "alter".to_string()
            } else {
                op
            };
            let t = slug(Some(table));
            let operation = slug(Some(&Value::String(op)));
            return json!({
                "table": if t.is_empty() { "schema".into() } else { t },
                "operation": if operation.is_empty() { "alter".into() } else { operation },
            });
        }
        if tables.len() > 1 {
            return json!({ "table": "schema", "operation": "alter" });
        }
        let operation = if ops
            .iter()
            .all(|o| o.get("op") == Some(&json!("create_table")))
        {
            "create"
        } else {
            "alter"
        };
        json!({ "table": slug(Some(table)), "operation": operation })
    }

    /// Forma canonica di una colonna, per confrontare solo modifiche vere
    pub fn normalize_column(&self, c: &Value) -> Map<String, Value> {
        let ty = self.canonical_type(c.get("type"));
        let kind = self
            .o
            .type_kinds
            .get(&ty)
            .and_then(Value::as_str)
            .map(str::to_string);
        let num = |v: Option<&Value>| -> Option<f64> {
            match v {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => None,
                other => js::number(other).filter(|n| !n.is_nan()),
            }
        };
        let mut out = Map::new();
        put(&mut out, "name", c.get("name").cloned());
        out.insert("type".into(), json!(ty));
        match kind.as_deref() {
            Some("length") => put(&mut out, "length", num(c.get("length")).map(js::num)),
            Some("decimal") => {
                out.insert(
                    "length".into(),
                    js::num(num(c.get("length")).unwrap_or(10.0)),
                );
                out.insert("scale".into(), js::num(num(c.get("scale")).unwrap_or(0.0)));
            }
            Some("temporal") => {
                if let Some(n) = num(c.get("length")).filter(|n| *n != 0.0) {
                    out.insert("length".into(), js::num(n));
                }
            }
            Some("values") => {
                let list = array_values(c.get("values"))
                    .iter()
                    .map(|v| json!(string(Some(v))))
                    .collect();
                out.insert("values".into(), Value::Array(list));
            }
            _ => {}
        }
        if js::truthy(c.get("unsigned"))
            && matches!(kind.as_deref(), Some("int" | "decimal" | "float"))
        {
            out.insert("unsigned".into(), json!(true));
        }
        let nullable = js::truthy(c.get("nullable"));
        out.insert("nullable".into(), json!(nullable));
        let none = json!({ "kind": "none" });
        let d = or(c.get("default"), &none);
        let dk = d.get("kind");
        let default = match dk.and_then(Value::as_str) {
            Some(k @ ("value" | "expression")) => {
                let v = d.get("value").filter(|v| !v.is_null());
                json!({ "kind": k, "value": v.map_or(String::new(), |v| js::string(Some(v))) })
            }
            Some("null") => {
                if nullable {
                    json!({ "kind": "none" })
                } else {
                    json!({ "kind": "null" })
                }
            }
            _ => json!({ "kind": or(dk, &json!("none")) }),
        };
        out.insert("default".into(), default);
        if js::truthy(c.get("autoIncrement")) {
            out.insert("autoIncrement".into(), json!(true));
        }
        if js::truthy(c.get("onUpdateCurrentTimestamp")) {
            out.insert("onUpdateCurrentTimestamp".into(), json!(true));
        }
        if js::truthy(c.get("comment")) {
            out.insert("comment".into(), json!(js::string(c.get("comment"))));
        }
        if js::truthy(c.get("unsupported")) {
            out.insert("unsupported".into(), c["unsupported"].clone());
        }
        out
    }

    fn column_key(&self, c: Option<&Value>) -> String {
        let mut n = self.normalize_column(c.unwrap_or(&Value::Null));
        n.shift_remove("name");
        stringify(Some(&Value::Object(n)))
    }

    fn normalize_index(i: &Value) -> Value {
        let mut out = Map::new();
        put(&mut out, "name", i.get("name").cloned());
        out.insert(
            "columns".into(),
            Value::Array(array_values(i.get("columns"))),
        );
        out.insert("unique".into(), json!(js::truthy(i.get("unique"))));
        Value::Object(out)
    }

    fn normalize_fk(&self, f: &Value) -> Value {
        let mut out = Map::new();
        put(&mut out, "name", f.get("name").cloned());
        out.insert(
            "columns".into(),
            Value::Array(array_values(f.get("columns"))),
        );
        if js::truthy(f.get("refDatabase")) {
            out.insert("refDatabase".into(), f["refDatabase"].clone());
        }
        put(&mut out, "refTable", f.get("refTable").cloned());
        out.insert(
            "refColumns".into(),
            Value::Array(array_values(f.get("refColumns"))),
        );
        out.insert(
            "onDelete".into(),
            json!((self.o.fk_action)(f.get("onDelete"))),
        );
        out.insert(
            "onUpdate".into(),
            json!((self.o.fk_action)(f.get("onUpdate"))),
        );
        Value::Object(out)
    }

    /// Operazioni che portano `from` a `to`: `{ ops, ambiguous }`
    pub fn diff(&self, from: Option<&Value>, to: Option<&Value>, renames: Option<&Value>) -> Value {
        let empty = Map::new();
        let a = get(from, "tables")
            .filter(|v| js::truthy(Some(v)))
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let b = get(to, "tables")
            .filter(|v| js::truthy(Some(v)))
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let present = |m: &Map<String, Value>, t: &str| js::truthy(m.get(t));
        let mut phase: Vec<Vec<Value>> = vec![vec![]; 13];
        const DROP_FK: usize = 0;
        const DROP_INDEX: usize = 1;
        const DROP_PK: usize = 2;
        const RENAMES: usize = 3;
        const DROPS: usize = 4;
        const ADDS: usize = 5;
        const MODIFIES: usize = 6;
        const DROP_TABLE: usize = 7;
        const CREATE: usize = 8;
        const ADD_PK: usize = 9;
        const ADD_INDEX: usize = 10;
        const OPTIONS: usize = 11;
        const ADD_FK: usize = 12;
        let mut ambiguous = vec![];

        for t in sorted_keys(a) {
            if !present(b, &t) {
                phase[DROP_TABLE].push(json!({ "op": "drop_table", "table": t }));
            }
        }
        let new_tables: Vec<String> = b.keys().filter(|t| !present(a, t)).cloned().collect();
        for t in Self::order_by_foreign_keys(new_tables, b) {
            let mut definition = b[&t].as_object().cloned().unwrap_or_default();
            let fks = definition.shift_remove("foreignKeys");
            phase[CREATE]
                .push(json!({ "op": "create_table", "table": t, "definition": definition }));
            for fk in array_values(fks.as_ref()) {
                phase[ADD_FK].push(json!({ "op": "add_fk", "table": t, "fk": fk }));
            }
        }

        let renames_map = renames.and_then(Value::as_object);
        for t in sorted_keys(b).into_iter().filter(|t| present(a, t)) {
            let (x, y) = (&a[&t], &b[&t]);
            let x_cols = JsMap::from_list(x.get("columns"), "name");
            let y_cols = JsMap::from_list(y.get("columns"), "name");
            let mut dropped: Vec<Option<Value>> = x_cols
                .keys()
                .into_iter()
                .filter(|n| !y_cols.has(n.as_ref()))
                .collect();
            let mut added: Vec<Option<Value>> = y_cols
                .keys()
                .into_iter()
                .filter(|n| !x_cols.has(n.as_ref()))
                .collect();

            let mut renamed_from = JsMap::default();
            for n in added.clone() {
                let old = renames_map.and_then(|r| r.get(&format!("{t}.{}", string(n.as_ref()))));
                if js::truthy(old) && dropped.iter().any(|d| strict_eq(d.as_ref(), old)) {
                    let col = y_cols.get(n.as_ref()).cloned();
                    let mut op = Map::new();
                    op.insert("op".into(), json!("modify_column"));
                    op.insert("table".into(), json!(t));
                    put(&mut op, "name", old.cloned());
                    put(&mut op, "column", col);
                    phase[RENAMES].push(Value::Object(op));
                    renamed_from.set(n.clone(), old.cloned().unwrap());
                    dropped.retain(|d| !strict_eq(d.as_ref(), old));
                    added.retain(|m| !strict_eq(m.as_ref(), n.as_ref()));
                }
            }
            for n in &added {
                let key = self.column_key(y_cols.get(n.as_ref()));
                let candidates: Vec<Value> = dropped
                    .iter()
                    .filter(|d| self.column_key(x_cols.get(d.as_ref())) == key)
                    .map(|d| d.clone().unwrap_or(Value::Null))
                    .collect();
                if !candidates.is_empty() {
                    let mut amb = Map::new();
                    amb.insert("table".into(), json!(t));
                    put(&mut amb, "column", n.clone());
                    amb.insert("candidates".into(), Value::Array(candidates));
                    ambiguous.push(Value::Object(amb));
                }
            }

            let y_names: Vec<Option<Value>> = array_values(y.get("columns"))
                .iter()
                .map(|c| c.get("name").cloned())
                .collect();
            let after = |n: Option<&Value>| -> Option<Value> {
                let i = y_names.iter().position(|x| strict_eq(x.as_ref(), n));
                match i {
                    None | Some(0) => Some(json!("")),
                    Some(i) => y_names[i - 1].clone(),
                }
            };
            for n in &dropped {
                let mut op = Map::new();
                op.insert("op".into(), json!("drop_column"));
                op.insert("table".into(), json!(t));
                put(&mut op, "name", n.clone());
                phase[DROPS].push(Value::Object(op));
            }
            for n in &added {
                let mut op = Map::new();
                op.insert("op".into(), json!("add_column"));
                op.insert("table".into(), json!(t));
                put(&mut op, "column", y_cols.get(n.as_ref()).cloned());
                put(&mut op, "after", after(n.as_ref()));
                phase[ADDS].push(Value::Object(op));
            }
            let kept: Vec<Option<Value>> = y_names
                .iter()
                .filter(|n| x_cols.has(n.as_ref()) || renamed_from.has(n.as_ref()))
                .cloned()
                .collect();
            let old_name = |n: Option<&Value>| renamed_from.get(n).cloned().or_else(|| n.cloned());
            let x_order: Vec<Option<Value>> = array_values(x.get("columns"))
                .iter()
                .map(|c| c.get("name").cloned())
                .collect();
            let kept_old: Vec<Option<Value>> = kept.iter().map(|n| old_name(n.as_ref())).collect();
            let x_kept: Vec<Option<Value>> = x_order
                .into_iter()
                .filter(|n| kept_old.iter().any(|k| strict_eq(k.as_ref(), n.as_ref())))
                .collect();
            let seq: Vec<i64> = kept
                .iter()
                .map(|n| {
                    let o = old_name(n.as_ref());
                    x_kept
                        .iter()
                        .position(|x| strict_eq(x.as_ref(), o.as_ref()))
                        .map_or(-1, |p| p as i64)
                })
                .collect();
            let stay = longest_increasing(&seq);
            for (i, n) in kept.iter().enumerate() {
                let moved = self.o.positions && !stay.contains(&i);
                let changed = x_cols.has(n.as_ref())
                    && self.column_key(x_cols.get(n.as_ref()))
                        != self.column_key(y_cols.get(n.as_ref()));
                if moved || changed {
                    let mut op = Map::new();
                    op.insert("op".into(), json!("modify_column"));
                    op.insert("table".into(), json!(t));
                    put(&mut op, "name", n.clone());
                    put(&mut op, "column", y_cols.get(n.as_ref()).cloned());
                    if moved {
                        put(&mut op, "after", after(n.as_ref()));
                    }
                    phase[MODIFIES].push(Value::Object(op));
                }
            }

            let empty_list = json!([]);
            let (xp, yp) = (
                or(x.get("primaryKey"), &empty_list),
                or(y.get("primaryKey"), &empty_list),
            );
            if stringify(Some(xp)) != stringify(Some(yp)) {
                if length(xp) > 0 {
                    phase[DROP_PK].push(json!({ "op": "drop_primary_key", "table": t }));
                }
                if length(yp) > 0 {
                    let mut op = Map::new();
                    op.insert("op".into(), json!("add_primary_key"));
                    op.insert("table".into(), json!(t));
                    put(&mut op, "columns", y.get("primaryKey").cloned());
                    phase[ADD_PK].push(Value::Object(op));
                }
            }
            let (xi, yi) = (
                JsMap::from_list(x.get("indexes"), "name"),
                JsMap::from_list(y.get("indexes"), "name"),
            );
            let same_ix = |p: &Value, q: Option<&Value>| {
                q.is_some_and(|q| {
                    stringify(Some(&Self::normalize_index(p)))
                        == stringify(Some(&Self::normalize_index(q)))
                })
            };
            for (n, ix) in &xi.entries {
                if !same_ix(ix, yi.get(n.as_ref())) {
                    let mut op = Map::new();
                    op.insert("op".into(), json!("drop_index"));
                    op.insert("table".into(), json!(t));
                    put(&mut op, "name", n.clone());
                    phase[DROP_INDEX].push(Value::Object(op));
                }
            }
            for (n, ix) in &yi.entries {
                if !same_ix(ix, xi.get(n.as_ref())) {
                    phase[ADD_INDEX].push(json!({ "op": "add_index", "table": t, "index": ix }));
                }
            }
            let (xf, yf) = (
                JsMap::from_list(x.get("foreignKeys"), "name"),
                JsMap::from_list(y.get("foreignKeys"), "name"),
            );
            let same_fk = |p: &Value, q: Option<&Value>| {
                q.is_some_and(|q| {
                    stringify(Some(&self.normalize_fk(p))) == stringify(Some(&self.normalize_fk(q)))
                })
            };
            for (n, fk) in &xf.entries {
                if !same_fk(fk, yf.get(n.as_ref())) {
                    let mut op = Map::new();
                    op.insert("op".into(), json!("drop_fk"));
                    op.insert("table".into(), json!(t));
                    put(&mut op, "name", n.clone());
                    phase[DROP_FK].push(Value::Object(op));
                }
            }
            for (n, fk) in &yf.entries {
                if !same_fk(fk, xf.get(n.as_ref())) {
                    phase[ADD_FK].push(json!({ "op": "add_fk", "table": t, "fk": fk }));
                }
            }
            let truthy_or = |v: Option<&Value>, d: Value| {
                if js::truthy(v) {
                    v.cloned().unwrap()
                } else {
                    d
                }
            };
            if !strict_eq(
                Some(&truthy_or(x.get("engine"), Value::Null)),
                Some(&truthy_or(y.get("engine"), Value::Null)),
            ) || !strict_eq(
                Some(&truthy_or(x.get("comment"), json!(""))),
                Some(&truthy_or(y.get("comment"), json!(""))),
            ) {
                let mut op = Map::new();
                op.insert("op".into(), json!("table_options"));
                op.insert("table".into(), json!(t));
                if js::truthy(y.get("engine")) {
                    op.insert("engine".into(), y["engine"].clone());
                }
                if js::truthy(y.get("comment")) {
                    op.insert("comment".into(), y["comment"].clone());
                }
                phase[OPTIONS].push(Value::Object(op));
            }
        }

        let order = [
            DROP_FK, DROP_INDEX, DROP_PK, RENAMES, DROPS, ADDS, MODIFIES, DROP_TABLE, CREATE,
            ADD_PK, ADD_INDEX, OPTIONS, ADD_FK,
        ];
        let mut ops = vec![];
        for k in order {
            for (i, op) in phase[k].iter().enumerate() {
                let mut op = op.clone();
                if i == 0 {
                    op["newStatement"] = json!(true);
                }
                ops.push(op);
            }
        }
        json!({ "ops": ops, "ambiguous": ambiguous })
    }

    /// Tabelle nuove in ordine: prima quelle riferite dalle chiavi esterne delle altre
    pub fn order_by_foreign_keys(
        mut names: Vec<String>,
        tables: &Map<String, Value>,
    ) -> Vec<String> {
        names.sort_by(|a, b| js_cmp(a, b));
        let set: HashSet<String> = names.iter().cloned().collect();
        let mut done: HashSet<String> = HashSet::new();
        let mut out = vec![];
        fn visit(
            n: &str,
            stack: &mut HashSet<String>,
            set: &HashSet<String>,
            done: &mut HashSet<String>,
            out: &mut Vec<String>,
            tables: &Map<String, Value>,
        ) {
            if done.contains(n) || stack.contains(n) {
                return;
            }
            stack.insert(n.to_string());
            for fk in array_values(tables.get(n).and_then(|t| t.get("foreignKeys"))) {
                if let Some(r) = fk.get("refTable").and_then(Value::as_str)
                    && set.contains(r)
                    && r != n
                {
                    visit(r, stack, set, done, out, tables);
                }
            }
            done.insert(n.to_string());
            out.push(n.to_string());
        }
        for n in &names {
            // forEach(n => visit(n)): una pila nuova per ogni radice
            visit(n, &mut HashSet::new(), &set, &mut done, &mut out, tables);
        }
        out
    }
}

/// Indici della sottosequenza strettamente crescente più lunga
pub fn longest_increasing(seq: &[i64]) -> HashSet<usize> {
    let mut len = vec![1usize; seq.len()];
    let mut prev = vec![-1i64; seq.len()];
    let mut best: i64 = -1;
    for i in 0..seq.len() {
        for j in 0..i {
            if seq[j] < seq[i] && len[j] + 1 > len[i] {
                len[i] = len[j] + 1;
                prev[i] = j as i64;
            }
        }
        if best == -1 || len[i] > len[best as usize] {
            best = i as i64;
        }
    }
    let mut out = HashSet::new();
    let mut i = best;
    while i != -1 {
        out.insert(i as usize);
        i = prev[i as usize];
    }
    out
}
