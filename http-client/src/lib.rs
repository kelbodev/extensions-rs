//! Estensione `http-client`: sezioni di richieste (sezione "httpSections"), ognuna con URL di
//! base, variabili, environment, tipologie di utenza e richieste salvate; invio dal backend, rotte
//! Express trovate nel codice del progetto collegato, token per tipologia di utenza in memoria.

#![allow(clippy::result_large_err)]

mod auth;
mod discover;
mod mime;
mod native;
mod send;
mod tls;

use auth::{AUTH_TYPES, Auth, MAX_AFTER_STEPS, OAUTH_FLOWS, vars_of};
use kelbo_ext::validate::{KEY_RE, is_text};
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Service, Value, js, json};
use regex::Regex;
use send::{Pair, Req, SendError, build_url, execute, fill, has_header};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const BODY_TYPES: [&str; 5] = ["none", "json", "text", "file", "form"];
const STEP_BODY_TYPES: [&str; 3] = ["none", "json", "text"]; // azioni dopo il token
const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
const LOGIN_CONTENT_TYPES: [&str; 3] = ["json", "form", "text"];
const RESERVED_VARS: [&str; 4] = ["baseUrl", "username", "password", "token"];

static VAR_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.-]{0,63}$").unwrap());
static HEADER_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9!#$%&'*+.^_`|~-]{1,64}$").unwrap());
static HTTP_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://[^\s]{1,500}$").unwrap());
static REDIRECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^http://(localhost|127\.0\.0\.1):([0-9]{1,5})(/[^\s#?]*)$").unwrap()
});
static EXTRACT_FROM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(header:[A-Za-z0-9!#$%&'*+.^_`|~-]{1,64}|(json:)?[A-Za-z0-9_$-]+(\.[A-Za-z0-9_$-]+)*)$",
    )
    .unwrap()
});
static PORT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*(?:export\s+)?PORT\s*=\s*["']?([0-9]{1,5})["']?\s*(?:#.*)?$"#).unwrap()
});
static ISO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4})(?:-([0-9]{2})(?:-([0-9]{2}))?)?(?:T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?(Z|[+-][0-9]{2}:[0-9]{2})?)?$").unwrap()
});

struct Limits;
impl Limits {
    const SECTIONS: usize = 200;
    const REQUESTS: usize = 500;
    const USERS: usize = 30;
    const PAIRS: usize = 100;
    const VALUE: usize = 8000;
    const BODY: usize = 100000;
    const URL: usize = 4000;
    const FOLDERS: usize = 300;
    const DEPTH: usize = 10;
    const ENVIRONMENTS: usize = 20;
}

fn control(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}')
}

