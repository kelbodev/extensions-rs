//! Conversazioni degli agenti (SQLite in data/agents): ogni sessione aperta da agents con l'id
//! della conversazione dell'agente, per riprenderla, e se va riaperta dopo un riavvio di Kelbo.
//! L'id: Claude Code lo riceve da Kelbo (--session-id); Codex, Gemini CLI e Copilot CLI lo
//! scelgono da soli e si trova nei loro file (solo id e cartella, mai il contenuto)
#[cfg(test)]
use rusqlite::OptionalExtension;
use rusqlite::{Connection, params};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// conversazioni tenute (le più vecchie si dimenticano)
pub const KEEP: i64 = 200;
/// una conversazione si cerca nei file dell'agente per al massimo 6 ore dall'avvio
pub const FIND_FOR_MS: i64 = 6 * 3600 * 1000;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conv {
    pub id: String,
    pub agent: String,
    pub profile: String,
    pub project: String,
    pub section: Option<String>,
    pub title: String,
    pub tag: String,
    pub instructions: Option<String>,
    pub cwd: String,
    /// id della conversazione dell'agente, quando si sa
    pub resume: Option<String>,
    pub started: i64,
    pub last: i64,
    /// da riaprire dopo un riavvio di Kelbo (chiusa dall'utente o finita: no)
    pub open: bool,
    /// sessione del terminale che la mostra ora
    pub session: Option<String>,
    /// volte di fila che la sessione non c'era (o era finita) a un controllo
    pub gone: i64,
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS conversations (
           id TEXT PRIMARY KEY, agent TEXT NOT NULL, profile TEXT NOT NULL,
           project TEXT NOT NULL, section TEXT, title TEXT NOT NULL, tag TEXT NOT NULL,
           instructions TEXT, cwd TEXT NOT NULL, resume TEXT,
           started INTEGER NOT NULL, last INTEGER NOT NULL,
           open INTEGER NOT NULL DEFAULT 1, session TEXT, gone INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS conversations_last ON conversations(last);",
    )?;
    Ok(c)
}

const COLS: &str = "id, agent, profile, project, section, title, tag, instructions, cwd, resume, started, last, open, session, gone";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Conv> {
    Ok(Conv {
        id: r.get(0)?,
        agent: r.get(1)?,
        profile: r.get(2)?,
        project: r.get(3)?,
        section: r.get(4)?,
        title: r.get(5)?,
        tag: r.get(6)?,
        instructions: r.get(7)?,
        cwd: r.get(8)?,
        resume: r.get(9)?,
        started: r.get(10)?,
        last: r.get(11)?,
        open: r.get::<_, i64>(12)? != 0,
        session: r.get(13)?,
        gone: r.get(14)?,
    })
}

pub fn insert(c: &Connection, v: &Conv) -> rusqlite::Result<()> {
    c.execute(
        &format!("INSERT OR REPLACE INTO conversations ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"),
        params![v.id, v.agent, v.profile, v.project, v.section, v.title, v.tag, v.instructions,
            v.cwd, v.resume, v.started, v.last, v.open as i64, v.session, v.gone],
    )?;
    // le più vecchie (per ultimo uso) oltre KEEP
    c.execute(
        "DELETE FROM conversations WHERE id NOT IN (SELECT id FROM conversations ORDER BY last DESC LIMIT ?1)",
        [KEEP],
    )?;
    Ok(())
}

pub fn all(c: &Connection) -> rusqlite::Result<Vec<Conv>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM conversations ORDER BY last DESC"
    ))?;
    st.query_map([], row)?.collect()
}

#[cfg(test)]
pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<Conv>> {
    c.query_row(
        &format!("SELECT {COLS} FROM conversations WHERE id = ?1"),
        [id],
        row,
    )
    .optional()
}

/// Id nuovo per una conversazione di Kelbo, o un UUID v4 per Claude Code: byte casuali dal
/// RandomState della libreria standard (seme casuale del sistema per processo) e dall'ora
pub fn random_bytes() -> [u8; 16] {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = [0u8; 16];
    for (i, chunk) in out.chunks_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_i64(now_ms());
        h.write_usize(i);
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    out
}

