//! La sezione nativa di Kelbo 3 (ui.json). I riquadri aperti, la griglia e il layout scelto
//! sono nella cartella dati dell'estensione (`workspace.json`, non in config.json); i processi e
//! il loro output vengono da npm e script con il loro servizio `call`.

use crate::{GRIDS, MAX_PANES, Monitor, SOURCES, check, clean, key_ok};
use kelbo_ext::{Error, Request, Result, Value, js, json};
use serde_json::Map;
use std::sync::Mutex;

/// Un riquadro: sorgente, progetto, script (gli argomenti a parte, per gli script)
#[derive(Clone, PartialEq)]
struct Key {
    src: String,
    project: String,
    script: String,
}

impl Key {
    fn of(p: &Value, src: &str) -> Key {
        Key {
            src: src.into(),
            project: js::string_or_empty(p.get("projectId")),
            script: js::string_or_empty(p.get("script")),
        }
    }
    fn id(&self) -> String {
        json!([self.src, self.project, self.script]).to_string()
    }
    fn parse(s: &str) -> Option<Key> {
        let v: Value = serde_json::from_str(s).ok()?;
        let a = v.as_array().filter(|a| a.len() == 3)?;
        let k = Key {
            src: a[0].as_str()?.into(),
            project: a[1].as_str()?.into(),
            script: a[2].as_str()?.into(),
        };
        let ok = SOURCES.contains(&k.src.as_str())
            && key_ok(Some(&json!(k.project)))
            && !k.script.is_empty()
            && js::length(&k.script) <= 300;
        ok.then_some(k)
    }
}

#[derive(Default)]
pub(crate) struct Workspace {
    panes: Vec<Key>,
    args: Vec<(String, Vec<String>)>,
    grid: u8,
    max: Option<String>,
    layout: Option<String>,
    /// l'ultima riga dell'output quando il riquadro è stato pulito: si mostra quello dopo
    cleared: Vec<(String, String)>,
    loaded: bool,
}

impl Workspace {
    fn to_json(&self) -> Value {
        json!({
            "panes": self.panes.iter().map(Key::id).collect::<Vec<_>>(),
            "args": self.args.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<String, Value>>(),
            "grid": self.grid, "max": self.max, "layout": self.layout,
        })
    }
    fn from_json(v: &Value) -> Workspace {
        let panes: Vec<Key> = v["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str().and_then(Key::parse))
            .take(MAX_PANES)
            .collect();
        let grid = v["grid"]
            .as_u64()
            .filter(|g| (1..=4).contains(g))
            .unwrap_or(2) as u8;
        let args = v["args"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, a)| {
                        let l = a.as_array().into_iter().flatten();
                        (
                            k.clone(),
                            l.filter_map(|x| x.as_str().map(str::to_string)).collect(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Workspace {
            panes,
            args,
            grid,
            max: v["max"].as_str().map(str::to_string),
            layout: v["layout"].as_str().map(str::to_string),
            cleared: vec![],
            loaded: true,
        }
    }
    fn args_of(&self, k: &str) -> Vec<String> {
        self.args
            .iter()
            .find(|(x, _)| x == k)
            .map(|(_, a)| a.clone())
            .unwrap_or_default()
    }
    fn set_args(&mut self, k: &str, a: Vec<String>) {
        self.args.retain(|(x, _)| x != k);
        self.args.push((k.to_string(), a));
    }
}

/// Un processo di npm o di script, con la sua sorgente
struct Proc {
    src: String,
    v: Value,
}

fn label(src: &str, script: &str, args: &[String]) -> String {
    if src == "npm" {
        if script == "install" {
            "npm install".into()
        } else if script.starts_with("update ") {
            format!("npm {script}")
        } else {
            format!("npm run {script}")
        }
    } else {
        std::iter::once(script.to_string())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn args_of(p: &Value) -> Vec<String> {
    p["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

impl Monitor {
    fn ws(&self) -> std::sync::MutexGuard<'_, Workspace> {
        let mut w = self.ws.lock().expect("workspace");
        if !w.loaded {
            let file = self.ctx.data_dir().join("workspace.json");
            let v = std::fs::read_to_string(file)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            *w = Workspace::from_json(&v);
        }
        w
    }

    fn save_ws(&self, w: &Workspace) {
        let dir = self.ctx.data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("workspace.json"), w.to_json().to_string());
    }

    fn sources(&self) -> Vec<&'static str> {
        SOURCES
            .iter()
            .copied()
            .filter(|s| self.ctx.require(s))
            .collect()
    }

    fn call(&self, src: &str, handler: &str, params: Value, body: Value) -> Result<Value> {
        self.ctx
            .service_call(src, "call", &[json!(handler), params, body])
    }

    fn procs(&self) -> Vec<Proc> {
        let mut out = vec![];
        for src in self.sources() {
            if let Ok(Value::Array(l)) = self.call(src, "listProcesses", json!({}), json!({})) {
                out.extend(l.into_iter().map(|v| Proc { src: src.into(), v }));
            }
        }
        out
    }

    /// il processo di un riquadro: quello in esecuzione, altrimenti il più recente
    fn resolve<'a>(procs: &'a [Proc], k: &Key) -> Option<&'a Proc> {
        let mut same: Vec<&Proc> = procs
            .iter()
            .filter(|p| Key::of(&p.v, &p.src) == *k)
            .collect();
        if let Some(p) = same.iter().find(|p| p.v["running"] == true) {
            return Some(p);
        }
        same.sort_by_key(|p| std::cmp::Reverse(js::string_or_empty(p.v.get("startedAt"))));
        same.first().copied()
    }

    fn project_names(&self) -> Vec<(String, String)> {
        self.ctx
            .projects(&[])
            .into_iter()
            .map(|p| (p.id.clone(), p.label.clone()))
            .collect()
    }

    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "view" => Ok(self.view()),
            "op" => self.op(req),
            _ => return None,
        })
    }

