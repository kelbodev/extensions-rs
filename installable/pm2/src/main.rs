//! PM2 (Kelbo 3): lista dei processi, azioni e log. Ogni chiamata esegue la CLI pm2. Stesse
//! rotte, risposte, errori, strumenti MCP e servizi (per `ports`) di server.js della 1.1.2.
#![allow(clippy::result_large_err)]
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Service, Sse, Value, js, json};
use serde_json::Map;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ACTIONS: &[&str] = &["start", "stop", "restart", "delete"];

/// `PM2_TARGET_RE` di `ctx.lib.validate`: /^[A-Za-z0-9_.@:][A-Za-z0-9_.@:-]*$/
fn target_ok(s: &str) -> bool {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | ':');
    let mut chars = s.chars();
    chars.next().is_some_and(ok) && chars.all(|c| ok(c) || c == '-')
}

/// Come finisce pm2: il codice (None se pm2 non parte; -1 dopo il timeout), stdout, stderr e
/// l'errore di avvio
struct Run {
    code: Option<Value>,
    started: bool,
    out: String,
    err: String,
    error: Option<String>,
}

/// Avvia la CLI pm2 (`commandLine` per gli shim di Windows): Ok(processo) o il messaggio
/// dell'errore di avvio, come l'evento 'error'
fn spawn_pm2(
    args: &[String],
    output: impl Fn(kelbo_ext::process::Stream, String) + Send + Sync + 'static,
    exit: impl FnOnce(Option<Value>) + Send + 'static,
) -> std::result::Result<kelbo_ext::process::Proc, String> {
    let c = kelbo_ext::system::command_line("pm2", args).map_err(|e| e.to_string())?;
    kelbo_ext::process::spawn_streams(
        &c.command,
        &c.args,
        kelbo_ext::process::Options {
            shell: c.shell,
            ..Default::default()
        },
        output,
        exit,
    )
    .map_err(|e| format!("spawn {} {}", c.command, e.code))
}

/// Esegue pm2 e aspetta la fine (al massimo `timeout`)
fn run_pm2(args: &[&str], timeout: Option<Duration>) -> Run {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let buf = Arc::new(Mutex::new((String::new(), String::new())));
    let (tx, rx) = mpsc::channel();
    let b = buf.clone();
    let proc = spawn_pm2(
        &args,
        move |kind, text| {
            let mut b = b.lock().expect("pm2");
            match kind {
                kelbo_ext::process::Stream::Stdout => b.0.push_str(&text),
                kelbo_ext::process::Stream::Stderr => b.1.push_str(&text),
            }
        },
        move |code| {
            let _ = tx.send(code);
        },
    );
    let take = |code: Option<Value>, started: bool, error: Option<String>| {
        let b = buf.lock().expect("pm2");
        Run {
            code,
            started,
            out: b.0.clone(),
            err: b.1.clone(),
            error,
        }
    };
    let proc = match proc {
        Ok(p) => p,
        Err(e) => return take(None, false, Some(e)),
    };
    let code = match timeout {
        Some(t) => match rx.recv_timeout(t) {
            Ok(c) => c,
            Err(_) => {
                proc.kill(false);
                return take(Some(json!(-1)), true, None);
            }
        },
        None => rx.recv().unwrap_or(None),
    };
    take(code, true, None)
}

const TIMEOUT: Option<Duration> = Some(Duration::from_secs(15));

/// `processList(out)`: i campi che ci sono (un campo undefined in JavaScript non va nel JSON);
/// None se l'output non è un elenco di oggetti (l'eccezione di JSON.parse o di .map)
fn process_list(out: &str) -> Option<Vec<Map<String, Value>>> {
    let list: Value = serde_json::from_str(out.trim_start_matches('\u{feff}')).ok()?;
    let list = list.as_array()?;
    let mut res = vec![];
    for p in list {
        if p.is_null() {
            return None;
        }
        let mut m = Map::new();
        let mut put = |k: &str, v: Option<&Value>| {
            if let Some(v) = v {
                m.insert(k.into(), v.clone());
            }
        };
        let env = p.get("pm2_env").filter(|v| !v.is_null());
        let monit = p.get("monit").filter(|v| !v.is_null());
        put("id", p.get("pm_id"));
        put("name", p.get("name"));
        put("status", env.and_then(|e| e.get("status")));
        put("pid", p.get("pid"));
        put("cpu", monit.and_then(|e| e.get("cpu")));
        put("memory", monit.and_then(|e| e.get("memory")));
        put("uptime", env.and_then(|e| e.get("pm_uptime")));
        put("restarts", env.and_then(|e| e.get("restart_time")));
        res.push(m);
    }
    Some(res)
}

