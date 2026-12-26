//! Interfaccia nativa del client HTTP (`ui.json`, `widget.json`): le viste mettono insieme le
//! rotte di sempre (sezioni, ambienti, utenze, richieste, invio) nella forma dei componenti. La
//! richiesta aperta si modifica nello stato della sezione (parametri e header come righe di
//! testo `nome: valore`, `#` all'inizio per disattivarla) e si invia o si salva da lì.

use crate::{Inner, arr, err, get};
use kelbo_ext::{Error, Request, Result, Value, js, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Ultima risposta per richiesta ("sezione/richiesta") e gruppi chiusi dell'albero
static RESPONSES: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);
static CLOSED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
const MAX_DEPTH: usize = 3;
const BODY_PREVIEW: usize = 400_000;

fn responses<T>(f: impl FnOnce(&mut HashMap<String, Value>) -> T) -> T {
    f(RESPONSES
        .lock()
        .expect("risposte")
        .get_or_insert_with(HashMap::new))
}

fn closed<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    f(CLOSED
        .lock()
        .expect("albero")
        .get_or_insert_with(HashSet::new))
}

/// Il testo di un valore, vuoto se manca (`v ?? ''`)
fn jstr(v: Option<&Value>) -> String {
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
        format!("http-client.{}", e.name)
    };
    json!({ "code": code, "params": e.params })
}

/// Righe di testo → coppie `{ name, value, enabled? }`; `sep` separa nome e valore
pub(crate) fn pairs_of(text: &str, sep: char) -> Vec<Value> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let t = l.trim_start();
            let (off, t) = match t.strip_prefix('#') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, t),
            };
            let (n, v) = t.split_once(sep).unwrap_or((t, ""));
            let mut m = json!({ "name": n.trim(), "value": v.trim() });
            if off {
                m["enabled"] = json!(false);
            }
            m
        })
        .collect()
}

