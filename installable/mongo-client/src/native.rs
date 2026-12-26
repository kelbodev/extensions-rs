//! Interfaccia nativa del client MongoDB (`ui.json`, `widget.json`): le viste mettono insieme
//! le rotte di sempre (connessioni, database, collezioni, documenti, struttura, indici) nella
//! forma dei componenti; le modifiche passano sempre dall'anteprima con il token di conferma
//! (`ui.confirm` con `then`), come nella pagina web.

use crate::ejson::{self, from_canonical};
use crate::{Inner, PAGE_SIZES, RESULT_LIMITS, err, text};
use kelbo_ext::{Error, Map, Request, Result, Value, js, json};
use std::collections::HashMap;
use std::sync::Mutex;

/// Ultimo risultato della shell e cronologia, per connessione
static RESULTS: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);
static HISTORY: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);
/// Esito dell'ultima prova di ogni connessione (widget)
static TESTS: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);
const HISTORY_MAX: usize = 30;
const SUMMARY_MAX: usize = 160;

fn with<T, V>(
    m: &Mutex<Option<HashMap<String, V>>>,
    f: impl FnOnce(&mut HashMap<String, V>) -> T,
) -> T {
    f(m.lock().expect("native").get_or_insert_with(HashMap::new))
}

fn q<'a>(req: &'a Request, k: &str) -> &'a str {
    req.query.get(k).map(String::as_str).unwrap_or("")
}

/// Un errore come testo del catalogo per `{ "error": path }`
fn error_value(e: &Error) -> Value {
    if e.raw || e.name.is_empty() {
        let msg = e
            .body
            .as_ref()
            .and_then(|b| b.get("error"))
            .map(|v| js::string(Some(v)))
            .unwrap_or_default();
        return json!({ "code": "mongo-client.driver", "params": { "message": msg } });
    }
    let code = if e.name.contains('.') {
        e.name.clone()
    } else {
        format!("mongo-client.{}", e.name)
    };
    json!({ "code": code, "params": e.params })
}

