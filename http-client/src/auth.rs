//! Autorizzazione per tipologia di utenza: nessuna, basic auth, token incollato, token da una
//! richiesta di login, token OAuth / OpenID Connect. I token vivono solo in memoria; i segreti
//! (password, client secret) sono cifrati con il vault del core.

use crate::send::{
    self, Req, SendError, Vars, build_url, execute, fill, fill_with, json_inner, slice16,
};
use base64::Engine;
use kelbo_ext::{Ctx, Error, Map, Result, Value, js, json};
use regex::Regex;
use sha2::Digest;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const MAX_AFTER_STEPS: usize = 5;
const EXPIRY_SKEW_MS: f64 = 30.0 * 1000.0; // un token che scade entro 30 s si considera scaduto
const LOGIN_WAIT_MS: u64 = 5 * 60 * 1000; // tempo massimo per il login nel browser
pub const AUTH_TYPES: [&str; 5] = ["none", "basic", "manual", "login", "oauth"];
pub const OAUTH_FLOWS: [&str; 3] = ["pkce", "code", "implicit"];

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("numeri casuali");
    b
}

/// `Buffer.from(s, 'base64url')`: caratteri non validi saltati, fine al primo "="
fn base64_lenient(s: &str) -> Vec<u8> {
    let mut out = vec![];
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Scadenza (ms) di un JWT dal claim exp, None se il token non è un JWT o non ha exp
pub fn jwt_expiry(token: &str) -> Option<f64> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let text = String::from_utf8_lossy(&base64_lenient(parts[1])).into_owned();
    let payload: Value = serde_json::from_str(&text).ok()?;
    payload
        .get("exp")
        .and_then(Value::as_f64)
        .map(|e| e * 1000.0)
}

/// `v[k]` di JavaScript per i valori JSON (oggetti, array e stringhe)
fn member(v: &Value, k: &str) -> Option<Value> {
    let index = || -> Option<usize> {
        if k == "0" || (!k.starts_with('0') && k.bytes().all(|b| b.is_ascii_digit())) {
            k.parse().ok()
        } else {
            None
        }
    };
    match v {
        Value::Object(m) => m.get(k).cloned(),
        Value::Array(a) => {
            if k == "length" {
                return Some(json!(a.len()));
            }
            a.get(index()?).cloned()
        }
        Value::String(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            if k == "length" {
                return Some(json!(units.len()));
            }
            units
                .get(index()?)
                .map(|u| json!(String::from_utf16_lossy(&[*u])))
        }
        _ => None,
    }
}

/// Valore in un oggetto JSON dal percorso "data.token" o "items.0.token"
pub fn at_path(obj: &Value, p: &str) -> Option<Value> {
    let mut cur = Some(obj.clone());
    for k in p.split('.').filter(|k| !k.is_empty()) {
        cur = match cur {
            None | Some(Value::Null) => None,
            Some(v) => member(&v, k),
        };
    }
    cur
}

fn earliest(values: &[Option<f64>]) -> Option<f64> {
    values
        .iter()
        .flatten()
        .copied()
        .filter(|v| v.is_finite())
        .reduce(f64::min)
}

fn iso(ms: f64) -> String {
    kelbo_ext::iso_from_ms(ms.trunc() as i64)
}

fn header_of(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(h, _)| h.to_lowercase() == name)
        .map(|(_, v)| v.clone())
}

// ---- browser ----

/// Kelbo dentro WSL: il browser è quello di Windows, raggiunto dai percorsi /mnt/c/…
fn is_wsl() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    if std::env::var_os("WSL_DISTRO_NAME").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    std::fs::read_to_string("/proc/version").is_ok_and(|t| t.to_lowercase().contains("microsoft"))
}
const WSL_FIREFOX: [&str; 2] = [
    "/mnt/c/Program Files/Mozilla Firefox/firefox.exe",
    "/mnt/c/Program Files (x86)/Mozilla Firefox/firefox.exe",
];
const WSL_RUNDLL: &str = "/mnt/c/Windows/System32/rundll32.exe";

fn wsl_firefox() -> Option<&'static str> {
    WSL_FIREFOX.iter().copied().find(|f| Path::new(f).exists())
}

/// Browser che verrà usato (per il dialog): percorso impostato, oppure quello trovato da solo
pub fn browser_info(browser_path: Option<String>) -> Value {
    let wsl = is_wsl();
    json!({ "path": browser_path, "wsl": wsl, "firefox": if wsl { wsl_firefox() } else { None } })
}

fn io_code(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => "ENOENT".into(),
        PermissionDenied => "EACCES".into(),
        _ => match e.raw_os_error() {
            Some(8) => "ENOEXEC".into(),
            _ => e.to_string(),
        },
    }
}

/// Esito dell'apertura del browser: Ok(true) aperto, Ok(false) disattivato, Err(testo)
fn open_browser(
    url: &str,
    container: Option<&str>,
    browser_path: Option<String>,
) -> std::result::Result<bool, String> {
    let flag = std::env::var("KELBO_NO_BROWSER").or_else(|_| std::env::var("DEVDOCK_NO_BROWSER"));
    if flag.as_deref() == Ok("1") {
        return Ok(false);
    }
    let target = match container {
        Some(c) => format!(
            "ext+container:name={}&url={}",
            send::encode_uri_component(c),
            send::encode_uri_component(url)
        ),
        None => url.to_string(),
    };
    let (cmd, args): (String, Vec<String>) = if let Some(p) = browser_path {
        (p, vec![target])
    } else if is_wsl() {
        let firefox = wsl_firefox();
        if container.is_some() && firefox.is_none() {
            return Err("Firefox (C:\\Program Files\\Mozilla Firefox)".into());
        }
        match (container, firefox) {
            (Some(_), Some(f)) => (f.into(), vec![target]),
            _ => (
                WSL_RUNDLL.into(),
                vec!["url.dll,FileProtocolHandler".into(), target],
            ),
        }
    } else if cfg!(target_os = "macos") {
        match container {
            Some(_) => ("open".into(), vec!["-a".into(), "Firefox".into(), target]),
            None => ("open".into(), vec![target]),
        }
    } else if cfg!(windows) {
        match container {
            Some(_) => {
                let exe = ["ProgramFiles", "ProgramFiles(x86)"]
                    .iter()
                    .filter_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))
                    .map(|d| Path::new(&d).join("Mozilla Firefox").join("firefox.exe"))
                    .find(|f| f.exists())
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "firefox.exe".into());
                (exe, vec![target])
            }
            // niente cmd.exe: & nell'URL
            None => (
                "rundll32".into(),
                vec!["url.dll,FileProtocolHandler".into(), target],
            ),
        }
    } else {
        match container {
            Some(_) => ("firefox".into(), vec![target]),
            None => ("xdg-open".into(), vec![target]),
        }
    };
    let mut c = std::process::Command::new(&cmd);
    c.args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000 | 0x0000_0008);
    match c.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(true)
        }
        Err(e) => Err(format!("{cmd}: {}", io_code(&e))),
    }
}

