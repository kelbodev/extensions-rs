//! Agenti (solo Kelbo 3): le CLI degli agenti (Claude Code, Codex, Gemini CLI, qualsiasi altra)
//! avviate nel terminale dell'estensione `terminal` (servizio `openSession`), nella cartella del
//! progetto, con il server MCP di Kelbo già configurato e il pre-prompt della sezione che le apre
//! (quello predefinito della sezione o quello scritto per il progetto). Il comando è diviso in
//! argomenti qui (virgolette come nella shell) e passato senza che una shell lo rilegga.
//! Niente viene scritto nelle impostazioni dell'agente dell'utente né nei file del progetto: la
//! configurazione MCP sta in file di questa estensione (senza segreti: il ponte `kelbo mcp`
//! rilegge il token a ogni richiesta).
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use std::collections::HashSet;
use std::sync::Arc;

const SECTION: &str = "agents";
const MAX_AGENTS: usize = 20;
const MAX_PROMPT: usize = 20000;
const MAX_PROMPTS: usize = 50;
const MAX_CONTEXT: usize = 20;
const MAX_CONTEXT_VALUE: usize = 2000;
const MAX_COMMANDS: usize = 30;
const PROFILES: &[&str] = &["claude", "codex", "gemini", "copilot", "other"];
/// Tasti dei comandi rapidi (le sequenze sono nella pagina)
const COMMAND_KEYS: &[&str] = &[
    "esc",
    "shift-tab",
    "tab",
    "enter",
    "ctrl-c",
    "ctrl-d",
    "ctrl-l",
    "ctrl-o",
    "ctrl-r",
    "ctrl-t",
    "ctrl-y",
    "up",
    "down",
];

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

fn has_ctrl(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// Testo con gli a capo ammessi (pre-prompt): nessun altro carattere di controllo
fn text_ok(s: &str, max: usize) -> bool {
    js::length(s) <= max && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}

// ---- comando dell'agente: diviso in argomenti come farebbe una shell POSIX (spazi, '…', "…",
// \ fuori dagli apici), senza espansioni; NOME=valore all'inizio sono variabili d'ambiente ----

fn split_command(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut word = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' => {
                if word {
                    out.push(std::mem::take(&mut cur));
                    word = false;
                }
            }
            '\'' => {
                word = true;
                loop {
                    match it.next()? {
                        '\'' => break,
                        x => cur.push(x),
                    }
                }
            }
            '"' => {
                word = true;
                loop {
                    match it.next()? {
                        '"' => break,
                        '\\' if matches!(it.peek(), Some('"' | '\\' | '$' | '`')) => {
                            cur.push(it.next()?)
                        }
                        x => cur.push(x),
                    }
                }
            }
            '\\' => {
                word = true;
                cur.push(it.next()?);
            }
            x => {
                word = true;
                cur.push(x);
            }
        }
    }
    if word {
        out.push(cur);
    }
    Some(out)
}

fn env_assignment(w: &str) -> Option<(String, String)> {
    let (k, v) = w.split_once('=')?;
    let ok = !k.is_empty()
        && k.bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    ok.then(|| (k.to_string(), v.to_string()))
}

/// (variabili, argomenti) del comando; None se non si divide o non c'è un programma
type Env = Vec<(String, String)>;

fn parse_command(s: &str) -> Option<(Env, Vec<String>)> {
    let words = split_command(s)?;
    let n = words
        .iter()
        .take_while(|w| env_assignment(w).is_some())
        .count();
    let env = words[..n]
        .iter()
        .filter_map(|w| env_assignment(w))
        .collect();
    let argv = words[n..].to_vec();
    (!argv.is_empty()).then_some((env, argv))
}

