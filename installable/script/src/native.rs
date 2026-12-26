//! La sezione nativa di Kelbo 3 (ui.json): progetti con cartelle di script, script per cartella
//! con l'interprete, i prescript e le copie, il processo di ognuno; le azioni rispondono con il
//! messaggio, le sorgenti da ricaricare e la finestra dell'output. Le regole restano quelle
//! delle rotte di sempre, chiamate da qui.

use crate::Script;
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

/// "a 'b c' \"d\"" → ["a", "b c", "d"] (virgolette semplici e doppie, \ per il carattere dopo)
pub(crate) fn split_args(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut cur, mut quote, mut any) = (vec![], String::new(), None::<char>, false);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' && i + 1 < c.len() && quote != Some('\'') {
            i += 1;
            cur.push(c[i]);
            any = true;
        } else if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            any = true;
        } else if ch.is_whitespace() {
            if any {
                out.push(std::mem::take(&mut cur));
                any = false;
            }
        } else {
            cur.push(ch);
            any = true;
        }
        i += 1;
    }
    if any {
        out.push(cur);
    }
    out
}

/// Gli argomenti come si scrivono ('a b' tra virgolette)
pub(crate) fn args_text(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "\"'\\".contains(c)) {
                format!("'{}'", a.replace('\'', "'\\''"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| js::string(Some(x)))
        .collect()
}

fn toast(key: &str, params: Value) -> Value {
    json!({ "text": { "key": key, "params": params }, "kind": "success" })
}

/// Lo stato di un processo per la riga: pallino, da quanto gira, quale mostrare
fn proc_state(procs: &[&Value], now: i64) -> Value {
    let live = procs.iter().find(|p| p["running"] == true);
    let last = live.or(procs.last());
    let tone = match (live, last) {
        (Some(_), _) => "success",
        (None, Some(l)) if l["exitCode"] == 0 => "accent",
        (None, Some(_)) => "danger",
        _ => "muted",
    };
    let uptime = live
        .map(|p| {
            let since =
                kelbo_ext::ms_from_iso(p["startedAt"].as_str().unwrap_or("")).unwrap_or(now);
            kelbo_ext::uptime_text(now - since)
        })
        .unwrap_or_default();
    json!({
        "live": live.is_some(), "liveId": live.map(|p| p["id"].clone()).unwrap_or(json!("")),
        "lastId": last.map(|p| p["id"].clone()).unwrap_or(json!("")), "hasLast": last.is_some(),
        "tone": tone, "uptime": uptime,
        "exit": last.map(|p| js::string(p.get("exitCode"))).unwrap_or_default(),
        "liveArgs": live.map(|p| args_text(&strings(&p["args"]))).unwrap_or_default(),
    })
}

impl Script {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeProjects" => Ok(self.native_projects()),
            "nativeView" => self.native_view(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn processes(&self) -> Vec<Value> {
        match self.route("listProcesses", &request(&[], json!({}))) {
            Ok(Value::Array(a)) => a,
            _ => vec![],
        }
    }

    fn native_projects(&self) -> Value {
        let procs = self.processes();
        Value::Array(
            self.0
                .ctx
                .projects(&["scripts"])
                .into_iter()
                .map(|p| {
                    let n = procs
                        .iter()
                        .filter(|x| x["projectId"] == p.id.as_str() && x["running"] == true)
                        .count();
                    json!({ "id": p.id, "label": p.label, "path": p.path.to_string_lossy(), "running": n })
                })
                .collect(),
        )
    }

    fn native_view(&self, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let Some(p) = self.0.ctx.projects(&[]).into_iter().find(|p| p.id == id) else {
            return Ok(Value::Null);
        };
        let data = self.route("list", &request(&[("id", id)], json!({})))?;
        let now = kelbo_ext::now_ms();
        let procs = self.processes();
        let mine: Vec<&Value> = procs.iter().filter(|x| x["projectId"] == id).collect();
        let q = req.query("q").unwrap_or("").trim().to_lowercase();
        let locked = data["prescriptsLocked"] == true;
        let all_pre = js::string_or_empty(data["prescripts"].get("all"));
        let variants = data["variants"].as_array().cloned().unwrap_or_default();
        let scripts = data["scripts"].as_array().cloned().unwrap_or_default();
        let mut groups: Vec<Value> = vec![];
        let mut shown_count = 0;
        for s in &scripts {
            let sid = js::string_or_empty(s.get("id"));
            let copies: Vec<&Value> = variants
                .iter()
                .filter(|v| v["script"] == sid.as_str())
                .filter(|v| {
                    q.is_empty()
                        || sid.to_lowercase().contains(&q)
                        || js::string_or_empty(v.get("label"))
                            .to_lowercase()
                            .contains(&q)
                })
                .collect();
            if !q.is_empty() && !sid.to_lowercase().contains(&q) && copies.is_empty() {
                continue;
            }
            shown_count += 1;
            let own = js::string_or_empty(data["prescripts"]["scripts"].get(&sid));
            let available = s["available"] == true;
            let missing = js::string_or_empty(s.get("missing"));
            let mut rows = vec![];
            let script_procs: Vec<&Value> = mine
                .iter()
                .copied()
                .filter(|x| x["script"] == sid.as_str() && !js::truthy(x.get("variant")))
                .collect();
            let mut row = json!({
                "variant": false, "script": sid, "name": s["name"], "runner": s["runner"],
                "available": available, "missing": missing,
                "pre": if !own.is_empty() { "own" } else if !all_pre.is_empty() { "project" } else { "" },
                "preCommand": own, "inherited": if own.is_empty() { all_pre.clone() } else { String::new() },
                "locked": locked, "base": sid.rsplit('/').next().unwrap_or(&sid),
            });
            if let (Value::Object(r), Value::Object(st)) =
                (&mut row, proc_state(&script_procs, now))
            {
                r.extend(st);
            }
            rows.push(row);
            for v in copies {
                let vid = js::string_or_empty(v.get("id"));
                let vp: Vec<&Value> = mine
                    .iter()
                    .copied()
                    .filter(|x| x["variant"] == vid.as_str())
                    .collect();
                let args = strings(&v["args"]);
                let mut row = json!({
                    "variant": true, "variantId": vid, "script": sid, "name": v["label"], "runner": s["runner"],
                    "available": available, "missing": missing,
                    "pre": if !own.is_empty() || !all_pre.is_empty() { "project" } else { "" },
                    "args": args_text(&args), "noArgs": args.is_empty(), "label": v["label"], "base": v["label"],
                });
                if let (Value::Object(r), Value::Object(st)) = (&mut row, proc_state(&vp, now)) {
                    r.extend(st);
                }
                rows.push(row);
            }
            let folder = js::string_or_empty(s.get("folder"));
            match groups.iter_mut().find(|g| g["key"] == folder.as_str()) {
                Some(g) => {
                    g["rows"].as_array_mut().expect("rows").extend(rows);
                    g["count"] = json!(g["count"].as_u64().unwrap_or(0) + 1);
                }
                None => groups.push(json!({ "folder": format!("{folder}/"), "key": folder, "count": 1, "rows": rows })),
            }
        }
        for g in &mut groups {
            g.as_object_mut().expect("group").shift_remove("key");
        }
        let folders = strings(&data["folders"]);
        let empty = if scripts.is_empty() {
            if folders.is_empty() {
                "noFolders"
            } else {
                "noneInFolders"
            }
        } else if shown_count == 0 {
            "noMatch"
        } else {
            ""
        };
        let running = mine.iter().filter(|x| x["running"] == true).count();
        Ok(json!({
            "id": p.id, "label": p.label, "path": p.path.to_string_lossy(), "running": running,
            "locked": locked, "projectPre": all_pre, "groups": groups, "empty": empty,
            "folders": folders.join(", "),
        }))
    }

    /// La risposta dopo un avvio: la finestra con l'output del processo
    fn opened(&self, id: &Value, key: &str) -> Value {
        let name = self
            .processes()
            .into_iter()
            .find(|p| p["id"] == *id)
            .map(|p| {
                let args = strings(&p["args"]);
                let script = js::string_or_empty(p.get("script"));
                let label = std::iter::once(script)
                    .chain(args.iter().map(|a| {
                        if a.is_empty() || a.contains(char::is_whitespace) {
                            json!(a).to_string()
                        } else {
                            a.clone()
                        }
                    }))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{} · {label}", js::string_or_empty(p.get("projectLabel")))
            })
            .unwrap_or_default();
        json!({ "ok": true, "id": id, "ui": {
            "toast": toast(key, json!({})), "reload": ["view", "projects"],
            "set": { "logId": id, "logName": name }, "open": "logs",
        } })
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let s = |k: &str| js::string_or_empty(b.get(k));
        let project = s("project");
        let reload = |toast: Option<Value>, extra: Map<String, Value>| {
            let mut ui = Map::new();
            if let Some(t) = toast {
                ui.insert("toast".into(), t);
            }
            ui.insert("reload".into(), json!(["view", "projects"]));
            ui.extend(extra);
            json!({ "ok": true, "ui": ui })
        };
        let close = || {
            let mut m = Map::new();
            m.insert("close".into(), json!(true));
            m
        };
        match req.param("op") {
            "run" => {
                let body = if !s("variant").is_empty() {
                    json!({ "variant": s("variant") })
                } else {
                    json!({ "script": s("script"), "args": split_args(&s("args")) })
                };
                let r = self.route("run", &request(&[("id", &project)], body))?;
                Ok(self.opened(&r["id"], "toast.started"))
            }
            // di nuovo, come l'ultima volta (stessi argomenti o stessa copia)
            "again" => {
                let p = self
                    .processes()
                    .into_iter()
                    .find(|p| p["id"] == s("id").as_str())
                    .ok_or_else(|| Error::new(404, "process_not_found", json!({})))?;
                let body = if js::truthy(p.get("variant")) {
                    json!({ "variant": p["variant"] })
                } else {
                    json!({ "script": p["script"], "args": p["args"] })
                };
                let pid = js::string_or_empty(p.get("projectId"));
                let r = self.route("run", &request(&[("id", &pid)], body))?;
                Ok(self.opened(&r["id"], "toast.started"))
            }
            "stop" => {
                self.route("stopProcess", &request(&[("id", &s("id"))], json!({})))?;
                Ok(reload(Some(toast("toast.stopped", json!({}))), Map::new()))
            }
            "restart" => {
                self.route("restartProcess", &request(&[("id", &s("id"))], json!({})))?;
                Ok(reload(
                    Some(toast("toast.restarted", json!({}))),
                    Map::new(),
                ))
            }
            "dismiss" => {
                self.route("dismissProcess", &request(&[("id", &s("id"))], json!({})))?;
                Ok(reload(None, Map::new()))
            }
            "saveVariant" => {
                let body = json!({ "script": s("script"), "label": js::trim(&s("label")), "args": split_args(&s("args")) });
                if s("id").is_empty() {
                    self.route("createVariant", &request(&[("id", &project)], body))?;
                } else {
                    self.route(
                        "updateVariant",
                        &request(&[("id", &project), ("vid", &s("id"))], body),
                    )?;
                }
                Ok(reload(Some(toast("variant.saved", json!({}))), close()))
            }
            "deleteVariant" => {
                self.route(
                    "deleteVariant",
                    &request(&[("id", &project), ("vid", &s("id"))], json!({})),
                )?;
                Ok(reload(
                    Some(toast("variant.deleted", json!({}))),
                    Map::new(),
                ))
            }
            "savePrescript" => {
                let command = if b["remove"] == true {
                    String::new()
                } else {
                    s("command")
                };
                let mut body = json!({ "command": command });
                if !s("script").is_empty() {
                    body["script"] = json!(s("script"));
                }
                self.route("setPrescript", &request(&[("id", &project)], body))?;
                let key = if js::trim(&command).is_empty() {
                    "prescript.removed"
                } else {
                    "prescript.saved"
                };
                Ok(reload(Some(toast(key, json!({}))), close()))
            }
            _ => Err(Error::new(404, "process_not_found", json!({}))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argomenti_scritti_e_letti() {
        assert_eq!(split_args("a 'b c' \"d\""), ["a", "b c", "d"]);
        assert_eq!(split_args("x\\ y ''"), ["x y", ""]);
        assert_eq!(split_args("  "), Vec::<String>::new());
        assert_eq!(
            args_text(&["a".into(), "b c".into(), "".into(), "it's".into()]),
            "a 'b c' '' 'it'\\''s'"
        );
        assert_eq!(
            split_args(&args_text(&["b c".into(), "it's".into()])),
            ["b c", "it's"]
        );
    }
}