fn new_id() -> String {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("numeri casuali");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- valori come in JavaScript ----

/// `typeof v === 'string' && v.length <= max`
fn is_str(v: Option<&Value>, max: usize) -> bool {
    matches!(v, Some(Value::String(s)) if js::length(s) <= max)
}

/// `v ?? fallback`
fn or<'a>(v: Option<&'a Value>, fallback: &'a Value) -> &'a Value {
    match v {
        None | Some(Value::Null) => fallback,
        Some(x) => x,
    }
}

static EMPTY: Value = Value::String(String::new());
static NULL: Value = Value::Null;

fn nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// `v ?? null`
fn or_null(v: Option<&Value>) -> &Value {
    or(v, &NULL)
}

/// `String(v)` di un valore presente
fn jstr(v: Option<&Value>) -> String {
    js::string_or_undefined(v)
}

/// `RE.test(v || '')`
fn test_or_empty(re: &Regex, v: Option<&Value>) -> bool {
    re.is_match(&js::string_or_empty(v))
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn arr(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `typeof v === 'object' && v` (anche gli array)
fn is_obj(v: &Value) -> bool {
    v.is_object() || v.is_array()
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|m| m.get(k))
}

fn cfg_err(name: &str, params: Value) -> Error {
    Error::new(400, name, params)
}

fn err(status: u16, name: &str, params: Value) -> Error {
    Error::new(status, name, params)
}

// ---- validazione ----

fn validate_pairs(list: Option<&Value>, what: &str, id: &Value) -> Result<()> {
    if nullish(list) {
        return Ok(());
    }
    let bad = || cfg_err(&format!("{what}_invalid"), json!({ "id": id }));
    let Some(list) = list
        .and_then(Value::as_array)
        .filter(|l| l.len() <= Limits::PAIRS)
    else {
        return Err(bad());
    };
    for p in list {
        if !is_obj(p)
            || !is_str(get(p, "name"), 200)
            || !is_str(Some(or(get(p, "value"), &EMPTY)), Limits::VALUE)
            || !(nullish(get(p, "enabled")) || get(p, "enabled").is_some_and(Value::is_boolean))
        {
            return Err(bad());
        }
    }
    Ok(())
}

fn validate_request(r: &Value, users: &[Value]) -> Result<()> {
    let id = jstr(Some(or(get(r, "id"), &EMPTY)));
    let bad = |f: &str| cfg_err(&format!("request_{f}"), json!({ "id": id }));
    if !is_obj(r) {
        return Err(cfg_err("request_invalid", json!({ "id": "" })));
    }
    if !test_or_empty(&KEY_RE, get(r, "id")) {
        return Err(bad("id"));
    }
    if !is_text(get(r, "label"), 200) {
        return Err(bad("label"));
    }
    if !get(r, "method")
        .and_then(Value::as_str)
        .is_some_and(|m| METHODS.contains(&m))
    {
        return Err(bad("method"));
    }
    if !is_str(get(r, "url"), Limits::URL) {
        return Err(bad("url"));
    }
    validate_pairs(get(r, "query"), "request_query", &r["id"])?;
    validate_pairs(get(r, "headers"), "request_headers", &r["id"])?;
    if !or(get(r, "bodyType"), &json!("none"))
        .as_str()
        .is_some_and(|b| BODY_TYPES.contains(&b))
    {
        return Err(bad("body_type"));
    }
    if !is_str(Some(or(get(r, "body"), &EMPTY)), Limits::BODY) {
        return Err(bad("body"));
    }
    if !nullish(get(r, "file"))
        && !(is_str(get(r, "file"), 1000) && !control(&js::string(get(r, "file"))))
    {
        return Err(bad("file"));
    }
    if !nullish(get(r, "form")) {
        let ok = get(r, "form").and_then(Value::as_array).is_some_and(|f| {
            f.len() <= Limits::PAIRS
                && f.iter().all(|x| {
                    js::truthy(Some(x))
                        && is_str(get(x, "name"), 200)
                        && is_str(get(x, "value"), Limits::VALUE)
                        && !control(&js::string(get(x, "name")))
                        && or(get(x, "type"), &json!("text"))
                            .as_str()
                            .is_some_and(|t| t == "text" || t == "file")
                })
        });
        if !ok {
            return Err(bad("form"));
        }
    }
    if !nullish(get(r, "userType")) && !users.iter().any(|u| get(u, "id") == get(r, "userType")) {
        return Err(bad("user_type"));
    }
    Ok(())
}

fn secret_ok(v: Option<&Value>) -> bool {
    nullish(v) || v.is_some_and(kelbo_ext::is_box)
}

fn validate_user(u: &Value) -> Result<()> {
    let id = jstr(Some(or(get(u, "id"), &EMPTY)));
    let bad = |f: &str| cfg_err(&format!("user_{f}"), json!({ "id": id }));
    if !is_obj(u) {
        return Err(cfg_err("user_invalid", json!({ "id": "" })));
    }
    if !test_or_empty(&KEY_RE, get(u, "id")) {
        return Err(bad("id"));
    }
    if !is_text(get(u, "label"), 80) {
        return Err(bad("label"));
    }
    if !nullish(get(u, "header")) && !HEADER_NAME_RE.is_match(&jstr(get(u, "header"))) {
        return Err(bad("header"));
    }
    if !nullish(get(u, "format")) {
        let f = jstr(get(u, "format"));
        if !(is_str(get(u, "format"), 200) && f.contains("{token}") && !control(&f)) {
            return Err(bad("format"));
        }
    }
    let empty = json!({});
    let a = get(u, "auth").filter(|a| js::truthy(Some(a)));
    let Some(a) = a.filter(|a| {
        get(a, "type")
            .and_then(Value::as_str)
            .is_some_and(|t| AUTH_TYPES.contains(&t))
    }) else {
        return Err(bad("auth"));
    };
    let _ = &empty;
    let ty = a["type"].as_str().unwrap_or("");
    let s = |k: &str| js::string(get(a, k));
    if ty == "basic" {
        if !is_str(Some(or(get(a, "username"), &EMPTY)), 200) || !secret_ok(get(a, "password")) {
            return Err(bad("auth"));
        }
    } else if ty == "login" {
        let method_ok = get(a, "method")
            .and_then(Value::as_str)
            .is_some_and(|m| ["GET", "POST", "PUT", "PATCH"].contains(&m));
        let token_path = Some(js::string_or_empty(get(a, "tokenPath")))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "token".into());
        if !method_ok
            || !is_str(get(a, "url"), Limits::URL)
            || !js::truthy(get(a, "url"))
            || !get(a, "contentType")
                .and_then(Value::as_str)
                .is_some_and(|c| LOGIN_CONTENT_TYPES.contains(&c))
            || !is_str(Some(or(get(a, "body"), &EMPTY)), 20000)
            || !is_str(Some(or(get(a, "username"), &EMPTY)), 200)
            || !secret_ok(get(a, "password"))
            || !EXTRACT_FROM_RE.is_match(&token_path)
            || (js::truthy(get(a, "expiresPath")) && !EXTRACT_FROM_RE.is_match(&s("expiresPath")))
        {
            return Err(bad("login"));
        }
    } else if ty == "oauth" {
        for k in ["issuer", "authorizationEndpoint", "tokenEndpoint"] {
            if js::truthy(get(a, k)) && !HTTP_URL_RE.is_match(&s(k)) {
                return Err(bad("oauth_url"));
            }
        }
        if !js::truthy(get(a, "issuer")) && !js::truthy(get(a, "authorizationEndpoint")) {
            return Err(bad("oauth_url"));
        }
        if !is_text(get(a, "clientId"), 200) || control(&jstr(get(a, "clientId"))) {
            return Err(bad("oauth_client"));
        }
        if !get(a, "flow")
            .and_then(Value::as_str)
            .is_some_and(|f| OAUTH_FLOWS.contains(&f))
        {
            return Err(bad("oauth_flow"));
        }
        if !is_str(Some(or(get(a, "scope"), &EMPTY)), 500) {
            return Err(bad("oauth_scope"));
        }
        let redirect = js::string_or_empty(get(a, "redirectUri"));
        let port_ok = REDIRECT_RE
            .captures(&redirect)
            .and_then(|m| m[2].parse::<u32>().ok())
            .is_some_and(|p| (1..=65535).contains(&p));
        if !port_ok {
            return Err(bad("oauth_redirect"));
        }
        if !secret_ok(get(a, "clientSecret")) {
            return Err(bad("oauth_client"));
        }
        let c = get(a, "container");
        if !nullish(c) && c != Some(&EMPTY) && !(is_str(c, 100) && !control(&jstr(c))) {
            return Err(bad("oauth_container"));
        }
    }
    let steps = or(get(u, "afterToken"), &Value::Array(vec![])).clone();
    let Some(steps) = steps.as_array().filter(|s| s.len() <= MAX_AFTER_STEPS) else {
        return Err(bad("after_token"));
    };
    for st in steps {
        if !js::truthy(Some(st))
            || !get(st, "method")
                .and_then(Value::as_str)
                .is_some_and(|m| METHODS.contains(&m))
            || !is_str(get(st, "url"), Limits::URL)
            || !js::truthy(get(st, "url"))
            || !or(get(st, "bodyType"), &json!("none"))
                .as_str()
                .is_some_and(|b| STEP_BODY_TYPES.contains(&b))
            || !is_str(Some(or(get(st, "body"), &EMPTY)), Limits::BODY)
        {
            return Err(bad("after_token"));
        }
        validate_pairs(get(st, "headers"), "user_after_token", &u["id"])?;
        let extract = or(get(st, "extract"), &Value::Array(vec![])).clone();
        let ok = extract.as_array().is_some_and(|x| {
            x.len() <= 20
                && x.iter().all(|x| {
                    js::truthy(Some(x))
                        && test_or_empty(&VAR_NAME_RE, get(x, "name"))
                        && !["baseUrl", "username", "password"]
                            .contains(&jstr(get(x, "name")).as_str())
                        && test_or_empty(&EXTRACT_FROM_RE, get(x, "from"))
                })
        });
        if !ok {
            return Err(bad("after_token"));
        }
    }
    Ok(())
}

fn has_secret(u: &Value) -> bool {
    let a = get(u, "auth");
    js::truthy(a.and_then(|a| get(a, "password")))
        || js::truthy(a.and_then(|a| get(a, "clientSecret")))
}

fn validate_section(s: &Value, cfg: &Map<String, Value>) -> Result<()> {
    let sid = jstr(Some(or(get(s, "id"), &EMPTY)));
    let bad = |f: &str| cfg_err(&format!("section_{f}"), json!({ "id": sid }));
    if !is_obj(s) {
        return Err(cfg_err("section_invalid", json!({ "id": "" })));
    }
    if !test_or_empty(&KEY_RE, get(s, "id")) {
        return Err(bad("id"));
    }
    if !is_text(get(s, "label"), 100) {
        return Err(bad("label"));
    }
    if !nullish(get(s, "projectId")) && !KEY_RE.is_match(&jstr(get(s, "projectId"))) {
        return Err(bad("project"));
    }
    if !is_str(Some(or(get(s, "baseUrl"), &EMPTY)), 500)
        || control(&js::string_or_empty(get(s, "baseUrl")))
    {
        return Err(bad("base_url"));
    }
    let id = s["id"].clone();
    let check_vars = |vars: &Value, place: Value| -> Result<()> {
        let Some(vars) = vars.as_array().filter(|v| v.len() <= Limits::PAIRS) else {
            return Err(bad("variables"));
        };
        let mut names: Vec<String> = vec![];
        for v in vars {
            let name = js::string_or_empty(get(v, "name"));
            if !js::truthy(Some(v))
                || !test_or_empty(&VAR_NAME_RE, get(v, "name"))
                || RESERVED_VARS.contains(&jstr(get(v, "name")).as_str())
                || names.contains(&name)
                || !is_str(Some(or(get(v, "value"), &EMPTY)), Limits::VALUE)
            {
                return Err(cfg_err(
                    "section_variable",
                    json!({ "id": place, "name": jstr(Some(or(get(v, "name"), &EMPTY))) }),
                ));
            }
            names.push(name);
        }
        Ok(())
    };
    check_vars(or(get(s, "variables"), &Value::Array(vec![])), id.clone())?;
    // environment: variabili proprie (e un URL di base proprio, facoltativo) sopra le comuni
    let envs = or(get(s, "environments"), &Value::Array(vec![])).clone();
    let Some(envs) = envs.as_array().filter(|e| e.len() <= Limits::ENVIRONMENTS) else {
        return Err(bad("environments"));
    };
    let mut env_ids: Vec<Value> = vec![];
    for e in envs {
        let bad_env = || {
            cfg_err(
                "environment_invalid",
                json!({ "id": id, "env": jstr(Some(or(get(e, "id"), &EMPTY))) }),
            )
        };
        if !js::truthy(Some(e))
            || !test_or_empty(&KEY_RE, get(e, "id"))
            || env_ids.contains(&e["id"])
            || !is_text(get(e, "label"), 60)
            || !is_str(Some(or(get(e, "baseUrl"), &EMPTY)), 500)
            || control(&js::string_or_empty(get(e, "baseUrl")))
        {
            return Err(bad_env());
        }
        env_ids.push(e["id"].clone());
        let place = format!("{}/{}", jstr(Some(&id)), jstr(get(e, "label")));
        check_vars(or(get(e, "variables"), &Value::Array(vec![])), json!(place))?;
    }
    if !nullish(get(s, "activeEnvironment")) && !env_ids.contains(&s["activeEnvironment"]) {
        return Err(cfg_err(
            "environment_invalid",
            json!({ "id": id, "env": jstr(get(s, "activeEnvironment")) }),
        ));
    }
    let users = or(get(s, "userTypes"), &Value::Array(vec![])).clone();
    let Some(users) = users.as_array().filter(|u| u.len() <= Limits::USERS) else {
        return Err(bad("users"));
    };
    let mut user_ids: Vec<Value> = vec![];
    for u in users {
        validate_user(u)?;
        if user_ids.contains(&u["id"]) {
            return Err(cfg_err("user_duplicate", json!({ "id": u["id"] })));
        }
        user_ids.push(u["id"].clone());
        if has_secret(u) && !js::truthy(cfg.get("vault")) {
            return Err(cfg_err("secret_without_vault", json!({ "id": u["id"] })));
        }
    }
    // cartelle: sotto un'utenza (userType) o fuori da tutte, annidate (parent) con la stessa utenza
    let folders = or(get(s, "folders"), &Value::Array(vec![])).clone();
    let Some(folders) = folders.as_array().filter(|f| f.len() <= Limits::FOLDERS) else {
        return Err(bad("folders"));
    };
    let mut by_folder: Vec<&Value> = vec![];
    for fo in folders {
        let bad_fo = |f: Value| cfg_err("folder_invalid", json!({ "id": id, "folder": f }));
        if !js::truthy(Some(fo))
            || !test_or_empty(&KEY_RE, get(fo, "id"))
            || by_folder.iter().any(|x| x["id"] == fo["id"])
        {
            return Err(bad_fo(json!(jstr(Some(or(get(fo, "id"), &EMPTY))))));
        }
        if !is_text(get(fo, "label"), 100) {
            return Err(bad_fo(fo["id"].clone()));
        }
        if !nullish(get(fo, "userType")) && !user_ids.contains(&fo["userType"]) {
            return Err(bad_fo(fo["id"].clone()));
        }
        by_folder.push(fo);
    }
    let find = |fid: &Value| by_folder.iter().copied().find(|x| x["id"] == *fid);
    for fo in folders {
        let mut p = fo;
        let mut depth = 0;
        while !nullish(get(p, "parent")) {
            let parent = find(&p["parent"]);
            match parent {
                Some(parent)
                    if depth < Limits::DEPTH
                        && or_null(get(parent, "userType")) == or_null(get(p, "userType")) =>
                {
                    p = parent;
                }
                _ => {
                    return Err(cfg_err(
                        "folder_invalid",
                        json!({ "id": id, "folder": fo["id"] }),
                    ));
                }
            }
            depth += 1;
        }
    }
    let requests = or(get(s, "requests"), &Value::Array(vec![])).clone();
    let Some(requests) = requests.as_array().filter(|r| r.len() <= Limits::REQUESTS) else {
        return Err(bad("requests"));
    };
    let mut req_ids: Vec<Value> = vec![];
    for r in requests {
        validate_request(r, users)?;
        let folder = get(r, "folder");
        if !nullish(folder) {
            let fo = find(&r["folder"]);
            let fut = fo.map_or(&NULL, |f| or_null(get(f, "userType")));
            if fut != or_null(get(r, "userType")) || fo.is_none() {
                return Err(cfg_err("request_folder", json!({ "id": r["id"] })));
            }
        }
        if req_ids.contains(&r["id"]) {
            return Err(cfg_err("request_duplicate", json!({ "id": r["id"] })));
        }
        req_ids.push(r["id"].clone());
    }
    Ok(())
}

fn validate_sections(list: &Value, cfg: &Map<String, Value>) -> Result<()> {
    let Some(list) = list.as_array().filter(|l| l.len() <= Limits::SECTIONS) else {
        return Err(cfg_err("not_a_list", json!({ "section": "httpSections" })));
    };
    let mut seen: Vec<Value> = vec![];
    for s in list {
        validate_section(s, cfg)?;
        if seen.contains(&s["id"]) {
            return Err(cfg_err("section_duplicate", json!({ "id": s["id"] })));
        }
        seen.push(s["id"].clone());
    }
    Ok(())
}

/// `path.isAbsolute` (anche C:\… su Windows)
fn is_absolute(p: &str) -> bool {
    if cfg!(windows) {
        let b = p.as_bytes();
        p.starts_with('/')
            || p.starts_with('\\')
            || (b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/'))
    } else {
        p.starts_with('/')
    }
}

static WIN_ABS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z]:\\").unwrap());

/// Eseguibile del browser: percorso assoluto (anche C:\… su Windows), nessun argomento
fn valid_browser_path(p: &Value) -> bool {
    match p {
        Value::String(p) => {
            js::length(p) <= 500 && !control(p) && (is_absolute(p) || WIN_ABS_RE.is_match(p))
        }
        _ => false,
    }
}

/// `path.resolve(base, rel)` senza toccare il disco
fn resolve(base: &Path, rel: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(rel).components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `Date.parse` dei formati ISO (quello che manda l'interfaccia: toISOString)
fn parse_date(s: &str) -> Option<f64> {
    let c = ISO_RE.captures(s)?;
    let n = |i: usize, d: i64| c.get(i).map_or(Some(d), |m| m.as_str().parse::<i64>().ok());
    let (y, mo, d) = (n(1, 0)?, n(2, 1)?, n(3, 1)?);
    let (h, mi, se) = (n(4, 0)?, n(5, 0)?, n(6, 0)?);
    let ms = c.get(7).map_or(0, |m| {
        let f = format!("{:0<3}", m.as_str());
        f[..3].parse::<i64>().unwrap_or(0)
    });
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 24 || mi > 59 || se > 59 {
        return None;
    }
    let mdays = [
        31,
        if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
            29
        } else {
            28
        },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if d > mdays[(mo - 1) as usize] || (h == 24 && (mi, se, ms) != (0, 0, 0)) {
        return None;
    }
    // giorni dal 1970-01-01 (algoritmo di Howard Hinnant)
    let (yy, mm) = if mo <= 2 {
        (y - 1, mo + 9)
    } else {
        (y, mo - 3)
    };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut t = ((days * 24 + h) * 60 + mi) * 60 * 1000 + se * 1000 + ms;
    if let Some(off) = c.get(8).map(|m| m.as_str()).filter(|o| *o != "Z") {
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let oh: i64 = off[1..3].parse().ok()?;
        let om: i64 = off[4..6].parse().ok()?;
        t -= sign * (oh * 60 + om) * 60 * 1000;
    }
    Some(t as f64)
}

// ---- estensione ----

struct Inner {
    ctx: Arc<dyn Ctx>,
    auth: Arc<Auth>,
}

pub struct HttpClient(Arc<Inner>);

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    let auth = Auth::new(ctx.clone());
    Box::new(HttpClient(Arc::new(Inner { ctx, auth })))
}

/// `{ ...s, userTypes: … }` con i segreti trasformati (reset del vault: null)
fn map_secrets(list: &Value, f: &dyn Fn(&Value) -> Value) -> Value {
    Value::Array(
        list.as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let mut s2 = obj(s);
                let users: Vec<Value> = arr(get(s, "userTypes").filter(|u| js::truthy(Some(u))))
                    .iter()
                    .map(|u| {
                        let mut a = get(u, "auth").map(obj).unwrap_or_default();
                        for k in ["password", "clientSecret"] {
                            if js::truthy(a.get(k)) {
                                let v = f(&a[k]);
                                a.insert(k.into(), v);
                            }
                        }
                        let mut u2 = obj(u);
                        u2.insert("auth".into(), Value::Object(a));
                        Value::Object(u2)
                    })
                    .collect();
                s2.insert("userTypes".into(), Value::Array(users));
                Value::Object(s2)
            })
            .collect(),
    )
}