/// Il tipo dell'agente dal nome del programma (claude, codex, gemini, copilot, anche claude-… o
/// .cmd)
fn guess_profile(command: &str) -> &'static str {
    let Some((_, argv)) = parse_command(command) else {
        return "other";
    };
    let first = argv
        .iter()
        .find(|w| *w != "npx" && *w != "exec" && !w.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("");
    let base = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    let base = base
        .strip_suffix(".cmd")
        .or_else(|| base.strip_suffix(".exe"))
        .or_else(|| base.strip_suffix(".ps1"))
        .unwrap_or(&base)
        .to_string();
    PROFILES
        .iter()
        .find(|p| {
            base == **p || base.starts_with(&format!("{p}-")) || base.ends_with(&format!("/{p}"))
        })
        .copied()
        .unwrap_or("other")
}

// ---- configurazione (sezione `agents`): { agents: [...], prompts: { progetto: { sezione: testo } } } ----

fn check_commands(v: &Value) -> Option<Value> {
    let list = v.as_array().filter(|l| l.len() <= MAX_COMMANDS)?;
    let mut out = Vec::new();
    for c in list {
        let o = c.as_object()?;
        let label = js::trim(o.get("label")?.as_str()?).to_string();
        if label.is_empty() || js::length(&label) > 40 || has_ctrl(&label) {
            return None;
        }
        match (
            o.get("key").and_then(Value::as_str),
            o.get("text").and_then(Value::as_str),
        ) {
            (Some(k), None) if COMMAND_KEYS.contains(&k) => {
                out.push(json!({ "label": label, "key": k }))
            }
            (None, Some(t)) if !t.is_empty() && js::length(t) <= 200 && !has_ctrl(t) => {
                out.push(json!({ "label": label, "text": t }))
            }
            _ => return None,
        }
    }
    Some(Value::Array(out))
}

fn check_agent(a: &Value) -> Result<Value> {
    let empty = Map::new();
    let b = a.as_object().unwrap_or(&empty);
    let trimmed = |k: &str| match b.get(k) {
        Some(Value::String(s)) => js::trim(s).to_string(),
        _ => String::new(),
    };
    let name = trimmed("name");
    if name.is_empty() || js::length(&name) > 40 || has_ctrl(&name) {
        return Err(err(400, "agent_name"));
    }
    let id = match b.get("id") {
        Some(Value::String(s))
            if (4..=32).contains(&s.len())
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) =>
        {
            s.clone()
        }
        _ => return Err(err(400, "agent_name")),
    };
    let command = trimmed("command");
    if command.is_empty()
        || js::length(&command) > 2000
        || has_ctrl(&command)
        || parse_command(&command).is_none()
    {
        return Err(Error::new(400, "agent_command", json!({ "name": name })));
    }
    let profile = match b.get("profile") {
        None | Some(Value::Null) => guess_profile(&command).to_string(),
        Some(Value::String(p)) if PROFILES.contains(&p.as_str()) => p.clone(),
        _ => return Err(Error::new(400, "agent_profile", json!({ "name": name }))),
    };
    let tpl = |k: &str, def: &str| -> Result<String> {
        let x = match b.get(k) {
            Some(Value::String(s)) => s.clone(),
            _ => def.to_string(),
        };
        if js::length(&x) > 200 || has_ctrl(&x) {
            return Err(Error::new(400, "agent_mention", json!({ "name": name })));
        }
        Ok(x)
    };
    let mention = tpl("mention", "@{path}")?;
    let mention_lines = tpl("mentionLines", "@{path}#{start}-{end}")?;
    let mcp = !matches!(b.get("mcp"), Some(Value::Bool(false)));
    let mut out = json!({ "id": id, "name": name, "command": command, "profile": profile, "mcp": mcp,
        "mention": mention, "mentionLines": mention_lines });
    if let Some(c) = b.get("commands").filter(|v| !v.is_null()) {
        out["commands"] = check_commands(c)
            .ok_or_else(|| Error::new(400, "agent_commands", json!({ "name": name })))?;
    }
    Ok(out)
}

