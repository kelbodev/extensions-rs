//! La parte nativa del client database: la sidebar (`ui.json`: cartelle, connessioni e il loro
//! albero di database, tabelle, campi, indici e foreign key) e il widget (`widget.json`). Il
//! resto della sezione è il blocco web `workspace.js` (editor, risultati, griglia, designer,
//! migration, export, dialoghi), a cui la sidebar manda le sue azioni.

use crate::server::DbClient;
use kelbo_ext::{Error, Extension, Request, Result, Value, js, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Nodi aperti dell'albero: `c|conn`, `d|conn|db`, `t|conn|db|tabella`, `g|conn|db|tabella|tipo`
/// (i campi sono aperti finché non li si chiude: `!g|…`), `F|cartella` per una cartella chiusa
static OPEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// L'ultima prova di ogni connessione nel widget: id → `{ ok, text }` o `{ ok: false, error }`
static TESTS: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);
const MAX_TABLES: usize = 2000;

fn open_set<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    f(OPEN
        .lock()
        .expect("albero")
        .get_or_insert_with(HashSet::new))
}

fn tests<T>(f: impl FnOnce(&mut HashMap<String, Value>) -> T) -> T {
    f(TESTS
        .lock()
        .expect("prove")
        .get_or_insert_with(HashMap::new))
}

