//! La sezione nativa di Kelbo 3 (ui.json): i mock con quello che si mostra (porta, stato, rotte
//! con i loro colori, registro delle chiamate e dettaglio di una), e le azioni che rispondono con
//! il messaggio e le sorgenti da ricaricare. Le regole restano quelle delle rotte di sempre.

use crate::MockServer;
use kelbo_ext::{Error, Extension, Request, Result, Value, js, json};
use serde_json::Map;
use std::collections::HashMap;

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

fn method_tone(m: &str) -> &'static str {
    match m {
        "GET" => "success",
        "POST" => "accent",
        "PUT" | "PATCH" => "warning",
        "DELETE" => "danger",
        _ => "muted",
    }
}

fn status_tone(s: f64) -> &'static str {
    if s >= 500.0 {
        "danger"
    } else if s >= 400.0 {
        "warning"
    } else if s >= 300.0 {
        "accent"
    } else {
        "success"
    }
}

fn reply(toast: Option<Value>, extra: Map<String, Value>) -> Value {
    let mut ui = Map::new();
    if let Some(t) = toast {
        ui.insert("toast".into(), t);
    }
    ui.insert("reload".into(), json!(["view"]));
    ui.extend(extra);
    json!({ "ok": true, "ui": ui })
}

fn toast(key: &str, params: Value) -> Value {
    json!({ "text": { "key": key, "params": params }, "kind": "success" })
}