/// Script npm da far avviare a pm2: su Windows npm-cli.js (pm2 non avvia npm.cmd), altrove "npm"
fn npm_for_pm2() -> String {
    match kelbo_ext::system::command_line("npm", &[]) {
        Ok(c) if is_node(&c.command) && !c.args.is_empty() => c.args[0].clone(),
        _ => "npm".into(),
    }
}

/// È l'eseguibile di Node (`process.execPath`)?
fn is_node(command: &str) -> bool {
    let name = std::path::Path::new(command)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name == "node"
}

struct Pm2 {
    ctx: Arc<dyn Ctx>,
}

impl Pm2 {
    fn list(&self) -> Value {
        let r = run_pm2(&["jlist"], None);
        if !r.started {
            return json!([]);
        }
        match process_list(&r.out) {
            Some(l) => json!(l),
            None => json!([]),
        }
    }

    fn action(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let action = b.get("action");
        if !action
            .and_then(Value::as_str)
            .is_some_and(|a| ACTIONS.contains(&a))
        {
            return Err(Error::new(
                400,
                "action_unsupported",
                json!({ "action": js::string_or_undefined(action) }),
            ));
        }
        let action = action.and_then(Value::as_str).unwrap_or_default();
        let project_id = b.get("projectId");
        let args: Vec<String> = if action == "start" && js::truthy(project_id) {
            if !self.ctx.require("npm") {
                return Err(Error::new(400, "npm_unavailable", json!({})));
            }
            let id = js::string(project_id);
            let p = match project_id {
                Some(Value::String(_)) => self.ctx.project(&id),
                _ => None,
            }
            .ok_or_else(|| Error::new(404, "project_not_found", json!({ "id": id })))?;
            let mut raw = match &p.raw {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            raw.insert("path".into(), json!(p.path.to_string_lossy()));
            let pkg = self
                .ctx
                .service_call("npm", "readPackage", &[Value::Object(raw)])
                .unwrap_or(Value::Null);
            let script = b.get("script");
            let defined = match (script, pkg.get("scripts")) {
                (Some(Value::String(s)), Some(Value::Object(m))) => m.contains_key(s),
                _ => false,
            };
            if !defined {
                return Err(Error::new(
                    400,
                    "script_not_defined",
                    json!({ "script": js::string_or_undefined(script) }),
                ));
            }
            let script = js::string(script);
            vec![
                "start".into(),
                npm_for_pm2(),
                "--name".into(),
                format!("{}-{script}", p.id),
                "--cwd".into(),
                p.path.to_string_lossy().into_owned(),
                "--".into(),
                "run".into(),
                script,
            ]
        } else {
            let target = b.get("target");
            match target {
                Some(Value::String(t)) if target_ok(t) => vec![action.into(), t.clone()],
                _ => return Err(Error::new(400, "invalid_target", json!({}))),
            }
        };
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let r = run_pm2(&refs, None);
        if let Some(e) = r.error {
            return Err(Error::new(500, "command_failed", json!({ "output": e })));
        }
        if r.code == Some(json!(0)) {
            return Ok(json!({ "ok": true, "out": r.out }));
        }
        // l'output di pm2 resta com'è (non si traduce)
        let text = if !r.err.is_empty() {
            r.err
        } else if !r.out.is_empty() {
            r.out
        } else {
            format!("exit {}", r.code.map_or("null".into(), |c| c.to_string()))
        };
        Err(Error::new(
            500,
            "command_failed",
            json!({ "output": js::trim(&text) }),
        ))
    }

    fn view(&self, lang: &str) -> Value {
        let r = run_pm2(&["jlist"], TIMEOUT);
        if !r.started {
            return json!({ "installed": false, "processes": [] });
        }
        let list = process_list(&r.out).unwrap_or_default();
        let count = |st: &str| list.iter().filter(|p| p["status"] == st).count();
        let (online, stopped, errored) = (count("online"), count("stopped"), count("errored"));
        let processes: Vec<Value> = list
            .into_iter()
            .map(|p| {
                let status = js::string_or_empty(p.get("status"));
                let tone = match status.as_str() {
                    "online" => "success",
                    "errored" => "danger",
                    _ => "muted",
                };
                let cpu = js::number(p.get("cpu"))
                    .map(|c| {
                        let t = format!("{c:.1}%");
                        if lang == "it" { t.replace('.', ",") } else { t }
                    })
                    .unwrap_or_else(|| "—".into());
                let mem = js::number(p.get("memory"))
                    .map(|m| kelbo_ext::bytes_text(m, lang))
                    .unwrap_or_else(|| "—".into());
                let pid = p.get("pid").filter(|v| js::truthy(Some(v)));
                json!({
                    "id": p.get("id"), "name": p.get("name"), "status": if status.is_empty() { "?".into() } else { status.clone() },
                    "tone": tone, "online": status == "online",
                    "pid": pid.map_or(json!("—"), |v| json!(js::string(Some(v)))),
                    "cpuText": cpu, "memText": mem,
                    "restarts": js::number(p.get("restarts")).unwrap_or(0.0) as i64,
                })
            })
            .collect();
        json!({
            "installed": true, "processes": processes,
            "online": online, "stopped": stopped, "errored": errored,
        })
    }

    fn log_text(&self, name: &str) -> Result<Value> {
        if !name.is_empty() && !target_ok(name) {
            return Err(Error::new(400, "invalid_target", json!({})));
        }
        let mut args = vec!["logs"];
        if !name.is_empty() {
            args.push(name);
        }
        args.extend(["--lines", "200", "--nostream", "--raw"]);
        let r = run_pm2(&args, TIMEOUT);
        if !r.started {
            return Err(Error::new(503, "not_installed", json!({})));
        }
        let all = format!("{}{}", r.out, r.err);
        Ok(json!({ "text": js::trim(&all) }))
    }

    /// Log in streaming (SSE); ?name= per un solo processo, ?lines= righe iniziali
    fn logs(&self, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let name = req.query("name");
        if let Some(n) = name
            && !target_ok(n)
        {
            return Err(Error::new(400, "invalid_target", json!({})));
        }
        let lines = req
            .query("lines")
            .and_then(|l| js::parse_int(Some(&json!(l))))
            .filter(|n| *n != 0.0)
            .unwrap_or(50.0)
            .clamp(1.0, 5000.0);
        let lines = js::number_to_string(lines);
        let mut args: Vec<String> = vec!["logs".into()];
        if let Some(n) = name {
            args.push(n.into());
        }
        args.push("--lines".into());
        args.push(lines);
        let (out, exit_sse) = (sse.clone(), sse.clone());
        let proc = spawn_pm2(
            &args,
            move |kind, text| {
                let k = match kind {
                    kelbo_ext::process::Stream::Stdout => "stdout",
                    kelbo_ext::process::Stream::Stderr => "stderr",
                };
                out.send(k, json!(text));
            },
            move |_| {
                // il frontend scrive "stream terminato"
                exit_sse.send("exit", Value::Null);
                exit_sse.end();
            },
        );
        match proc {
            Err(e) => {
                sse.send("error", json!(e));
                sse.end();
            }
            Ok(p) => {
                // il client se n'è andato: via il processo
                std::thread::spawn(move || {
                    while !sse.closed() {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    p.kill(false);
                });
            }
        }
        Ok(())
    }
}

impl Extension for Pm2 {
    fn handlers(&self) -> &'static [&'static str] {
        &["list", "action", "logs", "view", "logText"]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["list", "logs"]
    }
    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "processes",
                is_async: true,
            },
            Service {
                name: "stop",
                is_async: true,
            },
        ]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            "list" => Ok(self.list()),
            "action" => {
                let out = self.action(req)?;
                Ok(with_ui(out, &req.body))
            }
            // la sezione nativa: i processi con quello che mostra, nella lingua `lang`
            "view" => Ok(self.view(req.query("lang").unwrap_or("it"))),
            // le ultime righe dei log come testo (la finestra dei log); senza `name`, tutti
            "logText" => self.log_text(req.query("name").unwrap_or("")),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
    fn stream(&self, _handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        self.logs(req, sse)
    }
    // per l'estensione ports: processi PM2 (pid) e arresto
    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        match name {
            "processes" => {
                let r = run_pm2(&["jlist"], TIMEOUT);
                if !r.started {
                    return Ok(json!([]));
                }
                Ok(json!(
                    process_list(&r.out)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|p| js::truthy(p.get("pid")))
                        .map(|p| {
                            let mut m = Map::new();
                            if let Some(n) = p.get("name") {
                                m.insert("name".into(), n.clone());
                            }
                            m.insert("pid".into(), p["pid"].clone());
                            m
                        })
                        .collect::<Vec<_>>()
                ))
            }
            "stop" => {
                let n = js::string_or_undefined(args.first());
                if !target_ok(&n) {
                    return Ok(json!(false));
                }
                Ok(json!(
                    run_pm2(&["stop", &n], TIMEOUT).code == Some(json!(0))
                ))
            }
            _ => Err(Error::internal(format!("servizio sconosciuto: {name}"))),
        }
    }
    // Strumenti MCP (sola lettura)
    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        match handler {
            "list" => {
                let r = run_pm2(&["jlist"], TIMEOUT);
                if !r.started {
                    return Err(Error::new(503, "not_installed", json!({})));
                }
                let Some(list) = process_list(&r.out) else {
                    return Ok(json!({ "processes": [] }));
                };
                let mut out = vec![];
                for mut p in list {
                    let up = p.get("uptime").cloned();
                    let iso = if js::truthy(up.as_ref()) {
                        // new Date(uptime).toISOString(): RangeError fuori dall'intervallo
                        match js::number(up.as_ref()).filter(|n| n.abs() <= 8.64e15) {
                            Some(ms) => json!(kelbo_ext::iso_from_ms(ms as i64)),
                            None => return Ok(json!({ "processes": [] })),
                        }
                    } else {
                        Value::Null
                    };
                    p.insert("uptime".into(), iso);
                    out.push(p);
                }
                Ok(json!({ "processes": out }))
            }
            "logs" => {
                let name = match args.get("name") {
                    Some(Value::String(n)) if target_ok(n) => n.clone(),
                    _ => return Err(Error::new(400, "invalid_target", json!({}))),
                };
                let n = js::parse_int(args.get("lines").or(Some(&json!(100))))
                    .filter(|n| *n != 0.0)
                    .unwrap_or(100.0)
                    .clamp(1.0, 1000.0) as usize;
                let ns = n.to_string();
                let r = run_pm2(
                    &["logs", &name, "--lines", &ns, "--nostream", "--raw"],
                    TIMEOUT,
                );
                if !r.started {
                    return Err(Error::new(503, "not_installed", json!({})));
                }
                let all = format!("{}{}", r.out, r.err);
                let text: Vec<&str> = all.split('\n').collect();
                let from = text.len().saturating_sub(n);
                Ok(json!({
                    "name": name,
                    "lines": text[from..].join("\n"),
                    "truncated": text.len() > n,
                }))
            }
            _ => Err(Error::internal(format!("strumento sconosciuto: {handler}"))),
        }
    }
}