fn is_open(key: &str) -> bool {
    open_set(|o| o.contains(key))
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

fn key(parts: &[&str]) -> String {
    parts.join("|")
}

fn list_text(v: &Value) -> String {
    match v {
        Value::Array(a) => a.iter().map(|x| s(Some(x))).collect::<Vec<_>>().join(", "),
        other => s(Some(other)),
    }
}

/// Destinazione di una connessione: il file (SQLite), il tunnel o host:porta, con il database
pub(crate) fn target(c: &Value) -> String {
    if js::truthy(c.get("file")) {
        return s(c.get("file"));
    }
    let mut out = format!("{}@", s(c.get("user")));
    if js::truthy(c.get("tunnel")) {
        out.push_str(&format!("⇄ {}", s(c.get("tunnel"))));
    } else {
        out.push_str(&s(c.get("host")));
        if js::truthy(c.get("port")) {
            out.push_str(&format!(":{}", s(c.get("port"))));
        }
    }
    if js::truthy(c.get("database")) {
        out.push_str(&format!(" / {}", s(c.get("database"))));
    }
    out
}

/// Una riga dell'albero: `kind` decide come si disegna, `depth` il rientro
fn row(kind: &str, depth: usize, extra: Value) -> Value {
    let mut r = json!({ "kind": kind, "depth": depth });
    if let (Some(o), Value::Object(e)) = (r.as_object_mut(), extra) {
        o.extend(e);
    }
    r
}

fn msg(depth: usize, name: &str, params: Value) -> Value {
    row("msg", depth, json!({ "msg": name, "params": params }))
}

/// Apre un nodo, o lo chiude se era già aperto e lo si sceglie di nuovo
fn open_or_toggle(k: String, again: bool) {
    open_set(|o| {
        if again && o.contains(&k) {
            o.remove(&k);
        } else {
            o.insert(k);
        }
    });
}

impl DbClient {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeTree" => self.native_tree(req),
            "nativeWidget" => self.native_widget(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn call(&self, h: &str, params: &[(&str, &str)], body: Value) -> Result<Value> {
        self.route(h, &request(params, body))
    }

    fn vault(&self) -> String {
        self.0.ctx.vault_state().unwrap_or_default()
    }

    fn native_tree(&self, req: &Request) -> Result<Value> {
        let state = self.vault();
        if state != "unlocked" {
            return Ok(
                json!({ "locked": true, "uninitialized": state == "uninitialized", "rows": [], "none": false }),
            );
        }
        let l = self.call("listConnections", &[], Value::Null)?;
        let (active, active_db) = (q(req, "conn"), q(req, "db"));
        let filter = q(req, "filter").trim().to_lowercase();
        let conns: Vec<Value> = l["connections"].as_array().cloned().unwrap_or_default();
        let folders: Vec<Value> = l["folders"].as_array().cloned().unwrap_or_default();
        let known: HashSet<String> = folders.iter().map(|f| s(f.get("id"))).collect();
        let mut rows = vec![];
        for f in &folders {
            let id = s(f.get("id"));
            let inner: Vec<&Value> = conns.iter().filter(|c| s(c.get("folder")) == id).collect();
            let closed = is_open(&key(&["F", &id]));
            rows.push(row(
                "folder",
                0,
                json!({ "id": id, "key": key(&["F", &id]), "label": f["label"], "open": !closed, "count": inner.len().to_string() }),
            ));
            if !closed {
                for c in inner {
                    self.conn_rows(&mut rows, c, 1, (active, active_db), &filter);
                }
            }
        }
        for c in conns
            .iter()
            .filter(|c| !known.contains(&s(c.get("folder"))))
        {
            self.conn_rows(&mut rows, c, 0, (active, active_db), &filter);
        }
        Ok(json!({ "locked": false, "rows": rows, "none": conns.is_empty() }))
    }

    fn conn_rows(
        &self,
        rows: &mut Vec<Value>,
        c: &Value,
        depth: usize,
        active: (&str, &str),
        filter: &str,
    ) {
        let id = s(c.get("id"));
        let open = is_open(&key(&["c", &id]));
        let ro = c["readOnly"] == true;
        let (warn, tone) = if c["engineMissing"] == true {
            (s(c.get("type")), "danger")
        } else if c["tunnelMissing"] == true {
            (format!("⇄ {}", s(c.get("tunnel"))), "warning")
        } else {
            (String::new(), "")
        };
        rows.push(row(
            "conn",
            depth,
            json!({ "conn": id, "label": c["label"], "sub": target(c), "open": open,
                "icon": if ro { "lock" } else { "database" }, "active": id == active.0,
                "warn": warn, "tone": tone }),
        ));
        if !open {
            return;
        }
        let d = match self.call("databases", &[("id", &id)], Value::Null) {
            Ok(d) => d,
            Err(e) => {
                rows.push(row("err", depth + 1, json!({ "err": error_value(&e) })));
                return;
            }
        };
        if d["defaultMissing"] == true {
            rows.push(msg(
                depth + 1,
                "dbMissing",
                json!({ "db": s(d.get("default")) }),
            ));
        }
        let dbs = d["databases"].as_array().cloned().unwrap_or_default();
        if dbs.is_empty() {
            rows.push(msg(depth + 1, "noDatabases", json!({})));
        }
        for db in dbs {
            let name = s(Some(&db));
            let dopen = is_open(&key(&["d", &id, &name]));
            rows.push(row(
                "db",
                depth + 1,
                json!({ "conn": id, "db": name, "open": dopen, "active": id == active.0 && name == active.1 }),
            ));
            if !dopen {
                continue;
            }
            let tables = match self.call("tables", &[("id", &id), ("db", &name)], Value::Null) {
                Ok(t) => t["tables"].as_array().cloned().unwrap_or_default(),
                Err(e) => {
                    rows.push(row("err", depth + 2, json!({ "err": error_value(&e) })));
                    continue;
                }
            };
            let shown: Vec<&Value> = tables
                .iter()
                .filter(|t| filter.is_empty() || s(t.get("name")).to_lowercase().contains(filter))
                .take(MAX_TABLES)
                .collect();
            if shown.is_empty() {
                let m = if tables.is_empty() {
                    "noTables"
                } else {
                    "noMatch"
                };
                rows.push(msg(depth + 2, m, json!({})));
            }
            for t in shown {
                self.table_rows(rows, &id, &name, t, depth + 2);
            }
        }
    }

    fn table_rows(&self, rows: &mut Vec<Value>, id: &str, db: &str, t: &Value, depth: usize) {
        let name = s(t.get("name"));
        let open = is_open(&key(&["t", id, db, &name]));
        let view = t["view"] == true;
        let est = t
            .get("rowsEstimate")
            .filter(|v| !v.is_null())
            .map(|v| s(Some(v)));
        rows.push(row(
            "table",
            depth,
            json!({ "conn": id, "db": db, "table": name, "key": key(&["t", id, db, &name]), "open": open, "view": view,
                "icon": if view { "eye" } else { "table-2" }, "sub": s(t.get("comment")),
                "est": est.clone().unwrap_or_default(), "hasEst": est.is_some() }),
        ));
        if !open {
            return;
        }
        let info = match self.call(
            "tableInfo",
            &[("id", id), ("db", db), ("table", &name)],
            Value::Null,
        ) {
            Ok(i) => i,
            Err(e) => {
                rows.push(row("err", depth + 1, json!({ "err": error_value(&e) })));
                return;
            }
        };
        let empty = vec![];
        let cols = info["columns"].as_array().unwrap_or(&empty);
        let mut idx: Vec<&Value> = info["indexes"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .collect();
        idx.sort_by_key(|i| i["name"] != "PRIMARY");
        let fks = info["foreignKeys"].as_array().unwrap_or(&empty);
        for (kind, count) in [
            ("fields", cols.len()),
            ("indexes", idx.len()),
            ("fks", fks.len()),
        ] {
            let gk = key(&["g", id, db, &name, kind]);
            // i campi sono aperti finché non li si chiude, indici e foreign key chiusi
            let (gopen, toggle) = if kind == "fields" {
                (!is_open(&format!("!{gk}")), format!("!{gk}"))
            } else {
                (is_open(&gk), gk.clone())
            };
            let icon = match kind {
                "fields" => "columns-3",
                "indexes" => "zap",
                _ => "link",
            };
            rows.push(row(
                "group",
                depth + 1,
                json!({ "group": format!("tree.{kind}"), "gkey": toggle, "open": gopen, "count": count.to_string(), "icon": icon }),
            ));
            if !gopen {
                continue;
            }
            if count == 0 {
                rows.push(msg(depth + 2, &format!("{kind}None"), json!({})));
            }
            match kind {
                "fields" => {
                    for c in cols {
                        let k = s(c.get("key"));
                        let ty = format!(
                            "{}{}",
                            s(c.get("type")),
                            if c["nullable"] == true { "" } else { " NN" }
                        );
                        let (icon, tone) = match k.as_str() {
                            "PRI" => ("key-round", "warning"),
                            "" => ("dot", "muted"),
                            _ => ("diamond", "accent"),
                        };
                        rows.push(row(
                            "col",
                            depth + 2,
                            json!({ "conn": id, "db": db, "table": name, "column": c["name"],
                                "icon": icon, "tone": tone, "type": ty }),
                        ));
                    }
                }
                "indexes" => {
                    for i in &idx {
                        let primary = i["name"] == "PRIMARY";
                        let unique = i["unique"] == true;
                        let ty = format!(
                            "{}{}",
                            list_text(&i["columns"]),
                            if unique && !primary { " UQ" } else { "" }
                        );
                        let (icon, tone) = if primary {
                            ("key-round", "warning")
                        } else if unique {
                            ("diamond", "accent")
                        } else {
                            ("dot", "muted")
                        };
                        rows.push(row(
                            "index",
                            depth + 2,
                            json!({ "label": i["name"], "type": ty, "icon": icon, "tone": tone }),
                        ));
                    }
                }
                _ => {
                    for f in fks {
                        let rdb = s(f.get("refDatabase"));
                        let prefix = if rdb.is_empty() || rdb == db {
                            String::new()
                        } else {
                            format!("{rdb}.")
                        };
                        let refs = format!(
                            "→ {prefix}{}({})",
                            s(f.get("refTable")),
                            list_text(&f["refColumns"])
                        );
                        rows.push(row(
                            "fk",
                            depth + 2,
                            json!({ "label": list_text(&f["columns"]), "type": refs }),
                        ));
                    }
                }
            }
        }
    }

    /// Le connessioni del progetto con la loro prova (automatica senza tunnel: quella via tunnel
    /// aprirebbe la connessione SSH solo guardando la dashboard) e le migration collegate
    fn native_widget(&self, req: &Request) -> Result<Value> {
        let project = q(req, "project");
        if self.vault() != "unlocked" {
            return Ok(json!({ "locked": true, "rows": [], "none": false }));
        }
        let l = self.call("listConnections", &[], Value::Null)?;
        let mut rows = vec![];
        for c in l["connections"].as_array().into_iter().flatten() {
            if project.is_empty() || s(c.get("projectId")) != project {
                continue;
            }
            let id = s(c.get("id"));
            let tunnel = js::truthy(c.get("tunnel"));
            let mut test = tests(|t| t.get(&id).cloned());
            if test.is_none() && !tunnel {
                test = Some(self.test_value(&id));
            }
            let mig = self
                .call("migrationStatus", &[("id", &id)], Value::Null)
                .unwrap_or(json!({}));
            let files = mig["files"].as_array().cloned().unwrap_or_default();
            let repo = mig["repo"]["label"]
                .as_str()
                .or(mig["repo"]["id"].as_str())
                .unwrap_or("")
                .to_string();
            let dir = s(mig.get("dir"));
            let place = if dir.is_empty() {
                repo
            } else {
                format!("{repo}/{dir}")
            };
            let dups = mig["duplicates"]
                .as_array()
                .map(|a| list_text(&Value::Array(a.clone())))
                .unwrap_or_default();
            let t = test.unwrap_or(Value::Null);
            rows.push(json!({
                "id": id, "label": c["label"], "sub": target(c), "readOnly": c["readOnly"] == true,
                "ok": t["ok"] == true, "failed": t["ok"] == false, "waiting": t.is_null(),
                "text": s(t.get("text")), "err": t.get("error").cloned().unwrap_or(Value::Null),
                "notTested": t.is_null() && tunnel,
                "linked": mig["linked"] == true, "place": place, "missing": mig["repo"]["missing"] == true,
                "count": files.len(), "last": files.last().map(|f| s(f.get("name"))).unwrap_or_default(),
                "hasFiles": !files.is_empty(), "dups": dups.clone(), "hasDups": !dups.is_empty(),
            }));
        }
        let failed = rows.iter().filter(|r| r["failed"] == true).count();
        Ok(json!({ "locked": false, "rows": rows, "none": rows.is_empty(), "failed": failed }))
    }

    fn test_value(&self, id: &str) -> Value {
        let v = match self.call("testConnection", &[("id", id)], Value::Null) {
            Ok(r) => {
                json!({ "ok": true, "text": format!("{} · {} ms", s(r.get("version")), s(r.get("ms"))) })
            }
            Err(e) => json!({ "ok": false, "error": error_value(&e) }),
        };
        tests(|t| t.insert(id.to_string(), v.clone()));
        v
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let t = |k: &str| s(b.get(k));
        let again = b["active"] == true;
        match req.param("op") {
            // un nodo aperto o chiuso: la chiave viene dall'albero, ma si controlla la forma
            "toggle" => {
                let k = t("key");
                let kind = k.split('|').next().unwrap_or("");
                if !["c", "d", "t", "g", "!g", "F"].contains(&kind) || k.len() > 600 {
                    return Err(Error::new(400, "native_op", json!({ "op": "toggle" })));
                }
                open_set(|o| {
                    if !o.remove(&k) {
                        o.insert(k);
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["tree"] } }))
            }
            // una connessione scelta: aperta nell'albero (chiusa se era già quella attiva)
            "select" => {
                let conn = t("conn");
                open_or_toggle(key(&["c", &conn]), again);
                Ok(
                    json!({ "ok": true, "ui": { "set": { "conn": conn, "db": "" }, "reload": ["tree"] } }),
                )
            }
            "useDb" => {
                let (conn, db) = (t("conn"), t("db"));
                open_or_toggle(key(&["d", &conn, &db]), again);
                Ok(
                    json!({ "ok": true, "ui": { "set": { "conn": conn, "db": db }, "reload": ["tree"] } }),
                )
            }
            "test" => {
                self.test_value(&t("conn"));
                Ok(json!({ "ok": true, "ui": { "reload": ["widget"] } }))
            }
            "retestAll" => {
                tests(|m| m.clear());
                Ok(json!({ "ok": true, "ui": { "reload": ["widget"] } }))
            }
            other => Err(Error::new(400, "native_op", json!({ "op": other }))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinazioni_e_righe() {
        assert_eq!(
            target(&json!({ "user": "u", "host": "h", "port": 3306, "database": "app" })),
            "u@h:3306 / app"
        );
        assert_eq!(
            target(&json!({ "user": "u", "tunnel": "prod" })),
            "u@⇄ prod"
        );
        assert_eq!(target(&json!({ "file": "/tmp/a.db" })), "/tmp/a.db");
        assert_eq!(list_text(&json!(["a", "b"])), "a, b");
        let r = row("db", 2, json!({ "db": "x" }));
        assert_eq!(
            (r["depth"].as_u64(), r["db"].as_str()),
            (Some(2), Some("x"))
        );
    }
}
