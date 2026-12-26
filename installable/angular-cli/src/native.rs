//! La sezione nativa di Kelbo 3 (ui.json) e il widget: workspace Angular dei progetti, i
//! generatori delle collezioni installate, i recenti; il dialog di un generatore con i campi dello
//! schema (nodo `fields`), l'anteprima e la generazione; ng add e ng update. Le operazioni che
//! scrivono girano come prima (rotte in streaming) con l'output raccolto in un lavoro che la
//! sezione rilegge ogni secondo.

use crate::Inner;
use angular_defaults::*;
use kelbo_ext::{Error, Map, Request, Result, Sse, Value, js, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod angular_defaults {
    pub const FEATURED: [&str; 3] = ["component", "service", "module"];
    pub const QUICK: [&str; 6] = [
        "component",
        "service",
        "module",
        "directive",
        "pipe",
        "guard",
    ];
    pub const NAME: &str = "__name";
    pub const PROJECT: &str = "__project";
    pub const FOLDER: &str = "__folder";
    pub const MAX_JOBS: usize = 20;
}

fn icon(schematic: &str) -> &'static str {
    match schematic {
        "component" => "component",
        "service" => "box",
        "directive" => "sparkles",
        "pipe" => "filter",
        "guard" => "shield",
        "interceptor" => "arrow-left-right",
        "resolver" => "git-merge",
        "class" => "braces",
        "interface" => "file-type",
        "enum" => "list",
        "module" => "boxes",
        "application" => "app-window",
        "library" => "library",
        "environments" => "leaf",
        "config" => "settings",
        "web-worker" => "cpu",
        "service-worker" => "wifi",
        "app-shell" => "layout-template",
        _ => "wand-sparkles",
    }
}

fn request(params: &[(&str, &str)], query: &[(&str, &str)], body: Value) -> Request {
    let map = |l: &[(&str, &str)]| {
        l.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<HashMap<_, _>>()
    };
    Request {
        params: map(params),
        query: map(query),
        body,
        headers: HashMap::new(),
    }
}

fn s(v: &Value, k: &str) -> String {
    js::string_or_empty(v.get(k))
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Array(a) => a
            .iter()
            .map(|x| js::string(Some(x)))
            .collect::<Vec<_>>()
            .join(", "),
        v => js::string(Some(v)),
    }
}

