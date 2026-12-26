//! Angular CLI (Kelbo 3): generatori (schematic) dei workspace Angular dei progetti con un form
//! costruito dal loro schema.json, anteprima con --dry-run prima di scrivere, ng add e ng
//! update. Sempre la CLI del progetto (node_modules/@angular/cli, avviata con Node, senza
//! shell), mai una globale. Riscrittura in Rust di `server.js` e `angular.js` (1.1.3): stesse
//! rotte, risposte, errori e strumenti MCP.

#![allow(clippy::result_large_err)]

mod angular;
mod native;

use angular::{DEFAULT_COLLECTION, Schema, Workspace, fail};
use kelbo_ext::process::{self, Options, Proc};
use kelbo_ext::{Ctx, Error, Extension, Map, Project, Request, Result, Sse, Value, js, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(60);
const UPDATES_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_OUTPUT: usize = 400_000;
const MAX_RECENT: usize = 10;
const MAX_SHOWN: usize = 20_000;

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

/// Risultato di ng: codice d'uscita e output senza colori
struct NgRun {
    code: Value,
    output: String,
}

/// Il comando di "ng generate" pronto, con quello che serve a ricordarlo
struct GenerateCommand {
    ws: Workspace,
    collection: String,
    schematic: String,
    project: Option<Value>,
    args: Vec<String>,
    options: Map<String, Value>,
}

/// Chi riceve l'output di ng man mano che arriva
type OnData = Arc<dyn Fn(&str) + Send + Sync>;
/// Quello da fare con il risultato di ng in streaming (ricordare il generatore)
type After = Box<dyn FnOnce(&NgRun) + Send>;

static NEXT: AtomicU64 = AtomicU64::new(1);

struct Inner {
    ctx: Arc<dyn Ctx>,
    /// progetti con un'operazione che scrive (generate, add, update)
    busy: Mutex<HashSet<String>>,
    /// processi figli, fermati allo spegnimento
    running: Mutex<Vec<(u64, Proc)>>,
}

/// Il progetto torna libero quando questo valore sparisce
struct Unlock(Arc<Inner>, String);

impl Drop for Unlock {
    fn drop(&mut self) {
        self.0.busy.lock().expect("busy").remove(&self.1);
    }
}

fn shown(args: &[String]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|a| {
            if angular::needs_quotes(a) {
                serde_json::to_string(a).unwrap_or_default()
            } else {
                a.clone()
            }
        })
        .collect();
    format!("ng {}", parts.join(" "))
}

/// File cambiati nell'albero di lavoro Git (None fuori da un repository o senza git)
fn git_changes(dir: &Path) -> Option<Vec<String>> {
    if !kelbo_ext::has_command("git") {
        return None;
    }
    let mut c = std::process::Command::new("git");
    c.args(["status", "--porcelain", "--untracked-files=normal"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let mut child = c.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut stdout, &mut buf).ok();
        buf
    });
    // execFile con timeout 15 s
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let out = reader.join().ok()?;
    // maxBuffer di execFile: 1 MB
    if !status?.success() || out.len() > 1024 * 1024 {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out)
            .split('\n')
            .filter(|l| !l.is_empty())
            .map(|l| js::trim(&l.chars().skip(3).collect::<String>()).to_string())
            .take(200)
            .collect(),
    )
}

impl Inner {
    fn project_or_404(&self, id: Option<&Value>) -> Result<Project> {
        let p = match id {
            Some(Value::String(s)) => self.ctx.project(s),
            _ => None,
        };
        p.ok_or_else(|| {
            err(
                404,
                "project_not_found",
                json!({ "id": js::string_or_undefined(id) }),
            )
        })
    }

    fn param_project(&self, req: &Request) -> Result<Project> {
        self.project_or_404(Some(&json!(req.param("id"))))
    }

    fn workspace_of(&self, p: &Project) -> Result<Workspace> {
        if !p.path.join("angular.json").exists() {
            return Err(err(404, "not_angular", json!({ "project": p.label })));
        }
        angular::workspace(&p.path)
    }

    fn installed_workspace(&self, p: &Project) -> Result<Workspace> {
        let ws = self.workspace_of(p)?;
        if !ws.installed {
            return Err(err(409, "not_installed", json!({ "project": p.label })));
        }
        Ok(ws)
    }

    // ---- generatori ----

