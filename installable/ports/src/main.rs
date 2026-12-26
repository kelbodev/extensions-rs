//! Porte in uso (Kelbo 3): porte TCP in ascolto con il processo, collegate a ciò che Kelbo conosce
//! (script npm, PM2, tunnel), e arresto del processo che occupa una porta. Stesse rotte, risposte
//! ed errori di server.js della 1.3.1.
#![allow(clippy::result_large_err)]
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use serde_json::Map;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Una porta in ascolto di un processo (`listListeningPorts` di Kelbo 2)
struct Listening {
    port: u16,
    addresses: Vec<String>,
    pid: Option<u32>,
    name: Option<String>,
    user: Option<String>,
    command: Option<String>,
    ppid: Option<u32>,
    pgid: Option<u32>,
}

/// `ps` dei processi: pid → (ppid, pgid, utente, riga di comando)
fn process_info(pids: &[u32]) -> HashMap<u32, (u32, u32, String, String)> {
    let mut out = HashMap::new();
    if pids.is_empty() || cfg!(windows) {
        return out;
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let text = kelbo_ext::ports::run_quiet(
        "ps",
        &["-o", "pid=,ppid=,pgid=,user=,command=", "-p", &list],
    );
    for line in text.lines() {
        // /^(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/ sulla riga senza spazi ai lati
        let mut rest = line.trim();
        let mut nums = [0u32; 3];
        let mut ok = true;
        for n in nums.iter_mut() {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let after = &rest[digits.len()..];
            if digits.is_empty() || !after.starts_with(char::is_whitespace) {
                ok = false;
                break;
            }
            *n = digits.parse().unwrap_or(0);
            rest = after.trim_start();
        }
        if !ok {
            continue;
        }
        let user: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
        let after = &rest[user.len()..];
        if user.is_empty() || !after.starts_with(char::is_whitespace) {
            continue;
        }
        out.insert(
            nums[0],
            (nums[1], nums[2], user, after.trim_start().to_string()),
        );
    }
    out
}

fn list_listening_ports() -> Vec<Listening> {
    let mut list: Vec<Listening> = vec![];
    for s in kelbo_ext::ports::listening_sockets() {
        let i = match list.iter().position(|e| e.port == s.port && e.pid == s.pid) {
            Some(i) => i,
            None => {
                list.push(Listening {
                    port: s.port,
                    addresses: vec![],
                    pid: s.pid,
                    name: s.name.clone().filter(|n| !n.is_empty() || !cfg!(windows)),
                    user: None,
                    command: None,
                    ppid: None,
                    pgid: None,
                });
                list.len() - 1
            }
        };
        if !list[i].addresses.contains(&s.address) {
            list[i].addresses.push(s.address);
        }
    }
    let mut pids: Vec<u32> = vec![];
    for p in list.iter().filter_map(|e| e.pid).filter(|p| *p != 0) {
        if !pids.contains(&p) {
            pids.push(p);
        }
    }
    let info = process_info(&pids);
    for e in &mut list {
        if let Some((ppid, pgid, user, command)) = e.pid.and_then(|p| info.get(&p)) {
            e.ppid = Some(*ppid);
            e.pgid = Some(*pgid);
            e.user = Some(user.clone());
            e.command = Some(command.clone());
        }
    }
    list.sort_by(|a, b| {
        a.port
            .cmp(&b.port)
            .then(a.pid.unwrap_or(0).cmp(&b.pid.unwrap_or(0)))
    });
    list
}

/// `process.platform`
fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

/// `os.userInfo().username`
fn current_user() -> String {
    if cfg!(windows) {
        return std::env::var("USERNAME").unwrap_or_default();
    }
    let id = kelbo_ext::ports::run_quiet("id", &["-un"]);
    let id = id.trim();
    if id.is_empty() {
        std::env::var("USER").unwrap_or_default()
    } else {
        id.to_string()
    }
}

/// Il processo di Kelbo (`process.pid` di Kelbo 2)
fn kelbo_pid() -> Option<u32> {
    if let Some(p) = std::env::var("KELBO_PID").ok().and_then(|p| p.parse().ok()) {
        return Some(p);
    }
    #[cfg(unix)]
    {
        Some(std::os::unix::process::parent_id())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Quello che Kelbo ha avviato: processi npm, PM2 e tunnel
struct Known {
    npm: Vec<Value>,
    pm2: Vec<Value>,
    tunnels: Vec<Value>,
}

fn same(v: &Value, n: Option<u32>) -> bool {
    match (v.as_f64(), n) {
        (Some(a), Some(b)) => a == f64::from(b),
        _ => false,
    }
}

struct Ports {
    ctx: Arc<dyn Ctx>,
    me: String,
    kelbo: Option<u32>,
}

impl Ports {
    fn service(&self, code: &str, name: &str, args: &[Value]) -> Option<Value> {
        if !self.ctx.require(code) {
            return None;
        }
        self.ctx.service_call(code, name, args).ok()
    }

    fn list_of(&self, code: &str, name: &str) -> Vec<Value> {
        self.service(code, name, &[])
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    }

    /// Chi ha avviato il processo, se è Kelbo (npm usa process group, ssh/autossh e PM2 il pid
    /// o il padre)
    fn owner_of(&self, p: &Listening, known: &Known) -> Value {
        if p.pid.is_some() && p.pid == self.kelbo {
            return json!({ "type": "kelbo" });
        }
        if let Some(x) = known
            .npm
            .iter()
            .find(|x| same(&x["pid"], p.pgid) || same(&x["pid"], p.pid))
        {
            let project_id = match x.get("projectId") {
                None | Some(Value::Null) => Value::Null,
                Some(v) => v.clone(),
            };
            return json!({
                "type": "npm",
                "id": x.get("id").cloned().unwrap_or(Value::Null),
                "label": format!("{} — {}", kelbo_ext::js::string_or_undefined(x.get("project")), kelbo_ext::js::string_or_undefined(x.get("script"))),
                "projectId": project_id,
            });
        }
        if let Some(x) = known
            .pm2
            .iter()
            .find(|x| same(&x["pid"], p.pid) || same(&x["pid"], p.ppid))
        {
            let name = x.get("name").cloned().unwrap_or(Value::Null);
            return json!({ "type": "pm2", "id": name, "label": name });
        }
        if let Some(x) = known
            .tunnels
            .iter()
            .find(|x| same(&x["pid"], p.pid) || same(&x["pid"], p.ppid))
        {
            return json!({
                "type": "tunnel",
                "id": x.get("id").cloned().unwrap_or(Value::Null),
                "label": format!("{} :{}", kelbo_ext::js::string_or_undefined(x.get("label")), kelbo_ext::js::string_or_undefined(x.get("port"))),
            });
        }
        Value::Null
    }

    /// Le porte in ascolto, con `own` (si fermano solo i processi dell'utente) e `owner`
    fn ports(&self) -> Vec<Map<String, Value>> {
        let known = Known {
            npm: self.list_of("npm", "processes"),
            pm2: self.list_of("pm2", "processes"),
            tunnels: self.list_of("tunnels", "activeTunnels"),
        };
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
        list_listening_ports()
            .iter()
            .map(|p| {
                let mut m = Map::new();
                m.insert("port".into(), json!(p.port));
                m.insert("addresses".into(), json!(p.addresses));
                m.insert("pid".into(), p.pid.map_or(Value::Null, |x| json!(x)));
                m.insert("name".into(), opt(&p.name));
                m.insert("user".into(), opt(&p.user));
                m.insert("command".into(), opt(&p.command));
                m.insert(
                    "own".into(),
                    json!(cfg!(windows) || p.user.as_deref() == Some(self.me.as_str())),
                );
                let owner = self.owner_of(p, &known);
                // si ferma solo un processo dell'utente, e mai Kelbo stesso
                let can_stop = m["own"] == true && owner["type"] != "kelbo";
                m.insert("owner".into(), owner);
                m.insert("canStop".into(), json!(can_stop));
                m
            })
            .collect()
    }

    /// La porta è stata liberata? (si aspetta al massimo ~2 s)
    fn freed(port: f64, pid: f64) -> bool {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(200));
            if !list_listening_ports()
                .iter()
                .any(|p| f64::from(p.port) == port && p.pid.is_some_and(|x| f64::from(x) == pid))
            {
                return true;
            }
        }
        false
    }

    /// Cosa mostra l'interfaccia dopo Ferma: la porta liberata, oppure (ancora occupata) la
    /// domanda per forzare la chiusura, e dopo una chiusura forzata l'avviso
    fn after_stop(port: f64, pid: f64, via: &str, force: bool, freed: bool) -> Value {
        let p = kelbo_ext::js::number_to_string(port);
        if freed {
            let mut toast = json!({
                "text": { "key": format!("stopped.{via}"), "params": { "port": p } },
                "kind": "success",
            });
            if force {
                toast["detail"] = json!("forced");
            }
            return json!({ "toast": toast, "reload": ["list"] });
        }
        if force {
            return json!({
                "toast": { "text": { "key": "stillListeningForced", "params": { "port": p } }, "kind": "error" },
                "reload": ["list"],
            });
        }
        json!({
            "reload": ["list"],
            "confirm": {
                "title": { "key": "stillListening", "params": { "port": p } },
                "ok": "forceStop",
                "variant": "danger",
            },
            "then": { "method": "POST", "path": "/stop", "body": { "port": port, "pid": pid, "force": true } },
        })
    }

    fn stop(&self, req: &Request) -> Result<Value> {
        let num = |k: &str| kelbo_ext::js::number(req.body.get(k)).unwrap_or(f64::NAN);
        let (port, pid) = (num("port"), num("pid"));
        let text = |n: f64| kelbo_ext::js::number_to_string(n);
        let all = self.ports();
        let Some(entry) = all
            .into_iter()
            .find(|p| p["port"].as_f64() == Some(port) && p["pid"].as_f64() == Some(pid))
        else {
            return Err(Error::new(
                404,
                "not_listening",
                json!({ "port": text(port), "pid": text(pid) }),
            ));
        };
        let owner = &entry["owner"];
        if owner["type"] == "kelbo" {
            return Err(Error::new(400, "self", json!({})));
        }
        if entry["own"] != true {
            let user = match &entry["user"] {
                Value::String(u) if !u.is_empty() => u.clone(),
                _ => "?".into(),
            };
            return Err(Error::new(403, "not_owner", json!({ "user": user })));
        }
        let via = owner["type"].as_str().unwrap_or("signal").to_string();
        let force = req.body.get("force") == Some(&Value::Bool(true));
        let opts = json!({ "force": force });
        let call = |code: &str, name: &str, args: &[Value]| -> std::result::Result<bool, String> {
            if !self.ctx.require(code) {
                // come chiamare un metodo di un servizio che non c'è
                return Err(format!("Cannot read properties of null (reading '{name}')"));
            }
            self.ctx
                .service_call(code, name, args)
                .map(|v| kelbo_ext::js::truthy(Some(&v)))
                .map_err(|e| self.ctx.message(&e))
        };
        let pid_u = pid as u32;
        let r: std::result::Result<bool, (bool, String)> = match via.as_str() {
            "npm" => {
                call("npm", "stopProcess", &[owner["id"].clone(), opts]).map_err(|e| (false, e))
            }
            "tunnel" => {
                call("tunnels", "stopTunnel", &[owner["id"].clone(), opts]).map_err(|e| (false, e))
            }
            "pm2" => {
                // PM2 riavvierebbe un processo ucciso: prima lo si ferma in PM2, poi (forzando)
                // il pid
                let ok = call("pm2", "stop", &[owner["id"].clone()]).map_err(|e| (false, e));
                if ok.is_ok() && force {
                    let _ = kill(pid_u, true);
                }
                ok
            }
            _ => kill(pid_u, force).map(|_| true),
        };
        let ok = match r {
            Ok(ok) => ok,
            Err((eperm, message)) => {
                return Err(Error::new(
                    if eperm { 403 } else { 500 },
                    "kill_failed",
                    json!({ "error": message }),
                ));
            }
        };
        if !ok {
            return Err(Error::new(500, "stop_failed", json!({ "via": via })));
        }
        let freed = Self::freed(port, pid);
        Ok(json!({
            "ok": true, "via": via, "force": force, "freed": freed,
            "ui": Self::after_stop(port, pid, &via, force, freed),
        }))
    }
}

/// `process.kill(pid, force ? 'SIGKILL' : 'SIGTERM')` (taskkill su Windows): l'errore è (EPERM?,
/// messaggio di Node)
fn kill(pid: u32, force: bool) -> std::result::Result<(), (bool, String)> {
    #[cfg(unix)]
    {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        let Ok(p) = libc::pid_t::try_from(pid) else {
            return Err((false, "kill ESRCH".into()));
        };
        // SAFETY: kill(2) con un pid e un segnale validi non tocca la memoria del processo
        if unsafe { libc::kill(p, sig) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let code = match err.raw_os_error() {
            Some(libc::EPERM) => "EPERM",
            Some(libc::ESRCH) => "ESRCH",
            _ => "EINVAL",
        };
        Err((code == "EPERM", format!("kill {code}")))
    }
    #[cfg(not(unix))]
    {
        let pid_s = pid.to_string();
        let mut args = vec!["/PID", pid_s.as_str()];
        if force {
            args.push("/F");
        }
        let mut c = std::process::Command::new("taskkill");
        c.args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        match c.output() {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err((
                false,
                format!(
                    "Command failed: taskkill {}\n{}",
                    args.join(" "),
                    String::from_utf8_lossy(&o.stderr)
                ),
            )),
            Err(e) => Err((false, format!("spawn taskkill {e}"))),
        }
    }
}

impl Extension for Ports {
    fn handlers(&self) -> &'static [&'static str] {
        &["list", "stop", "projectPorts"]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["list"]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            "list" => Ok(json!({ "ports": self.ports(), "platform": platform() })),
            // il widget di un progetto: le porte dei suoi processi npm, la più bassa prima
            "projectPorts" => {
                let id = req.param("id");
                let mut list: Vec<Value> = self
                    .ports()
                    .into_iter()
                    .map(Value::Object)
                    .filter(|p| p["owner"]["type"] == "npm" && p["owner"]["projectId"] == id)
                    .map(|mut p| {
                        let label = kelbo_ext::js::string_or_empty(p["owner"].get("label"));
                        let short = label.rsplit(" — ").next().unwrap_or("").to_string();
                        p["ownerShort"] = json!(short);
                        p
                    })
                    .collect();
                list.sort_by_key(|p| p["port"].as_u64().unwrap_or(0));
                Ok(json!({ "ports": list }))
            }
            "stop" => self.stop(req),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
    fn tool(&self, _handler: &str, args: &Value) -> Result<Value> {
        let all = self.ports();
        let filter = args.get("port").filter(|v| kelbo_ext::js::truthy(Some(v)));
        let wanted = filter.map(|v| kelbo_ext::js::number(Some(v)));
        let list: Vec<Value> = all
            .into_iter()
            .filter(|p| match &wanted {
                None => true,
                Some(n) => n.is_some() && p["port"].as_f64() == *n,
            })
            .map(|mut p| {
                p.remove("own");
                Value::Object(p)
            })
            .collect();
        Ok(json!({ "ports": list }))
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Ports {
            ctx,
            me: current_user(),
            kelbo: kelbo_pid(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn righe_di_ps() {
        if cfg!(windows) {
            return;
        }
        let me = std::process::id();
        let info = process_info(&[me]);
        let (_, _, user, command) = info.get(&me).expect("questo processo");
        assert!(!user.is_empty());
        assert!(!command.is_empty());
    }
}
