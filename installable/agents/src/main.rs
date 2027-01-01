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
use std::sync::{Arc, Mutex};

mod conv;
use conv::Conv;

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

#[derive(Clone)]
struct Agents {
    ctx: Arc<dyn Ctx>,
    /// registro delle conversazioni (conv.rs)
    db: Arc<Mutex<rusqlite::Connection>>,
}

/// etichetta della sessione: agents:<agente>[:<sezione>], al massimo 60 caratteri
fn tag_of(agent: &str, section: Option<&str>) -> String {
    let t = match section {
        Some(s) => format!("agents:{agent}:{s}"),
        None => format!("agents:{agent}"),
    };
    t.chars().take(60).collect()
}

/// argomenti per riprendere (o cominciare con il suo id) una conversazione dell'agente
fn resume_args(profile: &str, id: &str, exists: bool) -> Vec<String> {
    match profile {
        "claude" if exists => vec!["--resume".into(), id.into()],
        "claude" => vec!["--session-id".into(), id.into()],
        "codex" => vec!["resume".into(), id.into()],
        "gemini" | "copilot" => vec!["--resume".into(), id.into()],
        _ => vec![],
    }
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
        let now = conv::now_ms();
        let profile = agent["profile"].as_str().unwrap_or("other").to_string();
        let mut c = Conv {
            id: conv::new_id(),
            agent: id.to_string(),
            resume: (profile == "claude").then(conv::uuid_v4),
            profile,
            project: project.id.clone(),
            tag: tag_of(id, section.as_deref()),
            section,
            title: title.chars().take(80).collect(),
            instructions,
            cwd: project.path.to_string_lossy().into_owned(),
            started: now,
            last: now,
            open: true,
            session: None,
            gone: 0,
        };
        self.open_conv(&agent, &mut c, false, b)
    }

    /// Apre la conversazione in una sessione del terminale: nuova (Claude Code con l'id scelto qui)
    /// o ripresa con l'id dell'agente, se si sa; se no ne comincia una nuova
    fn open_conv(&self, agent: &Value, c: &mut Conv, resuming: bool, b: &Value) -> Result<Value> {
        let profile = agent["profile"].as_str().unwrap_or("other").to_string();
        let command = agent["command"].as_str().unwrap_or("");
        let env = parse_command(command).map(|x| x.0).unwrap_or_default();
        let mut resuming = resuming;
        // tipo cambiato nel frattempo: l'id dell'altro agente non serve
        if c.profile != profile {
            c.profile = profile.clone();
            c.resume = (profile == "claude").then(conv::uuid_v4);
            resuming = false;
        }
        if resuming && c.resume.is_none() {
            self.assign(c, &env, &HashSet::new());
        }
        let mut extra = vec![];
        let mut resumed = false;
        if let Some(r) = c.resume.clone() {
            let exists = profile != "claude" || conv::claude_has(&env, &r);
            if resuming || profile == "claude" {
                extra = resume_args(&profile, &r, resuming && exists);
                resumed = resuming && exists;
            }
        }
        if !resumed && profile != "claude" {
            // una conversazione nuova: l'id si cercherà da adesso
            c.resume = None;
            c.started = conv::now_ms();
        }
        let bridge = if agent["mcp"] == false {
            None
        } else {
            self.ctx.mcp_bridge().ok()
        };
        // Gemini CLI: le istruzioni sono il primo messaggio, già nella conversazione ripresa
        let instructions = if resumed && profile == "gemini" {
            None
        } else {
            c.instructions.clone()
        };
        let dir = self.ctx.data_dir();
        let mut l = launch(
            &profile,
            command,
            instructions.as_deref(),
            bridge.as_ref().map(|b| &b["bridge"]),
            &dir,
        )?;
        l.argv.extend(extra);
        let env: Map<String, Value> = l.env.into_iter().map(|(k, v)| (k, json!(v))).collect();
        let mut opts = json!({ "projectId": c.project, "argv": l.argv, "env": env, "title": c.title, "tag": c.tag });
        for k in ["cols", "rows"] {
            if let Some(n) = b.get(k).and_then(Value::as_u64) {
                opts[k] = json!(n);
            }
        }
        let session = self.ctx.service_call("terminal", "openSession", &[opts])?;
        c.session = session["id"].as_str().map(str::to_string);
        c.open = true;
        c.gone = 0;
        c.last = conv::now_ms();
        self.put(c);
        Ok(
            json!({ "session": session, "input": if resumed { None } else { l.input }, "mcp": bridge.is_some(),
            "conversation": c.id, "resumed": resumed }),
        )
    }

    fn put(&self, c: &Conv) {
        if let Err(e) = conv::insert(&self.db.lock().expect("db"), c) {
            eprintln!("agents: registro delle conversazioni: {e}");
        }
    }
    fn convs(&self) -> Vec<Conv> {
        conv::all(&self.db.lock().expect("db")).unwrap_or_default()
    }

    /// l'id della conversazione dell'agente (Codex, Gemini CLI, Copilot CLI) dai suoi file: la
    /// prima cominciata nella cartella dall'avvio che nessun'altra conversazione ha già
    fn assign(&self, c: &mut Conv, env: &[(String, String)], taken: &HashSet<String>) -> bool {
        let used: HashSet<String> = self
            .convs()
            .into_iter()
            .filter(|x| x.id != c.id)
            .filter_map(|x| x.resume)
            .chain(taken.iter().cloned())
            .collect();
        let found = conv::find(&c.profile, env, std::path::Path::new(&c.cwd), c.started);
        match found.into_iter().find(|f| !used.contains(&f.id)) {
            Some(f) => {
                c.resume = Some(f.id);
                true
            }
            None => false,
        }
    }

    /// sessioni del terminale (terminal 4.1 e successivi); None se il servizio non risponde
    fn alive(&self) -> Option<Vec<Value>> {
        self.ctx
            .service_call("terminal", "sessions", &[])
            .ok()
            .and_then(|v| v.as_array().cloned())
    }

    fn agent_env(agent: &Value) -> Vec<(String, String)> {
        parse_command(agent["command"].as_str().unwrap_or(""))
            .map(|x| x.0)
            .unwrap_or_default()
    }

    /// Dopo un riavvio di Kelbo: le conversazioni che erano aperte, riaperte nelle loro sezioni
    /// (riprese, dove l'agente lo permette); quelle del tipo "altro" no
    fn reopen(&self, alive: &[Value]) {
        let ids: HashSet<&str> = alive.iter().filter_map(|s| s["id"].as_str()).collect();
        let agents = self.agents();
        for mut c in self.convs().into_iter().filter(|c| c.open) {
            if c.session.as_deref().is_some_and(|s| ids.contains(s)) {
                continue;
            }
            let agent = agents.iter().find(|a| a["id"] == c.agent.as_str());
            let ok = agent.is_some_and(|a| a["profile"] != "other")
                && self.ctx.project(&c.project).is_some();
            if ok && let Some(a) = agent {
                if let Err(e) = self.open_conv(a, &mut c, true, &json!({})) {
                    eprintln!("agents: riapertura di {}: {}", c.id, e.name);
                } else {
                    continue;
                }
            }
            c.open = false;
            c.session = None;
            self.put(&c);
        }
    }

    /// Ogni tanto: gli id delle conversazioni ancora da trovare; chiuse quelle la cui sessione non
    /// c'è più (o è finita) per due controlli di fila (un riavvio di Kelbo ne lascia al più uno)
    fn tick(&self) {
        let Some(alive) = self.alive() else { return };
        let agents = self.agents();
        let now = conv::now_ms();
        let mut taken = HashSet::new();
        for mut c in self.convs() {
            let mut changed = false;
            if c.open {
                let s = alive
                    .iter()
                    .find(|s| c.session.is_some() && s["id"].as_str() == c.session.as_deref());
                if s.is_some_and(|s| s["exited"] != true) {
                    if c.gone != 0 {
                        c.gone = 0;
                        changed = true;
                    }
                } else {
                    c.gone += 1;
                    if c.gone >= 2 {
                        c.open = false;
                    }
                    changed = true;
                }
            }
            if c.resume.is_none()
                && ["codex", "gemini", "copilot"].contains(&c.profile.as_str())
                && now - c.started < conv::FIND_FOR_MS
                && let Some(a) = agents.iter().find(|a| a["id"] == c.agent.as_str())
                && self.assign(&mut c, &Self::agent_env(a), &taken)
            {
                changed = true;
            }
            if let Some(r) = &c.resume {
                taken.insert(r.clone());
            }
            if changed {
                self.put(&c);
            }
        }
    }

    /// conversazioni passate del progetto, dai file degli agenti configurati, con quello che il
    /// registro ne sa (sezione, sessione aperta)
    fn history(&self, project: &kelbo_ext::Project) -> Value {
        let alive: HashSet<String> = self
            .alive()
            .unwrap_or_default()
            .iter()
            .filter(|s| s["exited"] != true)
            .filter_map(|s| s["id"].as_str().map(str::to_string))
            .collect();
        let convs = self.convs();
        let mut out = vec![];
        let mut seen = HashSet::new();
        for a in self.agents() {
            let profile = a["profile"].as_str().unwrap_or("other");
            let env = Self::agent_env(&a);
            // due agenti dello stesso tipo e cartella vedono le stesse: una volta sola
            if !seen.insert((profile.to_string(), format!("{env:?}"))) {
                continue;
            }
            for p in conv::past(profile, &env, &project.path) {
                let known = convs
                    .iter()
                    .find(|c| c.profile == profile && c.resume.as_deref() == Some(p.id.as_str()));
                let agent_id = known
                    .map(|c| c.agent.clone())
                    .filter(|id| self.agents().iter().any(|x| x["id"] == id.as_str()))
                    .unwrap_or_else(|| a["id"].as_str().unwrap_or("").to_string());
                out.push(json!({ "agent": agent_id, "profile": profile, "id": p.id, "title": p.title,
                    "updated": p.updated, "section": known.and_then(|c| c.section.clone()),
                    "session": known.and_then(|c| c.session.clone()).filter(|s| alive.contains(s)) }));
            }
        }
        out.sort_by_key(|v| std::cmp::Reverse(v["updated"].as_i64().unwrap_or(0)));
        out.truncate(60);
        json!({ "conversations": out })
    }

    /// riprende una conversazione passata: { agent, project, id, section?, title?, cols?, rows? }
    fn resume(&self, b: &Value) -> Result<Value> {
        if !self.ctx.require("terminal") {
            return Err(err(409, "terminal_missing"));
        }
        let aid = b["agent"].as_str().unwrap_or("");
        let agent = self
            .agents()
            .into_iter()
            .find(|a| a["id"] == aid)
            .ok_or_else(|| Error::new(404, "agent_missing", json!({ "agent": aid })))?;
        let pid = b["project"].as_str().unwrap_or("");
        let project = self
            .ctx
            .project(pid)
            .ok_or_else(|| Error::new(404, "project_not_found", json!({ "project": pid })))?;
        let rid = b["id"]
            .as_str()
            .filter(|s| conv::resume_id_ok(s))
            .ok_or_else(|| err(400, "conversation_invalid"))?;
        let section = match b.get("section") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if section_ok(s) => Some(s.clone()),
            _ => return Err(err(400, "section_invalid")),
        };
        let profile = agent["profile"].as_str().unwrap_or("other").to_string();
        if profile == "other" {
            return Err(err(400, "conversation_invalid"));
        }
        // già nel registro: la stessa riga (e la sua sessione, se è ancora aperta)
        let known = self
            .convs()
            .into_iter()
            .find(|c| c.profile == profile && c.resume.as_deref() == Some(rid));
        if let Some(c) = &known
            && let Some(sid) = &c.session
            && let Some(s) = self
                .alive()
                .unwrap_or_default()
                .into_iter()
                .find(|s| s["id"] == sid.as_str() && s["exited"] != true)
        {
            return Ok(
                json!({ "session": s, "input": null, "mcp": true, "conversation": c.id, "resumed": true }),
            );
        }
        let title = match b.get("title") {
            Some(Value::String(t)) if !js::trim(t).is_empty() && !has_ctrl(t) => {
                let t: String = js::trim(t).chars().take(60).collect();
                format!("{} · {}", agent["name"].as_str().unwrap_or(""), t)
            }
            _ => format!(
                "{} · {}",
                agent["name"].as_str().unwrap_or(""),
                project.label
            ),
        };
        let now = conv::now_ms();
        let mut c = known.unwrap_or(Conv {
            id: conv::new_id(),
            agent: aid.to_string(),
            profile,
            project: project.id.clone(),
            tag: tag_of(aid, section.as_deref()),
            section: section.clone(),
            title: title.chars().take(80).collect(),
            instructions: None,
            cwd: project.path.to_string_lossy().into_owned(),
            resume: Some(rid.to_string()),
            started: now,
            last: now,
            open: true,
            session: None,
            gone: 0,
        });
        if section.is_some() && c.section != section {
            c.tag = tag_of(aid, section.as_deref());
            c.section = section;
        }
        c.agent = aid.to_string();
        self.open_conv(&agent, &mut c, true, b)
    }
}