/// Le opzioni di un generatore recente come testo: `standalone · style=scss`
fn options_text(o: &Value) -> String {
    o.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| match v {
            Value::Bool(true) => k.clone(),
            Value::Bool(false) => format!("no-{k}"),
            v => format!("{k}={}", value_text(v)),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Un campo dello schema come campo del nodo `fields` (chiave = nome dell'opzione)
fn field(f: &Value, default: &Value) -> Value {
    let name = s(f, "name");
    let label = if f["required"] == true {
        format!("{name} *")
    } else {
        name.clone()
    };
    let hint = s(f, "description");
    let d = if default.is_null() {
        f["default"].clone()
    } else {
        default.clone()
    };
    match f["type"].as_str().unwrap_or("string") {
        "boolean" => json!({ "key": name, "label": label, "type": "checkbox", "hint": hint,
            "default": d == true }),
        "enum" => {
            let mut options = vec![
                json!({ "value": "", "label": format!("({})", if d.is_null() { "—".into() } else { value_text(&d) }) }),
            ];
            options.extend(
                f["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| json!({ "value": c, "label": js::string(Some(c)) })),
            );
            json!({ "key": name, "label": label, "type": "select", "hint": hint, "options": options })
        }
        "number" | "integer" => {
            json!({ "key": name, "label": label, "type": "number", "hint": hint,
            "placeholder": value_text(&d) })
        }
        "list" => {
            let choices = f["choices"]
                .as_array()
                .map(|c| {
                    c.iter()
                        .map(|x| js::string(Some(x)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            json!({ "key": name, "label": label, "type": "text", "placeholder": value_text(&d),
                "hint": if choices.is_empty() { hint } else { format!("{hint} [{choices}]") } })
        }
        _ => {
            json!({ "key": name, "label": label, "type": "text", "hint": hint, "placeholder": value_text(&d) })
        }
    }
}

/// I valori del form (testo dei campi) come opzioni di ng, con il tipo dello schema
fn options_of(fields: &[Value], values: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for f in fields {
        let name = s(f, "name");
        let Some(v) = values.get(&name).filter(|v| !v.is_null() && *v != "") else {
            continue;
        };
        let v = match f["type"].as_str().unwrap_or("string") {
            "list" | "strings" => json!(
                js::string(Some(v))
                    .split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
            ),
            _ => v.clone(),
        };
        out.insert(name, v);
    }
    out
}

/// Un lavoro: l'output di una rotta in streaming, raccolto per la finestra della sezione
struct Job {
    id: String,
    project: String,
    title: String,
    text: String,
    files: Vec<Value>,
    code: Option<Value>,
    done: bool,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

struct JobSse(String);

impl JobSse {
    fn with(&self, f: impl FnOnce(&mut Job)) {
        if let Some(j) = JOBS
            .lock()
            .expect("jobs")
            .iter_mut()
            .find(|j| j.id == self.0)
        {
            f(j);
        }
    }
}

impl Sse for JobSse {
    fn send(&self, kind: &str, data: Value) -> bool {
        self.with(|j| match kind {
            "stdout" => j.text.push_str(&js::string(Some(&data))),
            "files" => j.files = data.as_array().cloned().unwrap_or_default(),
            "exit" => j.code = Some(data),
            _ => {}
        });
        true
    }
    fn comment(&self, _text: &str) -> bool {
        true
    }
    fn closed(&self) -> bool {
        false
    }
    fn end(&self) {
        self.with(|j| j.done = true);
    }
}

fn new_job(project: &str, title: String) -> Arc<JobSse> {
    let id = format!("j{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let mut jobs = JOBS.lock().expect("jobs");
    jobs.push(Job {
        id: id.clone(),
        project: project.into(),
        title,
        text: String::new(),
        files: vec![],
        code: None,
        done: false,
    });
    let n = jobs.len();
    if n > MAX_JOBS {
        jobs.drain(..n - MAX_JOBS);
    }
    Arc::new(JobSse(id))
}

fn drop_job(sse: &JobSse) {
    JOBS.lock().expect("jobs").retain(|j| j.id != sse.0);
}

impl Inner {
    pub(crate) fn native_route(
        self: &Arc<Self>,
        handler: &str,
        req: &Request,
    ) -> Option<Result<Value>> {
        Some(match handler {
            "nativeProjects" => Ok(self.native_projects()),
            "nativeView" => self.native_view(req),
            "nativeGenerator" => self.native_generator(req),
            "nativeAddFields" => self.native_add_fields(req),
            "nativeUpdates" => self.native_updates(req),
            "nativeJob" => Ok(native_job(req.query("id").unwrap_or(""))),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn native_projects(&self) -> Value {
        Value::Array(
            self.ctx
                .projects(&["angular"])
                .into_iter()
                .map(|p| json!({ "id": p.id, "label": p.label, "path": p.path.to_string_lossy() }))
                .collect(),
        )
    }

    fn workspace(self: &Arc<Self>, id: &str) -> Result<Value> {
        self.route("workspace", &request(&[("id", id)], &[], json!({})))
    }

    fn native_view(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let Some(p) = self.ctx.projects(&[]).into_iter().find(|p| p.id == id) else {
            return Ok(Value::Null);
        };
        let head = json!({ "id": p.id, "label": p.label, "path": p.path.to_string_lossy() });
        let ws = match self.workspace(id) {
            Ok(ws) => ws,
            Err(e) => {
                return Ok(
                    json!({ "project": head, "error": { "code": format!("angular-cli.{}", e.name), "params": e.params } }),
                );
            }
        };
        let q = req.query("q").unwrap_or("").trim().to_lowercase();
        let installed = ws["installed"] == true;
        let many = ws["projects"].as_array().is_some_and(|a| a.len() > 1);
        let apps: Vec<Value> = ws["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| {
                let lib = x["type"] == "library";
                json!({ "name": x["name"], "type": format!("type.{}", s(x, "type")), "icon": if lib { "library" } else { "app-window" }, "root": x["root"] })
            })
            .collect();
        let base = ws["collections"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["name"] == crate::angular::DEFAULT_COLLECTION);
        let featured: Vec<Value> = if q.is_empty() {
            FEATURED
                .iter()
                .filter_map(|n| base.and_then(|b| b["schematics"].as_array()?.iter().find(|x| x["name"] == *n)))
                .map(|x| {
                    let n = s(x, "name");
                    let alias = x["aliases"].get(0).map(|a| js::string(Some(a))).unwrap_or_else(|| n.clone());
                    json!({ "name": n, "icon": icon(&n), "title": format!("featured.{n}"), "hint": format!("featured.{n}Hint"),
                        "cmd": format!("ng g {alias}"), "collection": crate::angular::DEFAULT_COLLECTION })
                })
                .collect()
        } else {
            vec![]
        };
        let matches = |x: &Value| {
            q.is_empty()
                || s(x, "name").contains(&q)
                || x["aliases"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|a| js::string(Some(a)) == q))
                || s(x, "description").to_lowercase().contains(&q)
        };
        let collections: Vec<Value> = ws["collections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let items: Vec<Value> = c["schematics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|x| matches(x))
                    .map(|x| {
                        let n = s(x, "name");
                        let aliases = x["aliases"].as_array().map(|a| a.iter().map(|x| js::string(Some(x))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                        json!({ "collection": c["name"], "name": n, "icon": icon(&n), "aliases": aliases, "description": x["description"] })
                    })
                    .collect();
                (!items.is_empty()).then(|| json!({ "name": c["name"], "version": c["version"], "items": items }))
            })
            .collect();
        let recent: Vec<Value> = ws["recent"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| self.recent_row(r, many))
            .collect();
        let empty = if !installed || !collections.is_empty() {
            ""
        } else if ws["collections"].as_array().is_some_and(|c| !c.is_empty()) {
            "noMatch"
        } else {
            "noSchematics"
        };
        Ok(json!({
            "project": head, "error": null, "installed": installed, "nodeModules": ws["nodeModules"],
            "notice": if installed { "" } else if ws["nodeModules"] == true { "notInstalledCli" } else { "notInstalled" },
            "cli": value_text(&ws["cli"]), "core": value_text(&ws["core"]),
            "hasCli": js::truthy(ws.get("cli")), "hasCore": js::truthy(ws.get("core")),
            "apps": apps, "featured": featured, "hasFeatured": !featured.is_empty(), "recent": recent, "hasRecent": !recent.is_empty(),
            "collections": collections, "empty": empty, "npm": self.ctx.require("npm"),
            "busy": ws["busy"],
        }))
    }

    fn recent_row(&self, r: &Value, many: bool) -> Value {
        let mut values = r["options"].as_object().cloned().unwrap_or_default();
        for (k, v) in values.iter_mut() {
            let _ = k;
            if let Value::Array(a) = v {
                *v = json!(
                    a.iter()
                        .map(|x| js::string(Some(x)))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        if js::truthy(r.get("project")) {
            values.insert(PROJECT.into(), r["project"].clone());
        }
        let opts = options_text(&r["options"]);
        let coll = s(r, "collection");
        json!({
            "collection": coll, "schematic": r["schematic"], "icon": icon(&s(r, "schematic")),
            "other": coll != crate::angular::DEFAULT_COLLECTION, "project": if many { s(r, "project") } else { String::new() },
            "options": opts.clone(), "defaults": opts.is_empty(), "values": values,
        })
    }

    /// Il form di un generatore: progetto del workspace, nome, cartella, opzioni dello schema
    fn native_generator(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let collection = req
            .query("collection")
            .unwrap_or(crate::angular::DEFAULT_COLLECTION);
        let schematic = req.query("schematic").unwrap_or("");
        let d = self.route(
            "schematic",
            &request(
                &[("id", id)],
                &[("collection", collection), ("name", schematic)],
                json!({}),
            ),
        )?;
        let ws = self.workspace(id)?;
        let projects: Vec<Value> = ws["projects"].as_array().cloned().unwrap_or_default();
        let target = projects
            .iter()
            .find(|x| x["name"] == ws["defaultProject"])
            .or(projects.first())
            .map(|x| s(x, "name"))
            .unwrap_or_default();
        let defaults = d["defaults"][&target].clone();
        let mut fields = vec![];
        if d["projectOption"] == true && projects.len() > 1 {
            let mut options = vec![json!({ "value": "", "label": format!("({target})") })];
            options.extend(projects.iter().map(|x| json!({ "value": x["name"], "label": format!("{} · {}", s(x, "name"), s(x, "type")) })));
            fields.push(
                json!({ "key": PROJECT, "label": "project", "type": "select", "options": options }),
            );
        }
        if let Some(pos) = d["positional"].as_object() {
            let pos = Value::Object(pos.clone());
            let label = if pos["required"] == true {
                format!("{} *", s(&pos, "name"))
            } else {
                s(&pos, "name")
            };
            let hint = [s(&pos, "label"), s(&pos, "description")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default();
            if pos["type"] == "enum" {
                let options: Vec<Value> = pos["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| json!({ "value": c, "label": js::string(Some(c)) }))
                    .collect();
                fields.push(json!({ "key": NAME, "label": label, "type": "select", "options": options, "hint": hint }));
            } else {
                fields.push(json!({ "key": NAME, "label": label, "type": "text", "hint": hint }));
            }
        }
        if d["pathOption"] == true {
            let folder = projects
                .iter()
                .find(|x| x["name"] == target.as_str())
                .map(|x| s(x, "defaultPath"))
                .unwrap_or_default();
            fields.push(json!({ "key": FOLDER, "label": "path", "type": "text", "placeholder": folder, "dependsOn": [PROJECT] }));
        }
        let schema: Vec<Value> = d["fields"].as_array().cloned().unwrap_or_default();
        // prima i campi, poi le caselle (come la pagina web)
        for boolean in [false, true] {
            for f in schema
                .iter()
                .filter(|f| (f["type"] == "boolean") == boolean)
            {
                fields.push(field(f, &defaults[&s(f, "name")]));
            }
        }
        let prefix = if collection == crate::angular::DEFAULT_COLLECTION {
            String::new()
        } else {
            format!("{collection}:")
        };
        Ok(json!({
            "title": format!("ng generate {prefix}{}", s(&d, "name")), "description": d["description"],
            "fields": fields, "needName": d["positional"]["required"] == true,
        }))
    }

    /// Il corpo di generate/preview dai valori del form
    fn generate_body(self: &Arc<Self>, b: &Value) -> Result<Value> {
        let id = s(b, "project");
        let collection = s(b, "collection");
        let schematic = s(b, "schematic");
        let d = self.route(
            "schematic",
            &request(
                &[("id", &id)],
                &[("collection", &collection), ("name", &schematic)],
                json!({}),
            ),
        )?;
        let values = b["values"].as_object().cloned().unwrap_or_default();
        let schema: Vec<Value> = d["fields"].as_array().cloned().unwrap_or_default();
        let mut body = json!({ "collection": collection, "schematic": schematic,
            "options": options_of(&schema, &values) });
        for (key, name) in [(NAME, "name"), (PROJECT, "project"), (FOLDER, "folder")] {
            let v = js::trim(&js::string_or_empty(values.get(key)))
                .trim_end_matches('/')
                .to_string();
            if !v.is_empty() {
                body[name] = json!(v);
            }
        }
        Ok(body)
    }

    fn native_add_fields(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let pkg = req.query("package").unwrap_or("");
        let r = self.route(
            "addOptions",
            &request(&[("id", id)], &[("package", pkg)], json!({})),
        )?;
        let fields: Vec<Value> = r["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| field(f, &Value::Null))
            .collect();
        Ok(
            json!({ "package": r["package"], "installed": r["installed"], "fields": fields, "hasFields": !fields.is_empty() }),
        )
    }

    fn native_updates(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let r = self.route("updates", &request(&[("id", id)], &[], json!({})))?;
        let rows: Vec<Value> = r["updates"].as_array().cloned().unwrap_or_default();
        let targets: Vec<Value> = rows.iter().map(|u| u["target"].clone()).collect();
        Ok(
            json!({ "ok": r["ok"], "output": r["output"], "rows": rows, "none": rows.is_empty() && r["ok"] == true,
            "many": rows.len() > 1, "all": targets }),
        )
    }

    /// Una rotta in streaming come lavoro: la finestra dell'output si apre; un albero git con
    /// modifiche chiede prima di procedere (e rifà la chiamata con confirmDirty)
    fn start(
        self: &Arc<Self>,
        handler: &str,
        project: &str,
        title: String,
        body: Value,
        again: Value,
    ) -> Result<Value> {
        let sse = new_job(project, title.clone());
        match self.stream(
            handler,
            &request(&[("id", project)], &[], body),
            sse.clone(),
        ) {
            Ok(()) => Ok(json!({ "ok": true, "job": sse.0, "ui": {
                "set": { "jobId": sse.0, "jobTitle": title }, "open": "job", "reload": ["view"] } })),
            Err(e) if e.status == 409 && e.name == "git_dirty" => {
                drop_job(&sse);
                let files: Vec<String> = e.extra["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(30)
                    .map(|f| js::string(Some(f)))
                    .collect();
                let mut then = again;
                then["body"]["confirmDirty"] = json!(true);
                Ok(json!({ "ui": { "confirm": {
                    "title": "dirty.title", "text": { "key": "dirty.text", "params": { "count": e.params["count"] } },
                    "code": files.join("\n"), "ok": "dirty.proceed", "variant": "danger" }, "then": then } }))
            }
            Err(e) => {
                drop_job(&sse);
                Err(e)
            }
        }
    }

    fn native_op(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let b = &req.body;
        let project = s(b, "project");
        let again = |op: &str| json!({ "method": "POST", "path": "/native/:op", "params": { "op": op }, "body": b });
        match req.param("op") {
            "preview" => {
                let body = self.generate_body(b)?;
                let r = self.route("preview", &request(&[("id", &project)], &[], body))?;
                let files: Vec<Value> = r["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| json!({ "action": format!("action.{}", s(f, "action")), "path": f["path"], "conflict": f["conflict"] == true,
                        "tone": if f["conflict"] == true { "danger" } else if f["action"] == "create" { "success" } else { "accent" } }))
                    .collect();
                let failed = r["code"] != 0;
                let preview = json!({
                    "shown": true, "command": r["command"], "ok": r["ok"], "failed": failed, "output": r["output"],
                    "nothing": !failed && r["nothing"] == true && files.is_empty(), "files": files,
                    "conflicts": r["conflicts"].as_array().map(|c| c.len()).unwrap_or(0),
                    "hasConflicts": r["conflicts"].as_array().is_some_and(|c| !c.is_empty()),
                });
                Ok(json!({ "ok": true, "ui": { "set": { "preview": preview } } }))
            }
            "generate" => {
                let body = self.generate_body(b)?;
                let name = s(&body, "name");
                let title = format!(
                    "ng generate {}{}",
                    s(b, "schematic"),
                    if name.is_empty() {
                        String::new()
                    } else {
                        format!(" {name}")
                    }
                );
                self.start("generate", &project, title, body, again("generate"))
            }
            "add" => {
                let pkg = js::trim(&s(b, "package")).to_string();
                let fields: Vec<Value> = self
                    .route(
                        "addOptions",
                        &request(&[("id", &project)], &[("package", &pkg)], json!({})),
                    )
                    .ok()
                    .and_then(|r| r["fields"].as_array().cloned())
                    .unwrap_or_default();
                let values = b["values"].as_object().cloned().unwrap_or_default();
                let mut options = options_of(&fields, &values);
                // le caselle uguali al predefinito non servono
                for f in &fields {
                    let n = s(f, "name");
                    if f["type"] == "boolean"
                        && options.get(&n) == Some(&json!(f["default"] == true))
                    {
                        options.shift_remove(&n);
                    }
                }
                let mut body = json!({ "package": pkg, "options": options });
                if b["confirmDirty"] == true {
                    body["confirmDirty"] = json!(true);
                }
                self.start("add", &project, format!("ng add {pkg}"), body, again("add"))
            }
            "update" => {
                let packages = b["packages"].clone();
                let names = packages
                    .as_array()
                    .map(|p| {
                        p.iter()
                            .map(|x| js::string(Some(x)))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let mut body = json!({ "packages": packages });
                if b["confirmDirty"] == true {
                    body["confirmDirty"] = json!(true);
                }
                self.start(
                    "update",
                    &project,
                    format!("ng update {names}"),
                    body,
                    again("update"),
                )
            }
            "clearRecent" => {
                self.route("clearRecent", &request(&[("id", &project)], &[], json!({})))?;
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "npmInstall" => {
                self.ctx.service_call(
                    "npm",
                    "call",
                    &[
                        json!("runScript"),
                        json!({ "id": project }),
                        json!({ "script": "install" }),
                    ],
                )?;
                Ok(
                    json!({ "ok": true, "ui": { "toast": { "text": { "key": "toast.npmInstall" }, "kind": "success" } } }),
                )
            }
            _ => Err(Error::new(404, "project_not_found", json!({}))),
        }
    }

    /// Il widget: versione della CLI, generatori rapidi, recenti
    pub(crate) fn native_widget(self: &Arc<Self>, req: &Request) -> Result<Value> {
        let id = req.query("project").unwrap_or("");
        let ws = match self.workspace(id) {
            Ok(ws) => ws,
            Err(e) => {
                return Ok(
                    json!({ "error": { "code": format!("angular-cli.{}", e.name), "params": e.params } }),
                );
            }
        };
        let available: Vec<String> = ws["collections"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["name"] == crate::angular::DEFAULT_COLLECTION)
            .and_then(|c| c["schematics"].as_array())
            .into_iter()
            .flatten()
            .map(|x| s(x, "name"))
            .collect();
        let quick: Vec<Value> = QUICK
            .iter()
            .filter(|n| available.iter().any(|a| a == *n))
            .map(|n| json!({ "name": n, "icon": icon(n), "main": FEATURED.contains(n) }))
            .collect();
        let many = ws["projects"].as_array().is_some_and(|a| a.len() > 1);
        let recent: Vec<Value> = ws["recent"]
            .as_array()
            .into_iter()
            .flatten()
            .take(4)
            .map(|r| self.recent_row(r, many))
            .collect();
        let apps = ws["projects"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| s(x, "name"))
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default();
        let installed = ws["installed"] == true;
        Ok(json!({
            "error": null, "installed": installed, "cli": value_text(&ws["cli"]),
            "notice": if installed { "" } else if ws["nodeModules"] == true { "notInstalledCli" } else { "notInstalled" },
            "quick": quick, "recent": recent, "hasRecent": !recent.is_empty(), "apps": apps,
        }))
    }
}

fn native_job(id: &str) -> Value {
    let jobs = JOBS.lock().expect("jobs");
    let Some(j) = jobs.iter().find(|j| j.id == id) else {
        return Value::Null;
    };
    let files: Vec<Value> = j
        .files
        .iter()
        .map(|f| json!({ "action": format!("action.{}", s(f, "action")), "path": f["path"] }))
        .collect();
    let ok = j.code.as_ref().is_some_and(|c| *c == 0);
    json!({
        "title": j.title, "project": j.project, "text": j.text, "done": j.done, "running": !j.done,
        "code": j.code.as_ref().map(value_text).unwrap_or_default(), "ok": j.done && ok, "failed": j.done && !ok,
        "files": files, "hasFiles": !files.is_empty(),
    })
}