    fn collections(&self, p: &Project) -> Vec<Value> {
        angular::collection_names(&p.path)
            .into_iter()
            .filter_map(|name| {
                let schematics: Vec<Value> = angular::schematics_of(&p.path, &name)
                    .iter()
                    .map(|s| Value::Object(s.public()))
                    .collect();
                if schematics.is_empty() {
                    return None;
                }
                let mut parts = vec!["node_modules"];
                parts.extend(name.split('/'));
                parts.push("package.json");
                let file = angular::join(&p.path, &parts);
                let mut c = Map::new();
                c.insert("name".into(), json!(name));
                // JSON.parse(…).version: null se il file non si legge, assente se non c'è
                let version = match std::fs::read_to_string(&file)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                {
                    None | Some(Value::Null) => Some(Value::Null),
                    Some(v) => v.get("version").cloned(),
                };
                if let Some(v) = version {
                    c.insert("version".into(), v);
                }
                c.insert("schematics".into(), Value::Array(schematics));
                Some(Value::Object(c))
            })
            .collect()
    }

    /// Lo schematic (anche per alias) con il suo schema
    fn schematic_or_404(
        &self,
        p: &Project,
        collection: &Value,
        schematic: &Value,
    ) -> Result<(angular::Schematic, Schema)> {
        let test = |v: &Value, re: &regex::Regex| {
            let s = if js::truthy(Some(v)) {
                js::string(Some(v))
            } else {
                String::new()
            };
            re.is_match(&s)
        };
        if !test(collection, &angular::COLLECTION_RE) || !test(schematic, &angular::SCHEMATIC_RE) {
            return Err(err(400, "schematic_invalid", json!({})));
        }
        let names = angular::collection_names(&p.path);
        let Some(c) = collection.as_str().filter(|c| names.iter().any(|n| n == c)) else {
            return Err(err(
                404,
                "collection_not_found",
                json!({ "collection": collection }),
            ));
        };
        let found = angular::schematics_of(&p.path, c).into_iter().find(|x| {
            schematic
                .as_str()
                .is_some_and(|s| x.name == s || x.aliases.iter().any(|a| a == s))
        });
        let Some(s) = found else {
            let label = format!(
                "{}:{}",
                js::string_or_undefined(Some(collection)),
                js::string_or_undefined(Some(schematic))
            );
            return Err(err(
                404,
                "schematic_not_found",
                json!({ "schematic": label }),
            ));
        };
        let schema = angular::read_schema(s.schema_file.as_deref());
        Ok((s, schema))
    }

    /// Argomenti di "ng generate" dal corpo di una richiesta (validati)
    fn generate_command(&self, p: &Project, body: &Value) -> Result<GenerateCommand> {
        let ws = self.installed_workspace(p)?;
        // { collection = DEFAULT_COLLECTION } = body: solo se manca, non se è null
        let collection = body
            .get("collection")
            .cloned()
            .unwrap_or_else(|| json!(DEFAULT_COLLECTION));
        let schematic = body.get("schematic").cloned().unwrap_or(Value::Null);
        let (s, schema) = self.schematic_or_404(p, &collection, &schematic)?;
        let collection = collection.as_str().unwrap_or_default().to_string();
        // project || ws.defaultProject || undefined
        let target: Option<Value> = [body.get("project"), Some(&ws.default_project)]
            .into_iter()
            .flatten()
            .find(|v| js::truthy(Some(v)))
            .cloned();
        let defaults = match &target {
            Some(t) => angular::defaults_for(&ws, Some(t), &collection, &s.name),
            None => Map::new(),
        };
        let target_project = ws
            .projects
            .iter()
            .find(|x| target.as_ref().and_then(Value::as_str) == Some(x.name.as_str()));
        let options = match body.get("options") {
            Some(o) if js::truthy(Some(o)) => o.clone(),
            _ => json!({}),
        };
        let (args, chosen) = angular::generate_args(angular::GenerateInput {
            collection: &collection,
            schematic: &s.name,
            schema: &schema,
            project: target.as_ref(),
            projects: ws.projects.iter().map(|x| x.name.clone()).collect(),
            name: body.get("name"),
            options: &options,
            defaults: &defaults,
            folder: body.get("folder"),
            base_folder: target_project.map(angular::default_path),
        })?;
        Ok(GenerateCommand {
            ws,
            collection,
            schematic: s.name,
            project: target,
            args,
            options: chosen,
        })
    }

    // ---- ng add ----