fn check_agents(list: Option<&Value>) -> Result<Vec<Value>> {
    let list = match list {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= MAX_AGENTS => a,
        _ => return Err(err(400, "agents_invalid")),
    };
    let mut ids = HashSet::new();
    let mut out = Vec::new();
    for a in list {
        let x = check_agent(a)?;
        if !ids.insert(x["id"].as_str().unwrap_or("").to_string()) {
            return Err(err(400, "agents_invalid"));
        }
        out.push(x);
    }
    Ok(out)
}

/// Codice della sezione che apre l'agente: quello di un'estensione, con `:qualcosa` se serve
fn section_ok(s: &str) -> bool {
    (1..=60).contains(&s.len())
        && s.bytes().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b":_-".contains(&c))
}

fn check_prompts(v: Option<&Value>) -> Result<()> {
    let bad = || err(400, "prompts_invalid");
    let m = match v {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Object(m)) => m,
        _ => return Err(bad()),
    };
    for (project, sections) in m {
        let s = sections
            .as_object()
            .filter(|s| s.len() <= MAX_PROMPTS)
            .ok_or_else(bad)?;
        if !KEY_RE.is_match(project) {
            return Err(bad());
        }
        for (k, t) in s {
            let t = t.as_str().ok_or_else(bad)?;
            if !section_ok(k) || t.is_empty() || !text_ok(t, MAX_PROMPT) {
                return Err(bad());
            }
        }
    }
    Ok(())
}

// ---- argomenti per il tipo di agente ----

/// Stringa TOML tra virgolette (per `-c chiave=valore` di Codex)
fn toml_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Launch {
    argv: Vec<String>,
    env: Vec<(String, String)>,
    /// testo da incollare nel programma appena parte (tipo "other": il pre-prompt come primo
    /// messaggio, senza Invio)
    input: Option<String>,
}

/// Hash FNV-1a a 64 bit, per dare un nome stabile alla cartella delle istruzioni di Copilot
fn fnv64(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Cartelle delle istruzioni di Copilot tenute (le più recenti; le altre si tolgono)
const COPILOT_KEEP: usize = 32;

/// Toglie le cartelle delle istruzioni di Copilot più vecchie, tenendo `keep` (solo quelle col
/// nome di un hash: 16 cifre esadecimali)
fn prune_copilot(root: &std::path::Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, std::path::PathBuf)> = rd
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.len() == 16 && n.chars().all(|c| c.is_ascii_hexdigit()) && e.path().is_dir()
        })
        .map(|e| {
            let t = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (t, e.path())
        })
        .collect();
    dirs.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, d) in dirs.into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// `bridge`: `{ command, args, env }` del ponte `kelbo mcp` (None: niente MCP); `dir`: la
