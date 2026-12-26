//! Interfaccia nativa del client database (`ui.json`, `widget.json`): le viste mettono insieme
//! le rotte di sempre (connessioni, cartelle, database, tabelle, righe, query) nella forma dei
//! componenti. Una griglia ha le colonne decise dai dati: `head` è una lista di una sola riga con
//! i nomi, che la tabella della vista legge con la stessa variabile delle righe.

use crate::server::DbClient;
use kelbo_ext::{Error, Extension, Request, Result, Value, js, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Database aperti nell'albero ("conn/db") e ultimo risultato di una query per connessione
static OPEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static RESULTS: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);
const CELL_MAX: usize = 300;
const MAX_TABLES: usize = 500;

fn open_set<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    f(OPEN
        .lock()
        .expect("albero")
        .get_or_insert_with(HashSet::new))
}

fn results<T>(f: impl FnOnce(&mut HashMap<String, Value>) -> T) -> T {
    f(RESULTS
        .lock()
        .expect("risultati")
        .get_or_insert_with(HashMap::new))
}

fn s(v: Option<&Value>) -> String {
    js::string_or_empty(v)
}

fn q<'a>(req: &'a Request, k: &str) -> &'a str {
    req.query.get(k).map(String::as_str).unwrap_or("")
}

fn request(params: &[(&str, &str)], body: Value) -> Request {
    Request {
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        query: HashMap::new(),
        body,
        headers: HashMap::new(),
    }
}

fn error_value(e: &Error) -> Value {
    let code = if e.name.contains('.') {
        e.name.clone()
    } else {
        format!("db-client.{}", e.name)
    };
    json!({ "code": code, "params": e.params })
}

/// Il testo di una cella: NULL a parte, oggetti in JSON, testi lunghi accorciati
fn cell(v: &Value) -> Value {
    let text = match v {
        Value::Null => return json!({ "v": "NULL", "null": true }),
        Value::String(t) => t.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    let one = text.replace(['\n', '\r', '\t'], " ");
    let short = if one.chars().count() > CELL_MAX {
        format!("{}…", one.chars().take(CELL_MAX).collect::<String>())
    } else {
        one
    };
    json!({ "v": short, "null": false })
}

/// Colonne e righe → `head` (una riga con i nomi) e `rows` con le celle
pub(crate) fn grid(columns: &[Value], rows: &[Value]) -> Value {
    let names: Vec<Value> = columns
        .iter()
        .map(|c| json!({ "v": s(c.get("name")), "null": false }))
        .collect();
    let rows: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let cells: Vec<Value> = match r {
                Value::Array(a) => a.iter().map(cell).collect(),
                Value::Object(o) => columns
                    .iter()
                    .map(|c| cell(o.get(&s(c.get("name"))).unwrap_or(&Value::Null)))
                    .collect(),
                other => vec![cell(other)],
            };
            json!({ "i": i, "cells": cells })
        })
        .collect();
    json!({ "head": [{ "cells": names }], "rows": rows, "empty": rows.is_empty(), "cols": columns.len() })
}

fn sub_of(c: &Value) -> String {
    if js::truthy(c.get("file")) {
        return s(c.get("file"));
    }
    let host = s(c.get("host"));
    let port = s(c.get("port"));
    let db = s(c.get("database"));
    let mut out = if port.is_empty() {
        host
    } else {
        format!("{host}:{port}")
    };
    if !db.is_empty() {
        out.push('/');
        out.push_str(&db);
    }
    out
}