    /// Campi dello schematic ng-add di un pacchetto installato → { installed, fields | null }
    fn ng_add_fields(&self, p: &Project, name: &str) -> (bool, Option<Vec<Value>>) {
        let Some((file, pkg_dir)) = angular::collection_file(&p.path, name) else {
            let mut parts = vec!["node_modules"];
            parts.extend(name.split('/'));
            parts.push("package.json");
            return (angular::join(&p.path, &parts).exists(), None);
        };
        let meta = angular::read_json(&file)
            .and_then(|d| d.get("schematics").and_then(|s| s.get("ng-add")).cloned());
        let Some(schema) = meta
            .as_ref()
            .and_then(|m| m.get("schema"))
            .and_then(Value::as_str)
        else {
            return (true, None);
        };
        let f = angular::resolve(file.parent().unwrap_or(Path::new("")), schema);
        let inside = f != pkg_dir && f.starts_with(&pkg_dir);
        (true, inside.then(|| angular::read_schema(Some(&f)).fields))
    }

    // ---- processi ----

    /// ng con gli argomenti dati nella cartella del progetto; `on_data` per l'output in diretta
    fn run_ng(
        &self,
        p: &Project,
        ws: &Workspace,
        args: &[String],
        timeout: Option<Duration>,
        on_data: Option<OnData>,
    ) -> NgRun {
        let output = Arc::new(Mutex::new((String::new(), 0usize)));
        let add = {
            let output = output.clone();
            let on_data = on_data.clone();
            move |text: &str| {
                {
                    let mut o = output.lock().expect("output");
                    if o.1 < MAX_OUTPUT {
                        o.0.push_str(text);
                        o.1 += js::length(text);
                    }
                }
                if let Some(f) = &on_data {
                    f(text);
                }
            }
        };
        let add = Arc::new(add);
        let mut argv: Vec<String> = vec![
            ws.ng_bin
                .as_ref()
                .map(|b| b.to_string_lossy().to_string())
                .unwrap_or_default(),
        ];
        argv.extend(args.iter().cloned());
        let (tx, rx) = channel::<Option<Value>>();
        let out_add = add.clone();
        let env = [
            ("NG_CLI_ANALYTICS", "false"),
            ("NO_COLOR", "1"),
            ("FORCE_COLOR", "0"),
            ("NG_FORCE_TTY", "false"),
        ];
        let opts = Options {
            cwd: Some(&p.path),
            group: false,
            shell: false,
            no_stderr: false,
            env: &env,
        };
        let spawned = process::spawn_with(
            "node",
            &argv,
            opts,
            move |t: String| out_add(&t),
            move |code| {
                let _ = tx.send(code);
            },
        );
        let code = match spawned {
            Ok(proc) => {
                let id = NEXT.fetch_add(1, Ordering::SeqCst);
                self.running
                    .lock()
                    .expect("running")
                    .push((id, proc.clone()));
                let code = match timeout {
                    Some(t) => match rx.recv_timeout(t) {
                        Ok(c) => c,
                        Err(RecvTimeoutError::Timeout) => {
                            add(&format!("\n[timeout {}s]\n", t.as_secs()));
                            proc.kill(true);
                            rx.recv().ok().flatten()
                        }
                        Err(RecvTimeoutError::Disconnected) => None,
                    },
                    None => rx.recv().ok().flatten(),
                };
                self.running
                    .lock()
                    .expect("running")
                    .retain(|(x, _)| *x != id);
                code
            }
            Err(e) => {
                // come Node: evento "error", poi "close" con il codice negativo
                add(&format!("\n[error: spawn node {}]\n", e.code));
                Some(json!(e.errno))
            }
        };
        let text = output.lock().expect("output").0.clone();
        NgRun {
            code: code.filter(|c| !c.is_null()).unwrap_or(json!(-1)),
            output: angular::strip_ansi(&text),
        }
    }

    fn check_clean(&self, p: &Project, confirmed: Option<&Value>) -> Result<bool> {
        let files = git_changes(&p.path);
        if let Some(f) = &files
            && !f.is_empty()
            && confirmed != Some(&Value::Bool(true))
        {
            return Err(err(409, "git_dirty", json!({ "count": f.len() }))
                .with_extra(json!({ "files": f })));
        }
        Ok(files.is_some_and(|f| !f.is_empty()))
    }

    // ---- generatori recenti (per computer, non esportati) ----

    fn recent_file(&self) -> PathBuf {
        self.ctx.data_dir().join("recent.json")
    }