/// Dati per il frontend: mai i segreti, solo se ci sono
fn public_user(u: &Value) -> Value {
    let mut a = get(u, "auth")
        .filter(|a| js::truthy(Some(a)))
        .map(obj)
        .unwrap_or_default();
    let password = a.shift_remove("password");
    let client_secret = a.shift_remove("clientSecret");
    if let Some(p) = password {
        a.insert("hasPassword".into(), json!(js::truthy(Some(&p))));
    }
    if let Some(c) = client_secret {
        a.insert("hasClientSecret".into(), json!(js::truthy(Some(&c))));
    }
    let mut u2 = obj(u);
    u2.insert("auth".into(), Value::Object(a));
    Value::Object(u2)
}

fn public_section(s: &Value) -> Value {
    let mut m = obj(s);
    let list = |k: &str| Value::Array(arr(get(s, k).filter(|v| js::truthy(Some(v)))));
    m.insert("variables".into(), list("variables"));
    m.insert("environments".into(), list("environments"));
    let active = get(s, "activeEnvironment")
        .filter(|a| js::truthy(Some(a)))
        .cloned()
        .unwrap_or(Value::Null);
    m.insert("activeEnvironment".into(), active);
    m.insert("requests".into(), list("requests"));
    m.insert("folders".into(), list("folders"));
    m.insert(
        "userTypes".into(),
        Value::Array(
            arr(get(s, "userTypes").filter(|v| js::truthy(Some(v))))
                .iter()
                .map(public_user)
                .collect(),
        ),
    );
    Value::Object(m)
}

/// Coppie dal form: { name, value, enabled? }, vuote scartate
fn pairs(list: Option<&Value>) -> Vec<Value> {
    arr(list)
        .iter()
        .filter(|p| {
            js::truthy(Some(p)) && (js::truthy(get(p, "name")) || js::truthy(get(p, "value")))
        })
        .map(|p| {
            let mut m = Map::new();
            m.insert("name".into(), json!(js::string(get(p, "name"))));
            m.insert("value".into(), json!(js::string(get(p, "value"))));
            if get(p, "enabled") == Some(&Value::Bool(false)) {
                m.insert("enabled".into(), json!(false));
            }
            Value::Object(m)
        })
        .collect()
}

fn named_pairs(list: Option<&Value>) -> Value {
    Value::Array(
        pairs(list)
            .iter()
            .map(|p| json!({ "name": js::trim(&js::string(p.get("name"))), "value": p["value"] }))
            .collect(),
    )
}

/// `{ ...x }` senza la chiave
fn without(v: &Value, k: &str) -> Value {
    let mut m = obj(v);
    m.shift_remove(k);
    Value::Object(m)
}

impl Inner {
    fn sections(&self) -> Vec<Value> {
        arr(Some(&self.ctx.config_get("httpSections")))
    }

    fn save(&self, list: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("httpSections".into(), Value::Array(list));
        self.ctx.config_update(m)
    }

    fn replace_section(&self, s: Value) -> Result<()> {
        let list = self
            .sections()
            .into_iter()
            .map(|x| {
                if x.get("id") == s.get("id") {
                    s.clone()
                } else {
                    x
                }
            })
            .collect();
        self.save(list)
    }

    fn section_or_404(&self, id: &Value) -> Result<Value> {
        self.find_section(Some(id))
    }

    fn find_section(&self, id: Option<&Value>) -> Result<Value> {
        self.sections()
            .into_iter()
            .find(|x| get(x, "id").is_some() && get(x, "id") == id)
            .ok_or_else(|| err(404, "section_not_found", json!({ "id": jstr(id) })))
    }

    fn section_param(&self, req: &Request) -> Result<Value> {
        self.section_or_404(&json!(req.param("id")))
    }

    fn browser_path(&self) -> Option<String> {
        Some(js::string_or_empty(
            self.ctx.config_get("httpBrowser").get("path"),
        ))
        .filter(|p| !p.is_empty())
    }

    fn vault_state(&self) -> Result<String> {
        self.ctx.vault_state()
    }

