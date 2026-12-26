//! La sezione e il widget nativi (`ui.json`, `widget.json`): dati pronti da mostrare e, nelle
//! risposte delle rotte che cambiano qualcosa, quello che la sezione fa dopo (`ui`)

use crate::{Npm, read_package};
use kelbo_ext::{Map, Request, Result, Value, js, json};
use std::collections::HashMap;

/// Quanti script mostra il widget
const MAX_SCRIPTS: usize = 6;

/// `npm install`, `npm update x`, `npm run x`
fn script_label(s: &str) -> String {
    if s == "install" {
        "npm install".into()
    } else if s.starts_with("update ") {
        format!("npm {s}")
    } else {
        format!("npm run {s}")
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

/// Un processo con quello che si mostra: etichetta, da quanto gira
fn process_view(p: &Value, now: i64) -> Value {
    let mut m = p.as_object().cloned().unwrap_or_default();
    let script = js::string_or_empty(p.get("script"));
    m.insert("label".into(), json!(script_label(&script)));
    let up = if p["running"] == true {
        let since = kelbo_ext::ms_from_iso(p["startedAt"].as_str().unwrap_or("")).unwrap_or(now);
        kelbo_ext::uptime_text(now - since)
    } else {
        String::new()
    };
    m.insert("uptime".into(), json!(up));
    let ports: Vec<String> = p["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| format!(":{}", js::string(Some(x))))
        .collect();
    m.insert("portsText".into(), json!(ports.join(" ")));
    Value::Object(m)
}

impl Npm {
    /// Le rotte della vista nativa (`None`: non è una di loro)
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        let me = &self.0;
        let now = kelbo_ext::now_ms();
        Some(match handler {
            // i progetti Node.js della sidebar, con i processi in esecuzione
            "projectsView" => {
                let procs = me.public_all();
                let list: Vec<Value> = me
                    .ctx
                    .projects(&["node"])
                    .into_iter()
                    .map(|p| {
                        let running = procs
                            .iter()
                            .filter(|x| x["projectId"] == p.id.as_str() && x["running"] == true)
                            .count();
                        json!({ "id": p.id, "label": p.label, "path": p.path.to_string_lossy(), "running": running })
                    })
                    .collect();
                Ok(Value::Array(list))
            }
            "view" => self.view(req, now),
            // l'output di un processo come testo (la finestra dei log)
            "logText" => self.route_inner("processLogs", req).map(|v| {
                let text: Vec<String> = v["logs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| js::string_or_empty(l.get("text")))
                    .collect();
                let proc = me
                    .public_all()
                    .into_iter()
                    .find(|p| p["id"] == req.param("id"))
                    .map(|p| process_view(&p, now))
                    .unwrap_or(Value::Null);
                json!({ "text": text.concat().trim_end(), "running": v["running"], "exitCode": v["exitCode"], "process": proc })
            }),
            // i server dei tunnel, con quelli collegati al progetto
            "tunnelsView" => me.project_or_404(req).map(|p| {
                let linked: Vec<Value> = me
                    .linked()
                    .get(&p.id)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let servers = me
                    .ctx
                    .service_call("tunnels", "listServers", &[])
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                let rows: Vec<Value> = servers
                    .into_iter()
                    .map(|mut s| {
                        s["linked"] = json!(linked.contains(&s["key"]));
                        s
                    })
                    .collect();
                json!({ "available": me.has_tunnels(), "rows": rows, "count": linked.len() })
            }),
            // un server collegato al progetto o scollegato (con setTunnels)
            "toggleTunnel" => (|| {
                let p = me.project_or_404(req)?;
                let key = req.body["key"].clone();
                let mut list: Vec<Value> = me
                    .linked()
                    .get(&p.id)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if list.contains(&key) {
                    list.retain(|k| *k != key);
                } else {
                    list.push(key);
                }
                let r = request(&[("id", &p.id)], json!({ "tunnels": list }));
                let mut v = self.route_inner("setTunnels", &r)?;
                v["ui"] = json!({ "reload": ["tunnels", "view"] });
                Ok(v)
            })(),
            // il widget: processi del progetto e script più usati
            "widgetView" => (|| {
                let p = me.project_or_404(req)?;
                let scripts: Vec<String> = read_package(&p.path)
                    .and_then(|pkg| pkg.get("scripts").and_then(Value::as_object).cloned())
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                let procs: Vec<Value> = me
                    .public_all()
                    .into_iter()
                    .filter(|x| x["projectId"] == p.id.as_str())
                    .map(|x| process_view(&x, now))
                    .collect();
                let usage = me.read_usage()[p.id.as_str()].clone();
                let count = |s: &str| usage[s]["count"].as_u64().unwrap_or(0);
                let mut ranked = scripts.clone();
                // più usati per numero di avvii, poi nell'ordine di package.json
                ranked.sort_by_key(|s| std::cmp::Reverse(count(s)));
                ranked.truncate(MAX_SCRIPTS);
                let ranked: Vec<Value> = ranked
                    .iter()
                    .map(|s| {
                        let running = procs.iter().any(|x| x["script"] == s.as_str() && x["running"] == true);
                        json!({ "name": s, "label": script_label(s), "count": count(s), "running": running })
                    })
                    .collect();
                let running = procs.iter().filter(|x| x["running"] == true).count();
                Ok(json!({ "procs": procs, "ranked": ranked, "running": running, "empty": scripts.is_empty() && procs.is_empty() }))
            })(),
            _ => return None,
        })
    }

    /// Un progetto: script con il loro processo, dipendenze con la versione installata e, con
    /// `outdated=1`, quella più recente
    fn view(&self, req: &Request, now: i64) -> Result<Value> {
        let me = &self.0;
        let p = me.project_or_404(req)?;
        let pkg = self.route_inner("packageInfo", req)?;
        let procs: Vec<Value> = me
            .public_all()
            .into_iter()
            .filter(|x| x["projectId"] == p.id.as_str())
            .map(|x| process_view(&x, now))
            .collect();
        let proc_of = |name: &str| {
            procs
                .iter()
                .find(|x| x["script"] == name)
                .cloned()
                .unwrap_or(Value::Null)
        };
        let mut scripts =
            vec![json!({ "name": "install", "cmd": "npm install", "proc": proc_of("install") })];
        for (name, cmd) in pkg["scripts"].as_object().into_iter().flatten() {
            scripts.push(json!({ "name": name, "cmd": cmd, "proc": proc_of(name) }));
        }
        let names: Vec<Value> = ["dependencies", "devDependencies"]
            .iter()
            .flat_map(|k| {
                pkg[*k]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(n, _)| json!(n))
            })
            .collect();
        let installed = self
            .route_inner(
                "installedVersions",
                &request(&[("id", &p.id)], json!({ "packages": names })),
            )
            .unwrap_or(json!({}));
        let outdated = if req.query("outdated") == Some("true") {
            Some(self.route_inner("outdated", req))
        } else {
            None
        };
        let latest = match &outdated {
            Some(Ok(v)) => v.clone(),
            _ => json!({}),
        };
        let deps = |k: &str| -> Vec<Value> {
            pkg[k]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(n, ver)| {
                    let info = &latest[n.as_str()];
                    json!({
                        "name": n, "version": ver, "installed": installed[n.as_str()],
                        "current": info["current"], "latest": info["latest"],
                    })
                })
                .collect()
        };
        let mut m = Map::new();
        m.insert("id".into(), json!(p.id));
        m.insert("label".into(), json!(p.label));
        m.insert("path".into(), json!(p.path.to_string_lossy()));
        m.insert(
            "running".into(),
            json!(procs.iter().filter(|x| x["running"] == true).count()),
        );
        m.insert("scripts".into(), Value::Array(scripts));
        m.insert("deps".into(), Value::Array(deps("dependencies")));
        m.insert("devDeps".into(), Value::Array(deps("devDependencies")));
        let linked = me
            .linked()
            .get(&p.id)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        m.insert(
            "tunnels".into(),
            json!(if me.has_tunnels() { Some(linked) } else { None }),
        );
        let traits = p.raw["traitsActive"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        m.insert(
            "angular".into(),
            json!(traits.iter().any(|t| t == "angular") && me.ctx.require("angular-cli")),
        );
        m.insert(
            "outdated".into(),
            match outdated {
                None => Value::Null,
                Some(Ok(v)) => json!({ "count": v.as_object().map_or(0, Map::len) }),
                Some(Err(e)) => json!({ "error": me.ctx.message(&e) }),
            },
        );
        Ok(Value::Object(m))
    }

    /// Le risposte delle rotte che cambiano qualcosa: messaggio, sorgenti da ricaricare e, per
    /// uno script avviato, la finestra con il suo output
    pub(crate) fn with_ui(&self, handler: &str, req: &Request, mut v: Value) -> Value {
        let toast = |key: &str, params: Value| json!({ "text": { "key": key, "params": params }, "kind": "success" });
        let ui = match handler {
            "runScript" | "updatePackage" => {
                let script = match handler {
                    "runScript" => js::string_or_empty(req.body.get("script")),
                    _ => format!("update {}", js::string_or_empty(req.body.get("package"))),
                };
                let label = script_label(&script);
                json!({
                    "toast": toast("toast.started", json!({ "script": label })),
                    "reload": ["view", "projects"],
                    "set": { "logId": v["id"], "logName": label },
                    "open": "logs",
                })
            }
            "stopProcess" => {
                json!({ "toast": toast("toast.stopped", json!({})), "reload": ["view", "projects", "log"] })
            }
            "restartProcess" => {
                json!({ "toast": toast("toast.restarted", json!({})), "reload": ["view", "projects", "log"] })
            }
            "dismissProcess" => {
                json!({ "reload": ["view", "projects"], "close": true, "set": { "logId": "" } })
            }
            _ => return v,
        };
        if let Value::Object(m) = &mut v {
            m.insert("ui".into(), ui);
        }
        v
    }
}