// ---- pagina del login nel browser ----

fn html_esc(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars() {
        match c {
            '&' | '<' | '>' | '"' | '\'' => out.push_str(&format!("&#{};", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

static LANG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z]{2,3}$").unwrap());

struct Page<'a> {
    kind: &'a str,
    lang: String,
    title: String,
    text: String,
    detail: String,
    hint: String,
    script: &'a str,
}

/// Pagina HTML autonoma mostrata nel browser alla fine del login (nessuna risorsa esterna):
/// scheda centrata con il nome di Kelbo, icona, titolo, messaggio ed eventuale dettaglio
fn oauth_page(p: &Page) -> String {
    let icon = match p.kind {
        "done" => r#"<div class="icon ok"><i data-icon="check"></i></div>"#,
        "failed" => r#"<div class="icon err">!</div>"#,
        _ => r#"<div class="icon spin"></div>"#,
    };
    let lang = if LANG_RE.is_match(&p.lang) {
        p.lang.as_str()
    } else {
        "it"
    };
    let role = if p.kind == "failed" {
        "alert"
    } else {
        "status"
    };
    let detail = if p.detail.is_empty() {
        String::new()
    } else {
        format!("<pre>{}</pre>", html_esc(&p.detail))
    };
    let hint = if p.hint.is_empty() {
        String::new()
    } else {
        format!(r#"<p class="hint">{}</p>"#, html_esc(&p.hint))
    };
    format!(
        r#"<!doctype html><html lang="{lang}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>{title} · Kelbo</title>
<style>
:root{{--bg:#f4f6f8;--card:#fff;--text:#1f2328;--muted:#59636e;--border:#d1d9e0;--ok:#1a7f37;--err:#cf222e;--accent:#0969da;--code:#f6f8fa}}
@media (prefers-color-scheme:dark){{:root{{--bg:#0d1117;--card:#161b22;--text:#e6edf3;--muted:#8d96a0;--border:#30363d;--ok:#3fb950;--err:#f85149;--accent:#58a6ff;--code:#0d1117}}}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;background:var(--bg);color:var(--text);font:15px/1.5 system-ui,-apple-system,"Segoe UI",sans-serif}}
.card{{width:100%;max-width:440px;background:var(--card);border:1px solid var(--border);border-radius:14px;padding:32px 28px 24px;text-align:center;box-shadow:0 8px 30px rgba(0,0,0,.08)}}
.brand{{font:600 13px/1 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.02em;color:var(--muted);margin-bottom:22px}}
.brand b{{color:var(--accent)}}
.icon{{width:56px;height:56px;margin:0 auto 16px;border-radius:50%;display:flex;align-items:center;justify-content:center;font-size:28px;font-weight:700;color:#fff}}
.icon.ok{{background:var(--ok)}}.icon.err{{background:var(--err)}}
.icon.spin{{border:4px solid var(--border);border-top-color:var(--accent);animation:spin .8s linear infinite}}
@keyframes spin{{to{{transform:rotate(360deg)}}}}
h1{{font-size:20px;margin:0 0 8px}}
p{{margin:0;color:var(--muted)}}
pre{{margin:16px 0 0;padding:10px 12px;background:var(--code);border:1px solid var(--border);border-radius:8px;text-align:left;white-space:pre-wrap;word-break:break-word;font:12.5px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--err)}}
.hint{{margin-top:20px;font-size:12.5px}}
</style></head><body><main class="card" role="{role}">
<div class="brand">Kel<b>bo</b></div>{icon}<h1>{title}</h1><p id="m">{text}</p>
{detail}{hint}
</main>{script}</body></html>"#,
        lang = html_esc(lang),
        title = html_esc(&p.title),
        text = html_esc(&p.text),
        script = p.script,
    )
}

static TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$").unwrap());
static PARAM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_]+)\}").unwrap());

// ---- token ----

#[derive(Clone, Debug)]
pub struct Entry {
    pub token: String,
    pub expires_at: Option<f64>,
    pub refresh_token: Option<String>,
    pub source: &'static str,
    pub obtained_at: i64,
    pub vars: Vec<(String, String)>,
}

impl Entry {
    fn valid(&self) -> bool {
        self.expires_at
            .is_none_or(|e| (kelbo_ext::now_ms() as f64) < e - EXPIRY_SKEW_MS)
    }
}

/// Login OAuth in corso
#[derive(Default)]
struct PendingState {
    auth_url: Option<String>,
    browser_error: Option<String>,
    started: bool,
    result: Option<std::result::Result<Entry, Error>>,
    listeners: Vec<SocketAddr>,
}

#[derive(Default)]
struct Pending {
    st: Mutex<PendingState>,
    cv: Condvar,
}

pub struct Auth {
    ctx: Arc<dyn Ctx>,
    tokens: Mutex<HashMap<String, Entry>>,
    logins: Mutex<HashMap<String, Arc<Pending>>>,
    discovery: Mutex<HashMap<String, Value>>,
    catalogs: Mutex<HashMap<String, Option<Value>>>,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn key_of(section: &Value, user: &Value) -> String {
    format!(
        "{}\0{}\0{}",
        js::string(section.get("id")),
        js::string(user.get("id")),
        js::string_or_empty(section.get("activeEnvironment"))
    )
}

/// Environment attivo della sezione (dev, staging, prod…)
pub fn env_of(s: &Value) -> Option<&Value> {
    let active = s.get("activeEnvironment").filter(|a| js::truthy(Some(a)))?;
    s.get("environments")?
        .as_array()?
        .iter()
        .find(|e| e.get("id") == Some(active))
}

/// Variabili della sezione: {{baseUrl}} e quelle definite dall'utente; quelle dell'environment
/// attivo (e il suo URL di base, se c'è) prevalgono sulle comuni
pub fn vars_of(s: &Value) -> Vars {
    let env = env_of(s);
    let base = env
        .and_then(|e| e.get("baseUrl"))
        .filter(|b| js::truthy(Some(b)))
        .or_else(|| s.get("baseUrl"))
        .filter(|b| js::truthy(Some(b)));
    let base = js::string_or_empty(base);
    let mut vars = Vars::new();
    vars.insert("baseUrl".into(), base.trim_end_matches('/').to_string());
    let mut add = |list: Option<&Value>| {
        for v in list.and_then(Value::as_array).into_iter().flatten() {
            vars.insert(
                js::string_or_undefined(v.get("name")),
                js::string_or_undefined(v.get("value")),
            );
        }
    };
    add(s.get("variables"));
    add(env.and_then(|e| e.get("variables")));
    vars
}

fn token_header(user: &Value, token: &str) -> (String, String) {
    let name = js::string_or_empty(user.get("header"));
    let name = if name.is_empty() {
        "Authorization".to_string()
    } else {
        name
    };
    let format = js::string_or_empty(user.get("format"));
    let format = if format.is_empty() {
        "Bearer {token}".to_string()
    } else {
        format
    };
    (
        name,
        format.split("{token}").collect::<Vec<_>>().join(token),
    )
}

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

fn from_send(e: SendError) -> Error {
    e.to_error()
}

impl Auth {
    pub fn new(ctx: Arc<dyn Ctx>) -> Arc<Auth> {
        Arc::new(Auth {
            ctx,
            tokens: Mutex::default(),
            logins: Mutex::default(),
            discovery: Mutex::default(),
            catalogs: Mutex::default(),
        })
    }

    /// `err.message`: il testo dal catalogo, o quello che arriva da fuori
    pub fn message(&self, e: &Error) -> String {
        e.foreign_message().unwrap_or_else(|| self.ctx.message(e))
    }

    fn browser_path(&self) -> Option<String> {
        let v = self.ctx.config_get("httpBrowser");
        Some(js::string_or_empty(v.get("path"))).filter(|p| !p.is_empty())
    }

    fn secret(&self, b: Option<&Value>) -> Result<String> {
        match b {
            Some(v) if js::truthy(Some(v)) => self.ctx.vault_decrypt(v),
            _ => Ok(String::new()),
        }
    }

    /// Testi della pagina del login nella lingua del browser
    fn page_text(&self, accept_language: &str, key: &str, params: &Map<String, Value>) -> String {
        let tags: Vec<String> = accept_language
            .split(',')
            .map(|x| x.split(';').next().unwrap_or("").trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
        let mut all = tags.clone();
        all.extend(
            tags.iter()
                .map(|t| t.split('-').next().unwrap_or("").to_string()),
        );
        all.push("it".into());
        for tag in all {
            if !TAG_RE.is_match(&tag) {
                continue;
            }
            let mut cats = self.catalogs.lock().expect("cataloghi");
            let cat = cats.entry(tag.clone()).or_insert_with(|| {
                std::fs::read_to_string(self.ctx.dir().join("i18n").join(format!("{tag}.json")))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
            });
            if let Some(text) = cat
                .as_ref()
                .and_then(|c| c.get(key))
                .and_then(Value::as_str)
            {
                return PARAM_RE
                    .replace_all(text, |c: &regex::Captures| match params.get(&c[1]) {
                        Some(v) => js::string_or_undefined(Some(v)),
                        None => c[0].to_string(),
                    })
                    .into_owned();
            }
        }
        key.to_string()
    }

    // Token ottenuto: azioni dopo il token (richieste che usano il nuovo token e ne estraggono
    // valori), poi salvato in memoria. Se un'azione fallisce il token non viene tenuto.
    pub fn store(
        &self,
        section: &Value,
        user: &Value,
        token: String,
        expires_at: Option<f64>,
        refresh_token: Option<String>,
        source: &'static str,
    ) -> Result<Entry> {
        let mut entry = Entry {
            expires_at: earliest(&[expires_at, jwt_expiry(&token)]),
            token,
            refresh_token,
            source,
            obtained_at: kelbo_ext::now_ms(),
            vars: vec![],
        };
        let k = key_of(section, user);
        self.tokens.lock().expect("token").remove(&k);
        self.after_token(section, user, &mut entry)?;
        self.tokens.lock().expect("token").insert(k, entry.clone());
        Ok(entry)
    }

    fn after_token(&self, section: &Value, user: &Value, entry: &mut Entry) -> Result<()> {
        let steps = user
            .get("afterToken")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (i, step) in steps.iter().enumerate() {
            let mut vars = vars_of(section);
            for (k, v) in &entry.vars {
                vars.insert(k.clone(), v.clone());
            }
            vars.insert("token".into(), entry.token.clone());
            let attempt = || -> std::result::Result<send::Res, Error> {
                let mut headers = vec![token_header(user, &entry.token)];
                for h in step
                    .get("headers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if js::truthy(h.get("name")) {
                        let name = fill(&js::string(h.get("name")), &vars).map_err(from_send)?;
                        let value = fill(&js::string(h.get("value")), &vars).map_err(from_send)?;
                        send::set_header(&mut headers, &name, value);
                    }
                }
                let bt = s(step, "bodyType");
                let mut body = None;
                if bt == "json" || bt == "text" {
                    let enc: &dyn Fn(&str) -> String = if bt == "json" {
                        &json_inner
                    } else {
                        &|v: &str| v.to_string()
                    };
                    body = Some(
                        fill_with(&js::string(step.get("body")), &vars, enc)
                            .map_err(from_send)?
                            .into_bytes(),
                    );
                    if !send::has_header(&headers, "content-type") {
                        let t = if bt == "json" {
                            "application/json"
                        } else {
                            "text/plain"
                        };
                        headers.push(("Content-Type".into(), t.into()));
                    }
                }
                let url = build_url(&js::string(step.get("url")), &[], &vars).map_err(from_send)?;
                execute(
                    Req {
                        method: js::string(step.get("method")),
                        url,
                        headers,
                        body,
                    },
                    send::Opts::default(),
                )
                .map_err(from_send)
            };
            let res = attempt().map_err(|e| {
                err(
                    e.status,
                    "after_token_failed",
                    json!({ "step": i + 1, "error": self.message(&e) }),
                )
            })?;
            if !(200..300).contains(&res.status) {
                return Err(err(
                    502,
                    "after_token_status",
                    json!({ "step": i + 1, "status": res.status, "body": slice16(res.body.as_deref().unwrap_or(""), 0, Some(300)) }),
                ));
            }
            let mut parsed: Option<Value> = None;
            for x in step
                .get("extract")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let from = js::string(x.get("from"));
                let value = if let Some(name) = from.strip_prefix("header:") {
                    header_of(&res.headers, &js::trim(name).to_lowercase()).map(Value::String)
                } else {
                    let json = parsed.get_or_insert_with(|| {
                        res.body
                            .as_deref()
                            .and_then(|b| serde_json::from_str(b).ok())
                            .unwrap_or(Value::Null)
                    });
                    if json.is_null() {
                        None
                    } else {
                        at_path(json, from.strip_prefix("json:").unwrap_or(&from))
                    }
                };
                let name = js::string(x.get("name"));
                let value = match value {
                    Some(v) if !v.is_null() && !v.is_object() && !v.is_array() => {
                        js::string(Some(&v))
                    }
                    _ => {
                        return Err(err(
                            502,
                            "after_token_extract",
                            json!({ "step": i + 1, "name": x.get("name"), "from": x.get("from") }),
                        ));
                    }
                };
                if name == "token" {
                    // secondo token (es. scambio): prende il posto del primo
                    entry.expires_at = earliest(&[jwt_expiry(&value)]);
                    entry.token = value;
                } else {
                    match entry.vars.iter_mut().find(|(k, _)| *k == name) {
                        Some(v) => v.1 = value,
                        None => entry.vars.push((name, value)),
                    }
                }
            }
        }
        Ok(())
    }

    fn cancel(&self, k: &str) {
        let p = self.logins.lock().expect("login").get(k).cloned();
        if let Some(p) = p {
            self.finish(k, &p, Err(err(409, "oauth_cancelled", json!({}))));
        }
    }

    pub fn forget(&self, section: &Value, user: &Value) {
        let k = key_of(section, user);
        self.tokens.lock().expect("token").remove(&k);
        self.cancel(&k);
    }

    /// Tutti i token di una sezione (utenze cambiate o eliminate, sezione eliminata)
    pub fn forget_section(&self, section_id: &str, user_id: Option<&str>) {
        let matches = |k: &str| {
            let mut it = k.split('\0');
            it.next() == Some(section_id) && user_id.is_none_or(|u| it.next() == Some(u))
        };
        self.tokens
            .lock()
            .expect("token")
            .retain(|k, _| !matches(k));
        let keys: Vec<String> = self
            .logins
            .lock()
            .expect("login")
            .keys()
            .filter(|k| matches(k))
            .cloned()
            .collect();
        for k in keys {
            self.cancel(&k);
        }
    }

    /// Vault bloccato: i token in memoria non restano disponibili senza la master password
    pub fn forget_all(&self) {
        self.tokens.lock().expect("token").clear();
        self.shutdown();
    }

    pub fn shutdown(&self) {
        let keys: Vec<String> = self.logins.lock().expect("login").keys().cloned().collect();
        for k in keys {
            self.cancel(&k);
        }
    }

    pub fn state(&self, section: &Value, user: &Value) -> Value {
        let k = key_of(section, user);
        let entry = self.tokens.lock().expect("token").get(&k).cloned();
        let pending = self.logins.lock().expect("login").get(&k).cloned();
        let (auth_url, browser_error) = match &pending {
            Some(p) => {
                let st = p.st.lock().expect("login");
                (st.auth_url.clone(), st.browser_error.clone())
            }
            None => (None, None),
        };
        json!({
            "id": user.get("id"),
            "vars": entry.as_ref().map(|e| e.vars.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>()).unwrap_or_default(),
            "hasToken": entry.is_some(),
            "expired": entry.as_ref().is_some_and(|e| !e.valid()),
            "expiresAt": entry.as_ref().and_then(|e| e.expires_at).filter(|e| *e != 0.0).map(iso),
            "obtainedAt": entry.as_ref().map(|e| kelbo_ext::iso_from_ms(e.obtained_at)),
            "refreshable": entry.as_ref().is_some_and(|e| e.refresh_token.is_some()),
            "pendingLogin": auth_url,
            "browserError": browser_error,
        })
    }

    /// Token in memoria così com'è (senza rinnovarlo né chiedere un login)
    pub fn peek(&self, section: &Value, user: &Value) -> Option<Entry> {
        self.tokens
            .lock()
            .expect("token")
            .get(&key_of(section, user))
            .cloned()
    }

    /// Header di autorizzazione per l'invio (vuoti con "nessuna") e variabili ricavate dalle
    /// azioni dopo il token
    pub fn headers_for(self: &Arc<Self>, section: &Value, user: &Value) -> Result<(Pairs, Pairs)> {
        let a = user
            .get("auth")
            .cloned()
            .unwrap_or(json!({ "type": "none" }));
        match s(&a, "type") {
            "none" => Ok((vec![], vec![])),
            "basic" => {
                let raw = format!(
                    "{}:{}",
                    js::string_or_empty(a.get("username")),
                    self.secret(a.get("password"))?
                );
                let value = format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(raw)
                );
                let (name, _) = token_header(user, "");
                Ok((vec![(name, value)], vec![]))
            }
            _ => {
                let entry = self.token_for(section, user)?;
                Ok((vec![token_header(user, &entry.token)], entry.vars))
            }
        }
    }

    fn token_for(self: &Arc<Self>, section: &Value, user: &Value) -> Result<Entry> {
        let entry = self
            .tokens
            .lock()
            .expect("token")
            .get(&key_of(section, user))
            .cloned();
        if let Some(e) = entry.as_ref().filter(|e| e.valid()) {
            return Ok(e.clone());
        }
        let a = &user["auth"];
        match s(a, "type") {
            "manual" => Err(err(
                409,
                if entry.is_some() {
                    "token_expired"
                } else {
                    "token_missing"
                },
                json!({ "user": user.get("label") }),
            )),
            "login" => self.login_request(section, user),
            "oauth" => {
                if let Some(rt) = entry.and_then(|e| e.refresh_token)
                    && let Ok(e) = self.refresh(section, user, &rt)
                {
                    return Ok(e);
                }
                let p = self.start_oauth(section, user);
                Self::wait_result(&p)
            }
            _ => Err(err(400, "auth_type_invalid", json!({}))),
        }
    }

    // ---- token da una richiesta di login ----

    fn login_request(&self, section: &Value, user: &Value) -> Result<Entry> {
        let a = &user["auth"];
        let mut creds = vars_of(section);
        creds.insert("username".into(), js::string_or_empty(a.get("username")));
        creds.insert("password".into(), self.secret(a.get("password"))?);
        let ct = s(a, "contentType");
        let method = js::string(a.get("method"));
        let res = (|| -> std::result::Result<send::Res, SendError> {
            let url = build_url(&js::string(a.get("url")), &[], &creds)?;
            let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
            let body = if method == "GET" {
                None
            } else {
                let text = match ct {
                    "json" => fill_with(&js::string(a.get("body")), &creds, &json_inner)?,
                    "form" => fill_with(
                        &js::string(a.get("body")),
                        &creds,
                        &send::encode_uri_component,
                    )?,
                    _ => fill(&js::string(a.get("body")), &creds)?,
                };
                Some(text.into_bytes())
            };
            if body.is_some() {
                let t = match ct {
                    "json" => "application/json",
                    "form" => "application/x-www-form-urlencoded",
                    _ => "text/plain",
                };
                headers.push(("Content-Type".into(), t.into()));
            }
            execute(
                Req {
                    method: method.clone(),
                    url,
                    headers,
                    body,
                },
                send::Opts::default(),
            )
        })()
        .map_err(from_send)?;
        if !(200..300).contains(&res.status) {
            return Err(err(
                502,
                "login_failed",
                json!({ "status": res.status, "body": slice16(res.body.as_deref().unwrap_or(""), 0, Some(300)) }),
            ));
        }
        let token_path = Some(js::string_or_empty(a.get("tokenPath")))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "token".into());
        let mut expires_in = None;
        let token: Option<Value> = if let Some(name) = token_path.strip_prefix("header:") {
            static BEARER: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"(?i)^bearer\s+").unwrap());
            header_of(&res.headers, &js::trim(name).to_lowercase())
                .filter(|t| !t.is_empty())
                .map(|t| Value::String(BEARER.replace(&t, "").into_owned()))
        } else {
            let json: Value = match res.body.as_deref() {
                None => Value::Null,
                Some(b) => {
                    serde_json::from_str(b).map_err(|_| err(502, "login_not_json", json!({})))?
                }
            };
            if js::truthy(a.get("expiresPath")) {
                // Number(undefined) = NaN
                expires_in = js::number(at_path(&json, &js::string(a.get("expiresPath"))).as_ref());
            }
            if json.is_null() {
                None
            } else {
                at_path(&json, &token_path)
            }
        };
        let token = match token {
            Some(Value::String(t)) if !t.is_empty() => t,
            _ => return Err(err(502, "login_no_token", json!({ "path": token_path }))),
        };
        let expires_at = expires_in
            .filter(|e| e.is_finite() && *e > 0.0)
            .map(|e| kelbo_ext::now_ms() as f64 + e * 1000.0);
        self.store(section, user, token, expires_at, None, "login")
    }

    // ---- OAuth / OpenID Connect ----

    fn endpoints(&self, a: &Value) -> Result<(String, Option<String>)> {
        let authz = js::string_or_empty(a.get("authorizationEndpoint"));
        let token = js::string_or_empty(a.get("tokenEndpoint"));
        if !authz.is_empty() && (!token.is_empty() || s(a, "flow") == "implicit") {
            return Ok((authz, Some(token).filter(|t| !t.is_empty())));
        }
        let issuer = js::string_or_empty(a.get("issuer"));
        if issuer.is_empty() {
            return Err(err(400, "oauth_endpoints_missing", json!({})));
        }
        let doc = self.discover(&issuer)?;
        let pick = |own: String, k: &str| {
            if own.is_empty() {
                js::string_or_empty(doc.get(k))
            } else {
                own
            }
        };
        Ok((
            pick(authz, "authorization_endpoint"),
            Some(pick(token, "token_endpoint")).filter(|t| !t.is_empty()),
        ))
    }

    /// Documento /.well-known/openid-configuration dell'issuer
    pub fn discover(&self, issuer: &str) -> Result<Value> {
        if let Some(d) = self.discovery.lock().expect("discovery").get(issuer) {
            return Ok(d.clone());
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let res = (|| {
            let url = build_url(&url, &[], &Vars::new())?;
            execute(
                Req {
                    method: "GET".into(),
                    url,
                    headers: vec![("Accept".into(), "application/json".into())],
                    body: None,
                },
                send::Opts {
                    timeout_ms: 10000,
                    ..Default::default()
                },
            )
        })()
        .map_err(from_send)?;
        let doc = (res.status == 200)
            .then(|| {
                res.body
                    .as_deref()
                    .and_then(|b| serde_json::from_str::<Value>(b).ok())
            })
            .flatten()
            .filter(|d| js::truthy(d.get("authorization_endpoint")));
        let Some(doc) = doc else {
            return Err(err(
                502,
                "oidc_discovery_failed",
                json!({ "issuer": issuer, "status": res.status }),
            ));
        };
        self.discovery
            .lock()
            .expect("discovery")
            .insert(issuer.to_string(), doc.clone());
        Ok(doc)
    }

    fn token_request(&self, a: &Value, endpoint: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut form: Vec<(String, String)> = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        form.push((
            "client_id".into(),
            js::string_or_undefined(a.get("clientId")),
        ));
        // client "confidential" (es. Keycloak con Client authentication): il secret serve anche con PKCE
        if s(a, "flow") != "implicit" && js::truthy(a.get("clientSecret")) {
            let secret = self.secret(a.get("clientSecret"))?;
            search_set(&mut form, "client_secret", secret);
        }
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&form)
            .finish();
        let res = (|| {
            let url = build_url(endpoint, &[], &Vars::new())?;
            execute(
                Req {
                    method: "POST".into(),
                    url,
                    headers: vec![
                        (
                            "Content-Type".into(),
                            "application/x-www-form-urlencoded".into(),
                        ),
                        ("Accept".into(), "application/json".into()),
                    ],
                    body: Some(body.into_bytes()),
                },
                send::Opts {
                    timeout_ms: 15000,
                    ..Default::default()
                },
            )
        })()
        .map_err(from_send)?;
        let json: Option<Value> = res
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str(b).ok());
        let ok = json
            .as_ref()
            .is_some_and(|j| js::truthy(j.get("access_token")));
        if res.status != 200 || !ok {
            let j = json.clone().unwrap_or(Value::Null);
            let error = [j.get("error_description"), j.get("error")]
                .into_iter()
                .flatten()
                .find(|v| js::truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| json!(slice16(res.body.as_deref().unwrap_or(""), 0, Some(200))));
            return Err(err(
                502,
                "oauth_token_failed",
                json!({ "status": res.status, "error": error }),
            ));
        }
        Ok(json.unwrap_or(Value::Null))
    }

    fn token_entry(&self, section: &Value, user: &Value, json: &Value) -> Result<Entry> {
        let expires = js::number(json.get("expires_in")).filter(|n| *n > 0.0);
        self.store(
            section,
            user,
            js::string_or_undefined(json.get("access_token")),
            expires.map(|n| kelbo_ext::now_ms() as f64 + n * 1000.0),
            Some(json.get("refresh_token"))
                .filter(|r| js::truthy(*r))
                .map(js::string),
            "oauth",
        )
    }

    fn refresh(&self, section: &Value, user: &Value, refresh_token: &str) -> Result<Entry> {
        let a = &user["auth"];
        let (_, token) = self.endpoints(a)?;
        let Some(token) = token else {
            return Err(err(400, "oauth_endpoints_missing", json!({})));
        };
        let mut json = self.token_request(
            a,
            &token,
            &[
                ("grant_type", "refresh_token".into()),
                ("refresh_token", refresh_token.into()),
            ],
        )?;
        if !js::truthy(json.get("refresh_token"))
            && let Some(m) = json.as_object_mut()
        {
            m.insert("refresh_token".into(), json!(refresh_token));
        }
        self.token_entry(section, user, &json)
    }

    fn finish(&self, k: &str, p: &Arc<Pending>, result: std::result::Result<Entry, Error>) {
        {
            let mut logins = self.logins.lock().expect("login");
            if !logins.get(k).is_some_and(|x| Arc::ptr_eq(x, p)) {
                return;
            }
            logins.remove(k);
        }
        let listeners = {
            let mut st = p.st.lock().expect("login");
            st.result = Some(result);
            std::mem::take(&mut st.listeners)
        };
        p.cv.notify_all();
        // l'accept in attesa si sveglia e vede il login finito
        for a in listeners {
            let _ = TcpStream::connect_timeout(&a, Duration::from_millis(500));
        }
    }

    fn current(&self, k: &str, p: &Arc<Pending>) -> bool {
        self.logins
            .lock()
            .expect("login")
            .get(k)
            .is_some_and(|x| Arc::ptr_eq(x, p))
    }

    fn wait_result(p: &Arc<Pending>) -> Result<Entry> {
        let mut st = p.st.lock().expect("login");
        while st.result.is_none() {
            st = p.cv.wait(st).expect("login");
        }
        st.result.clone().expect("esito")
    }

    // Login nel browser: Kelbo ascolta sulla porta del redirect URI solo per la durata del
    // login, riceve il codice (o il token nel frammento, flusso implicit) e lo scambia
    fn start_oauth(self: &Arc<Self>, section: &Value, user: &Value) -> Arc<Pending> {
        let k = key_of(section, user);
        let p = {
            let mut logins = self.logins.lock().expect("login");
            if let Some(p) = logins.get(&k) {
                return p.clone();
            }
            let p = Arc::new(Pending::default());
            logins.insert(k.clone(), p.clone());
            p
        };
        let me = self.clone();
        let (section, user, pending) = (section.clone(), user.clone(), p.clone());
        std::thread::spawn(move || {
            if let Err(e) = me.oauth_setup(&k, &pending, &section, &user) {
                me.finish(&k, &pending, Err(e));
            }
        });
        p
    }

    fn oauth_setup(
        self: &Arc<Self>,
        k: &str,
        p: &Arc<Pending>,
        section: &Value,
        user: &Value,
    ) -> Result<()> {
        let a = &user["auth"];
        let redirect_uri = js::string(a.get("redirectUri"));
        let redirect = url::Url::parse(&redirect_uri).map_err(Error::internal)?;
        let state_param = b64url(&random(16));
        let verifier = b64url(&random(32));
        let flow = s(a, "flow").to_string();
        let (authorization, _) = self.endpoints(a)?;
        let mut auth_url = url::Url::parse(&authorization)
            .map_err(|_| Error::internal(format!("Invalid URL: {authorization}")))?;
        let mut q: Vec<(String, String)> = auth_url.query_pairs().into_owned().collect();
        search_set(
            &mut q,
            "response_type",
            if flow == "implicit" { "token" } else { "code" }.into(),
        );
        search_set(
            &mut q,
            "client_id",
            js::string_or_undefined(a.get("clientId")),
        );
        search_set(&mut q, "redirect_uri", redirect_uri.clone());
        if js::truthy(a.get("scope")) {
            search_set(&mut q, "scope", js::string(a.get("scope")));
        }
        search_set(&mut q, "state", state_param.clone());
        if flow == "pkce" {
            search_set(
                &mut q,
                "code_challenge",
                b64url(&sha2::Sha256::digest(verifier.as_bytes())),
            );
            search_set(&mut q, "code_challenge_method", "S256".into());
        }
        if flow == "implicit" {
            search_set(&mut q, "nonce", b64url(&random(12)));
        }
        auth_url.set_query(None);
        auth_url.query_pairs_mut().extend_pairs(&q);
        // in ascolto su 127.0.0.1 (e ::1 quando c'è): "localhost" del redirect può essere l'uno o l'altro
        let port = redirect.port_or_known_default().unwrap_or(80);
        let v4 = TcpListener::bind(("127.0.0.1", port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                err(409, "oauth_port_busy", json!({ "port": port }))
            } else {
                Error::internal(e)
            }
        })?;
        let mut listeners = vec![v4];
        if redirect.host_str() != Some("127.0.0.1")
            && let Ok(v6) = TcpListener::bind(("::1", port))
        {
            listeners.push(v6);
        }
        let flow_ctx = Arc::new(Flow {
            key: k.to_string(),
            pending: p.clone(),
            section: section.clone(),
            user: user.clone(),
            path: redirect.path().to_string(),
            state: state_param,
            verifier,
        });
        {
            let mut st = p.st.lock().expect("login");
            if !self.current(k, p) {
                return Ok(()); // annullato nel frattempo
            }
            st.listeners = listeners
                .iter()
                .filter_map(|l| l.local_addr().ok())
                .collect();
            st.auth_url = Some(auth_url.to_string());
        }
        for l in listeners {
            let (me, f) = (self.clone(), flow_ctx.clone());
            std::thread::spawn(move || me.accept_loop(l, f));
        }
        // scadenza del login
        let (me, pend, key) = (self.clone(), p.clone(), k.to_string());
        std::thread::spawn(move || {
            let st = pend.st.lock().expect("login");
            let (st, _) = pend
                .cv
                .wait_timeout_while(st, Duration::from_millis(LOGIN_WAIT_MS), |s| {
                    s.result.is_none()
                })
                .expect("login");
            let done = st.result.is_some();
            drop(st);
            if !done {
                me.finish(&key, &pend, Err(err(408, "oauth_timeout", json!({}))));
            }
        });
        let container = Some(js::string_or_empty(a.get("container"))).filter(|c| !c.is_empty());
        let opened = open_browser(auth_url.as_ref(), container.as_deref(), self.browser_path());
        let mut st = p.st.lock().expect("login");
        if let Err(e) = opened {
            st.browser_error = Some(e); // l'interfaccia mostra il link da aprire a mano
        }
        st.started = true;
        drop(st);
        p.cv.notify_all();
        Ok(())
    }

    fn accept_loop(self: Arc<Self>, l: TcpListener, f: Arc<Flow>) {
        for conn in l.incoming() {
            if f.pending.st.lock().expect("login").result.is_some() {
                return;
            }
            let Ok(conn) = conn else { continue };
            let (me, f) = (self.clone(), f.clone());
            std::thread::spawn(move || me.on_request(conn, &f));
        }
    }

    fn respond(conn: &mut TcpStream, status: u16, html: Option<String>) {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            _ => "Internal Server Error",
        };
        let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
        let body = html.unwrap_or_default();
        if !body.is_empty() {
            head.push_str("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n");
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let _ = conn.write_all(head.as_bytes());
        let _ = conn.write_all(body.as_bytes());
        let _ = conn.flush();
    }

    fn on_request(&self, mut conn: TcpStream, f: &Flow) {
        let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
        let started = Instant::now();
        let mut buf = vec![];
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            if buf.len() > 65536 || started.elapsed() > Duration::from_secs(30) {
                return;
            }
            match conn.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        };
        let mut hdrs = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut hdrs);
        if !matches!(
            req.parse(&buf[..head_end]),
            Ok(httparse::Status::Complete(_))
        ) {
            return Self::respond(&mut conn, 400, None);
        }
        let method = req.method.unwrap_or("GET").to_string();
        let target = req.path.unwrap_or("/").to_string();
        let hv = |n: &str| {
            req.headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(n))
                .map(|h| String::from_utf8_lossy(h.value).into_owned())
        };
        let host = hv("host")
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "localhost".into());
        let lang = hv("accept-language").unwrap_or_default();
        let length: usize = hv("content-length")
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or(0);
        let chunked = hv("transfer-encoding").is_some_and(|t| t.to_lowercase().contains("chunked"));
        let Ok(u) = url::Url::parse(&format!("http://{host}")).and_then(|b| b.join(&target)) else {
            return Self::respond(&mut conn, 400, None);
        };
        if u.path() != f.path {
            return Self::respond(&mut conn, 404, None);
        }
        let mut params: Vec<(String, String)> = u.query_pairs().into_owned().collect();
        if method == "POST" {
            // flusso implicit: la pagina rimanda il frammento
            let mut raw = buf[head_end..].to_vec();
            let body = if chunked {
                read_chunked_body(&mut conn, raw)
            } else {
                while raw.len() < length.min(16385) {
                    match conn.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                raw.truncate(length);
                raw
            };
            params = url::form_urlencoded::parse(&body).into_owned().collect();
        }
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let page =
            |conn: &mut TcpStream, kind: &str, p: Map<String, Value>, status: u16, script: &str| {
                let tx = |key: &str| self.page_text(&lang, &format!("oauthPage.{key}"), &p);
                let html = oauth_page(&Page {
                    kind,
                    lang: tx("lang"),
                    title: tx(&format!("{kind}Title")),
                    text: tx(kind),
                    detail: js::string_or_empty(p.get("error")),
                    hint: if kind == "wait" {
                        String::new()
                    } else {
                        tx("closeHint")
                    },
                    script,
                });
                Self::respond(conn, status, Some(html));
            };
        let one = |k: &str, v: String| {
            let mut m = Map::new();
            m.insert(k.into(), Value::String(v));
            m
        };
        let a = &f.user["auth"];
        let flow = s(a, "flow");
        if let Some(e) = get("error").filter(|e| !e.is_empty()) {
            let e = err(
                401,
                "oauth_denied",
                json!({ "error": e, "description": get("error_description").unwrap_or_default() }),
            );
            page(&mut conn, "failed", one("error", self.message(&e)), 400, "");
            return self.finish(&f.key, &f.pending, Err(e));
        }
        if flow == "implicit" && method == "GET" && get("access_token").is_none_or(|t| t.is_empty())
        {
            // il token è nel frammento (#access_token=…), che il browser non invia: lo rimanda la pagina
            return page(
                &mut conn,
                "wait",
                Map::new(),
                200,
                r#"<script>fetch(location.pathname,{method:"POST",body:location.hash.slice(1)}).then(r=>r.text()).then(t=>{document.open();document.write(t);document.close()})</script>"#,
            );
        }
        if get("state").as_deref() != Some(f.state.as_str()) {
            let e = err(401, "oauth_state", json!({}));
            page(
                &mut conn,
                "failed",
                one("error", self.ctx.message(&e)),
                400,
                "",
            );
            return self.finish(&f.key, &f.pending, Err(e));
        }
        let result = (|| -> Result<Entry> {
            if flow == "implicit" {
                let json =
                    json!({ "access_token": get("access_token"), "expires_in": get("expires_in") });
                return self.token_entry(&f.section, &f.user, &json);
            }
            let (_, token) = self.endpoints(a)?;
            let mut p = vec![
                ("grant_type", "authorization_code".to_string()),
                ("code", get("code").unwrap_or_default()),
                ("redirect_uri", js::string(a.get("redirectUri"))),
            ];
            if flow == "pkce" {
                p.push(("code_verifier", f.verifier.clone()));
            }
            let json = self.token_request(a, &token.unwrap_or_else(|| "undefined".into()), &p)?;
            self.token_entry(&f.section, &f.user, &json)
        })();
        match result {
            Ok(entry) => {
                page(
                    &mut conn,
                    "done",
                    one("user", js::string_or_undefined(f.user.get("label"))),
                    200,
                    "",
                );
                self.finish(&f.key, &f.pending, Ok(entry));
            }
            Err(e) => {
                page(&mut conn, "failed", one("error", self.message(&e)), 500, "");
                self.finish(&f.key, &f.pending, Err(e));
            }
        }
    }

    /// Login avviato dalla UI (login e OAuth): per OAuth restituisce subito l'URL di autorizzazione
    pub fn login(self: &Arc<Self>, section: &Value, user: &Value) -> Result<Value> {
        match s(&user["auth"], "type") {
            "login" => {
                self.login_request(section, user)?;
                Ok(self.state(section, user))
            }
            "oauth" => {
                let k = key_of(section, user);
                let entry = self.tokens.lock().expect("token").remove(&k);
                if let Some(rt) = entry.and_then(|e| e.refresh_token)
                    && self.refresh(section, user, &rt).is_ok()
                {
                    return Ok(self.state(section, user));
                }
                let p = self.start_oauth(section, user);
                // l'URL è pronto appena il listener è in ascolto (o il login fallisce subito), e dopo
                // il tentativo di aprire il browser, per riportarne l'eventuale errore
                {
                    let st = p.st.lock().expect("login");
                    let _ =
                        p.cv.wait_timeout_while(st, Duration::from_secs(3), |s| {
                            !s.started && s.result.is_none()
                        })
                        .expect("login");
                }
                let ready = p.st.lock().expect("login").auth_url.is_some();
                if !ready {
                    Self::wait_result(&p)?; // l'errore di avvio
                }
                Ok(self.state(section, user))
            }
            _ => Err(err(400, "login_not_supported", json!({}))),
        }
    }
}