    /// Utenze, password e token solo con il vault sbloccato (423 del core: da sbloccare o da creare)
    fn require_vault(&self) -> Result<()> {
        if self.vault_state()? != "unlocked" {
            self.ctx.vault_encrypt("")?;
        }
        Ok(())
    }

    fn build_section(&self, body: &Value, existing: Map<String, Value>) -> Result<Value> {
        let mut s = existing;
        if let Some(l) = get(body, "label") {
            s.insert("label".into(), json!(js::trim(&jstr(Some(l)))));
        }
        if let Some(p) = get(body, "projectId") {
            s.insert(
                "projectId".into(),
                if js::truthy(Some(p)) {
                    p.clone()
                } else {
                    Value::Null
                },
            );
        }
        if js::truthy(s.get("projectId")) && self.ctx.project(&jstr(s.get("projectId"))).is_none() {
            return Err(err(
                400,
                "project_unknown",
                json!({ "id": jstr(s.get("projectId")) }),
            ));
        }
        if let Some(b) = get(body, "baseUrl") {
            s.insert("baseUrl".into(), json!(js::trim(&jstr(Some(b)))));
        }
        if get(body, "variables").is_some() {
            s.insert("variables".into(), named_pairs(get(body, "variables")));
        }
        if !js::truthy(s.get("projectId")) {
            s.shift_remove("projectId");
        }
        Ok(Value::Object(s))
    }

    fn build_environment(&self, body: &Value, existing: &Value) -> Result<Map<String, Value>> {
        let label = js::trim(&js::string(Some(or(
            get(body, "label"),
            or(get(existing, "label"), &EMPTY),
        ))))
        .to_string();
        if label.is_empty() || !is_text(Some(&json!(label)), 60) {
            return Err(err(400, "environment_label", json!({})));
        }
        let mut e = Map::new();
        e.insert("label".into(), json!(label));
        let base = js::trim(&js::string(Some(or(
            get(body, "baseUrl"),
            or(get(existing, "baseUrl"), &EMPTY),
        ))))
        .to_string();
        e.insert("baseUrl".into(), json!(base));
        let vars = if get(body, "variables").is_some() {
            named_pairs(get(body, "variables"))
        } else {
            get(existing, "variables")
                .filter(|v| js::truthy(Some(v)))
                .cloned()
                .unwrap_or(json!([]))
        };
        e.insert("variables".into(), vars);
        if base.is_empty() {
            e.shift_remove("baseUrl");
        }
        Ok(e)
    }

    fn build_request(&self, body: &Value, existing: Map<String, Value>) -> Value {
        let ex = Value::Object(existing.clone());
        let pick = |k: &str| or(get(body, k), or(get(&ex, k), &NULL)).clone();
        let str_of = |k: &str, d: &str| {
            let v = pick(k);
            if v.is_null() {
                d.to_string()
            } else {
                jstr(Some(&v))
            }
        };
        let mut r = existing.clone();
        r.insert("label".into(), json!(js::trim(&str_of("label", ""))));
        r.insert(
            "method".into(),
            json!(str_of("method", "GET").to_uppercase()),
        );
        r.insert("url".into(), json!(str_of("url", "")));
        let list = |k: &str| {
            if get(body, k).is_some() {
                Value::Array(pairs(get(body, k)))
            } else {
                get(&ex, k)
                    .filter(|v| js::truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!([]))
            }
        };
        r.insert("query".into(), list("query"));
        r.insert("headers".into(), list("headers"));
        let bt = pick("bodyType");
        r.insert(
            "bodyType".into(),
            if bt.is_null() { json!("none") } else { bt },
        );
        r.insert("body".into(), json!(str_of("body", "")));
        let link = |k: &str| match get(body, k) {
            Some(v) => {
                if js::truthy(Some(v)) {
                    v.clone()
                } else {
                    Value::Null
                }
            }
            None => or_null(get(&ex, k)).clone(),
        };
        r.insert("userType".into(), link("userType"));
        r.insert("folder".into(), link("folder"));
        // corpo "file": percorso del file; "form": campi multipart di testo o file (percorsi)
        r.insert("file".into(), json!(js::trim(&str_of("file", ""))));
        let form_src = match get(body, "form") {
            Some(Value::Array(a)) => a.clone(),
            _ => arr(get(&ex, "form").filter(|v| js::truthy(Some(v)))),
        };
        let form: Vec<Value> = form_src
            .iter()
            .filter(|f| {
                js::truthy(Some(f)) && (js::truthy(get(f, "name")) || js::truthy(get(f, "value")))
            })
            .map(|f| {
                let mut m = Map::new();
                m.insert("name".into(), json!(js::string(get(f, "name"))));
                m.insert("value".into(), json!(js::string(get(f, "value"))));
                if get(f, "type") == Some(&json!("file")) {
                    m.insert("type".into(), json!("file"));
                }
                if get(f, "enabled") == Some(&Value::Bool(false)) {
                    m.insert("enabled".into(), json!(false));
                }
                Value::Object(m)
            })
            .collect();
        let form_empty = form.is_empty();
        r.insert("form".into(), Value::Array(form));
        for k in ["userType", "folder", "file"] {
            if !js::truthy(r.get(k)) {
                r.shift_remove(k);
            }
        }
        if form_empty {
            r.shift_remove("form");
        }
        Value::Object(r)
    }

    fn folder_or_404(s: &Value, fid: &Value) -> Result<Value> {
        arr(get(s, "folders").filter(|f| js::truthy(Some(f))))
            .into_iter()
            .find(|x| get(x, "id") == Some(fid))
            .ok_or_else(|| err(404, "folder_not_found", json!({ "id": jstr(Some(fid)) })))
    }

    fn user_or_404(s: &Value, uid: &Value) -> Result<Value> {
        arr(get(s, "userTypes").filter(|f| js::truthy(Some(f))))
            .into_iter()
            .find(|x| get(x, "id") == Some(uid))
            .ok_or_else(|| err(404, "user_not_found", json!({ "id": jstr(Some(uid)) })))
    }

    /// cartella fid e tutte quelle dentro (a qualsiasi livello)
    fn subtree(s: &Value, fid: &Value) -> Vec<Value> {
        let mut out = vec![fid.clone()];
        let folders = arr(get(s, "folders").filter(|f| js::truthy(Some(f))));
        loop {
            let mut grew = false;
            for f in &folders {
                if js::truthy(get(f, "parent"))
                    && out.contains(&f["parent"])
                    && !out.contains(&f["id"])
                {
                    out.push(f["id"].clone());
                    grew = true;
                }
            }
            if !grew {
                return out;
            }
        }
    }

    fn folder_label(v: Option<&Value>) -> Result<String> {
        let label = js::trim(&js::string(v)).to_string();
        if label.is_empty() || !is_text(Some(&json!(label)), 100) {
            return Err(err(400, "folder_label", json!({})));
        }
        Ok(label)
    }

    // La cartella di una richiesta ha la sua stessa utenza: cambiando utenza la richiesta esce dalla
    // cartella (una cartella nuova con un'altra utenza è un errore)
    fn place_request(s: &Value, r: Value, body: &Value, cur: &Value) -> Result<Value> {
        if !js::truthy(get(&r, "folder")) {
            return Ok(r);
        }
        let fo = Self::folder_or_404(s, &r["folder"])?;
        if or_null(get(&fo, "userType")) == or_null(get(&r, "userType")) {
            return Ok(r);
        }
        if js::truthy(get(body, "folder")) && get(body, "folder") != get(cur, "folder") {
            return Err(err(400, "folder_user", json!({})));
        }
        Ok(without(&r, "folder"))
    }

    /// password / clientSecret: stringa = nuovo valore (cifrato subito), null = rimosso, assente = invariato
    fn secret_field(&self, input: Option<&Value>, current: Option<&Value>) -> Result<Value> {
        match input {
            Some(Value::Null) => Ok(Value::Null),
            Some(Value::String(s)) if !s.is_empty() => self.ctx.vault_encrypt(s),
            _ => Ok(or_null(current).clone()),
        }
    }