/// cartella dei dati dell'estensione, dove scrivere la configurazione per Claude Code, Gemini CLI
/// e Copilot
fn launch(
    profile: &str,
    command: &str,
    instructions: Option<&str>,
    bridge: Option<&Value>,
    dir: &std::path::Path,
) -> Result<Launch> {
    let (env, mut argv) = parse_command(command).ok_or_else(|| err(400, "agent_command"))?;
    let mut l = Launch {
        argv: vec![],
        env,
        input: None,
    };
    let server =
        bridge.map(|b| json!({ "command": b["command"], "args": b["args"], "env": b["env"] }));
    let write = |path: &std::path::Path, v: Value| -> Result<String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(Error::internal)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(&v).unwrap_or_default())
            .map_err(Error::internal)?;
        Ok(path.to_string_lossy().into_owned())
    };
    match profile {
        // istruzioni aggiunte a quelle di Claude Code (non al loro posto), server MCP da un file
        // in più rispetto a quelli dell'utente
        "claude" => {
            if let Some(s) = &server {
                let mut srv = s.clone();
                srv["type"] = json!("stdio");
                let f = write(
                    &dir.join("mcp-claude.json"),
                    json!({ "mcpServers": { "kelbo": srv } }),
                )?;
                argv.extend(["--mcp-config".into(), f]);
            }
            if let Some(i) = instructions {
                argv.extend(["--append-system-prompt".into(), i.to_string()]);
            }
        }
        // istruzioni per lo sviluppatore e server MCP come valori di configurazione (-c)
        "codex" => {
            if let Some(s) = &server {
                let args: Vec<String> = s["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| toml_str(a.as_str().unwrap_or("")))
                    .collect();
                let env: Vec<String> = s["env"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| format!("{k}={}", toml_str(v.as_str().unwrap_or(""))))
                    .collect();
                argv.extend([
                    "-c".into(),
                    format!(
                        "mcp_servers.kelbo.command={}",
                        toml_str(s["command"].as_str().unwrap_or(""))
                    ),
                    "-c".into(),
                    format!("mcp_servers.kelbo.args=[{}]", args.join(", ")),
                ]);
                if !env.is_empty() {
                    argv.extend([
                        "-c".into(),
                        format!("mcp_servers.kelbo.env={{ {} }}", env.join(", ")),
                    ]);
                }
            }
            if let Some(i) = instructions {
                argv.extend([
                    "-c".into(),
                    format!("developer_instructions={}", toml_str(i)),
                ]);
            }
        }
        // MCP nelle impostazioni predefinite di sistema (le sue, dell'utente e del progetto
        // restano e valgono di più); il pre-prompt come primo messaggio
        "gemini" => {
            if let Some(s) = &server {
                let f = write(
                    &dir.join("gemini-defaults.json"),
                    json!({ "mcpServers": { "kelbo": s } }),
                )?;
                l.env.push(("GEMINI_CLI_SYSTEM_DEFAULTS_PATH".into(), f));
            }
            if let Some(i) = instructions {
                argv.extend(["-i".into(), i.to_string()]);
            }
        }
        // server MCP in più rispetto a quelli dell'utente (--additional-mcp-config @file);
        // istruzioni in un AGENTS.md di una cartella in più per le istruzioni
        // (COPILOT_CUSTOM_INSTRUCTIONS_DIRS, separate da virgole: con una virgola nel percorso,
        // primo messaggio)
        "copilot" => {
            if let Some(s) = &server {
                let mut srv = s.clone();
                srv["type"] = json!("local");
                srv["tools"] = json!(["*"]);
                let f = write(
                    &dir.join("mcp-copilot.json"),
                    json!({ "mcpServers": { "kelbo": srv } }),
                )?;
                argv.extend(["--additional-mcp-config".into(), format!("@{f}")]);
            }
            if let Some(i) = instructions {
                let root = dir.join("copilot-instructions");
                let d = root.join(format!("{:016x}", fnv64(i)));
                let path = d.to_string_lossy().into_owned();
                if path.contains(',') {
                    argv.extend(["-i".into(), i.to_string()]);
                } else {
                    std::fs::create_dir_all(&d).map_err(Error::internal)?;
                    std::fs::write(d.join("AGENTS.md"), i).map_err(Error::internal)?;
                    prune_copilot(&root, COPILOT_KEEP);
                    l.env
                        .push(("COPILOT_CUSTOM_INSTRUCTIONS_DIRS".into(), path));
                }
            }
        }
        _ => l.input = instructions.map(str::to_string),
    }
    l.argv = argv;
    Ok(l)
}

struct Agents {
    ctx: Arc<dyn Ctx>,
}