impl MockServer {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeView" => self.native_view(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn native_view(&self, req: &Request) -> Result<Value> {
        let lang = req.query("lang").unwrap_or("it");
        let list = match self.route("list", &request(&[], json!({})))? {
            Value::Array(a) => a,
            _ => vec![],
        };
        let mocks: Vec<Value> = list
            .iter()
            .map(|m| {
                let running = m["running"] == true;
                json!({
                    "id": m["id"], "label": m["label"], "port": format!(":{}", js::string(m.get("port"))),
                    "running": running, "tone": if running { "success" } else { "muted" },
                })
            })
            .collect();
        let sel = req.query("mock").unwrap_or("");
        let Some(m) = list.iter().find(|m| m["id"] == sel) else {
            return Ok(json!({ "mocks": mocks, "mock": null, "call": null }));
        };
        let now = kelbo_ext::now_ms();
        let running = m["running"] == true;
        let routes_raw = m["routes"].as_array().cloned().unwrap_or_default();
        let n = routes_raw.len();
        let routes: Vec<Value> = routes_raw
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let method = js::string_or_empty(r.get("method"));
                let status = r["status"].as_f64().unwrap_or(0.0);
                let body = js::string_or_empty(r.get("body"));
                let none = r["bodyType"] == "none" || body.is_empty();
                let preview: String = body.chars().take(80).collect();
                let delay = r["delayMs"].as_f64().unwrap_or(0.0);
                let headers = r["headers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|h| format!("{}: {}", js::string_or_empty(h.get("name")), js::string_or_empty(h.get("value"))))
                    .collect::<Vec<_>>()
                    .join("\n");
                json!({
                    "id": r["id"], "index": i, "first": i == 0, "last": i + 1 == n,
                    "method": method, "any": method == "ANY", "methodTone": method_tone(&method),
                    "path": r["path"], "label": js::string_or_empty(r.get("label")),
                    "status": js::string(r.get("status")), "statusTone": status_tone(status),
                    "noBody": none, "preview": preview.replace('\n', " "),
                    "delay": if delay > 0.0 { json!(delay as i64) } else { json!("") },
                    "hasDelay": delay > 0.0,
                    // i campi della finestra di modifica
                    "edit": {
                        "rId": r["id"], "rFrom": "", "rMethod": method, "rPath": r["path"],
                        "rStatus": js::string(r.get("status")), "rDelay": format!("{}", delay as i64),
                        "rLabel": js::string_or_empty(r.get("label")), "rHeaders": headers,
                        "rBodyType": r.get("bodyType").cloned().unwrap_or(json!("json")), "rBody": body,
                    },
                })
            })
            .collect();
        let id = js::string(m.get("id"));
        let calls_raw = match self.route("calls", &request(&[("id", &id)], json!({}))) {
            Ok(v) => v["calls"].as_array().cloned().unwrap_or_default(),
            Err(_) => vec![],
        };
        let unmatched = calls_raw
            .iter()
            .filter(|c| !js::truthy(c.get("route")) && c["preflight"] != true)
            .count();
        let only = req.query("unmatched") == Some("true");
        let calls: Vec<Value> = calls_raw
            .iter()
            .rev()
            .filter(|c| !only || (!js::truthy(c.get("route")) && c["preflight"] != true))
            .map(|c| {
                let method = js::string_or_empty(c.get("method"));
                let ms = kelbo_ext::ms_from_iso(c["time"].as_str().unwrap_or("")).unwrap_or(0);
                let tag = if c["preflight"] == true {
                    "calls.preflight"
                } else if !js::truthy(c.get("route")) {
                    "calls.noMatch"
                } else {
                    ""
                };
                json!({
                    "id": js::string(c.get("id")), "time": kelbo_ext::time_text(ms, lang, false),
                    "method": method, "methodTone": method_tone(&method), "path": c["path"],
                    "status": js::string(c.get("status")), "statusTone": status_tone(c["status"].as_f64().unwrap_or(0.0)),
                    "tag": tag, "tagTone": if tag == "calls.noMatch" { "warning" } else { "muted" },
                })
            })
            .collect();
        let call = req
            .query("call")
            .and_then(|cid| calls_raw.iter().find(|c| js::string(c.get("id")) == cid))
            .map(|c| self.call_view(c, &routes_raw, lang));
        let started = kelbo_ext::ms_from_iso(m["startedAt"].as_str().unwrap_or("")).unwrap_or(now);
        Ok(json!({
            "mocks": mocks,
            "mock": {
                "id": m["id"], "label": m["label"], "running": running,
                "tone": if running { "success" } else { "muted" },
                "url": format!("http://127.0.0.1:{}", js::string(m.get("port"))),
                "cors": m["cors"] == true, "uptime": if running { kelbo_ext::uptime_text(now - started) } else { String::new() },
                "routes": routes, "routeCount": n, "calls": calls, "callCount": calls_raw.len(),
                "unmatched": unmatched,
                "edit": { "mId": m["id"], "mLabel": m["label"], "mPort": js::string(m.get("port")), "mCors": m["cors"] == true },
            },
            "call": call,
        }))
    }

    fn call_view(&self, c: &Value, routes: &[Value], lang: &str) -> Value {
        let method = js::string_or_empty(c.get("method"));
        let ms = kelbo_ext::ms_from_iso(c["time"].as_str().unwrap_or("")).unwrap_or(0);
        let route_id = c.get("route").filter(|r| js::truthy(Some(r)));
        let outcome = if c["preflight"] == true {
            "preflight"
        } else if route_id.is_some_and(|r| routes.iter().any(|x| x.get("id") == Some(r))) {
            "matched"
        } else if route_id.is_some() {
            "gone"
        } else {
            "unmatched"
        };
        let pairs = |v: &Value| -> Vec<Value> {
            v.as_array()
                .into_iter()
                .flatten()
                .map(|p| match p {
                    Value::Array(a) => json!({ "name": js::string(a.first()), "value": js::string(a.get(1)) }),
                    o => json!({ "name": js::string_or_empty(o.get("name")), "value": js::string_or_empty(o.get("value")) }),
                })
                .collect()
        };
        let b = &c["body"];
        let kind = js::string_or_empty(b.get("kind"));
        let size = b["size"].as_f64().unwrap_or(0.0);
        let mut text = js::string_or_empty(b.get("text"));
        if kind == "json"
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            text = serde_json::to_string_pretty(&v).unwrap_or(text);
        }
        let any = !["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]
            .contains(&method.as_str());
        json!({
            "id": js::string(c.get("id")), "method": method, "methodTone": method_tone(&method),
            "path": c["path"], "status": js::string(c.get("status")),
            "statusTone": status_tone(c["status"].as_f64().unwrap_or(0.0)),
            "time": kelbo_ext::time_text(ms, lang, true), "ms": js::string(c.get("ms")),
            "outcome": outcome, "routeLabel": js::string_or_empty(c.get("routeLabel")),
            "query": pairs(&c["query"]), "headers": pairs(&c["headers"]),
            "bodyKind": kind, "bodyText": text, "size": kelbo_ext::bytes_text(size, lang),
            "hasSize": size > 0.0, "type": js::string_or_empty(b.get("type")),
            "truncated": b["truncated"] == true,
            // "crea rotta da questa chiamata": metodo e percorso, la risposta da scrivere
            "newRoute": {
                "rId": "", "rFrom": "1", "rMethod": if any { "ANY".to_string() } else { method.clone() },
                "rPath": c["path"], "rStatus": "200", "rDelay": "0", "rLabel": "", "rHeaders": "",
                "rBodyType": "json", "rBody": "{\n  \n}",
            },
        })
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let s = |k: &str| js::string_or_empty(b.get(k));
        let mock = s("mock");
        match req.param("op") {
            "toggle" => {
                let id = s("id");
                let list = self.route("list", &request(&[], json!({})))?;
                let m = list
                    .as_array()
                    .and_then(|l| l.iter().find(|m| m["id"] == id.as_str()).cloned())
                    .ok_or_else(|| Error::new(404, "mock_not_found", json!({ "id": id })))?;
                let params = json!({ "name": m["label"], "port": m["port"] });
                if m["running"] == true {
                    self.route("stop", &request(&[("id", &id)], json!({})))?;
                    Ok(reply(Some(toast("state.stoppedToast", params)), Map::new()))
                } else {
                    self.route("start", &request(&[("id", &id)], json!({})))?;
                    Ok(reply(Some(toast("state.startedToast", params)), Map::new()))
                }
            }
            "saveMock" => {
                let id = s("id");
                let label = s("label");
                let label = js::trim(&label);
                if label.is_empty() {
                    return Err(Error::new(400, "mock_label", json!({})));
                }
                let body = json!({
                    "label": label,
                    "port": js::number(b.get("port")).map(js::num).unwrap_or(Value::Null),
                    "cors": b.get("cors") != Some(&json!(false)),
                });
                let saved = if id.is_empty() {
                    self.route("create", &request(&[], body))?
                } else {
                    self.route("update", &request(&[("id", &id)], body))?
                };
                let mut extra = Map::new();
                extra.insert("close".into(), json!(true));
                extra.insert(
                    "set".into(),
                    json!({ "mock": saved["id"], "tab": "routes", "call": "" }),
                );
                Ok(reply(None, extra))
            }
            "removeMock" => {
                self.route("remove", &request(&[("id", &s("id"))], json!({})))?;
                let mut extra = Map::new();
                extra.insert("set".into(), json!({ "mock": "", "call": "" }));
                Ok(reply(None, extra))
            }
            "saveRoute" => {
                let rid = s("id");
                let body_type = if s("bodyType").is_empty() {
                    "json".to_string()
                } else {
                    s("bodyType")
                };
                let text = s("body");
                if body_type == "json"
                    && b["force"] != true
                    && !js::trim(&text).is_empty()
                    && let Err(e) = serde_json::from_str::<Value>(&text)
                {
                    let mut again = b.clone();
                    again["force"] = json!(true);
                    return Ok(json!({ "ok": false, "ui": {
                        "confirm": { "title": "routeDlg.body", "text": { "key": "routeDlg.invalidJson", "params": { "error": e.to_string() } } },
                        "then": { "method": "POST", "path": "/native/saveRoute", "body": again },
                    } }));
                }
                let headers: Vec<Value> = s("headers")
                    .split('\n')
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| match l.find(':') {
                        Some(i) => json!({ "name": l[..i].trim(), "value": l[i + 1..].trim() }),
                        None => json!({ "name": l, "value": "" }),
                    })
                    .collect();
                let body = json!({
                    "method": s("method"), "path": js::trim(&s("path")),
                    "status": js::number(b.get("status")).map(js::num).unwrap_or(Value::Null),
                    "delayMs": js::number(b.get("delay")).filter(|n| !n.is_nan()).map(js::num).unwrap_or(json!(0)),
                    "label": js::trim(&s("label")), "headers": headers, "bodyType": body_type, "body": text,
                });
                let r = if rid.is_empty() {
                    self.route("createRoute", &request(&[("id", &mock)], body))?
                } else {
                    self.route(
                        "updateRoute",
                        &request(&[("id", &mock), ("rid", &rid)], body),
                    )?
                };
                let name = format!(
                    "{} {}",
                    js::string(r.get("method")),
                    js::string(r.get("path"))
                );
                let key = if rid.is_empty() {
                    "routeDlg.added"
                } else {
                    "routeDlg.saved"
                };
                let mut extra = Map::new();
                extra.insert("close".into(), json!(true));
                extra.insert("set".into(), json!({ "tab": "routes" }));
                Ok(reply(Some(toast(key, json!({ "route": name }))), extra))
            }
            "deleteRoute" => {
                self.route(
                    "deleteRoute",
                    &request(&[("id", &mock), ("rid", &s("id"))], json!({})),
                )?;
                Ok(reply(None, Map::new()))
            }
            "move" => {
                let list = self.route("list", &request(&[], json!({})))?;
                let m = list
                    .as_array()
                    .and_then(|l| l.iter().find(|m| m["id"] == mock.as_str()).cloned())
                    .ok_or_else(|| Error::new(404, "mock_not_found", json!({ "id": mock })))?;
                let mut ids: Vec<Value> = m["routes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| r["id"].clone())
                    .collect();
                let i = b["index"].as_u64().unwrap_or(0) as usize;
                let j = if b["dir"].as_i64() == Some(-1) {
                    i.checked_sub(1)
                } else {
                    Some(i + 1)
                };
                if let Some(j) = j.filter(|j| *j < ids.len() && i < ids.len()) {
                    ids.swap(i, j);
                    self.route("reorder", &request(&[("id", &mock)], json!({ "ids": ids })))?;
                }
                Ok(reply(None, Map::new()))
            }
            "clearCalls" => {
                self.route("clearCalls", &request(&[("id", &mock)], json!({})))?;
                let mut extra = Map::new();
                extra.insert("set".into(), json!({ "call": "" }));
                Ok(reply(None, extra))
            }
            _ => Err(Error::new(404, "mock_not_found", json!({ "id": "" }))),
        }
    }
}