pub fn uuid_v4() -> String {
    let mut b = random_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// id di un'altra conversazione: 12 caratteri [a-z0-9]
pub fn new_id() -> String {
    random_bytes()
        .iter()
        .take(12)
        .map(|b| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[(*b % 36) as usize]))
        .collect()
}

/// Un id di conversazione dell'agente che si può passare come argomento: niente spazi né
/// caratteri che il CLI potrebbe leggere come un'opzione
pub fn resume_id_ok(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ---- dove gli agenti tengono le conversazioni ----

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// cartella di un agente: la variabile (dal comando dell'agente o dall'ambiente) o ~/<dir>
fn root(env: &[(String, String)], var: &str, dir: &str) -> Option<PathBuf> {
    env.iter()
        .rev()
        .find(|(k, _)| k == var)
        .map(|(_, v)| PathBuf::from(v))
        .or_else(|| std::env::var_os(var).map(PathBuf::from))
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|h| h.join(dir)))
}

fn created_ms(p: &Path) -> Option<i64> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.created().or_else(|_| m.modified()).ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// la prima riga di un file JSONL (al massimo 16 MB: quella di Codex ha le istruzioni di base)
fn first_json_line(p: &Path) -> Option<Value> {
    let f = std::fs::File::open(p).ok()?;
    let mut line = String::new();
    BufReader::new(f.take(16 << 20)).read_line(&mut line).ok()?;
    serde_json::from_str(line.trim_end()).ok()
}

fn dirs(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn files(p: &Path, prefix: &str, ext: &str) -> Vec<PathBuf> {
    std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix) && n.ends_with(ext))
        })
        .collect()
}

/// la stessa cartella, scritta com'è o come la risolve il sistema (/private/tmp su macOS)
fn same_dir(a: &str, cwd: &Path) -> bool {
    let a = Path::new(a);
    a == cwd
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(cwd)), (Ok(x), Ok(y)) if x == y)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: String,
    pub created: i64,
}

/// Conversazioni dell'agente cominciate nella cartella da `since` in poi (ms), dalla prima
pub fn find(profile: &str, env: &[(String, String)], cwd: &Path, since: i64) -> Vec<Found> {
    let from = since - 10_000;
    let mut out = vec![];
    match profile {
        // CODEX_HOME/sessions/AAAA/MM/GG/rollout-…-<id>.jsonl; prima riga session_meta con id e cwd
        "codex" => {
            let Some(r) = root(env, "CODEX_HOME", ".codex") else {
                return out;
            };
            let mut days = vec![];
            for y in dirs(&r.join("sessions")).into_iter().rev().take(2) {
                for m in dirs(&y).into_iter().rev().take(2) {
                    days.extend(dirs(&m).into_iter().rev().take(2));
                }
            }
            days.sort();
            for d in days.into_iter().rev().take(2) {
                for f in files(&d, "rollout-", ".jsonl") {
                    let Some(created) = created_ms(&f).filter(|t| *t >= from) else {
                        continue;
                    };
                    let Some(v) = first_json_line(&f) else {
                        continue;
                    };
                    let p = &v["payload"];
                    if v["type"] == "session_meta"
                        && p["cwd"].as_str().is_some_and(|c| same_dir(c, cwd))
                        && let Some(id) = p["id"].as_str().filter(|s| resume_id_ok(s))
                    {
                        out.push(Found {
                            id: id.into(),
                            created,
                        });
                    }
                }
            }
        }
        // ~/.gemini/tmp/<progetto>/chats/session-…jsonl; prima riga con sessionId e projectHash
        // (sha256 della cartella)
        "gemini" => {
            let Some(r) = home().map(|h| h.join(".gemini").join("tmp")) else {
                return out;
            };
            let mut hashes = vec![cwd.to_string_lossy().into_owned()];
            if let Ok(c) = std::fs::canonicalize(cwd) {
                hashes.push(c.to_string_lossy().into_owned());
            }
            let hashes: Vec<String> = hashes
                .iter()
                .map(|p| format!("{:x}", Sha256::digest(p.as_bytes())))
                .collect();
            for d in dirs(&r) {
                for f in files(&d.join("chats"), "session-", ".jsonl") {
                    let Some(created) = created_ms(&f).filter(|t| *t >= from) else {
                        continue;
                    };
                    let Some(v) = first_json_line(&f) else {
                        continue;
                    };
                    if v["projectHash"]
                        .as_str()
                        .is_some_and(|h| hashes.iter().any(|x| x == h))
                        && let Some(id) = v["sessionId"].as_str().filter(|s| resume_id_ok(s))
                    {
                        out.push(Found {
                            id: id.into(),
                            created,
                        });
                    }
                }
            }
        }
        // COPILOT_HOME/session-state/<id>/workspace.yaml con id e cwd
        "copilot" => {
            let Some(r) = root(env, "COPILOT_HOME", ".copilot") else {
                return out;
            };
            for d in dirs(&r.join("session-state")) {
                let Some(created) = created_ms(&d).filter(|t| *t >= from) else {
                    continue;
                };
                let Ok(y) = std::fs::read_to_string(d.join("workspace.yaml")) else {
                    continue;
                };
                let field = |k: &str| {
                    y.lines().find_map(|l| {
                        let v = l.strip_prefix(k)?.strip_prefix(':')?.trim();
                        Some(v.trim_matches(|c| c == '"' || c == '\'').to_string())
                    })
                };
                let id = field("id")
                    .or_else(|| d.file_name().and_then(|n| n.to_str()).map(str::to_string));
                if field("cwd").is_some_and(|c| same_dir(&c, cwd))
                    && let Some(id) = id.filter(|s| resume_id_ok(s))
                {
                    out.push(Found { id, created });
                }
            }
        }
        _ => {}
    }
    out.sort_by_key(|f| f.created);
    out
}