    fn build_user(&self, body: &Value, existing: &Value) -> Result<Value> {
        let a = get(body, "auth")
            .filter(|a| js::truthy(Some(a)))
            .cloned()
            .unwrap_or(json!({}));
        let ty = get(&a, "type").cloned();
        let prev = match get(existing, "auth") {
            Some(p) if get(p, "type") == ty.as_ref() => p.clone(),
            _ => json!({}),
        };
        let st = |k: &str| js::string(get(&a, k));
        let truthy_or = |k: &str, d: &str| match get(&a, k) {
            Some(v) if js::truthy(Some(v)) => v.clone(),
            _ => json!(d),
        };
        let mut next = Map::new();
        if let Some(t) = &ty {
            next.insert("type".into(), t.clone());
        }
        match ty.as_ref().and_then(Value::as_str) {
            Some("basic") => {
                next.insert("username".into(), json!(st("username")));
                next.insert(
                    "password".into(),
                    self.secret_field(get(&a, "password"), get(&prev, "password"))?,
                );
            }
            Some("login") => {
                next.insert(
                    "method".into(),
                    json!(jstr(Some(&truthy_or("method", "POST"))).to_uppercase()),
                );
                next.insert("url".into(), json!(st("url")));
                next.insert("contentType".into(), truthy_or("contentType", "json"));
                next.insert("body".into(), json!(st("body")));
                next.insert("username".into(), json!(st("username")));
                next.insert(
                    "password".into(),
                    self.secret_field(get(&a, "password"), get(&prev, "password"))?,
                );
                next.insert(
                    "tokenPath".into(),
                    json!(js::trim(&jstr(Some(&truthy_or("tokenPath", "token"))))),
                );
                if js::truthy(get(&a, "expiresPath")) {
                    next.insert("expiresPath".into(), json!(js::trim(&st("expiresPath"))));
                }
            }
            Some("oauth") => {
                let flow = truthy_or("flow", "pkce");
                next.insert("flow".into(), flow.clone());
                next.insert("clientId".into(), json!(js::trim(&st("clientId"))));
                next.insert("scope".into(), json!(js::trim(&st("scope"))));
                next.insert("redirectUri".into(), json!(js::trim(&st("redirectUri"))));
                for k in [
                    "issuer",
                    "authorizationEndpoint",
                    "tokenEndpoint",
                    "container",
                ] {
                    let v = js::trim(&st(k)).to_string();
                    if !v.is_empty() {
                        next.insert(k.into(), json!(v));
                    }
                }
                let secret = if flow != json!("implicit") {
                    self.secret_field(get(&a, "clientSecret"), get(&prev, "clientSecret"))?
                } else {
                    Value::Null
                };
                next.insert("clientSecret".into(), secret);
            }
            _ => {}
        }
        for k in ["password", "clientSecret"] {
            if next.get(k) == Some(&Value::Null) {
                next.shift_remove(k);
            }
        }
        let mut u = Map::new();
        if let Some(id) = get(existing, "id") {
            u.insert("id".into(), id.clone());
        }
        let label = or(get(body, "label"), or(get(existing, "label"), &EMPTY));
        u.insert("label".into(), json!(js::trim(&js::string(Some(label)))));
        u.insert("auth".into(), Value::Object(next));
        let header = js::trim(&js::string(Some(or(
            get(body, "header"),
            or(get(existing, "header"), &EMPTY),
        ))))
        .to_string();
        let format = js::trim(&js::string(Some(or(
            get(body, "format"),
            or(get(existing, "format"), &EMPTY),
        ))))
        .to_string();
        if !header.is_empty() && header != "Authorization" {
            u.insert("header".into(), json!(header));
        }
        if !format.is_empty() && format != "Bearer {token}" {
            u.insert("format".into(), json!(format));
        }
        let steps = if get(body, "afterToken").is_some() {
            get(body, "afterToken")
        } else {
            get(existing, "afterToken")
        };
        let ty_str = ty.as_ref().and_then(Value::as_str);
        if let Some(steps) = steps.and_then(Value::as_array).filter(|s| !s.is_empty())
            && ty_str != Some("none")
            && ty_str != Some("basic")
        {
            let list: Vec<Value> = steps
                .iter()
                .map(|st| {
                    let method = match get(st, "method") {
                        Some(m) if js::truthy(Some(m)) => jstr(Some(m)),
                        _ => "GET".into(),
                    };
                    let bt = match get(st, "bodyType") {
                        Some(b) if js::truthy(Some(b)) => b.clone(),
                        _ => json!("none"),
                    };
                    let extract: Vec<Value> = arr(get(st, "extract"))
                        .iter()
                        .filter(|x| js::truthy(Some(x)) && (js::truthy(get(x, "name")) || js::truthy(get(x, "from"))))
                        .map(|x| json!({ "name": js::trim(&js::string(get(x, "name"))), "from": js::trim(&js::string(get(x, "from"))) }))
                        .collect();
                    json!({
                        "method": method.to_uppercase(), "url": js::string(get(st, "url")),
                        "headers": pairs(get(st, "headers")), "bodyType": bt, "body": js::string(get(st, "body")),
                        "extract": extract,
                    })
                })
                .collect();
            u.insert("afterToken".into(), Value::Array(list));
        }
        Ok(Value::Object(u))
    }

    /// File da inviare: percorso assoluto, o relativo alla cartella del progetto collegato
    fn read_upload(
        &self,
        section: &Value,
        p: &str,
    ) -> std::result::Result<(String, Vec<u8>), SendError> {
        let raw = js::trim(p).to_string();
        if raw.is_empty() {
            return Err(SendError::with_status(
                "upload_missing",
                json!({ "path": "" }),
                400,
            ));
        }
        let full = if is_absolute(&raw) {
            PathBuf::from(&raw)
        } else {
            let project = js::truthy(get(section, "projectId"))
                .then(|| self.ctx.project(&jstr(get(section, "projectId"))))
                .flatten();
            let Some(project) = project else {
                return Err(SendError::with_status(
                    "upload_relative",
                    json!({ "path": raw }),
                    400,
                ));
            };
            resolve(&project.path, &raw)
        };
        let shown = full.to_string_lossy().into_owned();
        let meta = std::fs::metadata(&full).ok().filter(|m| m.is_file());
        let Some(meta) = meta else {
            return Err(SendError::with_status(
                "upload_missing",
                json!({ "path": shown }),
                400,
            ));
        };
        if meta.len() > MAX_UPLOAD_BYTES {
            return Err(SendError::with_status(
                "upload_too_large",
                json!({ "path": shown, "max": MAX_UPLOAD_BYTES / 1048576 }),
                413,
            ));
        }
        let data = std::fs::read(&full)
            .map_err(|_| SendError::with_status("upload_missing", json!({ "path": shown }), 400))?;
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok((name, data))
    }

    fn send_request(&self, section: &Value, r: &Value, timeout_ms: Option<u64>) -> Result<Value> {
        let user = if js::truthy(get(r, "userType")) {
            Some(Self::user_or_404(section, &r["userType"])?)
        } else {
            None
        };
        let (auth_headers, user_vars) = match &user {
            Some(u) => self.auth.headers_for(section, u)?,
            None => (vec![], vec![]),
        };
        let mut vars = vars_of(section);
        vars.extend(user_vars);
        let attempt = || -> std::result::Result<Value, SendError> {
            let query: Vec<Pair> = arr(get(r, "query")).iter().map(Pair::from_value).collect();
            let url = build_url(&js::string(get(r, "url")), &query, &vars)?;
            let mut headers: Vec<(String, String)> = vec![];
            for h in arr(get(r, "headers")) {
                if get(&h, "enabled") == Some(&Value::Bool(false)) || !js::truthy(get(&h, "name")) {
                    continue;
                }
                let name = js::trim(&fill(&js::string(get(&h, "name")), &vars)?).to_string();
                if !HEADER_NAME_RE.is_match(&name) {
                    return Err(SendError::new("header_invalid", json!({ "name": name })));
                }
                let value = fill(&js::string(get(&h, "value")), &vars)?;
                if control(&value.replace('\t', "")) {
                    return Err(SendError::new("header_invalid", json!({ "name": name })));
                }
                send::set_header(&mut headers, &name, value);
            }
            for (k, v) in &auth_headers {
                if !has_header(&headers, k) {
                    send::set_header(&mut headers, k, v.clone()); // un header scritto a mano vince
                }
            }
            let bt = js::string(get(r, "bodyType"));
            let mut body: Option<Vec<u8>> = None;
            if bt == "json" || bt == "text" {
                body = Some(fill(&js::string(get(r, "body")), &vars)?.into_bytes());
                if !has_header(&headers, "content-type") {
                    let t = if bt == "json" {
                        "application/json"
                    } else {
                        "text/plain; charset=utf-8"
                    };
                    headers.push(("Content-Type".into(), t.into()));
                }
            } else if bt == "file" {
                let (name, data) =
                    self.read_upload(section, &fill(&js::string_or_empty(get(r, "file")), &vars)?)?;
                body = Some(data);
                if !has_header(&headers, "content-type") {
                    headers.push(("Content-Type".into(), mime::type_of_file(&name).into()));
                }
            } else if bt == "form" {
                let mut rnd = [0u8; 12];
                getrandom::fill(&mut rnd).expect("numeri casuali");
                let boundary = format!(
                    "----KelboForm{}",
                    rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()
                );
                let q = |v: &str| v.replace('"', "%22").replace(['\r', '\n'], " ");
                let mut out: Vec<u8> = vec![];
                for f in arr(get(r, "form")) {
                    if get(&f, "enabled") == Some(&Value::Bool(false))
                        || !js::truthy(get(&f, "name"))
                    {
                        continue;
                    }
                    let name = fill(&js::string(get(&f, "name")), &vars)?;
                    if get(&f, "type") == Some(&json!("file")) {
                        let (fname, data) = self
                            .read_upload(section, &fill(&js::string(get(&f, "value")), &vars)?)?;
                        out.extend_from_slice(
                            format!(
                                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                                q(&name),
                                q(&fname),
                                mime::type_of_file(&fname)
                            )
                            .as_bytes(),
                        );
                        out.extend_from_slice(&data);
                        out.extend_from_slice(b"\r\n");
                    } else {
                        let value = fill(&js::string(get(&f, "value")), &vars)?;
                        out.extend_from_slice(
                            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n", q(&name)).as_bytes(),
                        );
                    }
                }
                out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                body = Some(out);
                // il boundary deve essere quello del corpo: un Content-Type scritto a mano viene sostituito
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                headers.push((
                    "Content-Type".into(),
                    format!("multipart/form-data; boundary={boundary}"),
                ));
            }
            let url_text = url.to_string();
            let res = execute(
                Req {
                    method: js::string(get(r, "method")),
                    url,
                    headers,
                    body,
                },
                send::Opts {
                    timeout_ms: timeout_ms.unwrap_or(send::DEFAULT_TIMEOUT_MS),
                    max_bytes: send::MAX_RESPONSE_BYTES,
                    max_binary_bytes: send::MAX_DOWNLOAD_BYTES,
                },
            )?;
            let mut m = Map::new();
            m.insert("url".into(), json!(url_text));
            m.insert(
                "user".into(),
                user.as_ref().map_or(Value::Null, |u| u["id"].clone()),
            );
            m.extend(res.to_map());
            Ok(Value::Object(m))
        };
        attempt().map_err(|e| e.to_error())
    }