impl Agents {
    fn config(&self) -> Value {
        let v = self.ctx.config_get(SECTION);
        if v.is_object() { v } else { json!({}) }
    }
    fn agents(&self) -> Vec<Value> {
        self.config()["agents"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    fn prompts(&self) -> Map<String, Value> {
        self.config()["prompts"]
            .as_object()
            .cloned()
            .unwrap_or_default()
    }
    fn save(&self, agents: Vec<Value>, prompts: Map<String, Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert(
            SECTION.into(),
            json!({ "agents": agents, "prompts": prompts }),
        );
        self.ctx.config_update(m)
    }

    /// Il terminale ha il servizio openSession (4.0.0 e successivi)? Lo si chiede con argomenti
    /// vuoti, che il 4.x rifiuta prima di aprire qualcosa (400); il 3.x non ha il servizio
    fn terminal_ready(&self) -> bool {
        match self
            .ctx
            .service_call("terminal", "openSession", &[json!({})])
        {
            Ok(_) => true,
            // argomenti rifiutati (400): il servizio c'è; sconosciuto: un errore interno o 404
            Err(e) => e.status == 400,
        }
    }

    fn start(&self, b: &Value) -> Result<Value> {
        if !self.ctx.require("terminal") {
            return Err(err(409, "terminal_missing"));
        }
        let id = b["agent"].as_str().unwrap_or("");
        let agent = self
            .agents()
            .into_iter()
            .find(|a| a["id"] == id)
            .ok_or_else(|| Error::new(404, "agent_missing", json!({ "agent": id })))?;
        let pid = b["project"].as_str().unwrap_or("");
        let project = self
            .ctx
            .project(pid)
            .ok_or_else(|| Error::new(404, "project_not_found", json!({ "project": pid })))?;
        let section = match b.get("section") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if section_ok(s) => Some(s.clone()),
            _ => return Err(err(400, "section_invalid")),
        };
        // pre-prompt: quello scritto per il progetto e la sezione, altrimenti quello della sezione
        let given = match b.get("prompt") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if text_ok(s, MAX_PROMPT) => {
                Some(s.clone()).filter(|s| !s.trim().is_empty())
            }
            _ => return Err(err(400, "prompt_invalid")),
        };
        let own = section.as_ref().and_then(|s| {
            self.prompts()
                .get(&project.id)?
                .get(s)?
                .as_str()
                .map(str::to_string)
        });
        let prompt = own.or(given);
        // contesto della sezione (connessione, tabella, file…) in righe "chiave: valore"
        let mut context = vec![];
        match b.get("context") {
            None | Some(Value::Null) => {}
            Some(Value::Object(m)) if m.len() <= MAX_CONTEXT => {
                for (k, v) in m {
                    let v = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(x) => x.to_string(),
                        _ => return Err(err(400, "context_invalid")),
                    };
                    if !KEY_RE.is_match(k) || js::length(&v) > MAX_CONTEXT_VALUE || has_ctrl(&v) {
                        return Err(err(400, "context_invalid"));
                    }
                    context.push(format!("- {k}: {v}"));
                }
            }
            _ => return Err(err(400, "context_invalid")),
        }
        let instructions = (prompt.is_some() || !context.is_empty()).then(|| {
            let mut t = prompt.clone().unwrap_or_default();
            // per l'agente, non per l'interfaccia: in inglese, che tutti i modelli seguono
            let head = "Context from Kelbo (the local developer dashboard that started you):";
            let mut lines = vec![format!(
                "- project: {} ({})",
                project.label,
                project.path.to_string_lossy()
            )];
            lines.extend(context.iter().cloned());
            if !t.is_empty() {
                t.push_str("\n\n");
            }
            t.push_str(&format!("{head}\n{}", lines.join("\n")));
            t
        });
        let bridge = if agent["mcp"] == false {
            None
        } else {
            self.ctx.mcp_bridge().ok()
        };
        let dir = self.ctx.data_dir();
        let l = launch(
            agent["profile"].as_str().unwrap_or("other"),
            agent["command"].as_str().unwrap_or(""),
            instructions.as_deref(),
            bridge.as_ref().map(|b| &b["bridge"]),
            &dir,
        )?;
        let title = match b.get("title") {
            Some(Value::String(t))
                if !js::trim(t).is_empty() && js::length(js::trim(t)) <= 60 && !has_ctrl(t) =>
            {
                format!("{} · {}", agent["name"].as_str().unwrap_or(""), js::trim(t))
            }
            None | Some(Value::Null) => format!(
                "{} · {}",
                agent["name"].as_str().unwrap_or(""),
                project.label
            ),
            _ => return Err(err(400, "title_invalid")),
        };
        let title: String = title.chars().take(80).collect();
        let tag = match &section {
            Some(s) => format!("agents:{id}:{s}"),
            None => format!("agents:{id}"),
        };
        let tag: String = tag.chars().take(60).collect();
        let env: Map<String, Value> = l.env.into_iter().map(|(k, v)| (k, json!(v))).collect();
        let mut opts = json!({ "projectId": project.id, "argv": l.argv, "env": env, "title": title, "tag": tag });
        for k in ["cols", "rows"] {
            if let Some(n) = b.get(k).and_then(Value::as_u64) {
                opts[k] = json!(n);
            }
        }
        let session = self.ctx.service_call("terminal", "openSession", &[opts])?;
        Ok(json!({ "session": session, "input": l.input, "mcp": bridge.is_some() }))
    }
}