    fn read_recent(&self) -> Map<String, Value> {
        match angular::read_json(&self.recent_file()) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }

    fn write_recent(&self, all: &Map<String, Value>, atomic: bool) {
        let text = serde_json::to_string_pretty(all).unwrap_or_default();
        let file = self.recent_file();
        if atomic {
            let tmp = PathBuf::from(format!("{}.tmp", file.to_string_lossy()));
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &file);
            }
        } else {
            let _ = std::fs::write(&file, text);
        }
    }

    fn remember(&self, project_id: &str, cmd: &GenerateCommand) {
        let mut all = self.read_recent();
        let entry = all
            .get(project_id)
            .filter(|e| e.is_object() || e.is_array())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let key = format!("{}:{}", cmd.collection, cmd.schematic);
        let options = Value::Object(cmd.options.clone());
        let mut item = Map::new();
        item.insert("collection".into(), json!(cmd.collection));
        item.insert("schematic".into(), json!(cmd.schematic));
        if let Some(p) = cmd.project.as_ref().filter(|p| js::truthy(Some(p))) {
            item.insert("project".into(), p.clone());
        }
        item.insert("options".into(), options.clone());
        item.insert("at".into(), json!(kelbo_ext::iso_now()));
        let opts = angular::js_json(&options);
        let mut list: Vec<Value> = vec![Value::Object(item)];
        list.extend(
            entry
                .get("recent")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|r| {
                    !(r.get("collection") == Some(&json!(cmd.collection))
                        && r.get("schematic") == Some(&json!(cmd.schematic))
                        && r.get("project") == cmd.project.as_ref()
                        && r.get("options").map(angular::js_json) == Some(opts.clone()))
                })
                .cloned(),
        );
        list.truncate(MAX_RECENT);
        let mut last = match entry.get("last") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        last.insert(key, options);
        all.insert(project_id.into(), json!({ "recent": list, "last": last }));
        self.write_recent(&all, true);
    }

    /// (recenti, ultime opzioni per schematic)
    fn recent_of(&self, project_id: &str) -> (Vec<Value>, Value) {
        let all = self.read_recent();
        let e = all.get(project_id);
        let recent = e
            .and_then(|e| e.get("recent"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let last = e
            .and_then(|e| e.get("last"))
            .filter(|l| l.is_object() || l.is_array())
            .cloned()
            .unwrap_or_else(|| json!({}));
        (recent, last)
    }

    // ---- dati pubblici ----

    fn summary(&self, p: &Project) -> Result<Map<String, Value>> {
        let ws = self.workspace_of(p)?;
        let projects: Vec<Value> = ws
            .projects
            .iter()
            .map(|x| {
                json!({
                    "name": x.name, "type": if x.library { "library" } else { "application" },
                    "root": x.root, "sourceRoot": x.source_root, "prefix": x.prefix,
                    "defaultPath": angular::default_path(x),
                })
            })
            .collect();
        let mut m = Map::new();
        m.insert("projects".into(), Value::Array(projects));
        m.insert("defaultProject".into(), ws.default_project.clone());
        m.insert("defaults".into(), Value::Object(ws.defaults.clone()));
        m.insert("cli".into(), ws.cli.clone());
        m.insert("core".into(), ws.core.clone());
        m.insert("nodeModules".into(), json!(ws.node_modules));
        m.insert("installed".into(), json!(ws.installed));
        Ok(m)
    }

    fn schematic_detail(&self, p: &Project, collection: &str, schematic: &str) -> Result<Value> {
        let ws = self.workspace_of(p)?;
        let (s, schema) = self.schematic_or_404(p, &json!(collection), &json!(schematic))?;
        let defaults: Map<String, Value> = ws
            .projects
            .iter()
            .map(|x| {
                (
                    x.name.clone(),
                    Value::Object(angular::defaults_for(
                        &ws,
                        Some(&json!(x.name)),
                        collection,
                        &s.name,
                    )),
                )
            })
            .collect();
        let mut m = Map::new();
        m.insert("collection".into(), json!(collection));
        m.insert("name".into(), json!(s.name));
        m.insert("description".into(), json!(s.description));
        m.insert("aliases".into(), json!(s.aliases));
        m.extend(schema.to_map());
        m.insert("defaults".into(), Value::Object(defaults));
        let last = self
            .recent_of(&p.id)
            .1
            .get(format!("{collection}:{}", s.name))
            .filter(|v| js::truthy(Some(v)))
            .cloned();
        m.insert("last".into(), last.unwrap_or(Value::Null));
        Ok(Value::Object(m))
    }

    fn preview(&self, p: &Project, body: &Value) -> Result<Map<String, Value>> {
        let cmd = self.generate_command(p, body)?;
        let mut args = cmd.args.clone();
        args.extend(["--dry-run".to_string(), "--interactive=false".to_string()]);
        let r = self.run_ng(p, &cmd.ws, &args, Some(PREVIEW_TIMEOUT), None);
        let changes = angular::parse_changes(&r.output, Some(&p.path));
        let conflicts = changes["conflicts"]
            .as_array()
            .is_some_and(|c| !c.is_empty());
        let mut m = Map::new();
        m.insert("ok".into(), json!(r.code == json!(0) && !conflicts));
        m.insert("code".into(), r.code);
        m.insert("command".into(), json!(shown(&cmd.args)));
        m.extend(changes);
        m.insert(
            "output".into(),
            json!(angular::tail(js::trim(&r.output), MAX_SHOWN)),
        );
        Ok(m)
    }

    fn lock(self: &Arc<Self>, p: &Project) -> Result<Unlock> {
        let mut busy = self.busy.lock().expect("busy");
        if busy.contains(&p.id) {
            return Err(err(409, "busy", json!({ "project": p.label })));
        }
        busy.insert(p.id.clone());
        Ok(Unlock(self.clone(), p.id.clone()))
    }

    /// Esecuzione con l'output in SSE: stdout a pezzi, poi "files" (se richiesto) ed "exit";
    /// `after` con il risultato, a progetto ancora occupato
    fn stream_ng(
        self: &Arc<Self>,
        sse: Arc<dyn Sse>,
        p: Project,
        ws: Workspace,
        args: Vec<String>,
        parse: bool,
        after: Option<After>,
    ) -> Result<()> {
        let unlock = self.lock(&p)?;
        let me = self.clone();
        std::thread::spawn(move || {
            sse.send("stdout", json!(format!("$ {}\n", shown(&args))));
            let live = sse.clone();
            let on_data: OnData = Arc::new(move |t: &str| {
                live.send("stdout", json!(angular::strip_ansi(t)));
            });
            let r = me.run_ng(&p, &ws, &args, None, Some(on_data));
            if parse {
                sse.send(
                    "files",
                    angular::parse_changes(&r.output, None)["files"].clone(),
                );
            }
            // i recenti si scrivono prima della fine della risposta: chi chiede subito il
            // workspace li trova già
            if let Some(f) = after {
                f(&r);
            }
            sse.send("exit", r.code.clone());
            drop(unlock);
            sse.end();
        });
        Ok(())
    }

    // ---- rotte ----

    fn route(self: &Arc<Self>, handler: &str, req: &Request) -> Result<Value> {
        if handler == "nativeWidget" {
            return self.native_widget(req);
        }
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        match handler {
            // Workspace, collezioni con i loro generatori, recenti
            "workspace" => {
                let p = self.param_project(req)?;
                let mut m = self.summary(&p)?;
                let collections = if m["installed"] == true {
                    self.collections(&p)
                } else {
                    vec![]
                };
                m.insert("collections".into(), Value::Array(collections));
                let (recent, last) = self.recent_of(&p.id);
                m.insert("recent".into(), Value::Array(recent));
                m.insert("last".into(), last);
                m.insert(
                    "busy".into(),
                    json!(self.busy.lock().expect("busy").contains(&p.id)),
                );
                Ok(Value::Object(m))
            }
            // Cartelle dei sorgenti del workspace, per scegliere dove generare
            "folders" => {
                let p = self.param_project(req)?;
                let ws = self.workspace_of(&p)?;
                Ok(json!({ "folders": angular::folders(&p.path, &ws) }))
            }
            "schematic" => {
                let p = self.param_project(req)?;
                let collection = req
                    .query("collection")
                    .filter(|c| !c.is_empty())
                    .unwrap_or(DEFAULT_COLLECTION);
                self.schematic_detail(&p, collection, req.query("name").unwrap_or(""))
            }
            "preview" => {
                let p = self.param_project(req)?;
                Ok(Value::Object(self.preview(&p, &req.body)?))
            }
            "clearRecent" => {
                let p = self.param_project(req)?;
                let mut all = self.read_recent();
                all.shift_remove(&p.id);
                self.write_recent(&all, false);
                Ok(json!({ "ok": true }))
            }
            "gitStatus" => {
                let p = self.param_project(req)?;
                let files = git_changes(&p.path);
                Ok(json!({ "repository": files.is_some(), "files": files.unwrap_or_default() }))
            }
            // Opzioni di ng-add di un pacchetto già installato (fields null se non ne ha o non c'è)
            "addOptions" => {
                let p = self.param_project(req)?;
                self.workspace_of(&p)?;
                let pkg = req.query("package").unwrap_or("");
                let name = angular::package_name(&angular::check_package(Some(&json!(pkg)))?);
                let (installed, fields) = self.ng_add_fields(&p, &name);
                Ok(json!({ "package": name, "installed": installed, "fields": fields }))
            }
            // Pacchetti che ng update sa aggiornare (legge il registro npm: può metterci un po')
            "updates" => {
                let p = self.param_project(req)?;
                let ws = self.installed_workspace(&p)?;
                let r = self.run_ng(
                    &p,
                    &ws,
                    &["update".to_string()],
                    Some(UPDATES_TIMEOUT),
                    None,
                );
                Ok(json!({
                    "ok": r.code == json!(0),
                    "updates": angular::parse_updates(&r.output),
                    "output": angular::tail(js::trim(&r.output), MAX_SHOWN),
                }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn stream(self: &Arc<Self>, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let body = &req.body;
        match handler {
            "generate" => {
                let p = self.param_project(req)?;
                let cmd = self.generate_command(&p, body)?;
                let mut args = cmd.args.clone();
                args.push("--interactive=false".into());
                let me = self.clone();
                let id = p.id.clone();
                let ws = cmd.ws.clone();
                let after = Box::new(move |r: &NgRun| {
                    if r.code == json!(0) {
                        me.remember(&id, &cmd);
                    }
                });
                self.stream_ng(sse, p, ws, args, true, Some(after))
            }
            // ng add <pacchetto>: con le opzioni del form se il pacchetto è già installato e le
            // dichiara, altrimenti con le risposte predefinite (--defaults)
            "add" => {
                let p = self.param_project(req)?;
                let ws = self.installed_workspace(&p)?;
                let pkg = angular::check_package(body.get("package"))?;
                let mut args = vec![
                    "add".to_string(),
                    pkg.clone(),
                    "--skip-confirmation".into(),
                    "--interactive=false".into(),
                ];
                match body.get("options") {
                    Some(Value::Object(options)) if !options.is_empty() => {
                        let fields = self
                            .ng_add_fields(&p, &angular::package_name(&pkg))
                            .1
                            .unwrap_or_default();
                        for (key, raw) in options {
                            let Some(field) = fields.iter().find(|f| f["name"] == key.as_str())
                            else {
                                return fail("option_unknown", json!({ "option": key }));
                            };
                            if raw.is_null() || raw.as_str() == Some("") {
                                continue;
                            }
                            args.extend(angular::option_args(
                                field,
                                &angular::check_value(field, raw)?,
                            ));
                        }
                    }
                    _ => args.push("--defaults".into()),
                }
                self.check_clean(&p, body.get("confirmDirty"))?;
                self.stream_ng(sse, p, ws, args, true, None)
            }
            // ng update di uno o più pacchetti ("nome@versione" come nella tabella di ng update)
            "update" => {
                let p = self.param_project(req)?;
                let ws = self.installed_workspace(&p)?;
                let Some(list) = body
                    .get("packages")
                    .and_then(Value::as_array)
                    .filter(|l| !l.is_empty() && l.len() <= 50)
                else {
                    return Err(err(400, "packages_required", json!({})));
                };
                let packages = list
                    .iter()
                    .map(|x| angular::check_package(Some(x)))
                    .collect::<Result<Vec<_>>>()?;
                let dirty = self.check_clean(&p, body.get("confirmDirty"))?;
                let mut args = vec!["update".to_string()];
                args.extend(packages);
                if dirty {
                    args.push("--allow-dirty".into());
                }
                self.stream_ng(sse, p, ws, args, false, None)
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn tool(self: &Arc<Self>, handler: &str, a: &Value) -> Result<Value> {
        match handler {
            "workspaces" => {
                let list: Vec<Value> = self
                    .ctx
                    .projects(&["angular"])
                    .iter()
                    .map(|p| {
                        let mut m = Map::new();
                        m.insert("id".into(), json!(p.id));
                        m.insert("label".into(), json!(p.label));
                        m.insert("path".into(), json!(p.path.to_string_lossy()));
                        match self.summary(p) {
                            Ok(s) => m.extend(s),
                            Err(e) => {
                                m.insert("error".into(), json!(self.ctx.message(&e)));
                            }
                        }
                        Value::Object(m)
                    })
                    .collect();
                Ok(json!({ "workspaces": list }))
            }
            "generators" => {
                let p = self.project_or_404(a.get("project"))?;
                self.workspace_of(&p)?;
                let list: Vec<Value> = self
                    .collections(&p)
                    .into_iter()
                    .map(|mut c| {
                        let all = angular::schematics_of(&p.path, c["name"].as_str().unwrap_or(""));
                        let schematics: Vec<Value> = c["schematics"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|s| {
                                let file = all
                                    .iter()
                                    .find(|x| s["name"] == x.name.as_str())
                                    .and_then(|x| x.schema_file.clone());
                                let mut m = s.as_object().cloned().unwrap_or_default();
                                m.extend(angular::read_schema(file.as_deref()).to_map());
                                Value::Object(m)
                            })
                            .collect();
                        c["schematics"] = Value::Array(schematics);
                        c
                    })
                    .collect();
                Ok(json!({ "project": p.id, "collections": list }))
            }
            "generate" => {
                let p = self.project_or_404(a.get("project"))?;
                let collection = a
                    .get("collection")
                    .filter(|c| js::truthy(Some(c)))
                    .cloned()
                    .unwrap_or_else(|| json!(DEFAULT_COLLECTION));
                let mut body = Map::new();
                body.insert("collection".into(), collection);
                for (k, from) in [
                    ("schematic", "schematic"),
                    ("name", "name"),
                    ("options", "options"),
                    ("project", "workspaceProject"),
                    ("folder", "folder"),
                ] {
                    if let Some(v) = a.get(from) {
                        body.insert(k.into(), v.clone());
                    }
                }
                let body = Value::Object(body);
                let dry = self.preview(&p, &body)?;
                if a.get("apply") != Some(&Value::Bool(true)) || dry["ok"] != true {
                    let mut m = Map::new();
                    m.insert("applied".into(), json!(false));
                    m.extend(dry);
                    return Ok(Value::Object(m));
                }
                let cmd = self.generate_command(&p, &body)?;
                let _unlock = self.lock(&p)?;
                let mut args = cmd.args.clone();
                args.push("--interactive=false".into());
                let r = self.run_ng(&p, &cmd.ws, &args, None, None);
                if r.code == json!(0) {
                    self.remember(&p.id, &cmd);
                }
                Ok(json!({
                    "applied": r.code == json!(0),
                    "code": r.code,
                    "command": shown(&cmd.args),
                    "files": angular::parse_changes(&r.output, None)["files"],
                    "output": angular::tail(js::trim(&r.output), MAX_SHOWN),
                }))
            }
            _ => Err(Error::internal(format!("strumento sconosciuto: {handler}"))),
        }
    }
}

struct AngularCli(Arc<Inner>);

impl Extension for AngularCli {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "workspace",
            "schematic",
            "folders",
            "preview",
            "generate",
            "clearRecent",
            "gitStatus",
            "addOptions",
            "add",
            "updates",
            "update",
            "nativeProjects",
            "nativeView",
            "nativeGenerator",
            "nativeAddFields",
            "nativeUpdates",
            "nativeJob",
            "nativeOp",
            "nativeWidget",
        ]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["workspaces", "generators", "generate"]
    }
    fn has_project_links(&self) -> bool {
        true
    }
    /// Dati collegati a un progetto (pannello Progetti): i generatori recenti, solo su questo
    /// computer
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let n = self.0.recent_of(&js::string(project.get("id"))).0.len();
        if n == 0 {
            return vec![];
        }
        vec![json!({ "key": "links.recent", "params": { "count": n } })]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.0.route(handler, req)
    }
    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        self.0.stream(handler, req, sse)
    }
    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        self.0.tool(handler, args)
    }
    fn shutdown(&self) {
        for (_, p) in self.0.running.lock().expect("running").iter() {
            p.kill(false);
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(AngularCli(Arc::new(Inner {
            ctx,
            busy: Mutex::new(HashSet::new()),
            running: Mutex::new(Vec::new()),
        })))
    })
}