/// Corpo "chunked" di una richiesta, fino a 16 KB
fn read_chunked_body(conn: &mut TcpStream, mut raw: Vec<u8>) -> Vec<u8> {
    let mut body = vec![];
    let mut chunk = [0u8; 4096];
    let mut more = |raw: &mut Vec<u8>| match conn.read(&mut chunk) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            raw.extend_from_slice(&chunk[..n]);
            true
        }
    };
    loop {
        let Some(i) = raw.windows(2).position(|w| w == b"\r\n") else {
            if !more(&mut raw) {
                return body;
            }
            continue;
        };
        let line = String::from_utf8_lossy(&raw[..i]).to_string();
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return body;
        };
        if size == 0 || body.len() > 16384 {
            return body;
        }
        while raw.len() < i + 2 + size + 2 {
            if !more(&mut raw) {
                let end = raw.len().min(i + 2 + size);
                body.extend_from_slice(&raw[(i + 2).min(end)..end]);
                return body;
            }
        }
        body.extend_from_slice(&raw[i + 2..i + 2 + size]);
        raw.drain(..i + 2 + size + 2);
    }
}

/// Coppie nome/valore in ordine
type Pairs = Vec<(String, String)>;

/// Dati del login in corso per il listener del redirect
struct Flow {
    key: String,
    pending: Arc<Pending>,
    section: Value,
    user: Value,
    path: String,
    state: String,
    verifier: String,
}