impl Extension for Agents {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "agents",
            "saveAgents",
            "prompts",
            "savePrompt",
            "start",
            "history",
            "resume",
            "closed",
        ]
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
            "history" => {
                let p = req.query.get("project").map(String::as_str).unwrap_or("");
                let project = self
                    .ctx
                    .project(p)
                    .ok_or_else(|| Error::new(404, "project_not_found", json!({ "project": p })))?;
                Ok(self.history(&project))
            }
            "resume" => self.resume(b),
            // la pagina ha chiuso la sessione: la conversazione non si riapre dopo un riavvio
            "closed" => {
                let sid = b["session"].as_str().unwrap_or("");
                for mut c in self
                    .convs()
                    .into_iter()
                    .filter(|c| c.session.as_deref() == Some(sid))
                {
                    c.open = false;
                    self.put(&c);
                }
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::internal("gestore sconosciuto")),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        let path = ctx.data_dir().join("agents.sqlite");
        let db = conv::open(&path)
            .or_else(|e| {
                eprintln!("agents: {}: {e}", path.display());
                conv::open(std::path::Path::new(":memory:"))
            })
            .expect("registro delle conversazioni");
        let a = Agents {
            ctx,
            db: Arc::new(Mutex::new(db)),
        };
        // riapertura dopo un riavvio (appena il terminale risponde), poi i controlli
        let w = a.clone();
        std::thread::spawn(move || {
            let mut alive = None;
            for _ in 0..90 {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if let Some(v) = w.alive() {
                    alive = Some(v);
                    break;
                }
            }
            let Some(v) = alive else { return };
            w.reopen(&v);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(20));
                w.tick();
            }
        });
        Box::new(a)
    })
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