impl DbClient {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeConns" => self.native_conns(req),
            "nativeView" => self.native_view(req),
            "nativeData" => self.native_data(req),
            "nativeResult" => {
                Ok(results(|r| r.get(q(req, "conn")).cloned()).unwrap_or(json!({ "none": true })))
            }
            "nativeOptions" => self.native_options(req),
            "nativeDbs" => {
                let mut o = vec![json!({ "value": "", "label": "—" })];
                if let Ok(d) = self.call("databases", &[("id", q(req, "conn"))], Value::Null) {
                    o.extend(
                        d["databases"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|x| json!({ "value": x, "label": x })),
                    );
                }
                Ok(json!({ "options": o }))
            }
            "nativeWidget" => self.native_widget(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn call(&self, h: &str, params: &[(&str, &str)], body: Value) -> Result<Value> {
        self.route(h, &request(params, body))
    }

    fn list(&self) -> Value {
        self.call("listConnections", &[], Value::Null)
            .unwrap_or(json!({ "connections": [], "folders": [] }))
    }

    fn native_conns(&self, req: &Request) -> Result<Value> {
        let l = self.list();
        let active = q(req, "conn");
        let engines: HashMap<String, String> = l["engines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| (s(e.get("id")), s(e.get("title"))))
            .collect();
        let item = |c: &Value| {
            let ty = s(c.get("type"));
            json!({ "id": c["id"], "label": c["label"], "sub": sub_of(c), "engine": engines.get(&ty).cloned().unwrap_or(ty),
                "active": s(c.get("id")) == active, "readOnly": c["readOnly"] == true })
        };
        let conns: Vec<Value> = l["connections"].as_array().cloned().unwrap_or_default();
        let folders: Vec<Value> = l["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                let id = s(f.get("id"));
                let inner: Vec<Value> = conns
                    .iter()
                    .filter(|c| s(c.get("folder")) == id)
                    .map(item)
                    .collect();
                json!({ "id": id, "label": f["label"], "conns": inner, "empty": inner.is_empty() })
            })
            .collect();
        let known: HashSet<String> = folders.iter().map(|f| s(f.get("id"))).collect();
        let loose: Vec<Value> = conns
            .iter()
            .filter(|c| !known.contains(&s(c.get("folder"))))
            .map(item)
            .collect();
        let locked = self
            .0
            .ctx
            .vault_state()
            .map(|v| v != "unlocked")
            .unwrap_or(true);
        Ok(
            json!({ "folders": folders, "loose": loose, "none": conns.is_empty(), "locked": locked }),
        )
    }

    fn native_view(&self, req: &Request) -> Result<Value> {
        let id = q(req, "conn");
        let l = self.list();
        let Some(c) = l["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| s(c.get("id")) == id)
            .cloned()
        else {
            return Ok(json!({ "none": true }));
        };
        let table = q(req, "table");
        let current_db = q(req, "db");
        let mut out = json!({ "id": id, "label": c["label"], "sub": sub_of(&c), "readOnly": c["readOnly"] == true, "engine": s(c.get("type")),
            "tableOpen": !table.is_empty(), "table": table, "db": current_db });
        let mut tree = vec![];
        match self.call("databases", &[("id", id)], Value::Null) {
            Err(e) => {
                out["error"] = error_value(&e);
                out["failed"] = json!(true);
            }
            Ok(d) => {
                let default = s(d.get("default"));
                for db in d["databases"].as_array().into_iter().flatten() {
                    let name = s(Some(db));
                    let key = format!("{id}/{name}");
                    let open = open_set(|o| o.contains(&key))
                        || (name == default && !open_set(|o| o.contains(&format!("!{key}"))));
                    tree.push(json!({ "db": true, "name": name, "key": key, "open": open, "active": name == current_db && table.is_empty() }));
                    if !open {
                        continue;
                    }
                    if let Ok(t) = self.call("tables", &[("id", id), ("db", &name)], Value::Null) {
                        for x in t["tables"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .take(MAX_TABLES)
                        {
                            let tn = s(x.get("name"));
                            tree.push(json!({ "table": true, "name": tn, "dbName": name, "view": x["view"] == true,
                                "active": tn == table && name == current_db }));
                        }
                    }
                }
            }
        }
        out["tree"] = json!(tree);
        if !table.is_empty() {
            match self.call(
                "tableInfo",
                &[("id", id), ("db", current_db), ("table", table)],
                Value::Null,
            ) {
                Ok(t) => {
                    out["columns"] = json!(t["columns"].as_array().into_iter().flatten().map(|c| json!({
                        "name": c["name"], "type": c["type"], "nullable": c["nullable"] == true, "key": s(c.get("key")),
                        "default": c.get("default").filter(|d| !d.is_null()).map(|d| s(Some(d))).unwrap_or_default(),
                        "extra": s(c.get("extra")), "pk": c["key"] == "PRI" })).collect::<Vec<_>>());
                    out["indexes"] = json!(t["indexes"].as_array().into_iter().flatten().map(|i| json!({
                        "name": i["name"], "unique": i["unique"] == true,
                        "columns": i["columns"].as_array().map(|a| a.iter().map(|x| s(Some(x))).collect::<Vec<_>>().join(", ")).unwrap_or_default() })).collect::<Vec<_>>());
                    out["fks"] = json!(t["foreignKeys"].as_array().into_iter().flatten().map(|f| json!({
                        "name": f.get("name").cloned().unwrap_or(Value::Null),
                        "text": format!("{} → {}.{}", f.get("columns").or(f.get("column")).map(|v| match v { Value::Array(a) => a.iter().map(|x| s(Some(x))).collect::<Vec<_>>().join(", "), x => s(Some(x)) }).unwrap_or_default(),
                            s(f.get("refTable").or(f.get("referencedTable"))),
                            f.get("refColumns").or(f.get("referencedColumns")).or(f.get("refColumn")).map(|v| match v { Value::Array(a) => a.iter().map(|x| s(Some(x))).collect::<Vec<_>>().join(", "), x => s(Some(x)) }).unwrap_or_default()) })).collect::<Vec<_>>());
                    out["noFks"] = json!(out["fks"].as_array().is_none_or(|a| a.is_empty()));
                }
                Err(e) => {
                    out["tableError"] = error_value(&e);
                }
            }
        }
        Ok(out)
    }

    fn native_data(&self, req: &Request) -> Result<Value> {
        let (id, db, table) = (q(req, "conn"), q(req, "db"), q(req, "table"));
        if table.is_empty() {
            return Ok(json!({ "none": true }));
        }
        let page = q(req, "page").parse::<u64>().unwrap_or(1).max(1);
        let size = q(req, "size").parse::<u64>().unwrap_or(50);
        match self.call(
            "rows",
            &[("id", id), ("db", db), ("table", table)],
            json!({ "page": page, "pageSize": size }),
        ) {
            Ok(r) => {
                let total = r["total"].as_u64();
                let size = r["pageSize"].as_u64().unwrap_or(size);
                let page = r["page"].as_u64().unwrap_or(page);
                let rows = r["rows"].as_array().cloned().unwrap_or_default();
                let mut g = grid(
                    r["columns"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                    &rows,
                );
                let from = if rows.is_empty() {
                    0
                } else {
                    (page - 1) * size + 1
                };
                let to = (page - 1) * size + rows.len() as u64;
                g["from"] = json!(from);
                g["to"] = json!(to);
                g["total"] = total.map_or(json!("?"), |t| json!(t));
                g["prev"] = json!(page > 1);
                g["next"] = json!(total.map_or(rows.len() as u64 == size, |t| to < t));
                g["page"] = json!(page);
                g["prevPage"] = json!(page.saturating_sub(1).max(1));
                g["nextPage"] = json!(page + 1);
                g["sizes"] = json!(
                    r["pageSizes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|n| json!({ "value": s(Some(n)), "label": s(Some(n)) }))
                        .collect::<Vec<_>>()
                );
                Ok(g)
            }
            Err(e) => Ok(json!({ "failed": true, "error": error_value(&e) })),
        }
    }

    fn native_options(&self, req: &Request) -> Result<Value> {
        let info = self.call("info", &[], Value::Null)?;
        let engine = q(req, "engine");
        let mut engines = vec![];
        let mut fields = json!({});
        for e in info["engines"].as_array().into_iter().flatten() {
            engines.push(json!({ "value": e["id"], "label": e["title"] }));
            if s(e.get("id")) == engine || (engine.is_empty() && e["id"] == info["defaultEngine"]) {
                for f in e["connection"]["fields"].as_array().into_iter().flatten() {
                    fields[s(Some(f))] = json!(true);
                }
                fields["tunnel"] = json!(e["connection"]["tunnel"] == true);
                fields["defaultPort"] = e["connection"]["defaultPort"].clone();
            }
        }
        let l = self.list();
        let mut folders = vec![json!({ "value": "", "label": "—" })];
        folders.extend(
            l["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| json!({ "value": f["id"], "label": f["label"] })),
        );
        let mut projects = vec![json!({ "value": "", "label": "—" })];
        projects.extend(
            self.0
                .ctx
                .projects(&[])
                .iter()
                .map(|p| json!({ "value": p.id, "label": p.label })),
        );
        let mut tunnels = vec![json!({ "value": "", "label": "—" })];
        if let Ok(list) = self.0.ctx.service_call("tunnels", "listServers", &[]) {
            tunnels.extend(list.as_array().into_iter().flatten().map(|t| json!({ "value": t["key"], "label": t.get("label").cloned().unwrap_or(t["key"].clone()) })));
        }
        Ok(
            json!({ "engines": engines, "fields": fields, "folders": folders, "projects": projects, "tunnels": tunnels, "hasTunnels": tunnels.len() > 1 }),
        )
    }

    fn native_widget(&self, req: &Request) -> Result<Value> {
        let project = q(req, "project");
        let l = self.list();
        let rows: Vec<Value> = l["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| !project.is_empty() && s(c.get("projectId")) == project)
            .map(|c| json!({ "id": c["id"], "label": c["label"], "sub": sub_of(c), "engine": s(c.get("type")), "readOnly": c["readOnly"] == true }))
            .collect();
        Ok(json!({ "rows": rows, "none": rows.is_empty() }))
    }

    fn conn_body(b: &Value) -> Value {
        let mut out = json!({ "label": s(b.get("label")), "type": s(b.get("engine")), "readOnly": b["readOnly"] == true });
        for (k, from) in [
            ("host", "host"),
            ("user", "user"),
            ("database", "database"),
            ("file", "file"),
        ] {
            let v = s(b.get(from));
            if !v.is_empty() {
                out[k] = json!(v);
            }
        }
        if let Ok(p) = s(b.get("port")).trim().parse::<u64>() {
            out["port"] = json!(p);
        }
        if !s(b.get("password")).is_empty() {
            out["password"] = json!(s(b.get("password")));
        }
        for (k, from) in [
            ("tunnel", "tunnel"),
            ("projectId", "project"),
            ("folder", "folder"),
        ] {
            let v = s(b.get(from));
            out[k] = if v.is_empty() { Value::Null } else { json!(v) };
        }
        out
    }

    /// Un id libero preso dal nome: minuscole, numeri, `_` e `-`, con `-2`, `-3`… se c'è già
    fn free_id(&self, label: &str) -> String {
        let base: String = label
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let base = if base.is_empty() {
            "db".to_string()
        } else {
            base.chars().take(40).collect()
        };
        let taken: HashSet<String> = self.list()["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| s(c.get("id")))
            .collect();
        let mut id = base.clone();
        let mut n = 2;
        while taken.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let t = |k: &str| s(b.get(k));
        let conn = t("conn");
        match req.param("op") {
            "toggleDb" => {
                let key = format!("{conn}/{}", t("db"));
                let open = b["open"] == true;
                open_set(|o| {
                    if open {
                        o.remove(&key);
                        o.insert(format!("!{key}"));
                    } else {
                        o.insert(key.clone());
                        o.remove(&format!("!{key}"));
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "openTable" => Ok(
                json!({ "ok": true, "ui": { "set": { "db": t("db"), "table": t("table"), "page": 1, "tab": "data" } } }),
            ),
            "newConn" => Ok(
                json!({ "ok": true, "ui": { "open": "conn", "set": { "cId": "", "cLabel": "", "cEngine": "mysql", "cHost": "127.0.0.1", "cPort": "",
                "cUser": "", "cPassword": "", "cHasPassword": false, "cDatabase": "", "cFile": "", "cTunnel": "", "cProject": "", "cFolder": t("folder"), "cReadOnly": false } } }),
            ),
            "editConn" => {
                let l = self.list();
                let c = l["connections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| s(c.get("id")) == conn)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(404, "connection_not_found", json!({ "id": conn }))
                    })?;
                Ok(
                    json!({ "ok": true, "ui": { "open": "conn", "set": { "cId": conn, "cLabel": c["label"], "cEngine": s(c.get("type")), "cHost": s(c.get("host")),
                    "cPort": s(c.get("port")), "cUser": s(c.get("user")), "cPassword": "", "cHasPassword": c["hasPassword"] == true, "cDatabase": s(c.get("database")),
                    "cFile": s(c.get("file")), "cTunnel": s(c.get("tunnel")), "cProject": s(c.get("projectId")), "cFolder": s(c.get("folder")), "cReadOnly": c["readOnly"] == true } } }),
                )
            }
            "saveConn" => {
                let mut body = Self::conn_body(b);
                let id = t("id");
                let saved = if id.is_empty() {
                    body["id"] = json!(self.free_id(&t("label")));
                    self.call("createConnection", &[], body)?
                } else {
                    self.call("updateConnection", &[("id", &id)], body)?
                };
                let sid = saved["connection"]["id"].clone();
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "set": { "conn": sid }, "reload": ["conns", "view"],
                    "toast": { "text": "native.saved", "kind": "success" } } }),
                )
            }
            "deleteConn" => {
                self.call("deleteConnection", &[("id", &conn)], Value::Null)?;
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "set": { "conn": "", "db": "", "table": "" }, "reload": ["conns"] } }),
                )
            }
            "testConn" => {
                let r = self.call("testConnection", &[("id", &conn)], Value::Null)?;
                Ok(
                    json!({ "ok": true, "ui": { "toast": { "text": { "key": "native.testOk", "params": { "ms": r.get("ms").cloned().unwrap_or(json!("?")),
                    "version": s(r.get("version").or(r.get("serverVersion"))) } }, "kind": "success" } } }),
                )
            }
            "saveFolder" => {
                let body = json!({ "label": t("label") });
                if t("id").is_empty() {
                    self.call("createFolder", &[], body)?;
                } else {
                    self.call("updateFolder", &[("id", &t("id"))], body)?;
                }
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["conns", "options"] } }))
            }
            "deleteFolder" => {
                self.call("deleteFolder", &[("id", &t("id"))], Value::Null)?;
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["conns", "options"] } }))
            }
            "run" => {
                let mut body = json!({ "sql": t("sql") });
                if !t("db").is_empty() {
                    body["database"] = json!(t("db"));
                }
                if !t("confirm").is_empty() {
                    body["confirm"] = json!(t("confirm"));
                }
                let res = match self.call("query", &[("id", &conn)], body) {
                    Ok(r) => r,
                    Err(e) if e.status == 428 => {
                        let mut m = e.body.clone().unwrap_or_default();
                        m.extend(e.extra.clone());
                        let x = Value::Object(m);
                        let token = s(x.get("token"));
                        let verb = s(x.get("verb"));
                        return Ok(json!({ "ok": true, "ui": { "confirm": {
                            "title": { "key": "native.confirmTitle", "params": { "verb": verb } },
                            "text": { "key": "native.confirmText", "params": { "db": s(x.get("database")) } },
                            "code": t("sql"), "ok": "native.run", "variant": "danger",
                        }, "then": { "method": "POST", "path": "/native/:op", "params": { "op": "run" },
                            "body": { "conn": conn, "db": t("db"), "sql": t("sql"), "confirm": token } } } }));
                    }
                    Err(e) => {
                        results(|m| {
                            m.insert(
                                conn.clone(),
                                json!({ "failed": true, "error": error_value(&e) }),
                            )
                        });
                        return Ok(json!({ "ok": true, "ui": { "reload": ["result"] } }));
                    }
                };
                let out = if res["kind"] == "rows" {
                    let rows = res["rows"].as_array().cloned().unwrap_or_default();
                    let mut g = grid(
                        res["columns"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                        &rows,
                    );
                    g["grid"] = json!(true);
                    g["count"] = json!(rows.len());
                    g["ms"] = res.get("ms").cloned().unwrap_or(json!(0));
                    g["truncated"] = json!(res["truncated"] == true);
                    g
                } else {
                    json!({ "message": true, "count": res.get("affectedRows").cloned().unwrap_or(json!(0)) })
                };
                results(|m| m.insert(conn.clone(), out));
                Ok(json!({ "ok": true, "ui": { "reload": ["result", "view"] } }))
            }
            other => Err(Error::new(400, "native_op", json!({ "op": other }))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn griglia_e_celle() {
        let cols = vec![json!({ "name": "id" }), json!({ "name": "nota" })];
        let g = grid(&cols, &[json!([1, null]), json!([2, "riga\nsotto"])]);
        assert_eq!(g["head"][0]["cells"][1]["v"], "nota");
        assert_eq!(
            g["rows"][0]["cells"][1],
            json!({ "v": "NULL", "null": true })
        );
        assert_eq!(g["rows"][1]["cells"][1]["v"], "riga sotto");
        let long = "x".repeat(400);
        assert_eq!(
            cell(&json!(long))["v"].as_str().unwrap().chars().count(),
            CELL_MAX + 1
        );
        assert_eq!(
            sub_of(&json!({ "host": "h", "port": 3306, "database": "app" })),
            "h:3306/app"
        );
        assert_eq!(sub_of(&json!({ "file": "/tmp/a.db" })), "/tmp/a.db");
    }
}