    fn tokens(&self) -> Value {
        let mut out = vec![];
        for s in self.sections() {
            for u in arr(get(&s, "userTypes").filter(|v| js::truthy(Some(v)))) {
                let ty = get(&u, "auth")
                    .and_then(|a| get(a, "type"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if ty == json!("none") || ty == json!("basic") {
                    continue;
                }
                let st = self.auth.state(&s, &u);
                out.push(json!({
                    "section": s["id"], "sectionLabel": s.get("label"), "user": u["id"], "userLabel": u.get("label"),
                    "authType": ty, "hasToken": st["hasToken"], "expired": st["expired"], "expiresAt": st["expiresAt"],
                    "obtainedAt": st["obtainedAt"],
                }));
            }
        }
        Value::Array(out)
    }

    fn token(&self, section_id: Option<&Value>, user_id: Option<&Value>) -> Result<Value> {
        self.require_vault()?;
        let s = self
            .sections()
            .into_iter()
            .find(|x| get(x, "id").is_some() && get(x, "id") == section_id);
        let u = s.as_ref().and_then(|s| {
            arr(get(s, "userTypes"))
                .into_iter()
                .find(|x| get(x, "id").is_some() && get(x, "id") == user_id)
        });
        let (Some(s), Some(u)) = (s, u) else {
            return Ok(Value::Null);
        };
        let Some(entry) = self.auth.peek(&s, &u) else {
            return Ok(Value::Null);
        };
        Ok(json!({
            "token": entry.token,
            "expiresAt": entry.expires_at.filter(|e| *e != 0.0).map(|e| kelbo_ext::iso_from_ms(e.trunc() as i64)),
            "source": entry.source, "section": s.get("label"), "user": u.get("label"),
        }))
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        let empty = json!({});
        let body = if req.body.is_object() {
            &req.body
        } else {
            &empty
        };
        match handler {
            "browser" => Ok(auth::browser_info(self.browser_path())),
            // { path } (vuoto: browser predefinito); il file deve esistere su questo computer
            "setBrowser" => {
                let p = match get(body, "path") {
                    Some(Value::String(s)) => js::trim(s).to_string(),
                    _ => String::new(),
                };
                if !p.is_empty() {
                    if !valid_browser_path(&json!(p)) {
                        return Err(err(400, "browser_invalid", json!({})));
                    }
                    if !std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
                        return Err(err(400, "browser_not_found", json!({ "path": p })));
                    }
                }
                let mut m = Map::new();
                m.insert(
                    "httpBrowser".into(),
                    if p.is_empty() {
                        json!({})
                    } else {
                        json!({ "path": p })
                    },
                );
                self.ctx.config_update(m)?;
                Ok(auth::browser_info(self.browser_path()))
            }
            "info" => Ok(json!({
                "vault": self.vault_state()?, "methods": METHODS, "maxResponseBytes": send::MAX_RESPONSE_BYTES,
                "maxAfterSteps": MAX_AFTER_STEPS,
            })),
            "listSections" => Ok(Value::Array(
                self.sections().iter().map(public_section).collect(),
            )),
            "createSection" => {
                let mut ex = Map::new();
                ex.insert("id".into(), json!(new_id()));
                ex.insert("variables".into(), json!([]));
                ex.insert("userTypes".into(), json!([]));
                ex.insert("requests".into(), json!([]));
                ex.insert("baseUrl".into(), json!(""));
                let s = self.build_section(body, ex)?;
                let mut list = self.sections();
                list.push(s.clone());
                self.save(list)?;
                Ok(public_section(&s))
            }
            "updateSection" => {
                let cur = self.section_param(req)?;
                let s = self.build_section(body, obj(&cur))?;
                self.replace_section(s.clone())?;
                Ok(public_section(&s))
            }
            // ---- environment (dev, staging, prod…): variabili proprie sopra le comuni ----
            "createEnvironment" => {
                let s = self.section_param(req)?;
                let mut e = Map::new();
                e.insert("id".into(), json!(new_id()));
                e.extend(self.build_environment(body, &json!({}))?);
                let eid = e["id"].clone();
                let mut envs = arr(get(&s, "environments").filter(|v| js::truthy(Some(v))));
                envs.push(Value::Object(e));
                let mut next = obj(&s);
                next.insert("environments".into(), Value::Array(envs));
                let active = get(&s, "activeEnvironment")
                    .filter(|a| js::truthy(Some(a)))
                    .cloned()
                    .unwrap_or(eid);
                next.insert("activeEnvironment".into(), active); // il primo diventa quello attivo
                self.replace_section(Value::Object(next))?;
                Ok(public_section(&self.section_or_404(&s["id"])?))
            }
            "updateEnvironment" => {
                let s = self.section_param(req)?;
                let eid = json!(req.param("eid"));
                let envs = arr(get(&s, "environments").filter(|v| js::truthy(Some(v))));
                let Some(cur) = envs.iter().find(|x| get(x, "id") == Some(&eid)) else {
                    return Err(err(
                        404,
                        "environment_not_found",
                        json!({ "id": req.param("eid") }),
                    ));
                };
                let mut e = Map::new();
                e.insert("id".into(), cur["id"].clone());
                e.extend(self.build_environment(body, cur)?);
                let e = Value::Object(e);
                let mut next = obj(&s);
                let list: Vec<Value> = envs
                    .iter()
                    .map(|x| {
                        if x.get("id") == e.get("id") {
                            e.clone()
                        } else {
                            x.clone()
                        }
                    })
                    .collect();
                next.insert("environments".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(public_section(&self.section_or_404(&s["id"])?))
            }
            "deleteEnvironment" => {
                let s = self.section_param(req)?;
                let eid = json!(req.param("eid"));
                let envs = arr(get(&s, "environments").filter(|v| js::truthy(Some(v))));
                if !envs.iter().any(|x| get(x, "id") == Some(&eid)) {
                    return Err(err(
                        404,
                        "environment_not_found",
                        json!({ "id": req.param("eid") }),
                    ));
                }
                let left: Vec<Value> = envs
                    .into_iter()
                    .filter(|x| get(x, "id") != Some(&eid))
                    .collect();
                let active = if get(&s, "activeEnvironment") == Some(&eid) {
                    left.first()
                        .and_then(|e| get(e, "id"))
                        .filter(|i| js::truthy(Some(i)))
                        .cloned()
                        .unwrap_or(Value::Null)
                } else {
                    or_null(get(&s, "activeEnvironment")).clone()
                };
                let mut next = obj(&s);
                next.insert("environments".into(), Value::Array(left));
                next.insert("activeEnvironment".into(), active.clone());
                if !js::truthy(Some(&active)) {
                    next.shift_remove("activeEnvironment");
                }
                self.replace_section(Value::Object(next))?;
                Ok(public_section(&self.section_or_404(&s["id"])?))
            }
            // { id } (o null: solo le variabili comuni)
            "setActiveEnvironment" => {
                let s = self.section_param(req)?;
                let id = get(body, "id")
                    .filter(|i| js::truthy(Some(i)))
                    .cloned()
                    .unwrap_or(Value::Null);
                if js::truthy(Some(&id))
                    && !arr(get(&s, "environments"))
                        .iter()
                        .any(|x| get(x, "id") == Some(&id))
                {
                    return Err(err(
                        404,
                        "environment_not_found",
                        json!({ "id": jstr(Some(&id)) }),
                    ));
                }
                let mut next = obj(&s);
                next.insert("activeEnvironment".into(), id.clone());
                if id.is_null() {
                    next.shift_remove("activeEnvironment");
                }
                self.replace_section(Value::Object(next))?;
                Ok(public_section(&self.section_or_404(&s["id"])?))
            }
            "deleteSection" => {
                let s = self.section_param(req)?;
                self.save(
                    self.sections()
                        .into_iter()
                        .filter(|x| x.get("id") != s.get("id"))
                        .collect(),
                )?;
                self.auth.forget_section(&js::string(s.get("id")), None);
                Ok(json!({ "ok": true }))
            }
            // URL di base proposto dalla PORT nel .env del progetto
            "suggestBaseUrl" => {
                let q = req.query("project").filter(|p| !p.is_empty());
                let p = q.and_then(|q| self.ctx.project(q));
                let Some(p) = p else {
                    return Err(err(
                        404,
                        "project_unknown",
                        json!({ "id": q.map(str::to_string).unwrap_or_default() }),
                    ));
                };
                let (mut port, mut source) = (None, None);
                for name in [".env", ".env.local", ".env.development", ".env.example"] {
                    let Ok(text) = std::fs::read_to_string(p.path.join(name)) else {
                        continue;
                    };
                    if let Some(n) = PORT_RE
                        .captures(&text)
                        .and_then(|m| m[1].parse::<u32>().ok())
                        && (1..=65535).contains(&n)
                    {
                        port = Some(n);
                        source = Some(name);
                        break;
                    }
                }
                Ok(
                    json!({ "port": port, "source": source, "baseUrl": format!("http://localhost:{}", port.unwrap_or(3000)) }),
                )
            }
            // ---- richieste ----
            "createRequest" => {
                let s = self.section_param(req)?;
                let mut ex = Map::new();
                ex.insert("id".into(), json!(new_id()));
                let r = Self::place_request(&s, self.build_request(body, ex), body, &json!({}))?;
                let mut list = arr(get(&s, "requests").filter(|v| js::truthy(Some(v))));
                list.push(r.clone());
                let mut next = obj(&s);
                next.insert("requests".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(r)
            }
            "updateRequest" => {
                let s = self.section_param(req)?;
                let rid = json!(req.param("rid"));
                let list = arr(get(&s, "requests").filter(|v| js::truthy(Some(v))));
                let Some(cur) = list.iter().find(|x| get(x, "id") == Some(&rid)).cloned() else {
                    return Err(err(
                        404,
                        "request_not_found",
                        json!({ "id": req.param("rid") }),
                    ));
                };
                let r = Self::place_request(&s, self.build_request(body, obj(&cur)), body, &cur)?;
                let mut next = obj(&s);
                let list: Vec<Value> = list
                    .into_iter()
                    .map(|x| {
                        if x.get("id") == r.get("id") {
                            r.clone()
                        } else {
                            x
                        }
                    })
                    .collect();
                next.insert("requests".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(r)
            }
            "deleteRequest" => {
                let s = self.section_param(req)?;
                let rid = json!(req.param("rid"));
                let mut next = obj(&s);
                let list: Vec<Value> = arr(get(&s, "requests").filter(|v| js::truthy(Some(v))))
                    .into_iter()
                    .filter(|x| get(x, "id") != Some(&rid))
                    .collect();
                next.insert("requests".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(json!({ "ok": true }))
            }
            // ---- cartelle (sotto un'utenza, annidabili) ----
            "createFolder" => {
                let s = self.section_param(req)?;
                let parent = if js::truthy(get(body, "parent")) {
                    Some(Self::folder_or_404(&s, &json!(jstr(get(body, "parent"))))?)
                } else {
                    None
                };
                let user_type = match &parent {
                    Some(p) => or_null(get(p, "userType")).clone(),
                    None => get(body, "userType")
                        .filter(|u| js::truthy(Some(u)))
                        .cloned()
                        .unwrap_or(Value::Null),
                };
                if js::truthy(Some(&user_type)) {
                    Self::user_or_404(&s, &user_type)?;
                }
                let mut fo = Map::new();
                fo.insert("id".into(), json!(new_id()));
                fo.insert(
                    "label".into(),
                    json!(Self::folder_label(get(body, "label"))?),
                );
                if let Some(p) = &parent {
                    fo.insert("parent".into(), p["id"].clone());
                }
                if js::truthy(Some(&user_type)) {
                    fo.insert("userType".into(), user_type);
                }
                let fo = Value::Object(fo);
                let mut list = arr(get(&s, "folders").filter(|v| js::truthy(Some(v))));
                list.push(fo.clone());
                let mut next = obj(&s);
                next.insert("folders".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(fo)
            }
            // { label?, parent?, userType? }: rinomina o sposta (in un'altra cartella o sotto un'altra
            // utenza, con le sottocartelle e le richieste che contiene)
            "updateFolder" => {
                let s = self.section_param(req)?;
                let cur = Self::folder_or_404(&s, &json!(req.param("fid")))?;
                let mut fo = obj(&cur);
                if get(body, "label").is_some() {
                    fo.insert(
                        "label".into(),
                        json!(Self::folder_label(get(body, "label"))?),
                    );
                }
                let inside = Self::subtree(&s, &cur["id"]);
                let user_of = |v: Option<&Value>| {
                    v.filter(|u| js::truthy(Some(u)))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                if get(body, "parent").is_some() {
                    if js::truthy(get(body, "parent")) {
                        let parent = Self::folder_or_404(&s, &json!(jstr(get(body, "parent"))))?;
                        if inside.contains(&parent["id"]) {
                            return Err(err(400, "folder_parent", json!({})));
                        }
                        fo.insert("parent".into(), parent["id"].clone());
                        fo.insert("userType".into(), or_null(get(&parent, "userType")).clone());
                    } else {
                        fo.shift_remove("parent");
                        if get(body, "userType").is_some() {
                            fo.insert("userType".into(), user_of(get(body, "userType")));
                        }
                    }
                } else if get(body, "userType").is_some() && !js::truthy(get(&cur, "parent")) {
                    fo.insert("userType".into(), user_of(get(body, "userType")));
                }
                if js::truthy(fo.get("userType")) {
                    Self::user_or_404(&s, &fo["userType"])?;
                } else {
                    fo.shift_remove("userType");
                }
                let user_type = or_null(fo.get("userType")).clone();
                let with_user = |x: &Value| {
                    let mut y = obj(x);
                    if js::truthy(Some(&user_type)) {
                        y.insert("userType".into(), user_type.clone());
                    } else {
                        y.shift_remove("userType");
                    }
                    Value::Object(y)
                };
                let fo = Value::Object(fo);
                let folders: Vec<Value> = arr(get(&s, "folders"))
                    .iter()
                    .map(|x| {
                        if x.get("id") == fo.get("id") {
                            fo.clone()
                        } else if inside.contains(&x["id"]) {
                            with_user(x)
                        } else {
                            x.clone()
                        }
                    })
                    .collect();
                let requests: Vec<Value> = arr(get(&s, "requests").filter(|v| js::truthy(Some(v))))
                    .iter()
                    .map(|r| {
                        if js::truthy(get(r, "folder")) && inside.contains(&r["folder"]) {
                            with_user(r)
                        } else {
                            r.clone()
                        }
                    })
                    .collect();
                let mut next = obj(&s);
                next.insert("folders".into(), Value::Array(folders));
                next.insert("requests".into(), Value::Array(requests));
                self.replace_section(Value::Object(next))?;
                Ok(fo)
            }
            // Sottocartelle e richieste salgono di un livello
            "deleteFolder" => {
                let s = self.section_param(req)?;
                let fo = Self::folder_or_404(&s, &json!(req.param("fid")))?;
                let up = |x: &Value, key: &str| {
                    let mut y = obj(x);
                    if js::truthy(get(&fo, "parent")) {
                        y.insert(key.into(), fo["parent"].clone());
                    } else {
                        y.shift_remove(key);
                    }
                    Value::Object(y)
                };
                let folders: Vec<Value> = arr(get(&s, "folders"))
                    .iter()
                    .filter(|x| x.get("id") != fo.get("id"))
                    .map(|x| {
                        if get(x, "parent").is_some() && get(x, "parent") == fo.get("id") {
                            up(x, "parent")
                        } else {
                            x.clone()
                        }
                    })
                    .collect();
                let requests: Vec<Value> = arr(get(&s, "requests").filter(|v| js::truthy(Some(v))))
                    .iter()
                    .map(|r| {
                        if get(r, "folder").is_some() && get(r, "folder") == fo.get("id") {
                            up(r, "folder")
                        } else {
                            r.clone()
                        }
                    })
                    .collect();
                let mut next = obj(&s);
                next.insert("folders".into(), Value::Array(folders));
                next.insert("requests".into(), Value::Array(requests));
                self.replace_section(Value::Object(next))?;
                Ok(json!({ "ok": true }))
            }
            // ---- tipologie di utenza ----
            "createUserType" => {
                self.require_vault()?;
                let s = self.section_param(req)?;
                let u = self.build_user(body, &json!({ "id": new_id() }))?;
                let mut list = arr(get(&s, "userTypes").filter(|v| js::truthy(Some(v))));
                list.push(u.clone());
                let mut next = obj(&s);
                next.insert("userTypes".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                Ok(public_user(&u))
            }
            "updateUserType" => {
                self.require_vault()?;
                let s = self.section_param(req)?;
                let cur = Self::user_or_404(&s, &json!(req.param("uid")))?;
                let u = self.build_user(body, &cur)?;
                let list: Vec<Value> = arr(get(&s, "userTypes"))
                    .into_iter()
                    .map(|x| {
                        if x.get("id") == u.get("id") {
                            u.clone()
                        } else {
                            x
                        }
                    })
                    .collect();
                let mut next = obj(&s);
                next.insert("userTypes".into(), Value::Array(list));
                self.replace_section(Value::Object(next))?;
                // configurazione cambiata: il token va riottenuto
                self.auth
                    .forget_section(&js::string(s.get("id")), Some(&js::string(u.get("id"))));
                Ok(public_user(&u))
            }
            // Le richieste che la usavano restano senza autorizzazione
            "deleteUserType" => {
                let s = self.section_param(req)?;
                let u = Self::user_or_404(&s, &json!(req.param("uid")))?;
                let uid = &u["id"];
                let drop_user = |list: Option<&Value>| -> Value {
                    Value::Array(
                        arr(list.filter(|v| js::truthy(Some(v))))
                            .iter()
                            .map(|x| {
                                if get(x, "userType") == Some(uid) {
                                    without(x, "userType")
                                } else {
                                    x.clone()
                                }
                            })
                            .collect(),
                    )
                };
                let mut next = obj(&s);
                next.insert(
                    "userTypes".into(),
                    Value::Array(
                        arr(get(&s, "userTypes"))
                            .into_iter()
                            .filter(|x| x.get("id") != Some(uid))
                            .collect(),
                    ),
                );
                // le sue cartelle restano, con le loro richieste, fra quelle senza autorizzazione
                next.insert("folders".into(), drop_user(get(&s, "folders")));
                next.insert("requests".into(), drop_user(get(&s, "requests")));
                self.replace_section(Value::Object(next))?;
                self.auth
                    .forget_section(&js::string(s.get("id")), Some(&js::string(Some(uid))));
                Ok(json!({ "ok": true }))
            }
            // ---- token (solo in memoria) ----
            "authState" => {
                let s = self.section_param(req)?;
                let users: Vec<Value> = arr(get(&s, "userTypes").filter(|v| js::truthy(Some(v))))
                    .iter()
                    .map(|u| self.auth.state(&s, u))
                    .collect();
                Ok(json!({ "vault": self.vault_state()?, "users": users }))
            }
            // Token incollato a mano { token, expiresAt? (ISO) }
            "setToken" => {
                self.require_vault()?;
                let s = self.section_param(req)?;
                let u = Self::user_or_404(&s, &json!(req.param("uid")))?;
                let ty = get(&u, "auth")
                    .and_then(|a| get(a, "type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if ty == "none" || ty == "basic" {
                    return Err(err(400, "token_not_used", json!({})));
                }
                let token = js::trim(&js::string(get(body, "token"))).to_string();
                if token.is_empty() || js::length(&token) > 16384 || control(&token) {
                    return Err(err(400, "token_invalid", json!({})));
                }
                let mut expires_at = None;
                if js::truthy(get(body, "expiresAt")) {
                    expires_at = parse_date(&jstr(get(body, "expiresAt")));
                    if expires_at.is_none() {
                        return Err(err(400, "expiry_invalid", json!({})));
                    }
                }
                self.auth.store(&s, &u, token, expires_at, None, "manual")?;
                Ok(self.auth.state(&s, &u))
            }
            "forgetToken" => {
                let s = self.section_param(req)?;
                let u = Self::user_or_404(&s, &json!(req.param("uid")))?;
                self.auth.forget(&s, &u);
                Ok(self.auth.state(&s, &u))
            }
            "login" => {
                self.require_vault()?;
                let s = self.section_param(req)?;
                let u = Self::user_or_404(&s, &json!(req.param("uid")))?;
                self.auth.login(&s, &u)
            }
            // ---- rotte Express del progetto collegato ----
            "discoverRoutes" => {
                let s = self.section_param(req)?;
                let p = js::truthy(get(&s, "projectId"))
                    .then(|| self.ctx.project(&jstr(get(&s, "projectId"))))
                    .flatten();
                let Some(p) = p else {
                    return Err(err(400, "section_no_project", json!({})));
                };
                if !p.path.exists() {
                    return Err(err(
                        404,
                        "project_path_missing",
                        json!({ "path": p.path.to_string_lossy() }),
                    ));
                }
                Ok(discover::discover(&p.path))
            }
            // Endpoint dal documento .well-known dell'issuer (per compilare il modulo)
            "oidcDiscovery" => {
                let issuer = js::trim(&js::string(get(body, "issuer"))).to_string();
                if !HTTP_URL_RE.is_match(&issuer) {
                    return Err(err(400, "issuer_invalid", json!({})));
                }
                let doc = self.auth.discover(&issuer)?;
                let or_null_truthy = |k: &str| {
                    doc.get(k)
                        .filter(|v| js::truthy(Some(v)))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                let scopes: Vec<Value> = doc
                    .get("scopes_supported")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().take(50).cloned().collect())
                    .unwrap_or_default();
                let pkce = doc
                    .get("code_challenge_methods_supported")
                    .and_then(Value::as_array)
                    .map(|a| a.contains(&json!("S256")));
                Ok(json!({
                    "authorizationEndpoint": or_null_truthy("authorization_endpoint"), "tokenEndpoint": or_null_truthy("token_endpoint"),
                    "scopes": scopes, "pkce": pkce,
                }))
            }
            // { section, request: { method, url, query, headers, bodyType, body, userType }, timeoutMs? }
            "send" => {
                let s = self.find_section(get(body, "section"))?;
                let mut ex = Map::new();
                ex.insert("id".into(), json!("send"));
                ex.insert("label".into(), json!("send"));
                let request = get(body, "request")
                    .filter(|r| js::truthy(Some(r)))
                    .cloned()
                    .unwrap_or(json!({}));
                let request = if request.is_object() {
                    request
                } else {
                    json!({})
                };
                let r = self.build_request(&request, ex);
                if let Err(e) = validate_request(&r, &arr(get(&s, "userTypes"))) {
                    return Err(err(
                        400,
                        "request_invalid_send",
                        json!({ "error": self.auth.message(&e) }),
                    ));
                }
                let t = js::number(get(body, "timeoutMs"));
                let timeout = t
                    .filter(|t| t.fract() == 0.0 && (1000.0..=300000.0).contains(t))
                    .map(|t| t as u64);
                self.send_request(&s, &r, timeout)
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

impl Extension for HttpClient {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "info",
            "browser",
            "setBrowser",
            "listSections",
            "createSection",
            "updateSection",
            "deleteSection",
            "createEnvironment",
            "updateEnvironment",
            "deleteEnvironment",
            "setActiveEnvironment",
            "suggestBaseUrl",
            "createRequest",
            "updateRequest",
            "deleteRequest",
            "createFolder",
            "updateFolder",
            "deleteFolder",
            "createUserType",
            "updateUserType",
            "deleteUserType",
            "authState",
            "setToken",
            "forgetToken",
            "login",
            "discoverRoutes",
            "oidcDiscovery",
            "send",
            "nativeSections",
            "nativeSection",
            "nativeResponse",
            "nativeUsers",
            "nativeWidget",
            "nativeOp",
            "nativeProjects",
        ]
    }

    fn sections(&self) -> Vec<Section> {
        vec![
            Section {
                key: "httpSections".into(),
                empty: Some(json!([])),
                id_field: Some("id".into()),
                validate: Some(Arc::new(validate_sections)),
                ..Default::default()
            },
            Section {
                key: "httpBrowser".into(),
                empty: Some(json!({})),
                local: Some(true),
                normalize: Some(Arc::new(|v: Value| match &v {
                    Value::Object(m) => {
                        if js::truthy(m.get("path")) {
                            json!({ "path": m["path"] })
                        } else {
                            json!({})
                        }
                    }
                    _ => v,
                })),
                validate: Some(Arc::new(|v: &Value, _: &Map<String, Value>| {
                    let Some(m) = v.as_object() else {
                        return Err(cfg_err("browser_invalid", json!({})));
                    };
                    if m.get("path").is_some() && !valid_browser_path(&m["path"]) {
                        return Err(cfg_err("browser_invalid", json!({})));
                    }
                    Ok(())
                })),
                ..Default::default()
            },
        ]
    }

    fn services(&self) -> &'static [Service] {
        &[
            Service {
                name: "tokens",
                is_async: false,
            },
            Service {
                name: "token",
                is_async: false,
            },
        ]
    }

    fn has_project_links(&self) -> bool {
        true
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.0.route(handler, req)
    }

    fn service(&self, name: &str, args: &[Value]) -> Result<Value> {
        match name {
            "tokens" => Ok(self.0.tokens()),
            "token" => self.0.token(args.first(), args.get(1)),
            _ => Err(Error::internal(format!("servizio sconosciuto: {name}"))),
        }
    }

    fn project_links(&self, project: &Value) -> Vec<Value> {
        self.0
            .sections()
            .iter()
            .filter(|s| get(s, "projectId").is_some() && get(s, "projectId") == project.get("id"))
            .map(|s| json!({ "key": "links.section", "params": { "name": s.get("label") } }))
            .collect()
    }

    fn shutdown(&self) {
        self.0.auth.shutdown();
    }

    fn vault_lock(&self) {
        self.0.auth.forget_all();
    }

    fn vault_reset(&self, cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        let list = cfg
            .get("httpSections")
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .unwrap_or(json!([]));
        let mut m = Map::new();
        m.insert("httpSections".into(), map_secrets(&list, &|_| Value::Null));
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_iso() {
        assert_eq!(
            parse_date("2030-01-01T00:00:00.000Z"),
            Some(1_893_456_000_000.0)
        );
        assert_eq!(parse_date("2030-01-01"), Some(1_893_456_000_000.0));
        assert_eq!(
            parse_date("2030-01-01T01:00:00+01:00"),
            Some(1_893_456_000_000.0)
        );
        assert_eq!(parse_date("1969-12-31T23:59:59.5Z"), Some(-500.0));
        assert_eq!(parse_date("2030-02-30"), None);
        assert_eq!(parse_date("ieri"), None);
    }
}