    fn view(&self) -> Value {
        let sources = self.sources();
        let procs = self.procs();
        let names = self.project_names();
        let name_of = |id: &str, v: Option<&Value>| {
            v.and_then(|v| v["projectLabel"].as_str().map(str::to_string))
                .or_else(|| names.iter().find(|(i, _)| i == id).map(|(_, l)| l.clone()))
                .unwrap_or_else(|| id.to_string())
        };
        let mut w = self.ws();
        let now = kelbo_ext::now_ms();
        // sidebar: i processi per progetto, più i riquadri il cui processo non c'è più
        let mut keys: Vec<Key> = vec![];
        for p in &procs {
            let k = Key::of(&p.v, &p.src);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        for k in &w.panes {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        let mut items: Vec<(String, Value)> = keys
            .iter()
            .map(|k| {
                let p = Self::resolve(&procs, k);
                let args = p
                    .map(|p| args_of(&p.v))
                    .unwrap_or_else(|| w.args_of(&k.id()));
                let tone = match p {
                    Some(p) if p.v["running"] == true => "success",
                    Some(p) if js::truthy(p.v.get("exitCode")) => "danger",
                    Some(_) => "muted",
                    None => "neutral",
                };
                let project = name_of(&k.project, p.map(|p| &p.v));
                (
                    project.clone(),
                    json!({
                        "key": k.id(), "src": k.src, "label": label(&k.src, &k.script, &args),
                        "on": w.panes.contains(k), "tone": tone, "project": project,
                    }),
                )
            })
            .collect();
        items.sort_by(|a, b| {
            js::locale_compare(&a.0, &b.0).then_with(|| {
                js::locale_compare(
                    &format!("{} {}", a.1["src"], a.1["label"]),
                    &format!("{} {}", b.1["src"], b.1["label"]),
                )
            })
        });
        let mut groups: Vec<Value> = vec![];
        for (project, item) in items {
            match groups.last_mut() {
                Some(g) if g["project"] == project.as_str() => {
                    g["items"].as_array_mut().expect("items").push(item)
                }
                _ => groups.push(json!({ "project": project, "items": [item] })),
            }
        }
        // riquadri
        let max = w
            .max
            .clone()
            .filter(|m| w.panes.iter().any(|k| k.id() == *m));
        let mut panes = vec![];
        let shown: Vec<Key> = match &max {
            Some(m) => w.panes.iter().filter(|k| k.id() == *m).cloned().collect(),
            None => w.panes.clone(),
        };
        for k in &shown {
            let p = Self::resolve(&procs, k);
            if let Some(p) = p
                && k.src == "script"
            {
                let a = args_of(&p.v);
                w.set_args(&k.id(), a);
            }
            let args = w.args_of(&k.id());
            let running = p.is_some_and(|p| p.v["running"] == true);
            let status = match p {
                Some(p) if running => {
                    let since = kelbo_ext::ms_from_iso(p.v["startedAt"].as_str().unwrap_or(""))
                        .unwrap_or(now);
                    kelbo_ext::uptime_text(now - since)
                }
                _ => String::new(),
            };
            let (text, exit) = match p {
                Some(p) => {
                    let handler = if p.src == "npm" {
                        "logText"
                    } else {
                        "processLogText"
                    };
                    let r = self
                        .call(&p.src, handler, json!({ "id": p.v["id"] }), json!({}))
                        .unwrap_or(Value::Null);
                    (js::string_or_empty(r.get("text")), p.v["exitCode"].clone())
                }
                None => (String::new(), Value::Null),
            };
            let text = match w.cleared.iter().find(|(x, _)| *x == k.id()) {
                Some((_, last)) if !last.is_empty() => match text.rfind(last.as_str()) {
                    Some(i) => text[i + last.len()..].trim_start_matches('\n').to_string(),
                    None => text,
                },
                Some(_) => String::new(),
                None => text,
            };
            let ports: Vec<String> = if running {
                p.and_then(|p| p.v["ports"].as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .map(|x| format!(":{}", js::string(Some(x))))
                    .collect()
            } else {
                vec![]
            };
            let tone = if running {
                "success"
            } else if p.is_some() && js::truthy(Some(&exit)) {
                "danger"
            } else {
                "muted"
            };
            panes.push(json!({
                "key": k.id(), "src": k.src, "project": name_of(&k.project, p.map(|p| &p.v)),
                "label": label(&k.src, &k.script, &args), "running": running, "exists": p.is_some(),
                "uptime": status, "exit": if exit.is_null() { json!("?") } else { exit },
                "tone": tone,
                "ports": ports.join(" "),
                "canRun": !running && sources.contains(&k.src.as_str()) && !(k.src == "npm" && k.script.starts_with("update ")),
                "max": max.is_some(), "text": text,
            }));
        }
        // righe della griglia: 1, 2, 3 colonne o 2×2
        let cols = if max.is_some() {
            1
        } else if w.grid == 4 {
            2
        } else {
            w.grid.max(1) as usize
        };
        let rows: Vec<Value> = panes.chunks(cols).map(|c| json!({ "panes": c })).collect();
        let layouts = self.layouts();
        let cur = w
            .layout
            .as_ref()
            .and_then(|id| layouts.iter().find(|l| l["id"] == id.as_str()));
        let current_ids: Vec<String> = w.panes.iter().map(Key::id).collect();
        let changed = cur.is_some_and(|l| {
            let ids: Vec<String> = l["panes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| Key::of(p, p["src"].as_str().unwrap_or("")).id())
                .collect();
            l["grid"].as_u64() != Some(w.grid as u64) || ids != current_ids
        });
        let stopped = w
            .panes
            .iter()
            .filter(|k| !Self::resolve(&procs, k).is_some_and(|p| p.v["running"] == true))
            .count();
        let mut options = vec![json!({ "value": "", "label": "" })];
        options.extend(
            layouts
                .iter()
                .map(|l| json!({ "value": l["id"], "label": l["name"] })),
        );
        json!({
            "sources": !sources.is_empty(), "groups": groups, "rows": rows, "count": w.panes.len(),
            "grid": w.grid, "layouts": options, "layout": w.layout.clone().unwrap_or_default(),
            "hasLayout": cur.is_some(), "changed": changed,
            "canSave": if cur.is_some() { changed } else { !w.panes.is_empty() },
            "stopped": stopped,
        })
    }

    /// Le azioni della sezione: POST /native/:op con il corpo dell'azione
    fn op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let key = js::string_or_empty(b.get("key"));
        let reload = |toast: Option<Value>| {
            let mut ui = json!({ "reload": ["view"] });
            if let Some(t) = toast {
                ui["toast"] = t;
            }
            Ok(json!({ "ok": true, "ui": ui }))
        };
        let toast = |k: &str, name: &str| json!({ "text": { "key": k, "params": { "name": name } }, "kind": "success" });
        match req.param("op") {
            "toggle" => {
                let k = Key::parse(&key)
                    .ok_or_else(|| Error::new(400, "layout_pane", json!({ "name": "" })))?;
                let mut w = self.ws();
                if let Some(i) = w.panes.iter().position(|x| *x == k) {
                    w.panes.remove(i);
                } else if w.panes.len() < MAX_PANES {
                    w.panes.push(k);
                }
                self.save_ws(&w);
                reload(None)
            }
            "grid" => {
                let g = js::number(b.get("grid")).filter(|g| GRIDS.contains(g));
                let Some(g) = g else {
                    return Err(Error::new(400, "layout_grid", json!({})));
                };
                let mut w = self.ws();
                w.grid = g as u8;
                w.max = None;
                self.save_ws(&w);
                reload(None)
            }
            "max" => {
                let mut w = self.ws();
                w.max = if w.max.as_deref() == Some(key.as_str()) {
                    None
                } else {
                    Some(key)
                };
                self.save_ws(&w);
                reload(None)
            }
            "clear" => {
                let procs = self.procs();
                let mut w = self.ws();
                let last = Key::parse(&key)
                    .and_then(|k| {
                        Self::resolve(&procs, &k).map(|p| (p.src.clone(), p.v["id"].clone()))
                    })
                    .and_then(|(src, id)| {
                        let h = if src == "npm" {
                            "logText"
                        } else {
                            "processLogText"
                        };
                        self.call(&src, h, json!({ "id": id }), json!({})).ok()
                    })
                    .map(|r| {
                        let t = js::string_or_empty(r.get("text"));
                        t.trim_end().rsplit('\n').next().unwrap_or("").to_string()
                    })
                    .unwrap_or_default();
                w.cleared.retain(|(x, _)| *x != key);
                w.cleared.push((key, last));
                reload(None)
            }
            "addRunning" => {
                let procs = self.procs();
                let mut w = self.ws();
                for p in procs.iter().filter(|p| p.v["running"] == true) {
                    let k = Key::of(&p.v, &p.src);
                    if !w.panes.contains(&k) && w.panes.len() < MAX_PANES {
                        w.panes.push(k);
                    }
                }
                self.save_ws(&w);
                reload(None)
            }
            "closeAll" => {
                let mut w = self.ws();
                w.panes.clear();
                w.max = None;
                self.save_ws(&w);
                reload(None)
            }
            "restart" | "stop" | "run" => {
                let k = Key::parse(&key)
                    .ok_or_else(|| Error::new(400, "layout_pane", json!({ "name": "" })))?;
                let procs = self.procs();
                let p = Self::resolve(&procs, &k);
                let args = p
                    .map(|p| args_of(&p.v))
                    .unwrap_or_else(|| self.ws().args_of(&key));
                let name = label(&k.src, &k.script, &args);
                match (req.param("op"), p) {
                    ("restart", Some(p)) => {
                        self.call(
                            &k.src,
                            "restartProcess",
                            json!({ "id": p.v["id"] }),
                            json!({}),
                        )?;
                        reload(Some(toast("toast.restarted", &name)))
                    }
                    ("stop", Some(p)) => {
                        self.call(&k.src, "stopProcess", json!({ "id": p.v["id"] }), json!({}))?;
                        reload(Some(toast("toast.stopped", &name)))
                    }
                    ("run", _) => {
                        self.start(&k, &args)?;
                        reload(Some(toast("toast.started", &name)))
                    }
                    _ => reload(None),
                }
            }
            "startStopped" => {
                let procs = self.procs();
                let w = self.ws();
                let todo: Vec<(Key, Vec<String>)> = w
                    .panes
                    .iter()
                    .filter(|k| !Self::resolve(&procs, k).is_some_and(|p| p.v["running"] == true))
                    .map(|k| (k.clone(), w.args_of(&k.id())))
                    .collect();
                drop(w);
                for (k, a) in todo {
                    let _ = self.start(&k, &a);
                }
                reload(None)
            }
            "layout" => {
                let id = js::string_or_empty(b.get("id"));
                let mut w = self.ws();
                if id.is_empty() {
                    w.layout = None;
                } else {
                    let Some(l) = self.layouts().into_iter().find(|l| l["id"] == id.as_str())
                    else {
                        return Err(Error::new(404, "layout_not_found", json!({})));
                    };
                    w.grid = l["grid"].as_u64().unwrap_or(2) as u8;
                    w.panes.clear();
                    w.max = None;
                    for p in l["panes"].as_array().into_iter().flatten() {
                        let k = Key::of(p, p["src"].as_str().unwrap_or(""));
                        w.set_args(&k.id(), args_of(p));
                        w.panes.push(k);
                    }
                    w.layout = Some(id);
                }
                self.save_ws(&w);
                reload(None)
            }
            "saveLayout" | "saveLayoutAs" => {
                let w = self.ws();
                let panes: Vec<Value> = w
                    .panes
                    .iter()
                    .map(|k| {
                        let mut p =
                            json!({ "src": k.src, "projectId": k.project, "script": k.script });
                        if k.src == "script" {
                            p["args"] = json!(w.args_of(&k.id()));
                        }
                        p
                    })
                    .collect();
                let as_new = req.param("op") == "saveLayoutAs" || w.layout.is_none();
                let all = self.layouts();
                let (id, name) = match (&w.layout, as_new) {
                    (Some(id), false) => {
                        let cur = all.iter().find(|l| l["id"] == id.as_str());
                        (
                            id.clone(),
                            cur.map(|l| js::string_or_empty(l.get("name")))
                                .unwrap_or_default(),
                        )
                    }
                    _ => (kelbo_ext::random_uuid(), js::string_or_empty(b.get("name"))),
                };
                let l = json!({ "id": id, "name": name, "grid": w.grid, "panes": panes });
                drop(w);
                if let Some(e) = check(&l) {
                    return Err(Error::new(400, e, json!({ "name": name })));
                }
                let saved = clean(&l, &name);
                let mut list: Vec<Value> =
                    all.into_iter().filter(|x| x["id"] != id.as_str()).collect();
                if list.len() >= crate::MAX_LAYOUTS {
                    return Err(Error::new(400, "layouts_invalid", json!({})));
                }
                list.push(saved);
                self.set(list)?;
                let mut w = self.ws();
                w.layout = Some(id);
                self.save_ws(&w);
                Ok(json!({ "ok": true, "ui": {
                    "toast": toast("layouts.saved", &name), "reload": ["view"], "close": true,
                } }))
            }
            "deleteLayout" => {
                let mut w = self.ws();
                let Some(id) = w.layout.take() else {
                    return Err(Error::new(404, "layout_not_found", json!({})));
                };
                self.set(
                    self.layouts()
                        .into_iter()
                        .filter(|l| l["id"] != id.as_str())
                        .collect(),
                )?;
                self.save_ws(&w);
                reload(None)
            }
            _ => Err(Error::new(404, "layout_not_found", json!({}))),
        }
    }

    fn start(&self, k: &Key, args: &[String]) -> Result<Value> {
        let body = if k.src == "npm" {
            json!({ "script": k.script })
        } else {
            json!({ "script": k.script, "args": args })
        };
        let h = if k.src == "npm" { "runScript" } else { "run" };
        self.call(&k.src, h, json!({ "id": k.project }), body)
    }
}

pub(crate) fn new_workspace() -> Mutex<Workspace> {
    Mutex::new(Workspace::default())
}