/// Un valore come lo scrive mongosh (`ObjectId('…')`, `ISODate('…')`)
fn shell_text(v: &Value) -> String {
    match from_canonical(v) {
        Ok(b) => ejson::shell(&b, "", false),
        Err(_) => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

fn one_line(s: &str) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > SUMMARY_MAX {
        format!("{}…", flat.chars().take(SUMMARY_MAX).collect::<String>())
    } else {
        flat
    }
}

fn size_text(n: f64) -> String {
    if n <= 0.0 {
        return String::new();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut x = n;
    let mut i = 0;
    while x >= 1024.0 && i < units.len() - 1 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{x:.0} {}", units[i])
    } else {
        format!("{x:.1} {}", units[i])
    }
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

impl Inner {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeConns" => Ok(self.native_conns()),
            "nativeView" => Ok(self.native_view(req)),
            "nativeDocs" => Ok(self.native_docs(req)),
            "nativeStructure" => Ok(self.native_structure(req)),
            "nativeIndexes" => Ok(self.native_indexes(req)),
            "nativeResult" => Ok(with(&RESULTS, |r| r.get(q(req, "conn")).cloned())
                .unwrap_or(json!({ "none": true }))),
            "nativeOptions" => Ok(self.native_options()),
            "nativeWidget" => Ok(self.native_widget(req)),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn locked(&self) -> bool {
        !self.vault_unlocked()
    }

    fn native_conns(&self) -> Value {
        if self.locked() {
            return json!({ "locked": true, "groups": [], "none": false });
        }
        let conns: Vec<Value> = self
            .connections()
            .iter()
            .map(|c| {
                let p = self.public_connection(c);
                let sub = if js::truthy(p.get("uri")) {
                    "URI".to_string()
                } else if js::truthy(p.get("tunnel")) {
                    format!("⇄ {}", text(p.get("tunnel")))
                } else {
                    format!("{}:{}", text(p.get("host")), p.get("port").map_or("27017".into(), |v| js::string(Some(v))))
                };
                json!({ "id": p["id"], "label": p["label"], "sub": sub, "folder": p.get("folder").cloned().unwrap_or(json!("")),
                    "readOnly": js::truthy(p.get("readOnly")) })
            })
            .collect();
        let mut groups = vec![];
        for f in self.folders() {
            let list: Vec<Value> = conns
                .iter()
                .filter(|c| c["folder"] == f["id"])
                .cloned()
                .collect();
            groups
                .push(json!({ "id": f["id"], "label": f["label"], "folder": true, "conns": list }));
        }
        let loose: Vec<Value> = conns
            .iter()
            .filter(|c| !groups.iter().any(|g| g["id"] == c["folder"]))
            .cloned()
            .collect();
        groups.push(json!({ "id": "", "label": "", "folder": false, "conns": loose }));
        json!({ "locked": false, "groups": groups, "none": conns.is_empty() })
    }

    fn native_view(&self, req: &Request) -> Value {
        let id = q(req, "conn");
        if self.locked() || id.is_empty() {
            return json!({ "none": true });
        }
        let Some(c) = self.find_conn(Some(&json!(id))) else {
            return json!({ "none": true });
        };
        let p = self.public_connection(&c);
        let (db, coll) = (q(req, "db"), q(req, "coll"));
        let mut out = json!({ "id": id, "label": p["label"], "readOnly": js::truthy(p.get("readOnly")),
            "tunnel": p.get("tunnel").cloned().unwrap_or(Value::Null), "tunnelMissing": js::truthy(p.get("tunnelMissing")),
            "db": db, "coll": coll, "hasColl": !coll.is_empty(), "hasDb": !db.is_empty(),
            "pageSizes": PAGE_SIZES.iter().map(|n| json!({ "value": n.to_string(), "label": n.to_string() })).collect::<Vec<_>>(),
            "resultLimits": RESULT_LIMITS.iter().map(|n| json!({ "value": n.to_string(), "label": n.to_string() })).collect::<Vec<_>>() });
        match self.list_databases(&c) {
            Ok(list) => {
                let mut dbs = vec![];
                for d in list {
                    let name = text(d.get("name"));
                    let open = name == db;
                    let mut colls: Vec<Value> = vec![];
                    if open {
                        match self.list_collections(&c, Some(&json!(name))) {
                            Ok(l) => {
                                colls = l
                                    .iter()
                                    .map(|x| {
                                        let n = text(x.get("name"));
                                        json!({ "name": n, "view": x["type"] == "view", "count": x.get("count").filter(|v| !v.is_null()).map(|v| js::string(Some(v))).unwrap_or_default(),
                                            "active": n == coll })
                                    })
                                    .collect()
                            }
                            Err(e) => out["collError"] = error_value(&e),
                        }
                    }
                    let size = js::number(d.get("sizeOnDisk"))
                        .map(size_text)
                        .unwrap_or_default();
                    dbs.push(json!({ "name": name, "size": size, "open": open, "collections": colls, "empty": open && colls.is_empty() }));
                }
                out["databases"] = json!(dbs);
            }
            Err(e) => out["error"] = error_value(&e),
        }
        out
    }

    fn coll_of(&self, req: &Request) -> Option<(Value, String, String)> {
        let (id, db, coll) = (q(req, "conn"), q(req, "db"), q(req, "coll"));
        if self.locked() || id.is_empty() || db.is_empty() || coll.is_empty() {
            return None;
        }
        Some((self.find_conn(Some(&json!(id)))?, db.into(), coll.into()))
    }

    fn native_docs(&self, req: &Request) -> Value {
        let Some((c, db, coll)) = self.coll_of(req) else {
            return json!({ "none": true });
        };
        let limit: u32 = q(req, "limit")
            .parse()
            .ok()
            .filter(|n| PAGE_SIZES.contains(n))
            .unwrap_or(PAGE_SIZES[1]);
        let skip: u64 = q(req, "skip").parse().unwrap_or(0);
        let body = json!({ "filter": q(req, "filter"), "projection": q(req, "projection"), "sort": q(req, "sort"),
            "limit": limit, "skip": skip });
        match self.find_documents(
            &c,
            Some(&json!(db)),
            Some(&json!(coll)),
            &body,
            f64::from(PAGE_SIZES[4]),
        ) {
            Ok(r) => {
                let docs = r["documents"].as_array().cloned().unwrap_or_default();
                let mut all = vec![];
                let rows: Vec<Value> = docs
                    .iter()
                    .enumerate()
                    .map(|(i, d)| {
                        let full = shell_text(d);
                        all.push(full.clone());
                        let mut rest = d.clone();
                        let idv = rest.as_object_mut().and_then(|m| m.shift_remove("_id")).unwrap_or(Value::Null);
                        json!({ "i": i, "n": skip + i as u64 + 1, "id": if idv.is_null() { String::new() } else { one_line(&shell_text(&idv)) },
                            "idJson": idv, "hasId": !idv.is_null(), "summary": one_line(&shell_text(&rest)) })
                    })
                    .collect();
                let total = r["total"].as_f64();
                let to = skip + rows.len() as u64;
                json!({ "rows": rows, "text": all.join("\n"), "empty": rows.is_empty(), "skip": skip, "limit": limit,
                    "hasPrev": skip > 0, "hasMore": r["hasMore"] == true, "prev": skip.saturating_sub(u64::from(limit)), "next": skip + u64::from(limit),
                    "range": if rows.is_empty() { String::new() } else { format!("{}–{to}", skip + 1) },
                    "total": total.map(|t| (t as u64).to_string()).unwrap_or_else(|| "?".into()), "ms": r["ms"] })
            }
            Err(e) => json!({ "error": error_value(&e), "rows": [], "empty": true }),
        }
    }

    fn native_structure(&self, req: &Request) -> Value {
        let Some((c, db, coll)) = self.coll_of(req) else {
            return json!({ "none": true });
        };
        match self.structure(&c, Some(&json!(db)), Some(&json!(coll))) {
            Ok(s) => {
                let sampled = s["sampled"].as_f64().unwrap_or(0.0);
                let fields: Vec<Value> = s["schema"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| {
                        let count = f["count"].as_f64().unwrap_or(0.0);
                        let mut types: Vec<(String, f64)> = f["types"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(k, n)| (k.clone(), n.as_f64().unwrap_or(0.0)))
                            .collect();
                        types.sort_by(|a, b| b.1.total_cmp(&a.1));
                        let types: Vec<String> = types.into_iter().map(|(k, _)| k).collect();
                        json!({ "path": f["path"], "types": types.join(", "),
                            "share": if sampled > 0.0 { format!("{:.0}%", count * 100.0 / sampled) } else { String::new() } })
                    })
                    .collect();
                let st = &s["stats"];
                let n = |k: &str| st[k].as_f64().unwrap_or(0.0);
                json!({ "type": s["type"], "view": s["type"] == "view", "sampled": sampled as u64, "fields": fields,
                    "hasStats": st.is_object(), "count": (n("count") as u64).to_string(), "size": size_text(n("size")),
                    "storage": size_text(n("storageSize")), "avg": size_text(n("avgObjSize")), "indexSize": size_text(n("totalIndexSize")),
                    "options": shell_text(&s["options"]), "hasOptions": s["options"].as_object().is_some_and(|o| !o.is_empty()) })
            }
            Err(e) => json!({ "error": error_value(&e), "fields": [] }),
        }
    }

    fn native_indexes(&self, req: &Request) -> Value {
        let Some((c, db, coll)) = self.coll_of(req) else {
            return json!({ "none": true });
        };
        let r = request(
            &[("id", &text(c.get("id"))), ("db", &db), ("coll", &coll)],
            Value::Null,
        );
        match self.route("indexes", &r) {
            Ok(v) => {
                let rows: Vec<Value> = v["indexes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| {
                        let mut flags = vec![];
                        for k in ["unique", "sparse", "hidden"] {
                            if i[k] == true {
                                flags.push(k.to_string());
                            }
                        }
                        if let Some(t) = i.get("expireAfterSeconds") {
                            flags.push(format!("TTL {}s", js::string(Some(t))));
                        }
                        json!({ "name": i["name"], "keys": one_line(&shell_text(&i["key"])), "flags": flags.join(" · "),
                            "builtin": i["name"] == "_id_" })
                    })
                    .collect();
                json!({ "rows": rows })
            }
            Err(e) => json!({ "error": error_value(&e), "rows": [] }),
        }
    }

    fn native_options(&self) -> Value {
        let mut folders = vec![json!({ "value": "", "label": "—" })];
        folders.extend(
            self.folders()
                .iter()
                .map(|f| json!({ "value": f["id"], "label": f["label"] })),
        );
        let mut projects = vec![json!({ "value": "", "label": "—" })];
        projects.extend(
            self.ctx
                .projects(&[])
                .iter()
                .map(|p| json!({ "value": p.id, "label": p.label })),
        );
        let mut tunnels = vec![json!({ "value": "", "label": "—" })];
        let has_tunnels = self.tunnels();
        if has_tunnels
            && let Ok(Value::Array(l)) = self.ctx.service_call("tunnels", "listServers", &[])
        {
            tunnels.extend(l.iter().map(|s| json!({ "value": s["key"], "label": format!("{} · {}", text(s.get("label")), text(s.get("meta"))) })));
        }
        json!({ "folders": folders, "projects": projects, "tunnels": tunnels, "hasTunnels": has_tunnels,
            "modes": [{ "value": "fields", "label": "Host · port" }, { "value": "uri", "label": "URI mongodb://" }] })
    }

    fn native_widget(&self, req: &Request) -> Value {
        if self.locked() {
            return json!({ "locked": true, "rows": [] });
        }
        let project = q(req, "project");
        let rows: Vec<Value> = self
            .connections()
            .iter()
            .filter(|c| !project.is_empty() && c.get("projectId") == Some(&json!(project)))
            .map(|c| {
                let id = text(c.get("id"));
                let t = with(&TESTS, |t| t.get(&id).cloned());
                json!({ "id": id, "label": c["label"], "tested": t.is_some(), "ok": t.as_ref().is_some_and(|t| t["ok"] == true),
                    "failed": t.as_ref().is_some_and(|t| t["ok"] == false), "detail": t.map(|t| t["detail"].clone()).unwrap_or(Value::Null) })
            })
            .collect();
        json!({ "locked": false, "rows": rows, "none": rows.is_empty() })
    }

    /// Un'operazione: prima l'anteprima da confermare, poi con il token
    fn native_operation(
        &self,
        conn: &str,
        op: Value,
        token: Option<&Value>,
        reload: Value,
    ) -> Result<Value> {
        let r = request(
            &[("id", conn)],
            json!({ "op": op, "token": token.cloned().unwrap_or(Value::Null) }),
        );
        let v = self.route("operation", &r)?;
        if token.is_none() {
            let count = v["count"].clone();
            let kind = text(op.get("op"));
            return Ok(json!({ "ok": true, "ui": {
                "confirm": { "title": "confirm.title", "text": if count.is_number() { json!({ "key": "confirm.count", "params": { "count": count } }) } else { json!("confirm.text") },
                    "code": v["preview"], "ok": "confirm.run", "variant": if v["dangerous"] == true || kind.starts_with("drop") || kind == "deleteMany" { "danger" } else { "primary" } },
                "then": { "method": "POST", "path": "/native/:op", "params": { "op": "operation" }, "body": { "conn": conn, "op": op, "token": v["token"], "reload": reload } } } }));
        }
        let kind = text(op.get("op"));
        let (key, params) = match kind.as_str() {
            "insertOne" | "insertMany" => ("done.inserted", json!({ "count": v["inserted"] })),
            "replaceOne" => (
                if js::truthy(v.get("modified")) {
                    "done.replaced"
                } else {
                    "done.unchanged"
                },
                json!({}),
            ),
            "deleteMany" => ("done.deleted", json!({ "count": v["deleted"] })),
            "dropCollection" => ("done.dropped", json!({ "name": op["collection"] })),
            "createCollection" => ("done.created", json!({ "name": op["collection"] })),
            "renameCollection" => ("done.renamed", json!({ "name": op["to"] })),
            "createIndex" => ("done.indexCreated", json!({ "name": v["index"] })),
            "dropIndex" => ("done.indexDropped", json!({ "name": op["name"] })),
            _ => ("done.updated", json!({ "count": v["modified"] })),
        };
        let mut ui = json!({ "close": true, "reload": reload, "toast": { "text": { "key": key, "params": params }, "kind": "success" } });
        if kind == "dropCollection" {
            ui["set"] = json!({ "coll": "" });
        }
        Ok(json!({ "ok": true, "ui": ui }))
    }

    fn native_shell(&self, b: &Value) -> Result<Value> {
        let conn = text(b.get("conn"));
        let code = text(b.get("code"));
        if code.trim().is_empty() {
            return Err(err(400, "code_required", json!({})));
        }
        let limit: f64 = text(b.get("limit"))
            .parse()
            .unwrap_or(f64::from(RESULT_LIMITS[1]));
        let body = json!({ "code": code, "database": b.get("db").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
            "limit": limit, "token": b.get("token").cloned().unwrap_or(Value::Null) });
        match self.route("shell", &request(&[("id", &conn)], body.clone())) {
            Ok(r) => {
                with(&HISTORY, |h| {
                    let l = h.entry(conn.clone()).or_default();
                    l.retain(|x| *x != code);
                    l.insert(0, code.clone());
                    l.truncate(HISTORY_MAX);
                });
                let kind = text(r.get("kind"));
                let (out, count) = match kind.as_str() {
                    "documents" => {
                        let docs = r["documents"].as_array().cloned().unwrap_or_default();
                        (
                            docs.iter().map(shell_text).collect::<Vec<_>>().join("\n"),
                            docs.len(),
                        )
                    }
                    "write" => (shell_text(&r["result"]), 0),
                    "use" => (String::new(), 0),
                    _ => (shell_text(&r["value"]), 0),
                };
                let res = json!({ "kind": kind, "text": out, "count": count, "docs": kind == "documents", "truncated": r["truncated"] == true,
                    "ms": r["ms"], "database": r["database"], "write": kind == "write" });
                with(&RESULTS, |m| m.insert(conn.clone(), res));
                let mut ui = json!({ "reload": ["result"] });
                if kind == "use" {
                    ui["set"] = json!({ "db": r["database"], "coll": "" });
                    ui["reload"] = json!(["result", "view"]);
                    ui["toast"] = json!({ "text": { "key": "result.use", "params": { "database": r["database"] } }, "kind": "success" });
                } else if kind == "write" {
                    ui["reload"] = json!(["result", "view", "docs"]);
                }
                Ok(json!({ "ok": true, "ui": ui }))
            }
            Err(e) if e.status == 428 && e.raw => {
                let p = e.body.clone().unwrap_or_default();
                let matches = p.get("matches").cloned().unwrap_or(Value::Null);
                let mut then = b.clone();
                then["token"] = p.get("token").cloned().unwrap_or(Value::Null);
                Ok(json!({ "ok": true, "ui": {
                    "confirm": { "title": "confirm.title",
                        "text": if matches.is_number() { json!({ "key": "confirm.count", "params": { "count": matches } }) } else { json!("confirm.text") },
                        "code": p.get("preview").cloned().unwrap_or_default(), "ok": "confirm.run",
                        "variant": if p.get("dangerous") == Some(&json!(true)) { "danger" } else { "primary" } },
                    "then": { "method": "POST", "path": "/native/:op", "params": { "op": "shell" }, "body": then } } }))
            }
            Err(e) => {
                let res = json!({ "kind": "error", "error": error_value(&e), "failed": true });
                with(&RESULTS, |m| m.insert(conn, res));
                Ok(json!({ "ok": false, "ui": { "reload": ["result"] } }))
            }
        }
    }

    /// I campi della finestra della connessione, nello stato
    fn conn_form(&self, c: Option<&Value>) -> Value {
        let p = c.map(|c| self.public_connection(c)).unwrap_or(json!({}));
        let s = |k: &str| {
            p.get(k)
                .filter(|v| !v.is_null())
                .map(|v| js::string(Some(v)))
                .unwrap_or_default()
        };
        json!({ "cId": s("id"), "cEdit": c.is_some(), "cLabel": s("label"), "cMode": if js::truthy(p.get("uri")) { "uri" } else { "fields" },
            "cUri": s("uri"), "cHost": if c.is_some() { s("host") } else { "127.0.0.1".into() }, "cPort": s("port"), "cUser": s("user"), "cPassword": "",
            "cHasPassword": js::truthy(p.get("hasPassword")), "cAuth": s("authSource"), "cDb": s("database"), "cTls": js::truthy(p.get("tls")),
            "cTlsInsecure": js::truthy(p.get("tlsInsecure")), "cTunnel": s("tunnel"), "cReadOnly": js::truthy(p.get("readOnly")),
            "cFolder": s("folder"), "cProject": s("projectId") })
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        self.require_vault()?;
        let b = &req.body;
        let s = |k: &str| text(b.get(k));
        let conn = s("conn");
        let coll_op = |kind: &str, extra: Value| -> Value {
            let mut op = json!({ "op": kind, "database": s("db"), "collection": s("coll") });
            if let (Some(o), Some(e)) = (op.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            op
        };
        match req.param("op") {
            "newConn" => {
                Ok(json!({ "ok": true, "ui": { "set": self.conn_form(None), "open": "conn" } }))
            }
            "editConn" => {
                let c = self.conn_or_404(&conn)?;
                Ok(json!({ "ok": true, "ui": { "set": self.conn_form(Some(&c)), "open": "conn" } }))
            }
            "saveConn" => {
                let uri = s("mode") == "uri";
                let label = s("label");
                let mut body = json!({ "label": label, "user": s("user"), "authSource": s("auth"), "database": s("database"),
                    "tls": b["tls"] == true, "tlsInsecure": b["tlsInsecure"] == true, "readOnly": b["readOnly"] == true,
                    "folder": s("folder"), "projectId": s("project") });
                if uri {
                    body["uri"] = json!(s("uri"));
                } else {
                    body["uri"] = json!("");
                    body["tunnel"] = json!(s("tunnel"));
                    body["host"] = json!(s("host"));
                    body["port"] = json!(s("port"));
                }
                if !s("password").is_empty() {
                    body["password"] = json!(s("password"));
                } else if b["clearPassword"] == true {
                    body["password"] = Value::Null;
                }
                let id = s("id");
                let saved = if b["edit"] == true {
                    self.route("updateConnection", &request(&[("id", &id)], body))?
                } else {
                    let slug: String = label
                        .to_lowercase()
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                        .collect::<String>()
                        .split('-')
                        .filter(|x| !x.is_empty())
                        .collect::<Vec<_>>()
                        .join("-");
                    let mut base = if slug.is_empty() {
                        "mongo".to_string()
                    } else {
                        slug.chars().take(40).collect()
                    };
                    if self.find_conn(Some(&json!(base))).is_some() {
                        let mut n = 2;
                        while self
                            .find_conn(Some(&json!(format!("{base}-{n}"))))
                            .is_some()
                        {
                            n += 1;
                        }
                        base = format!("{base}-{n}");
                    }
                    body["id"] = json!(base);
                    self.route("createConnection", &request(&[], body))?
                };
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["conns", "view"], "set": { "conn": saved["id"] },
                    "toast": { "text": { "key": "form.saved", "params": { "name": saved["label"] } }, "kind": "success" } } }),
                )
            }
            "deleteConn" => {
                self.route("deleteConnection", &request(&[("id", &conn)], Value::Null))?;
                Ok(
                    json!({ "ok": true, "ui": { "reload": ["conns"], "set": { "conn": "", "db": "", "coll": "" } } }),
                )
            }
            "testConn" => {
                let r = self.route("testConnection", &request(&[("id", &conn)], Value::Null));
                let (ok, detail) = match &r {
                    Ok(v) => (
                        true,
                        json!({ "key": "menu.testOk", "params": { "version": v["version"] } }),
                    ),
                    Err(e) => (false, error_value(e)),
                };
                with(&TESTS, |t| {
                    t.insert(conn.clone(), json!({ "ok": ok, "detail": detail.clone() }))
                });
                r?;
                Ok(
                    json!({ "ok": true, "ui": { "toast": { "text": detail, "kind": "success" }, "reload": ["view", "w"] } }),
                )
            }
            "saveFolder" => {
                let id = s("id");
                let body = json!({ "label": s("label") });
                if id.is_empty() {
                    self.route("createFolder", &request(&[], body))?;
                } else {
                    self.route("updateFolder", &request(&[("id", &id)], body))?;
                }
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["conns", "options"] } }))
            }
            "deleteFolder" => {
                self.route("deleteFolder", &request(&[("id", &s("id"))], Value::Null))?;
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["conns", "options"] } }))
            }
            "shell" => self.native_shell(b),
            "history" => {
                let list = with(&HISTORY, |h| h.get(&conn).cloned().unwrap_or_default());
                Ok(
                    json!({ "ok": true, "ui": { "set": { "history": list.iter().map(|c| json!({ "code": c, "line": one_line(c) })).collect::<Vec<_>>() }, "open": "history" } }),
                )
            }
            "operation" => {
                let op = b.get("op").cloned().unwrap_or(Value::Null);
                let reload = b.get("reload").cloned().unwrap_or(json!(["view", "docs"]));
                self.native_operation(
                    &conn,
                    op,
                    b.get("token").filter(|t| js::truthy(Some(t))),
                    reload,
                )
            }
            "openDoc" => {
                // il documento della pagina come testo da modificare (Extended JSON)
                let v = if b["new"] == true {
                    "{\n  \n}".to_string()
                } else {
                    let r = self.native_docs(&Request {
                        query: [
                            ("conn", conn.clone()),
                            ("db", s("db")),
                            ("coll", s("coll")),
                            ("filter", s("filter")),
                            ("projection", String::new()),
                            ("sort", s("sort")),
                            ("skip", s("skip")),
                            ("limit", s("limit")),
                        ]
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v))
                        .collect(),
                        ..request(&[], Value::Null)
                    });
                    let i = b["i"].as_u64().unwrap_or(u64::MAX) as usize;
                    let id = r["rows"]
                        .get(i)
                        .map(|x| x["idJson"].clone())
                        .ok_or_else(|| err(404, "document_not_found", json!({})))?;
                    let c = self.conn_or_404(&conn)?;
                    let one = self.find_documents(&c, Some(&json!(s("db"))), Some(&json!(s("coll"))),
                        &json!({ "filter": serde_json::to_string(&json!({ "_id": id })).unwrap_or_default(), "limit": 1, "count": false }), 1.0)?;
                    let d = one["documents"]
                        .get(0)
                        .cloned()
                        .ok_or_else(|| err(404, "document_not_found", json!({})))?;
                    serde_json::to_string_pretty(&d).unwrap_or_default()
                };
                let id = if b["new"] == true {
                    Value::Null
                } else {
                    serde_json::from_str::<Value>(&v)
                        .ok()
                        .and_then(|d| d.get("_id").cloned())
                        .unwrap_or(Value::Null)
                };
                Ok(
                    json!({ "ok": true, "ui": { "set": { "docText": v, "docId": id, "docNew": b["new"] == true }, "open": "doc" } }),
                )
            }
            "saveDoc" => {
                let textv = s("text");
                if b["new"] == true {
                    let parsed: Value = serde_json::from_str(&textv).map_err(|e| {
                        err(
                            400,
                            "json_invalid",
                            json!({ "what": "document", "error": e.to_string() }),
                        )
                    })?;
                    let op = if parsed.is_array() {
                        coll_op("insertMany", json!({ "documents": parsed }))
                    } else {
                        coll_op("insertOne", json!({ "document": parsed }))
                    };
                    self.native_operation(&conn, op, None, json!(["view", "docs"]))
                } else {
                    let op = coll_op("replaceOne", json!({ "id": b["id"], "document": textv }));
                    self.native_operation(&conn, op, None, json!(["docs"]))
                }
            }
            "deleteDoc" => self.native_operation(
                &conn,
                coll_op("deleteMany", json!({ "ids": [b["id"]] })),
                None,
                json!(["view", "docs"]),
            ),
            "dropCollection" => self.native_operation(
                &conn,
                coll_op("dropCollection", json!({})),
                None,
                json!(["view"]),
            ),
            "createCollection" => {
                let mut options = Map::new();
                if !s("validator").trim().is_empty() {
                    let v: Value = serde_json::from_str(&s("validator")).map_err(|e| {
                        err(
                            400,
                            "json_invalid",
                            json!({ "what": "validator", "error": e.to_string() }),
                        )
                    })?;
                    options.insert("validator".into(), v);
                }
                let op = json!({ "op": "createCollection", "database": s("db"), "collection": s("name"), "options": Value::Object(options) });
                self.native_operation(&conn, op, None, json!(["view"]))
            }
            "createIndex" => {
                let keys: Value = serde_json::from_str(&s("keys")).map_err(|e| {
                    err(
                        400,
                        "json_invalid",
                        json!({ "what": "keys", "error": e.to_string() }),
                    )
                })?;
                let mut options = Map::new();
                if !s("name").is_empty() {
                    options.insert("name".into(), json!(s("name")));
                }
                if b["unique"] == true {
                    options.insert("unique".into(), json!(true));
                }
                if b["sparse"] == true {
                    options.insert("sparse".into(), json!(true));
                }
                let op = coll_op(
                    "createIndex",
                    json!({ "keys": keys, "options": Value::Object(options) }),
                );
                self.native_operation(&conn, op, None, json!(["indexes", "structure"]))
            }
            "dropIndex" => self.native_operation(
                &conn,
                coll_op("dropIndex", json!({ "name": s("name") })),
                None,
                json!(["indexes", "structure"]),
            ),
            other => Err(err(404, "operation_invalid", json!({ "op": other }))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testi_di_supporto() {
        assert_eq!(size_text(0.0), "");
        assert_eq!(size_text(512.0), "512 B");
        assert_eq!(size_text(1536.0), "1.5 KB");
        assert_eq!(one_line("{\n  a: 1,\n  b: 2\n}"), "{ a: 1, b: 2 }");
        assert!(one_line(&"x ".repeat(200)).ends_with('…'));
        assert_eq!(
            shell_text(&json!({ "$oid": "65a0c0ffee0000000000abcd" })),
            "ObjectId(\"65a0c0ffee0000000000abcd\")"
        );
        let e = err(400, "json_invalid", json!({ "what": "filter" }));
        assert_eq!(error_value(&e)["code"], "mongo-client.json_invalid");
    }
}