/// La conversazione di Claude Code c'è (un file <id>.jsonl in una cartella dei progetti)? Prima
/// del primo messaggio non c'è, e --resume fallirebbe
pub fn claude_has(env: &[(String, String)], id: &str) -> bool {
    let Some(r) = root(env, "CLAUDE_CONFIG_DIR", ".claude") else {
        return false;
    };
    let name = format!("{id}.jsonl");
    dirs(&r.join("projects"))
        .iter()
        .any(|d| d.join(&name).is_file())
}

// ---- conversazioni passate di un progetto, dai file degli agenti ----

/// una conversazione passata: id per riprenderla, titolo (riassunto o primo messaggio) e
/// ultima modifica (ms)
#[derive(Debug, Clone, PartialEq)]
pub struct Past {
    pub id: String,
    pub title: String,
    pub updated: i64,
}

/// quante se ne mostrano per agente
pub const PAST_MAX: usize = 30;
/// righe lette di ogni file per trovare il titolo
const TITLE_LINES: usize = 400;

fn modified_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// titolo leggibile: la prima riga non vuota, senza caratteri di controllo, al massimo 80
pub fn clean_title(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let t: String = line.chars().filter(|c| !c.is_control()).take(80).collect();
    (!t.is_empty()).then_some(t)
}

/// il testo di un messaggio: una stringa o una lista di parti con "text"
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => {
            let t: Vec<&str> = a.iter().filter_map(|p| p["text"].as_str()).collect();
            (!t.is_empty()).then(|| t.join("\n"))
        }
        _ => None,
    }
}

/// le istruzioni di Kelbo (primo messaggio per Gemini CLI e "altro") non sono un titolo
fn from_kelbo(t: &str) -> bool {
    t.contains("Context from Kelbo (the local developer dashboard")
}

/// le prime righe JSON di un file, fino a TITLE_LINES (righe lunghe al massimo 4 MB)
fn json_lines(p: &Path) -> Vec<Value> {
    let Ok(f) = std::fs::File::open(p) else {
        return vec![];
    };
    BufReader::new(f.take(32 << 20))
        .lines()
        .take(TITLE_LINES)
        .map_while(|l| l.ok())
        .filter(|l| l.len() < (4 << 20))
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect()
}

/// il primo messaggio dell'utente che non sono le istruzioni di Kelbo (altrimenti quello)
fn first_user(msgs: impl Iterator<Item = String>) -> Option<String> {
    let mut first = None;
    for m in msgs {
        if m.trim().is_empty() || m.trim_start().starts_with('<') {
            continue;
        }
        if !from_kelbo(&m) {
            return clean_title(&m);
        }
        first.get_or_insert(m);
    }
    first.as_deref().and_then(clean_title)
}