impl Extension for Agents {
    fn handlers(&self) -> &'static [&'static str] {
        &["agents", "saveAgents", "prompts", "savePrompt", "start"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: SECTION.into(),
            empty: Some(json!({ "agents": [], "prompts": {} })),
            validate: Some(Arc::new(|value, _| {
                if !value.is_object()
                    || check_agents(value.get("agents")).is_err()
                    || check_prompts(value.get("prompts")).is_err()
                {
                    return Err(err(400, "agents_invalid"));
                }
                Ok(())
            })),
            // import in unione: agenti e pre-prompt nuovi si aggiungono, quelli che ci sono restano
            merge: Some(Arc::new(|current, incoming| {
                let list = |v: Option<&Value>| -> Vec<Value> {
                    v.and_then(|v| v["agents"].as_array().cloned())
                        .unwrap_or_default()
                };
                let mut agents = list(current);
                let have: HashSet<String> = agents.iter().map(|a| a["id"].to_string()).collect();
                agents.extend(
                    list(Some(&incoming))
                        .into_iter()
                        .filter(|a| !have.contains(&a["id"].to_string())),
                );
                agents.truncate(MAX_AGENTS);
                let mut prompts = current
                    .and_then(|v| v["prompts"].as_object().cloned())
                    .unwrap_or_default();
                for (p, s) in incoming["prompts"].as_object().into_iter().flatten() {
                    let mine = prompts.entry(p.clone()).or_insert_with(|| json!({}));
                    for (k, t) in s.as_object().into_iter().flatten() {
                        if mine.get(k).is_none()
                            && mine.as_object().is_some_and(|m| m.len() < MAX_PROMPTS)
                        {
                            mine[k] = t.clone();
                        }
                    }
                }
                Ok(json!({ "agents": agents, "prompts": prompts }))
            })),
            ..Default::default()
        }]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let b = &req.body;
        match handler {
            "agents" => {
                let terminal = self.ctx.require("terminal");
                Ok(json!({ "agents": self.agents(), "profiles": PROFILES,
                    "terminal": terminal, "terminalReady": terminal && self.terminal_ready() }))
            }
            "saveAgents" => {
                let list = check_agents(b.get("agents"))?;
                self.save(list.clone(), self.prompts())?;
                Ok(json!({ "agents": list }))
            }
            "prompts" => {
                let p = req.query.get("project").map(String::as_str).unwrap_or("");
                if !KEY_RE.is_match(p) {
                    return Err(Error::new(
                        404,
                        "project_not_found",
                        json!({ "project": p }),
                    ));
                }
                Ok(json!({ "prompts": self.prompts().get(p).cloned().unwrap_or(json!({})) }))
            }
            "savePrompt" => {
                let pid = b["project"].as_str().unwrap_or("");
                let project = self.ctx.project(pid).ok_or_else(|| {
                    Error::new(404, "project_not_found", json!({ "project": pid }))
                })?;
                let section = b["section"]
                    .as_str()
                    .filter(|s| section_ok(s))
                    .ok_or_else(|| err(400, "section_invalid"))?;
                let text = match b.get("prompt") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) if text_ok(s, MAX_PROMPT) => s.trim_end().to_string(),
                    _ => return Err(err(400, "prompt_invalid")),
                };
                let mut prompts = self.prompts();
                let mine = prompts
                    .entry(project.id.clone())
                    .or_insert_with(|| json!({}));
                let m = mine
                    .as_object_mut()
                    .ok_or_else(|| err(400, "prompts_invalid"))?;
                if text.trim().is_empty() {
                    m.remove(section);
                } else {
                    if !m.contains_key(section) && m.len() >= MAX_PROMPTS {
                        return Err(err(400, "prompts_invalid"));
                    }
                    m.insert(section.to_string(), json!(text));
                }
                if m.is_empty() {
                    prompts.remove(&project.id);
                }
                self.save(self.agents(), prompts.clone())?;
                Ok(json!({ "prompts": prompts.get(&project.id).cloned().unwrap_or(json!({})) }))
            }
            "start" => self.start(b),
            _ => Err(Error::internal("gestore sconosciuto")),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Agents { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comando_diviso_come_nella_shell() {
        assert_eq!(
            parse_command(r#"FOO=1 claude --model "opus 4" 'a b' c\ d"#).unwrap(),
            (
                vec![("FOO".into(), "1".into())],
                vec![
                    "claude".into(),
                    "--model".into(),
                    "opus 4".into(),
                    "a b".into(),
                    "c d".into()
                ]
            )
        );
        assert!(parse_command("claude \"aperto").is_none());
        assert!(parse_command("A=1").is_none());
        assert_eq!(guess_profile("npx @google/gemini-cli"), "gemini");
        assert_eq!(guess_profile("/usr/local/bin/claude --x"), "claude");
        assert_eq!(guess_profile("codex.cmd"), "codex");
        assert_eq!(guess_profile("gemini"), "gemini");
        assert_eq!(guess_profile("copilot --banner"), "copilot");
        assert_eq!(guess_profile("npx @github/copilot"), "copilot");
        assert_eq!(guess_profile("copilot --banner"), "copilot");
        assert_eq!(guess_profile("npx @github/copilot"), "copilot");
        assert_eq!(guess_profile("aider"), "other");
    }

    #[test]
    fn agenti_controllati() {
        let ok = json!({ "id": "ag01abcd", "name": " A ", "command": "claude" });
        assert_eq!(
            serde_json::to_string(&check_agent(&ok).unwrap()).unwrap(),
            r#"{"id":"ag01abcd","name":"A","command":"claude","profile":"claude","mcp":true,"mention":"@{path}","mentionLines":"@{path}#{start}-{end}"}"#
        );
        assert!(check_agents(Some(&json!([ok, ok]))).is_err());
        assert!(check_agent(&json!({ "id": "AB", "name": "a", "command": "b" })).is_err());
        assert!(
            check_agent(&json!({ "id": "ag01abcd", "name": "a", "command": "b", "profile": "x" }))
                .is_err()
        );
        assert!(check_agent(&json!({ "id": "ag01abcd", "name": "a", "command": "b\"" })).is_err());
        assert!(check_prompts(Some(&json!({ "p1": { "db-client": "Lavora sul db" } }))).is_ok());
        assert!(check_prompts(Some(&json!({ "p1": { "DB": "x" } }))).is_err());
        assert!(check_prompts(Some(&json!({ "../p": { "db": "x" } }))).is_err());
    }

    #[test]
    fn argomenti_per_tipo() {
        let dir = std::env::temp_dir().join(format!("kelbo-agents-test-{}", std::process::id()));
        let bridge =
            json!({ "command": "/opt/kelbo", "args": ["mcp"], "env": { "KELBO_PORT": "3600" } });
        let l = launch(
            "claude",
            "claude --model opus",
            Some("Fai \"x\"\nsu y"),
            Some(&bridge),
            &dir,
        )
        .unwrap();
        assert_eq!(l.argv[..3], ["claude", "--model", "opus"]);
        assert_eq!(
            l.argv[3..5],
            [
                "--mcp-config".to_string(),
                dir.join("mcp-claude.json").to_string_lossy().into_owned()
            ]
        );
        assert_eq!(l.argv[5..], ["--append-system-prompt", "Fai \"x\"\nsu y"]);
        let cfg: Value =
            serde_json::from_slice(&std::fs::read(dir.join("mcp-claude.json")).unwrap()).unwrap();
        assert_eq!(cfg["mcpServers"]["kelbo"]["command"], "/opt/kelbo");
        let l = launch("codex", "codex", Some("a\"b"), Some(&bridge), &dir).unwrap();
        assert!(
            l.argv
                .contains(&"mcp_servers.kelbo.command=\"/opt/kelbo\"".to_string())
        );
        assert!(
            l.argv
                .contains(&"mcp_servers.kelbo.args=[\"mcp\"]".to_string())
        );
        assert!(
            l.argv
                .contains(&"mcp_servers.kelbo.env={ KELBO_PORT=\"3600\" }".to_string())
        );
        assert_eq!(l.argv.last().unwrap(), "developer_instructions=\"a\\\"b\"");
        let l = launch("gemini", "gemini", Some("p"), Some(&bridge), &dir).unwrap();
        assert_eq!(l.argv, ["gemini", "-i", "p"]);
        assert_eq!(l.env[0].0, "GEMINI_CLI_SYSTEM_DEFAULTS_PATH");
        let l = launch("other", "X=1 aider --yes", Some("p"), Some(&bridge), &dir).unwrap();
        assert_eq!(
            (l.argv, l.env, l.input),
            (
                vec!["aider".into(), "--yes".into()],
                vec![("X".into(), "1".into())],
                Some("p".into())
            )
        );
        let l = launch(
            "copilot",
            "copilot --model x",
            Some("istr"),
            Some(&bridge),
            &dir,
        )
        .unwrap();
        let mcp = format!("@{}", dir.join("mcp-copilot.json").to_string_lossy());
        assert_eq!(
            l.argv,
            [
                "copilot",
                "--model",
                "x",
                "--additional-mcp-config",
                mcp.as_str()
            ]
        );
        let cfg: Value =
            serde_json::from_slice(&std::fs::read(dir.join("mcp-copilot.json")).unwrap()).unwrap();
        assert_eq!(cfg["mcpServers"]["kelbo"]["type"], "local");
        assert_eq!(cfg["mcpServers"]["kelbo"]["tools"], json!(["*"]));
        assert_eq!(cfg["mcpServers"]["kelbo"]["command"], "/opt/kelbo");
        assert_eq!(l.env[0].0, "COPILOT_CUSTOM_INSTRUCTIONS_DIRS");
        let md = std::path::Path::new(&l.env[0].1).join("AGENTS.md");
        assert_eq!(std::fs::read_to_string(md).unwrap(), "istr");
        // le cartelle delle istruzioni oltre le ultime si tolgono
        for n in 0..5 {
            launch("copilot", "copilot", Some(&format!("i{n}")), None, &dir).unwrap();
        }
        let root = dir.join("copilot-instructions");
        prune_copilot(&root, 3);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
        let l = launch("claude", "claude", None, None, &dir).unwrap();
        assert_eq!(l.argv, ["claude"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