/// `URLSearchParams.set`: il primo con quel nome cambia valore, gli altri spariscono
fn search_set(list: &mut Vec<(String, String)>, name: &str, value: String) {
    match list.iter().position(|(k, _)| k == name) {
        Some(i) => {
            list[i].1 = value;
            let mut n = 0;
            list.retain(|(k, _)| {
                let keep = k != name || n == 0;
                if k == name {
                    n += 1;
                }
                keep
            });
        }
        None => list.push((name.to_string(), value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(payload: &str) -> String {
        format!("h.{}.s", b64url(payload.as_bytes()))
    }

    #[test]
    fn scadenze_e_percorsi() {
        assert_eq!(
            jwt_expiry(&jwt(r#"{"exp":2000000000}"#)),
            Some(2_000_000_000_000.0)
        );
        assert_eq!(jwt_expiry("opaco"), None);
        assert_eq!(jwt_expiry(&jwt(r#"{"exp":"1"}"#)), None);
        assert_eq!(jwt_expiry(&jwt("null")), None);
        let v = json!({ "data": { "items": [{ "token": "t" }] }, "s": "abc" });
        assert_eq!(at_path(&v, "data.items.0.token"), Some(json!("t")));
        assert_eq!(at_path(&v, "s.length"), Some(json!(3)));
        assert_eq!(at_path(&v, "s.1"), Some(json!("b")));
        assert_eq!(at_path(&v, "nope.x"), None);
        assert_eq!(earliest(&[None, Some(3.0), Some(2.0)]), Some(2.0));
        let mut q = vec![
            ("a".into(), "1".into()),
            ("b".into(), "2".into()),
            ("a".into(), "3".into()),
        ];
        search_set(&mut q, "a", "x".into());
        assert_eq!(
            q,
            vec![("a".to_string(), "x".to_string()), ("b".into(), "2".into())]
        );
    }
}