/// cartella dei progetti di Claude Code: il percorso con ogni carattere non alfanumerico
/// cambiato in '-'
fn claude_dir_name(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Le conversazioni di un agente nella cartella del progetto, dalla più recente
pub fn past(profile: &str, env: &[(String, String)], cwd: &Path) -> Vec<Past> {
    let mut out = vec![];
    let mut cwds = vec![cwd.to_path_buf()];
    if let Ok(c) = std::fs::canonicalize(cwd)
        && c != cwd
    {
        cwds.push(c);
    }
    match profile {
        // CLAUDE_CONFIG_DIR/projects/<cartella>/<id>.jsonl: riga "summary" o primo messaggio
        "claude" => {
            let Some(r) = root(env, "CLAUDE_CONFIG_DIR", ".claude") else {
                return out;
            };
            for c in &cwds {
                for f in files(&r.join("projects").join(claude_dir_name(c)), "", ".jsonl") {
                    let Some(id) = f
                        .file_stem()
                        .and_then(|n| n.to_str())
                        .filter(|s| resume_id_ok(s))
                    else {
                        continue;
                    };
                    let lines = json_lines(&f);
                    let summary = lines.iter().rev().find_map(|v| {
                        (v["type"] == "summary")
                            .then(|| v["summary"].as_str().and_then(clean_title))
                            .flatten()
                    });
                    let title = summary.or_else(|| {
                        first_user(
                            lines
                                .iter()
                                .filter(|v| v["type"] == "user" && v["isMeta"] != true)
                                .filter_map(|v| text_of(&v["message"]["content"])),
                        )
                    });
                    // senza messaggi (aperta e chiusa subito): non si riprende
                    let Some(title) = title else { continue };
                    out.push(Past {
                        id: id.into(),
                        title,
                        updated: modified_ms(&f),
                    });
                }
            }
        }
        // CODEX_HOME/sessions/AAAA/MM/GG: session_meta con cwd, poi i messaggi dell'utente
        "codex" => {
            let Some(r) = root(env, "CODEX_HOME", ".codex") else {
                return out;
            };
            let mut days = vec![];
            for y in dirs(&r.join("sessions")) {
                for m in dirs(&y) {
                    days.extend(dirs(&m));
                }
            }
            days.sort();
            for d in days.into_iter().rev().take(60) {
                for f in files(&d, "rollout-", ".jsonl") {
                    let Some(meta) = first_json_line(&f) else {
                        continue;
                    };
                    let p = &meta["payload"];
                    if meta["type"] != "session_meta"
                        || !p["cwd"].as_str().is_some_and(|c| same_dir(c, cwd))
                    {
                        continue;
                    }
                    let Some(id) = p["id"].as_str().filter(|s| resume_id_ok(s)) else {
                        continue;
                    };
                    let lines = json_lines(&f);
                    let title = first_user(lines.iter().filter_map(|v| {
                        let p = &v["payload"];
                        if v["type"] == "event_msg" && p["type"] == "user_message" {
                            p["message"].as_str().map(str::to_string)
                        } else {
                            None
                        }
                    }))
                    .or_else(|| {
                        first_user(lines.iter().filter_map(|v| {
                            let p = &v["payload"];
                            (v["type"] == "response_item" && p["role"] == "user")
                                .then(|| text_of(&p["content"]))
                                .flatten()
                        }))
                    });
                    let Some(title) = title else { continue };
                    out.push(Past {
                        id: id.into(),
                        title,
                        updated: modified_ms(&f),
                    });
                }
                if out.len() >= PAST_MAX * 2 {
                    break;
                }
            }
        }
        // ~/.gemini/tmp/<progetto>/chats/session-*.jsonl con il projectHash della cartella
        "gemini" => {
            let Some(r) = home().map(|h| h.join(".gemini").join("tmp")) else {
                return out;
            };
            let hashes: Vec<String> = cwds
                .iter()
                .map(|p| format!("{:x}", Sha256::digest(p.to_string_lossy().as_bytes())))
                .collect();
            for d in dirs(&r) {
                for f in files(&d.join("chats"), "session-", ".jsonl") {
                    let lines = json_lines(&f);
                    let Some(meta) = lines.first() else { continue };
                    if !meta["projectHash"]
                        .as_str()
                        .is_some_and(|h| hashes.iter().any(|x| x == h))
                    {
                        continue;
                    }
                    let Some(id) = meta["sessionId"].as_str().filter(|s| resume_id_ok(s)) else {
                        continue;
                    };
                    let title = first_user(
                        lines
                            .iter()
                            .skip(1)
                            .filter(|v| v["type"] == "user")
                            .filter_map(|v| text_of(&v["content"])),
                    );
                    let Some(title) = title else { continue };
                    out.push(Past {
                        id: id.into(),
                        title,
                        updated: modified_ms(&f),
                    });
                }
            }
        }
        // COPILOT_HOME/session-state/<id>/workspace.yaml: cwd, name o summary
        "copilot" => {
            let Some(r) = root(env, "COPILOT_HOME", ".copilot") else {
                return out;
            };
            for d in dirs(&r.join("session-state")) {
                let Ok(y) = std::fs::read_to_string(d.join("workspace.yaml")) else {
                    continue;
                };
                let field = |k: &str| {
                    y.lines().find_map(|l| {
                        let v = l.strip_prefix(k)?.strip_prefix(':')?.trim();
                        Some(v.trim_matches(|c| c == '"' || c == '\'').to_string())
                    })
                };
                if !field("cwd").is_some_and(|c| same_dir(&c, cwd)) {
                    continue;
                }
                let Some(id) = field("id")
                    .or_else(|| d.file_name().and_then(|n| n.to_str()).map(str::to_string))
                    .filter(|s| resume_id_ok(s))
                else {
                    continue;
                };
                let title = field("name")
                    .and_then(|t| clean_title(&t))
                    .or_else(|| field("summary").and_then(|t| clean_title(&t)));
                let Some(title) = title else { continue };
                let ev = d.join("events.jsonl");
                let updated = if ev.is_file() {
                    modified_ms(&ev)
                } else {
                    modified_ms(&d)
                };
                out.push(Past { id, title, updated });
            }
        }
        _ => {}
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.updated));
    out.dedup_by(|a, b| a.id == b.id);
    out.truncate(PAST_MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversazioni_nel_db() {
        let c = open(Path::new(":memory:")).unwrap();
        let mut v = Conv {
            id: new_id(),
            agent: "a1b2c3d4".into(),
            profile: "claude".into(),
            project: "demo".into(),
            section: Some("editor".into()),
            title: "Claude · Demo".into(),
            tag: "agents:a1b2c3d4:editor".into(),
            instructions: None,
            cwd: "/tmp".into(),
            resume: Some(uuid_v4()),
            started: 1,
            last: 1,
            open: true,
            session: Some("s1".into()),
            gone: 0,
        };
        insert(&c, &v).unwrap();
        v.open = false;
        insert(&c, &v).unwrap();
        assert_eq!(all(&c).unwrap(), vec![v.clone()]);
        assert_eq!(get(&c, &v.id).unwrap(), Some(v));
    }

    #[test]
    fn id_validi() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(resume_id_ok(&u));
        assert_ne!(uuid_v4(), u);
        assert_eq!(new_id().len(), 12);
        assert!(!resume_id_ok("--yolo"));
        assert!(!resume_id_ok("a b"));
        assert!(!resume_id_ok(""));
    }

    #[test]
    fn conversazioni_trovate_nei_file_degli_agenti() {
        let base = std::env::temp_dir().join(format!("kelbo-agents-find-{}", new_id()));
        let cwd = base.join("progetto");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd_s = cwd.to_string_lossy().into_owned();
        // Codex
        let day = base.join("codex/sessions/2027/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let id = "019b1c2d-0000-7000-8000-000000000001";
        std::fs::write(
            day.join(format!("rollout-2027-01-02T10-00-00-{id}.jsonl")),
            format!(
                "{}\n{{}}\n",
                json!({ "type": "session_meta", "payload": { "id": id, "cwd": cwd_s } })
            ),
        )
        .unwrap();
        std::fs::write(
            day.join("rollout-2027-01-02T10-00-01-altro.jsonl"),
            format!(
                "{}\n",
                json!({ "type": "session_meta", "payload": { "id": "altro", "cwd": "/altrove" } })
            ),
        )
        .unwrap();
        let env = vec![(
            "CODEX_HOME".to_string(),
            base.join("codex").to_string_lossy().into_owned(),
        )];
        let f = find("codex", &env, &cwd, now_ms() - 60_000);
        assert_eq!(f.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [id]);
        // prima dell'avvio: non è sua
        assert!(find("codex", &env, &cwd, now_ms() + 3_600_000).is_empty());
        // Copilot
        let st = base.join("copilot/session-state/abc-123");
        std::fs::create_dir_all(&st).unwrap();
        std::fs::write(
            st.join("workspace.yaml"),
            format!("id: abc-123\ncwd: \"{cwd_s}\"\nsummary: x\n"),
        )
        .unwrap();
        let env = vec![(
            "COPILOT_HOME".to_string(),
            base.join("copilot").to_string_lossy().into_owned(),
        )];
        let f = find("copilot", &env, &cwd, now_ms() - 60_000);
        assert_eq!(
            f.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["abc-123"]
        );
        // Claude Code: il file della conversazione
        let cl = base.join("claude/projects/-tmp-progetto");
        std::fs::create_dir_all(&cl).unwrap();
        let u = uuid_v4();
        let env = vec![(
            "CLAUDE_CONFIG_DIR".to_string(),
            base.join("claude").to_string_lossy().into_owned(),
        )];
        assert!(!claude_has(&env, &u));
        std::fs::write(cl.join(format!("{u}.jsonl")), "{}\n").unwrap();
        assert!(claude_has(&env, &u));
        // elenco: Claude Code (riassunto), Codex (primo messaggio dell'utente), Copilot (summary)
        let cl = base.join("claude/projects").join(claude_dir_name(&cwd));
        std::fs::create_dir_all(&cl).unwrap();
        let u2 = uuid_v4();
        std::fs::write(
            cl.join(format!("{u2}.jsonl")),
            format!("{}\n{}\n", json!({ "type": "user", "message": { "role": "user", "content": "Sistema il login\naltro" } }), json!({ "type": "summary", "summary": "Correzione del login" })),
        )
        .unwrap();
        std::fs::write(cl.join(format!("{}.jsonl", uuid_v4())), "").unwrap();
        let env = vec![(
            "CLAUDE_CONFIG_DIR".to_string(),
            base.join("claude").to_string_lossy().into_owned(),
        )];
        assert_eq!(
            past("claude", &env, &cwd)
                .iter()
                .map(|p| (p.id.as_str(), p.title.as_str()))
                .collect::<Vec<_>>(),
            [(u2.as_str(), "Correzione del login")]
        );
        std::fs::write(
            day.join(format!("rollout-2027-01-02T10-00-00-{id}.jsonl")),
            format!("{}\n{}\n{}\n",
                json!({ "type": "session_meta", "payload": { "id": id, "cwd": cwd_s } }),
                json!({ "type": "event_msg", "payload": { "type": "user_message", "message": "Context from Kelbo (the local developer dashboard that started you):\n- project: x" } }),
                json!({ "type": "event_msg", "payload": { "type": "user_message", "message": "Aggiungi i test" } })),
        )
        .unwrap();
        let env = vec![(
            "CODEX_HOME".to_string(),
            base.join("codex").to_string_lossy().into_owned(),
        )];
        assert_eq!(
            past("codex", &env, &cwd)
                .iter()
                .map(|p| (p.id.as_str(), p.title.as_str()))
                .collect::<Vec<_>>(),
            [(id, "Aggiungi i test")]
        );
        let env = vec![(
            "COPILOT_HOME".to_string(),
            base.join("copilot").to_string_lossy().into_owned(),
        )];
        assert_eq!(
            past("copilot", &env, &cwd)
                .iter()
                .map(|p| (p.id.as_str(), p.title.as_str()))
                .collect::<Vec<_>>(),
            [("abc-123", "x")]
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