/// La risposta di un'azione per l'interfaccia nativa: il messaggio e la lista da ricaricare
fn with_ui(mut out: Value, body: &Value) -> Value {
    let action = js::string_or_empty(body.get("action"));
    let name = match body.get("target") {
        Some(Value::String(t)) => t.clone(),
        _ => format!(
            "{}-{}",
            js::string_or_empty(body.get("projectId")),
            js::string_or_empty(body.get("script"))
        ),
    };
    out["ui"] = json!({
        "toast": { "text": { "key": "done", "params": { "action": action, "name": name } }, "kind": "success" },
        "reload": ["view"],
    });
    out
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Pm2 { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomi_e_lista() {
        for ok in ["api", "app-1", "0", "a.b@c:d", "_x"] {
            assert!(target_ok(ok), "{ok}");
        }
        for bad in ["", "-x", "--help", "a b", "a/b"] {
            assert!(!target_ok(bad), "{bad}");
        }
        let l = process_list(r#"[{"pm_id":0,"name":"api","pid":123,"monit":{"cpu":1},"pm2_env":{"status":"online"}}]"#).unwrap();
        assert_eq!(
            serde_json::to_string(&l).unwrap(),
            r#"[{"id":0,"name":"api","status":"online","pid":123,"cpu":1}]"#
        );
        assert!(process_list("{}").is_none());
        assert!(process_list("[null]").is_none());
        assert!(process_list("x").is_none());
    }
}