/// Coppie → righe di testo
pub(crate) fn text_of(list: Option<&Value>, sep: &str) -> String {
    arr(list)
        .iter()
        .map(|p| {
            let off = if get(p, "enabled") == Some(&json!(false)) {
                "# "
            } else {
                ""
            };
            let v = jstr(get(p, "value"));
            if v.is_empty() {
                format!("{off}{}", jstr(get(p, "name")))
            } else {
                format!("{off}{}{sep}{v}", jstr(get(p, "name")))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn method_tone(m: &str) -> &'static str {
    match m {
        "GET" => "success",
        "POST" => "warning",
        "PUT" | "PATCH" => "accent",
        "DELETE" => "danger",
        _ => "neutral",
    }
}

fn status_tone(s: f64) -> &'static str {
    match s as u16 {
        200..=299 => "success",
        300..=399 => "accent",
        400..=499 => "warning",
        _ => "danger",
    }
}

fn size_text(n: f64) -> String {
    if n < 1024.0 {
        format!("{n:.0} B")
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else {
        format!("{:.1} MB", n / 1024.0 / 1024.0)
    }
}

impl Inner {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeSections" => Ok(self.native_sections(req)),
            "nativeSection" => Ok(self.native_section(req)),
            "nativeResponse" => Ok(responses(|r| {
                r.get(&format!("{}/{}", q(req, "sec"), q(req, "req")))
                    .cloned()
            })
            .unwrap_or(json!({ "none": true }))),
            "nativeUsers" => self.native_users(req),
            "nativeWidget" => Ok(self.native_widget(req)),
            "nativeOp" => self.native_op(req),
            "nativeProjects" => {
                let mut o = vec![json!({ "value": "", "label": "—" })];
                o.extend(
                    self.ctx
                        .projects(&[])
                        .into_iter()
                        .map(|p| json!({ "value": p.id, "label": p.label })),
                );
                Ok(json!({ "options": o }))
            }
            _ => return None,
        })
    }

    fn native_sections(&self, req: &Request) -> Value {
        let active = q(req, "sec");
        let current = q(req, "req");
        let list: Vec<Value> = self
            .sections()
            .iter()
            .map(|s| {
                let id = jstr(get(s, "id"));
                let open = id == active;
                let project = js::truthy(get(s, "projectId"))
                    .then(|| {
                        self.ctx
                            .project(&jstr(get(s, "projectId")))
                            .map(|p| p.label)
                    })
                    .flatten()
                    .unwrap_or_default();
                json!({ "id": id, "label": get(s, "label"), "project": project, "open": open,
                    "count": arr(get(s, "requests")).len().to_string(),
                    "rows": if open { self.tree_rows(s, current) } else { vec![] } })
            })
            .collect();
        json!({ "sections": list, "none": list.is_empty() })
    }

    /// L'albero della sezione: utenze (se ce ne sono), cartelle e richieste, con la profondità
    fn tree_rows(&self, s: &Value, current: &str) -> Vec<Value> {
        let sid = jstr(get(s, "id"));
        let users = arr(get(s, "userTypes"));
        let known: HashSet<String> = users.iter().map(|u| jstr(get(u, "id"))).collect();
        let user_of = |x: &Value| {
            let u = jstr(get(x, "userType"));
            if known.contains(&u) { u } else { String::new() }
        };
        let folders = arr(get(s, "folders"));
        let requests = arr(get(s, "requests"));
        let closed_set = closed(|c| c.clone());
        let mut rows = vec![];
        #[allow(clippy::too_many_arguments)]
        fn walk(
            rows: &mut Vec<Value>,
            folders: &[Value],
            requests: &[Value],
            user_of: &dyn Fn(&Value) -> String,
            sid: &str,
            uid: &str,
            parent: &str,
            depth: usize,
            closed: &HashSet<String>,
            current: &str,
        ) {
            for f in folders
                .iter()
                .filter(|f| user_of(f) == uid && jstr(get(f, "parent")) == parent)
            {
                let fid = jstr(get(f, "id"));
                let key = format!("{sid}|f|{fid}");
                let open = !closed.contains(&key);
                rows.push(json!({ "kind": "folder", "folder": true, "id": fid, "key": key, "label": get(f, "label"), "open": open,
                    "depth": depth.min(MAX_DEPTH), "user": uid }));
                if open {
                    walk(
                        rows,
                        folders,
                        requests,
                        user_of,
                        sid,
                        uid,
                        &fid,
                        depth + 1,
                        closed,
                        current,
                    );
                }
            }
            for r in requests
                .iter()
                .filter(|r| user_of(r) == uid && jstr(get(r, "folder")) == parent)
            {
                let id = jstr(get(r, "id"));
                let m = jstr(get(r, "method"));
                rows.push(json!({ "kind": "request", "request": true, "id": id, "label": get(r, "label"), "method": m,
                    "tone": method_tone(&m), "depth": depth.min(MAX_DEPTH), "active": id == current }));
            }
        }
        if users.is_empty() {
            walk(
                &mut rows,
                &folders,
                &requests,
                &user_of,
                &sid,
                "",
                "",
                0,
                &closed_set,
                current,
            );
            return rows;
        }
        let mut groups: Vec<(String, Value)> = users
            .iter()
            .map(|u| (jstr(get(u, "id")), u["label"].clone()))
            .collect();
        groups.push((String::new(), Value::Null));
        for (uid, label) in groups {
            let has = folders
                .iter()
                .chain(requests.iter())
                .any(|x| user_of(x) == uid);
            if uid.is_empty() && !has {
                continue;
            }
            let key = format!("{sid}|u|{uid}");
            let open = !closed_set.contains(&key);
            rows.push(json!({ "kind": "user", "userHead": true, "id": uid, "key": key, "label": label, "noUser": uid.is_empty(), "open": open, "depth": 0 }));
            if open {
                walk(
                    &mut rows,
                    &folders,
                    &requests,
                    &user_of,
                    &sid,
                    &uid,
                    "",
                    1,
                    &closed_set,
                    current,
                );
            }
        }
        rows
    }

    fn native_section(&self, req: &Request) -> Value {
        let Ok(s) = self.find_section(Some(&json!(q(req, "sec")))) else {
            return json!({ "none": true });
        };
        let active = jstr(get(&s, "activeEnvironment"));
        let mut envs = vec![json!({ "value": "", "label": "—" })];
        envs.extend(
            arr(get(&s, "environments"))
                .iter()
                .map(|e| json!({ "value": get(e, "id"), "label": get(e, "label") })),
        );
        let mut users = vec![json!({ "value": "", "label": "—" })];
        users.extend(
            arr(get(&s, "userTypes"))
                .iter()
                .map(|u| json!({ "value": get(u, "id"), "label": get(u, "label") })),
        );
        let mut folders = vec![json!({ "value": "", "label": "—" })];
        folders.extend(
            arr(get(&s, "folders"))
                .iter()
                .map(|f| json!({ "value": get(f, "id"), "label": get(f, "label") })),
        );
        let env = arr(get(&s, "environments"))
            .into_iter()
            .find(|e| jstr(get(e, "id")) == active);
        let vars: Vec<Value> = {
            let mut m: Vec<(String, String, bool)> = arr(get(&s, "variables"))
                .iter()
                .map(|v| (jstr(get(v, "name")), jstr(get(v, "value")), false))
                .collect();
            m.insert(0, ("baseUrl".into(), jstr(get(&s, "baseUrl")), false));
            if let Some(e) = &env {
                if js::truthy(get(e, "baseUrl")) {
                    m[0] = ("baseUrl".into(), jstr(get(e, "baseUrl")), true);
                }
                for v in arr(get(e, "variables")) {
                    let n = jstr(get(&v, "name"));
                    let val = jstr(get(&v, "value"));
                    match m.iter_mut().find(|x| x.0 == n) {
                        Some(x) => *x = (n, val, true),
                        None => m.push((n, val, true)),
                    }
                }
            }
            m.into_iter()
                .map(|(n, v, e)| json!({ "name": n, "value": v, "env": e }))
                .collect()
        };
        let project = js::truthy(get(&s, "projectId"))
            .then(|| self.ctx.project(&jstr(get(&s, "projectId"))))
            .flatten();
        let r = arr(get(&s, "requests"))
            .into_iter()
            .find(|r| jstr(get(r, "id")) == q(req, "req"));
        json!({ "id": s["id"], "label": s["label"], "env": active, "envs": envs, "hasEnvs": envs.len() > 1, "users": users, "folders": folders,
            "vars": vars, "baseUrl": get(&s, "baseUrl"), "hasProject": project.is_some(), "project": project.map(|p| p.label),
            "request": r.as_ref().map(|r| json!({ "id": r["id"], "label": r["label"], "method": r["method"] })).unwrap_or(Value::Null),
            "envList": arr(get(&s, "environments")).iter().map(|e| json!({ "id": e["id"], "label": e["label"], "active": jstr(get(e, "id")) == active })).collect::<Vec<_>>() })
    }

    fn native_users(&self, req: &Request) -> Result<Value> {
        let sid = q(req, "sec");
        let Ok(s) = self.find_section(Some(&json!(sid))) else {
            return Ok(json!({ "rows": [] }));
        };
        let st = self
            .route("authState", &request(&[("id", sid)], Value::Null))
            .unwrap_or(json!({ "users": [] }));
        let rows: Vec<Value> = arr(get(&s, "userTypes"))
            .iter()
            .map(|u| {
                let id = jstr(get(u, "id"));
                let a = st["users"].as_array().into_iter().flatten().find(|x| jstr(get(x, "id")) == id).cloned().unwrap_or(json!({}));
                let ty = jstr(u.get("auth").and_then(|a| a.get("type")));
                let ty = if ty.is_empty() { "none".to_string() } else { ty };
                let tokened = !(ty == "none" || ty == "basic");
                json!({ "id": id, "label": u["label"], "type": ty, "typeKey": format!("auth.{ty}"),
                    "tokened": tokened, "manual": ty == "manual", "canLogin": ty == "login" || ty == "oauth",
                    "hasToken": a["hasToken"] == true && a["expired"] != true, "expired": a["expired"] == true,
                    "expiresAt": a.get("expiresAt").cloned().unwrap_or(Value::Null), "pending": js::truthy(a.get("pendingLogin")) })
            })
            .collect();
        Ok(
            json!({ "rows": rows, "none": rows.is_empty(), "vault": st.get("vault").cloned().unwrap_or(Value::Null) }),
        )
    }

    fn native_widget(&self, req: &Request) -> Value {
        let project = q(req, "project");
        let rows: Vec<Value> = self
            .sections()
            .iter()
            .filter(|s| !project.is_empty() && jstr(get(s, "projectId")) == project)
            .flat_map(|s| {
                let sid = jstr(get(s, "id"));
                arr(get(s, "requests"))
                    .into_iter()
                    .take(8)
                    .map(move |r| {
                        let id = jstr(get(&r, "id"));
                        let last = responses(|x| x.get(&format!("{sid}/{id}")).cloned());
                        let m = jstr(get(&r, "method"));
                        json!({ "sec": sid, "id": id, "label": r["label"], "method": m, "tone": method_tone(&m),
                            "status": last.as_ref().map(|l| l["statusText"].clone()).unwrap_or(Value::Null),
                            "statusTone": last.as_ref().map(|l| l["tone"].clone()).unwrap_or(json!("neutral")) })
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        json!({ "rows": rows, "none": rows.is_empty() })
    }

    /// La richiesta dallo stato della finestra
    fn draft(b: &Value) -> Value {
        let s = |k: &str| jstr(get(b, k));
        let mut r = json!({ "label": s("label"), "method": s("method"), "url": s("url"), "bodyType": s("bodyType"), "body": s("body"),
            "query": pairs_of(&s("query"), '='), "headers": pairs_of(&s("headers"), ':') });
        if js::truthy(get(b, "userType")) {
            r["userType"] = json!(s("userType"));
        } else {
            r["userType"] = Value::Null;
        }
        if s("bodyType") == "file" {
            r["file"] = json!(s("file"));
        }
        if s("bodyType") == "form" {
            r["form"] = json!(
                pairs_of(&s("form"), '=')
                    .into_iter()
                    .map(|mut p| {
                        if let Some(v) = p["value"].as_str().and_then(|v| v.strip_prefix('@')) {
                            p["value"] = json!(v);
                            p["type"] = json!("file");
                        }
                        p
                    })
                    .collect::<Vec<_>>()
            );
        }
        r
    }

    fn open_reply(r: &Value) -> Value {
        let form = arr(get(r, "form"))
            .iter()
            .map(|f| {
                let v = jstr(get(f, "value"));
                let v = if get(f, "type") == Some(&json!("file")) {
                    format!("@{v}")
                } else {
                    v
                };
                let off = if get(f, "enabled") == Some(&json!(false)) {
                    "# "
                } else {
                    ""
                };
                format!("{off}{}={v}", jstr(get(f, "name")))
            })
            .collect::<Vec<_>>()
            .join("\n");
        json!({ "req": r["id"], "rLabel": r["label"], "rMethod": r["method"], "rUrl": r["url"], "rBodyType": r["bodyType"], "rBody": r["body"],
            "rQuery": text_of(get(r, "query"), "="), "rHeaders": text_of(get(r, "headers"), ": "), "rUser": jstr(get(r, "userType")),
            "rFile": jstr(get(r, "file")), "rForm": form, "rFolder": jstr(get(r, "folder")) })
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let s = |k: &str| jstr(get(b, k));
        let sec = s("sec");
        match req.param("op") {
            "select" => {
                let env = self
                    .find_section(Some(&json!(sec)))
                    .map(|x| jstr(get(&x, "activeEnvironment")))
                    .unwrap_or_default();
                Ok(json!({ "ok": true, "ui": { "set": { "sec": sec, "req": "", "env": env } } }))
            }
            "toggle" => {
                let key = s("key");
                closed(|c| {
                    if !c.remove(&key) {
                        c.insert(key);
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["sections"] } }))
            }
            "open" => {
                let sx = self.find_section(Some(&json!(sec)))?;
                let r = arr(get(&sx, "requests"))
                    .into_iter()
                    .find(|r| jstr(get(r, "id")) == s("id"))
                    .ok_or_else(|| err(404, "request_not_found", json!({ "id": s("id") })))?;
                let mut set = Self::open_reply(&r);
                set["sec"] = json!(sec);
                Ok(json!({ "ok": true, "ui": { "set": set } }))
            }
            "newRequest" => {
                let mut body =
                    json!({ "label": s("label"), "method": "GET", "url": "{{baseUrl}}/" });
                if js::truthy(get(b, "userType")) {
                    body["userType"] = json!(s("userType"));
                }
                if js::truthy(get(b, "folder")) {
                    body["folder"] = json!(s("folder"));
                }
                if let Some(m) = get(b, "method").filter(|m| js::truthy(Some(m))) {
                    body["method"] = m.clone();
                }
                if let Some(u) = get(b, "url").filter(|m| js::truthy(Some(m))) {
                    body["url"] = u.clone();
                }
                let r = self.route("createRequest", &request(&[("id", &sec)], body))?;
                let mut set = Self::open_reply(&r);
                set["sec"] = json!(sec);
                Ok(
                    json!({ "ok": true, "ui": { "set": set, "close": true, "reload": ["sections"] } }),
                )
            }
            "save" => {
                let mut body = Self::draft(b);
                body["folder"] = if js::truthy(get(b, "folder")) {
                    json!(s("folder"))
                } else {
                    Value::Null
                };
                self.route(
                    "updateRequest",
                    &request(&[("id", &sec), ("rid", &s("id"))], body),
                )?;
                Ok(
                    json!({ "ok": true, "ui": { "reload": ["sections", "section"], "toast": { "text": { "key": "editor.saved", "params": { "name": s("label") } }, "kind": "success" } } }),
                )
            }
            "duplicate" => {
                let mut body = Self::draft(b);
                body["label"] = json!(format!("{} (2)", s("label")));
                if js::truthy(get(b, "folder")) {
                    body["folder"] = json!(s("folder"));
                }
                let r = self.route("createRequest", &request(&[("id", &sec)], body))?;
                let mut set = Self::open_reply(&r);
                set["sec"] = json!(sec);
                Ok(json!({ "ok": true, "ui": { "set": set, "reload": ["sections"] } }))
            }
            "sendSaved" => {
                let sx = self.find_section(Some(&json!(sec)))?;
                let r = arr(get(&sx, "requests"))
                    .into_iter()
                    .find(|r| jstr(get(r, "id")) == s("id"))
                    .ok_or_else(|| err(404, "request_not_found", json!({ "id": s("id") })))?;
                let mut body = Self::open_reply(&r);
                let m = body.as_object_mut().expect("oggetto");
                let mut b2 = json!({ "sec": sec, "id": s("id") });
                for (k, v) in [
                    ("label", "rLabel"),
                    ("method", "rMethod"),
                    ("url", "rUrl"),
                    ("bodyType", "rBodyType"),
                    ("body", "rBody"),
                    ("query", "rQuery"),
                    ("headers", "rHeaders"),
                    ("userType", "rUser"),
                    ("file", "rFile"),
                    ("form", "rForm"),
                ] {
                    b2[k] = m.remove(v).unwrap_or(Value::Null);
                }
                let mut r2 = request(&[("op", "send")], b2);
                r2.query = req.query.clone();
                self.native_op(&r2)?;
                Ok(json!({ "ok": true, "ui": { "reload": ["w"] } }))
            }
            "deleteRequest" => {
                self.route(
                    "deleteRequest",
                    &request(&[("id", &sec), ("rid", &s("id"))], Value::Null),
                )?;
                Ok(json!({ "ok": true, "ui": { "set": { "req": "" }, "reload": ["sections"] } }))
            }
            "send" => {
                let r = Self::draft(b);
                let key = format!("{sec}/{}", s("id"));
                let res = match self.route(
                    "send",
                    &request(&[], json!({ "section": sec, "request": r })),
                ) {
                    Ok(v) => {
                        let status = v["status"].as_f64().unwrap_or(0.0);
                        let raw = jstr(get(&v, "body"));
                        let pretty = if v["json"] == true {
                            serde_json::from_str::<Value>(&raw)
                                .ok()
                                .and_then(|j| serde_json::to_string_pretty(&j).ok())
                                .unwrap_or(raw.clone())
                        } else {
                            raw.clone()
                        };
                        let body = if pretty.len() > BODY_PREVIEW {
                            format!("{}…", pretty.chars().take(BODY_PREVIEW).collect::<String>())
                        } else {
                            pretty
                        };
                        let headers: Vec<Value> = v["headers"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|h| json!({ "name": h[0], "value": h[1] }))
                            .collect();
                        json!({ "ok": true, "status": status, "statusText": format!("{} {}", status, jstr(get(&v, "statusText"))).trim().to_string(),
                            "tone": status_tone(status), "ms": format!("{:.0} ms", v["ms"].as_f64().unwrap_or(0.0)), "size": size_text(v["size"].as_f64().unwrap_or(0.0)),
                            "url": v["url"], "user": v["user"], "body": body, "headers": headers, "headerCount": headers.len(),
                            "binary": v["binary"] == true, "truncated": v["truncated"] == true, "empty": raw.is_empty() })
                    }
                    Err(e) => {
                        json!({ "failed": true, "error": error_value(&e), "tone": "danger", "statusText": "—" })
                    }
                };
                responses(|m| m.insert(key, res));
                Ok(json!({ "ok": true, "ui": { "reload": ["response"] } }))
            }
            "setEnv" => {
                let body = json!({ "id": if s("env").is_empty() { Value::Null } else { json!(s("env")) } });
                self.route("setActiveEnvironment", &request(&[("id", &sec)], body))?;
                Ok(json!({ "ok": true, "ui": { "reload": ["section"] } }))
            }
            "editSection" => {
                let set = if sec.is_empty() {
                    json!({ "sId": "", "sLabel": "", "sBase": "", "sVars": "", "sProject": "" })
                } else {
                    let sx = self.find_section(Some(&json!(sec)))?;
                    json!({ "sId": sec, "sLabel": sx["label"], "sBase": jstr(get(&sx, "baseUrl")), "sVars": text_of(get(&sx, "variables"), "="),
                        "sProject": jstr(get(&sx, "projectId")) })
                };
                Ok(json!({ "ok": true, "ui": { "set": set, "open": "section" } }))
            }
            "saveSection" => {
                let body = json!({ "label": s("label"), "baseUrl": s("baseUrl"), "variables": pairs_of(&s("vars"), '='),
                    "projectId": if s("project").is_empty() { Value::Null } else { json!(s("project")) } });
                let id = s("id");
                let saved = if id.is_empty() {
                    self.route("createSection", &request(&[], body))?
                } else {
                    self.route("updateSection", &request(&[("id", &id)], body))?
                };
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "set": { "sec": saved["id"], "env": jstr(get(&saved, "activeEnvironment")) }, "reload": ["sections", "section"] } }),
                )
            }
            "deleteSection" => {
                self.route("deleteSection", &request(&[("id", &s("id"))], Value::Null))?;
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "set": { "sec": "", "req": "" }, "reload": ["sections"] } }),
                )
            }
            "editEnv" => {
                let sx = self.find_section(Some(&json!(sec)))?;
                let e = arr(get(&sx, "environments"))
                    .into_iter()
                    .find(|e| jstr(get(e, "id")) == s("id"));
                let set = match e {
                    Some(e) => {
                        json!({ "eId": e["id"], "eLabel": e["label"], "eBase": jstr(get(&e, "baseUrl")), "eVars": text_of(get(&e, "variables"), "=") })
                    }
                    None => json!({ "eId": "", "eLabel": "", "eBase": "", "eVars": "" }),
                };
                Ok(json!({ "ok": true, "ui": { "set": set, "open": "env" } }))
            }
            "saveEnv" => {
                let body = json!({ "label": s("label"), "baseUrl": s("baseUrl"), "variables": pairs_of(&s("vars"), '=') });
                let id = s("id");
                let saved = if id.is_empty() {
                    self.route("createEnvironment", &request(&[("id", &sec)], body))?
                } else {
                    self.route(
                        "updateEnvironment",
                        &request(&[("id", &sec), ("eid", &id)], body),
                    )?
                };
                if id.is_empty() {
                    let _ = self.route(
                        "setActiveEnvironment",
                        &request(&[("id", &sec)], json!({ "id": saved["id"] })),
                    );
                }
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["section"] } }))
            }
            "deleteEnv" => {
                self.route(
                    "deleteEnvironment",
                    &request(&[("id", &sec), ("eid", &s("id"))], Value::Null),
                )?;
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": ["section"] } }))
            }
            "editFolder" => {
                let set = if s("id").is_empty() {
                    json!({ "fId": "", "fLabel": "", "fUser": s("userType"), "fParent": s("parent") })
                } else {
                    let sx = self.find_section(Some(&json!(sec)))?;
                    let f = Self::folder_or_404(&sx, &json!(s("id")))?;
                    json!({ "fId": f["id"], "fLabel": f["label"], "fUser": jstr(get(&f, "userType")), "fParent": jstr(get(&f, "parent")) })
                };
                Ok(json!({ "ok": true, "ui": { "set": set, "open": "folder" } }))
            }
            "saveFolder" => {
                let mut body = json!({ "label": s("label") });
                if s("id").is_empty() {
                    if js::truthy(get(b, "userType")) {
                        body["userType"] = json!(s("userType"));
                    }
                    if js::truthy(get(b, "parent")) {
                        body["parent"] = json!(s("parent"));
                    }
                    self.route("createFolder", &request(&[("id", &sec)], body))?;
                } else {
                    self.route(
                        "updateFolder",
                        &request(&[("id", &sec), ("fid", &s("id"))], body),
                    )?;
                }
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["sections", "section"] } }),
                )
            }
            "deleteFolder" => {
                self.route(
                    "deleteFolder",
                    &request(&[("id", &sec), ("fid", &s("id"))], Value::Null),
                )?;
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["sections", "section"] } }),
                )
            }
            "editUser" => {
                let set = if s("id").is_empty() {
                    json!({ "uId": "", "uLabel": "", "uType": "manual", "uUsername": "", "uPassword": "", "uHasPassword": false, "uUrl": "", "uMethod": "POST",
                        "uContentType": "json", "uBody": "", "uTokenPath": "", "uExpiresPath": "", "uIssuer": "", "uClientId": "", "uScope": "", "uFlow": "pkce", "uRedirect": "http://127.0.0.1:8765/callback", "uHeader": "", "uFormat": "" })
                } else {
                    let sx = self.find_section(Some(&json!(sec)))?;
                    let u = Self::user_or_404(&sx, &json!(s("id")))?;
                    let a = u.get("auth").cloned().unwrap_or(json!({}));
                    let f = |k: &str| jstr(get(&a, k));
                    json!({ "uId": u["id"], "uLabel": u["label"], "uType": if f("type").is_empty() { "none".into() } else { f("type") },
                        "uUsername": f("username"), "uPassword": "", "uHasPassword": js::truthy(get(&a, "hasPassword")) || js::truthy(get(&a, "password")),
                        "uUrl": f("url"), "uMethod": if f("method").is_empty() { "POST".into() } else { f("method") }, "uContentType": if f("contentType").is_empty() { "json".into() } else { f("contentType") },
                        "uBody": f("body"), "uTokenPath": f("tokenPath"), "uExpiresPath": f("expiresPath"), "uIssuer": f("issuer"), "uClientId": f("clientId"),
                        "uScope": f("scope"), "uFlow": if f("flow").is_empty() { "pkce".into() } else { f("flow") }, "uRedirect": if f("redirectUri").is_empty() { "http://127.0.0.1:8765/callback".into() } else { f("redirectUri") }, "uHeader": jstr(get(&u, "header")), "uFormat": jstr(get(&u, "format")) })
                };
                Ok(json!({ "ok": true, "ui": { "set": set, "open": "user" } }))
            }
            "saveUser" => {
                let ty = s("type");
                // i campi che la finestra non mostra restano quelli salvati (i segreti li tiene build_user)
                let mut auth = self
                    .find_section(Some(&json!(sec)))
                    .ok()
                    .and_then(|sx| Self::user_or_404(&sx, &json!(s("id"))).ok())
                    .and_then(|u| u.get("auth").cloned())
                    .filter(|a| jstr(get(a, "type")) == ty && a.is_object())
                    .unwrap_or(json!({ "type": ty }));
                if let Some(m) = auth.as_object_mut() {
                    m.remove("password");
                    m.remove("clientSecret");
                }
                let keep = |a: &mut Value, keys: &[&str]| {
                    for k in keys {
                        a[*k] = json!(jstr(get(b, k)));
                    }
                };
                match ty.as_str() {
                    "basic" => keep(&mut auth, &["username"]),
                    "login" => keep(
                        &mut auth,
                        &[
                            "username",
                            "url",
                            "method",
                            "contentType",
                            "body",
                            "tokenPath",
                            "expiresPath",
                        ],
                    ),
                    "oauth" => keep(
                        &mut auth,
                        &["issuer", "clientId", "scope", "flow", "redirectUri"],
                    ),
                    _ => {}
                }
                if (ty == "basic" || ty == "login") && !s("password").is_empty() {
                    auth["password"] = json!(s("password"));
                }
                let mut body = json!({ "label": s("label"), "auth": auth });
                if !s("header").is_empty() {
                    body["header"] = json!(s("header"));
                }
                if !s("format").is_empty() {
                    body["format"] = json!(s("format"));
                }
                let id = s("id");
                if id.is_empty() {
                    self.route("createUserType", &request(&[("id", &sec)], body))?;
                } else {
                    self.route(
                        "updateUserType",
                        &request(&[("id", &sec), ("uid", &id)], body),
                    )?;
                }
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["sections", "section", "users"] } }),
                )
            }
            "deleteUser" => {
                self.route(
                    "deleteUserType",
                    &request(&[("id", &sec), ("uid", &s("id"))], Value::Null),
                )?;
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["sections", "section", "users"] } }),
                )
            }
            "setToken" => {
                let mut body = json!({ "token": s("token") });
                if !s("expiresAt").is_empty() {
                    body["expiresAt"] = json!(s("expiresAt"));
                }
                self.route(
                    "setToken",
                    &request(&[("id", &sec), ("uid", &s("id"))], body),
                )?;
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["users"], "set": { "tokenText": "" },
                    "toast": { "text": "token.saved", "kind": "success" } } }),
                )
            }
            "forgetToken" => {
                self.route(
                    "forgetToken",
                    &request(&[("id", &sec), ("uid", &s("id"))], Value::Null),
                )?;
                Ok(json!({ "ok": true, "ui": { "reload": ["users"] } }))
            }
            "login" => {
                let r = self.route(
                    "login",
                    &request(&[("id", &sec), ("uid", &s("id"))], Value::Null),
                )?;
                let pending = js::truthy(get(&r, "pendingLogin"));
                Ok(json!({ "ok": true, "ui": { "reload": ["users"],
                    "toast": { "text": if pending { "users.loginOpened" } else { "users.loggedIn" }, "kind": "success" } } }))
            }
            "discover" => {
                let r = self.route("discoverRoutes", &request(&[("id", &sec)], Value::Null))?;
                let rows: Vec<Value> = r["routes"].as_array().into_iter().flatten().map(|x| {
                    let m = jstr(get(x, "method"));
                    let method = if m == "ALL" { "GET".to_string() } else { m.clone() };
                    json!({ "method": m, "send": method, "tone": method_tone(&m), "path": x["path"], "url": format!("{{{{baseUrl}}}}{}", jstr(get(x, "path"))),
                        "where": format!("{}:{}", jstr(get(x, "file")), x["line"]), "complete": x["complete"] == true })
                }).collect();
                Ok(json!({ "ok": true, "ui": { "set": { "routes": rows }, "open": "routes" } }))
            }
            other => Err(err(404, "request_not_found", json!({ "id": other }))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn righe_e_coppie() {
        let p = pairs_of(
            "Accept: application/json\n# X-Debug: 1\n\nAuthorization: Bearer {{token}}",
            ':',
        );
        assert_eq!(p.len(), 3);
        assert_eq!(
            p[0],
            json!({ "name": "Accept", "value": "application/json" })
        );
        assert_eq!(
            p[1],
            json!({ "name": "X-Debug", "value": "1", "enabled": false })
        );
        assert_eq!(
            text_of(Some(&json!(p)), ": "),
            "Accept: application/json\n# X-Debug: 1\nAuthorization: Bearer {{token}}"
        );
        let q = pairs_of("page=2\nq=a=b", '=');
        assert_eq!(q[1], json!({ "name": "q", "value": "a=b" }));
        assert_eq!(status_tone(204.0), "success");
        assert_eq!(status_tone(404.0), "warning");
        assert_eq!(method_tone("DELETE"), "danger");
        assert_eq!(size_text(2048.0), "2.0 KB");
    }
}
