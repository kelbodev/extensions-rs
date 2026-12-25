//! Angular CLI senza processi (`angular.js` di Kelbo 2): workspace (angular.json), collezioni di
//! schematic installate, campi del form dallo schema.json di uno schematic, validazione dei
//! valori, argomenti di "ng" e lettura del suo output. Tutto sincrono e senza effetti.

use kelbo_ext::{Error, Map, Result, Value, js, json};
use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

const MAX_TEXT: usize = 300;
const MAX_ITEMS: usize = 30;
pub const DEFAULT_COLLECTION: &str = "@schematics/angular";

/// `\s` di JavaScript (diverso da quello di Rust: niente U+0085, sì U+FEFF)
const S: &str = r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";
const NS: &str = r"[^\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";

fn re(pattern: &str) -> Regex {
    Regex::new(&pattern.replace("\\s", S).replace("\\S", NS)).expect("regex")
}

static NAME_SEGMENT: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_$][A-Za-z0-9_.$-]*$"));
static OPTION_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z][A-Za-z0-9-]*$"));
static PROJECT_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9@._/-]{1,100}$"));
pub static COLLECTION_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(@[a-z0-9-~][a-z0-9-._~]*/)?[a-z0-9-~][a-z0-9-._~]*$"));
pub static SCHEMATIC_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._-]*$"));
/// pacchetto per ng add: nome npm con versione o tag facoltativi (@angular/material@19, lodash@^4)
static PACKAGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(@[a-z0-9-~][a-z0-9-._~]*/)?[a-z0-9-~][a-z0-9-._~]*(@[A-Za-z0-9.^~<>=*+-]{1,50})?$")
});
static SELECTOR_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[a-zA-Z][.0-9a-zA-Z]*(-[a-zA-Z0-9][.0-9a-zA-Z]*)*$"));
static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b\[[0-9;?]*[A-Za-z]"));
static TRAILING_COMMA: LazyLock<Regex> = LazyLock::new(|| re(r",(\s*[}\]])"));
static CHANGE_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(CREATE|UPDATE|DELETE|RENAME)\s+(.+?)(?:\s+\((\d+) bytes\))?\s*$"));
static CONFLICT_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)merge conflicted on path "/?([^"]+)""#));
static EXISTS_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)ERROR!\s+/?(\S+)\s+already exists"));
static NOTHING_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)Nothing to be done"));
static UPDATE_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*(\S+)\s+(\S+)\s+->\s+(\S+)\s+ng update\s+(.+?)\s*$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static FLAG_RE: LazyLock<Regex> = LazyLock::new(|| re(r"([a-z0-9])([A-Z])"));
static VERSION_TAIL: LazyLock<Regex> = LazyLock::new(|| re(r"(.)@.*$"));
static LINE_END: LazyLock<Regex> = LazyLock::new(|| re(r"\r?\n"));
static DRIVE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z]:"));
static CONTROL_RE: LazyLock<Regex> = LazyLock::new(|| re(r"[\x00-\x1f\x7f]"));

/// Errore di una regola (`AngularError` di Kelbo 2): 400 con il nome del catalogo
pub fn fail<T>(name: &str, params: Value) -> Result<T> {
    Err(Error::new(400, name, params))
}

// ---- percorsi come path.join / path.resolve ----

/// Percorso senza "." e con ".." risolti (`path.normalize`)
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path.resolve(base, rel)`
pub fn resolve(base: &Path, rel: &str) -> PathBuf {
    normalize(&base.join(rel))
}

/// `path.join(dir, ...parts)`
pub fn join(dir: &Path, parts: &[&str]) -> PathBuf {
    let mut p = dir.to_path_buf();
    for x in parts.iter().filter(|x| !x.is_empty()) {
        p.push(x.trim_start_matches('/'));
    }
    normalize(&p)
}

/// `file.startsWith(dir + path.sep)`
fn inside(file: &Path, dir: &Path) -> bool {
    file != dir && file.starts_with(dir)
}

fn node_modules(dir: &Path, pkg: &str) -> PathBuf {
    let mut parts = vec!["node_modules"];
    parts.extend(pkg.split('/'));
    join(dir, &parts)
}

// ---- JSON ----

pub fn read_json(file: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str(&text).ok()
}

/// angular.json può avere commenti (lo legge anche la CLI): via quelli di riga e di blocco fuori
/// dalle stringhe, e le virgole prima di una chiusura
pub fn read_jsonc(file: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(file).ok()?;
    if let Ok(v) = serde_json::from_str(&text) {
        return Some(v);
    }
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut s = false;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if s {
            out.push(ch);
            if ch == '\\' {
                i += 1;
                if let Some(n) = c.get(i) {
                    out.push(*n);
                }
            } else if ch == '"' {
                s = false;
            }
        } else if ch == '"' {
            s = true;
            out.push(ch);
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            out.push('\n');
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 1;
        } else {
            out.push(ch);
        }
        i += 1;
    }
    serde_json::from_str(&TRAILING_COMMA.replace_all(&out, "$1")).ok()
}

/// `JSON.stringify(v)` (i numeri come in JavaScript: 1.0 → 1)
pub fn js_json(v: &Value) -> String {
    fn norm(v: &Value) -> Value {
        match v {
            Value::Number(n) if n.is_f64() => js::num(n.as_f64().unwrap_or(0.0)),
            Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
            Value::Object(m) => {
                Value::Object(m.iter().map(|(k, v)| (k.clone(), norm(v))).collect())
            }
            other => other.clone(),
        }
    }
    serde_json::to_string(&norm(v)).unwrap_or_default()
}

fn obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

/// `x || null`
fn or_null(v: Option<&Value>) -> Value {
    v.filter(|v| js::truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null)
}

fn version_of(dir: &Path, pkg: &str) -> Value {
    or_null(
        read_json(&node_modules(dir, pkg).join("package.json"))
            .as_ref()
            .and_then(|p| p.get("version")),
    )
}

// ---- workspace ----

#[derive(Clone, Debug)]
pub struct Project {
    pub name: String,
    pub library: bool,
    pub root: String,
    pub source_root: Option<String>,
    pub prefix: Option<String>,
    pub schematics: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub projects: Vec<Project>,
    pub default_project: Value,
    pub defaults: Map<String, Value>,
    pub cli: Value,
    pub core: Value,
    pub node_modules: bool,
    pub installed: bool,
    pub ng_bin: Option<PathBuf>,
}

pub fn workspace(dir: &Path) -> Result<Workspace> {
    let ws = read_jsonc(&dir.join("angular.json"));
    let Some(ws) = ws.as_ref().and_then(Value::as_object) else {
        return fail("workspace_invalid", json!({}));
    };
    let string = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let projects: Vec<Project> = obj(ws.get("projects"))
        .into_iter()
        .flatten()
        .map(|(name, p)| Project {
            name: name.clone(),
            library: p.get("projectType").and_then(Value::as_str) == Some("library"),
            root: string(p.get("root")).unwrap_or_default(),
            source_root: string(p.get("sourceRoot")),
            prefix: string(p.get("prefix")),
            schematics: obj(p.get("schematics")).cloned().unwrap_or_default(),
        })
        .collect();
    let cli_pkg = read_json(&join(
        dir,
        &["node_modules", "@angular", "cli", "package.json"],
    ));
    let bin = cli_pkg.as_ref().and_then(|c| match c.get("bin") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(b) => b.get("ng").and_then(Value::as_str).map(str::to_string),
        None => None,
    });
    let ng_bin = bin
        .filter(|b| !b.is_empty())
        .map(|b| join(dir, &["node_modules", "@angular", "cli", &b]));
    let apps: Vec<&Project> = projects.iter().filter(|p| !p.library).collect();
    let default_project = match ws.get("defaultProject") {
        Some(Value::String(s)) => json!(s),
        _ if apps.len() == 1 => json!(apps[0].name),
        _ => projects
            .first()
            .filter(|p| !p.name.is_empty())
            .map_or(Value::Null, |p| json!(p.name)),
    };
    Ok(Workspace {
        default_project,
        defaults: obj(ws.get("schematics")).cloned().unwrap_or_default(),
        cli: or_null(cli_pkg.as_ref().and_then(|c| c.get("version"))),
        core: version_of(dir, "@angular/core"),
        node_modules: dir.join("node_modules").exists(),
        installed: ng_bin.as_ref().is_some_and(|b| b.exists()),
        ng_bin,
        projects,
    })
}

/// Valori predefiniti di angular.json per uno schematic: quelli del workspace, poi quelli del
/// progetto
pub fn defaults_for(
    ws: &Workspace,
    project: Option<&Value>,
    collection: &str,
    schematic: &str,
) -> Map<String, Value> {
    let key = format!("{collection}:{schematic}");
    let mut out = obj(ws.defaults.get(&key)).cloned().unwrap_or_default();
    let p = ws
        .projects
        .iter()
        .find(|p| project.and_then(Value::as_str) == Some(p.name.as_str()));
    if let Some(m) = p.and_then(|p| obj(p.schematics.get(&key))) {
        for (k, v) in m {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// Cartella in cui la CLI genera per un progetto del workspace (come buildDefaultPath della
/// CLI): <root>/<sourceRoot>/app per le applicazioni, …/lib per le librerie
pub fn default_path(p: &Project) -> String {
    let clean = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let root = clean(&p.root);
    let source = match p.source_root.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => clean(s),
        None => clean(&format!(
            "{}src",
            if root.is_empty() {
                String::new()
            } else {
                format!("{root}/")
            }
        )),
    };
    format!("{source}/{}", if p.library { "lib" } else { "app" })
}

// ---- collezioni ----

/// Pacchetti del progetto con schematic: @schematics/angular per primo, poi quelli fra le
/// dipendenze di package.json che hanno il campo "schematics"
pub fn collection_names(dir: &Path) -> Vec<String> {
    let pkg = read_json(&dir.join("package.json"));
    let mut deps: Vec<String> = Vec::new();
    for k in ["dependencies", "devDependencies"] {
        for name in obj(pkg.as_ref().and_then(|p| p.get(k)))
            .into_iter()
            .flat_map(|m| m.keys())
        {
            if !deps.contains(name) && COLLECTION_RE.is_match(name) {
                deps.push(name.clone());
            }
        }
    }
    deps.sort();
    let mut names = Vec::new();
    if join(
        dir,
        &["node_modules", "@schematics", "angular", "collection.json"],
    )
    .exists()
    {
        names.push(DEFAULT_COLLECTION.to_string());
    }
    for n in deps {
        if n == DEFAULT_COLLECTION {
            continue;
        }
        let meta = read_json(&node_modules(dir, &n).join("package.json"));
        if meta
            .as_ref()
            .and_then(|m| m.get("schematics"))
            .is_some_and(Value::is_string)
        {
            names.push(n);
        }
    }
    names
}

/// File collection.json di un pacchetto installato e cartella del pacchetto (None se non c'è o
/// esce dal pacchetto)
pub fn collection_file(dir: &Path, name: &str) -> Option<(PathBuf, PathBuf)> {
    if !COLLECTION_RE.is_match(name) {
        return None;
    }
    let pkg_dir = node_modules(dir, name);
    let meta = read_json(&pkg_dir.join("package.json"))?;
    let rel = meta.get("schematics")?.as_str()?;
    let file = resolve(&pkg_dir, rel);
    (inside(&file, &pkg_dir) && file.exists()).then_some((file, pkg_dir))
}

#[derive(Clone, Debug)]
pub struct Schematic {
    pub name: String,
    pub description: String,
    pub aliases: Vec<String>,
    pub schema_file: Option<PathBuf>,
}

impl Schematic {
    /// `{ name, description, aliases }` (senza il file dello schema)
    pub fn public(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        m.insert("description".into(), json!(self.description));
        m.insert("aliases".into(), json!(self.aliases));
        m
    }
}

/// Schematic visibili di una collezione (via quelli nascosti, privati e "ng-new"/"workspace")
pub fn schematics_of(dir: &Path, name: &str) -> Vec<Schematic> {
    let Some((file, pkg_dir)) = collection_file(dir, name) else {
        return vec![];
    };
    let data = read_json(&file);
    let Some(list) = obj(data.as_ref().and_then(|d| d.get("schematics"))) else {
        return vec![];
    };
    let base = file.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out: Vec<Schematic> = list
        .iter()
        .filter(|(n, s)| {
            s.is_object()
                && !js::truthy(s.get("hidden"))
                && !js::truthy(s.get("private"))
                && !n.starts_with("private-")
                && !["ng-new", "workspace"].contains(&n.as_str())
                && SCHEMATIC_RE.is_match(n)
        })
        .map(|(n, s)| {
            let schema_file = s
                .get("schema")
                .and_then(Value::as_str)
                .map(|f| resolve(&base, f));
            Schematic {
                name: n.clone(),
                description: s
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                aliases: s
                    .get("aliases")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                // lo schema resta dentro il pacchetto
                schema_file: schema_file.filter(|f| inside(f, &pkg_dir)),
            }
        })
        .collect();
    out.sort_by(|a, b| js::locale_compare(&a.name, &b.name));
    out
}

// ---- campi del form da schema.json ----

/// `{ positional, fields, pathOption, projectOption }`: pathOption è l'opzione della cartella
/// (path, $default workingDirectory), projectOption quella del progetto del workspace
/// ($default projectName). Esclusi: project, path e workingDirectory, invisibili e deprecati
#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub positional: Option<Value>,
    pub fields: Vec<Value>,
    pub path_option: Option<String>,
    pub project_option: Option<String>,
}

impl Schema {
    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(
            "positional".into(),
            self.positional.clone().unwrap_or(Value::Null),
        );
        m.insert("fields".into(), Value::Array(self.fields.clone()));
        m.insert("pathOption".into(), json!(self.path_option));
        m.insert("projectOption".into(), json!(self.project_option));
        m
    }
}

fn prompt_text(p: Option<&Value>) -> Option<String> {
    match p {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(m)) => m.get("message").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
    .filter(|s| !s.is_empty())
}

const TYPES: [&str; 7] = [
    "boolean", "string", "number", "integer", "enum", "list", "strings",
];

pub fn fields_of(schema: &Value) -> Schema {
    let empty = Map::new();
    let props = obj(schema.get("properties")).unwrap_or(&empty);
    let required: Vec<&Value> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let mut out = Schema::default();
    for (name, p) in props {
        if !p.is_object() || !OPTION_RE.is_match(name) {
            continue;
        }
        let dflt = p.get("$default");
        let source = dflt.and_then(|d| d.get("$source"));
        let src = source.and_then(Value::as_str);
        if src == Some("workingDirectory")
            && p.get("type").and_then(Value::as_str) == Some("string")
        {
            out.path_option = Some(name.clone());
        }
        if src == Some("projectName") {
            out.project_option = Some(name.clone());
        }
        if matches!(src, Some("projectName" | "workingDirectory")) {
            continue;
        }
        if p.get("visible") == Some(&Value::Bool(false))
            || p.get("hidden") == Some(&Value::Bool(true))
            || js::truthy(p.get("x-deprecated"))
        {
            continue;
        }
        let mut ty: Option<Value> = p.get("type").cloned();
        let mut choices: Option<Vec<String>> = None;
        let items = p.get("items");
        let is_array_type = ty.as_ref().and_then(Value::as_str) == Some("array");
        match p.get("enum") {
            Some(Value::Array(e)) if e.iter().all(|v| v.is_string() || v.is_number()) => {
                ty = Some(json!("enum"));
                choices = Some(e.iter().map(|v| js::string(Some(v))).collect());
            }
            _ => {
                if let (true, Some(Value::Array(e))) =
                    (is_array_type, items.and_then(|i| i.get("enum")))
                {
                    ty = Some(json!("list"));
                    choices = Some(e.iter().map(|v| js::string_or_undefined(Some(v))).collect());
                } else if is_array_type
                    && items.and_then(|i| i.get("type")).and_then(Value::as_str) == Some("string")
                {
                    ty = Some(json!("strings"));
                }
            }
        }
        if let Some(Value::Array(t)) = &ty {
            ty = if t.iter().any(|x| x == "boolean") {
                Some(json!("boolean"))
            } else {
                t.iter().find(|x| *x != "null").cloned()
            };
        }
        let Some(ty) = ty
            .as_ref()
            .and_then(Value::as_str)
            .filter(|t| TYPES.contains(t))
        else {
            continue;
        };
        let mut f = Map::new();
        f.insert("name".into(), json!(name));
        f.insert("type".into(), json!(ty));
        if let Some(c) = &choices {
            f.insert("choices".into(), json!(c));
        }
        if let Some(d) = p.get("default") {
            f.insert("default".into(), d.clone());
        }
        f.insert("label".into(), json!(prompt_text(p.get("x-prompt"))));
        f.insert(
            "description".into(),
            json!(p.get("description").and_then(Value::as_str).unwrap_or("")),
        );
        let req = required.iter().any(|r| r.as_str() == Some(name));
        f.insert("required".into(), json!(req));
        if let Some(fmt) = p.get("format").and_then(Value::as_str) {
            f.insert("format".into(), json!(fmt));
        }
        match p.get("aliases") {
            Some(Value::Array(a)) => {
                f.insert(
                    "aliases".into(),
                    json!(a.iter().filter(|x| x.is_string()).collect::<Vec<_>>()),
                );
            }
            _ if js::truthy(p.get("alias")) => {
                f.insert("aliases".into(), json!([js::string(p.get("alias"))]));
            }
            _ => {}
        }
        let index_zero = match dflt.and_then(|d| d.get("index")) {
            None | Some(Value::Null) => true,
            Some(v) => v.as_f64() == Some(0.0),
        };
        if src == Some("argv") && index_zero {
            let mut pos = f.clone();
            pos.insert(
                "required".into(),
                json!(req || js::truthy(p.get("x-prompt"))),
            );
            out.positional = Some(Value::Object(pos));
        } else {
            out.fields.push(Value::Object(f));
        }
    }
    out
}

pub fn read_schema(file: Option<&Path>) -> Schema {
    match file.and_then(read_json) {
        Some(v) if v.is_object() => fields_of(&v),
        _ => Schema::default(),
    }
}

// ---- cartelle ----

/// Cartella scelta (relativa al workspace, anche nuova): segmenti come i nomi, niente ".." né
/// assoluti
pub fn check_folder(value: &Value) -> Result<String> {
    let Value::String(raw) = value else {
        return fail(
            "folder_invalid",
            json!({ "folder": js::string(Some(value)) }),
        );
    };
    let v = js::trim(raw).replace('\\', "/");
    let v = v
        .strip_prefix("./")
        .unwrap_or(&v)
        .trim_end_matches('/')
        .to_string();
    let bad = v.is_empty()
        || js::length(&v) > 300
        || v.starts_with('/')
        || DRIVE_RE.is_match(&v)
        || v.split('/')
            .any(|x| !NAME_SEGMENT.is_match(x) || x == ".." || x == ".");
    if bad {
        return fail("folder_invalid", json!({ "folder": raw }));
    }
    Ok(v)
}

const SKIP_DIRS: [&str; 6] = ["node_modules", "dist", "out-tsc", "coverage", "tmp", "e2e"];

/// Cartelle del workspace sotto le radici dei sorgenti dei progetti (src, projects/x/src…):
/// percorsi relativi, senza nascoste, node_modules e cartelle di build
pub fn folders(dir: &Path, ws: &Workspace) -> Vec<String> {
    const MAX: usize = 1000;
    const DEPTH: usize = 8;
    let mut roots: Vec<String> = Vec::new();
    for p in &ws.projects {
        let r = match p.source_root.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => format!(
                "{}src",
                if p.root.is_empty() {
                    String::new()
                } else {
                    format!("{}/", p.root.trim_end_matches('/'))
                }
            ),
        };
        let r = r.replace('\\', "/").trim_end_matches('/').to_string();
        if !roots.contains(&r) {
            roots.push(r);
        }
    }
    fn walk(dir: &Path, rel: &str, level: usize, out: &mut Vec<String>) {
        if out.len() >= MAX || level > DEPTH {
            return;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        let Ok(read) = std::fs::read_dir(join(dir, &parts)) else {
            return;
        };
        out.push(rel.to_string());
        let mut entries: Vec<(String, bool)> = read
            .filter_map(|e| e.ok())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().to_string(),
                    e.file_type().is_ok_and(|t| t.is_dir()),
                )
            })
            .collect();
        entries.sort_by(|a, b| js::locale_compare(&a.0, &b.0));
        for (name, is_dir) in entries {
            if !is_dir
                || name.starts_with('.')
                || SKIP_DIRS.contains(&name.as_str())
                || !NAME_SEGMENT.is_match(&name)
            {
                continue;
            }
            walk(dir, &format!("{rel}/{name}"), level + 1, out);
        }
    }
    let mut out = Vec::new();
    for r in roots {
        if !r.is_empty() && !r.split('/').any(|x| x == "..") {
            walk(dir, &r, 0, &mut out);
        }
    }
    out
}

// ---- validazione e argomenti ----

fn is_text(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| js::length(s) <= MAX_TEXT && !CONTROL_RE.is_match(s))
}

/// Nome con percorso facoltativo (features/orders/order-list): segmenti senza "..", né
/// assoluto, né opzione ("-…")
pub fn check_name(value: &Value) -> Result<String> {
    let raw = match value {
        Value::String(s) if !js::trim(s).is_empty() => s,
        _ => return fail("name_required", json!({})),
    };
    let v = js::trim(raw).replace('\\', "/");
    if js::length(&v) > 200
        || v.starts_with('/')
        || v.starts_with('-')
        || v.split('/')
            .any(|s| !NAME_SEGMENT.is_match(s) || s == ".." || s == ".")
    {
        return fail("name_invalid", json!({ "name": raw }));
    }
    Ok(v)
}

fn choices(field: &Value) -> Vec<&str> {
    field["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Valore di un campo validato (i numeri come in JavaScript)
pub fn check_value(field: &Value, value: &Value) -> Result<Value> {
    let bad = || fail("option_invalid", json!({ "option": field["name"] }));
    let num = |n: &serde_json::Number| js::num(n.as_f64().unwrap_or(0.0));
    match field["type"].as_str().unwrap_or("") {
        "boolean" => match value {
            Value::Bool(_) => Ok(value.clone()),
            _ => bad(),
        },
        "number" => match value {
            Value::Number(n) => Ok(num(n)),
            _ => bad(),
        },
        "integer" => match value {
            Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0) => Ok(num(n)),
            _ => bad(),
        },
        "enum" => {
            let s = js::string_or_undefined(Some(value));
            if choices(field).contains(&s.as_str()) {
                Ok(json!(s))
            } else {
                bad()
            }
        }
        "list" => {
            let Some(a) = value.as_array().filter(|a| a.len() <= MAX_ITEMS) else {
                return bad();
            };
            let c = choices(field);
            let strs: Vec<String> = a.iter().map(|x| js::string_or_undefined(Some(x))).collect();
            if !strs.iter().all(|s| c.contains(&s.as_str())) {
                return bad();
            }
            let mut out: Vec<String> = Vec::new();
            for s in strs {
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            Ok(json!(out))
        }
        "strings" => {
            let Some(a) = value.as_array().filter(|a| a.len() <= MAX_ITEMS) else {
                return bad();
            };
            if !a.iter().all(|x| {
                is_text(x)
                    && x.as_str()
                        .is_some_and(|s| !js::trim(s).is_empty() && !s.starts_with('-'))
            }) {
                return bad();
            }
            Ok(json!(
                a.iter()
                    .map(|x| js::trim(x.as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
            ))
        }
        _ => {
            if !is_text(value) {
                return bad();
            }
            let s = value.as_str().unwrap_or("");
            if field["format"] == "html-selector" && !s.is_empty() && !SELECTOR_RE.is_match(s) {
                return bad();
            }
            Ok(value.clone())
        }
    }
}

/// Nome dell'opzione sulla riga di comando: kebab-case (skipTests → --skip-tests)
pub fn flag(name: &str) -> String {
    FLAG_RE.replace_all(name, "$1-$2").to_lowercase()
}

/// Opzione → argomenti: --x / --no-x, --x=valore, una volta per elemento delle liste
pub fn option_args(field: &Value, value: &Value) -> Vec<String> {
    let f = flag(field["name"].as_str().unwrap_or(""));
    if field["type"] == "boolean" {
        return vec![if js::truthy(Some(value)) {
            format!("--{f}")
        } else {
            format!("--no-{f}")
        }];
    }
    if let Value::Array(a) = value {
        return a
            .iter()
            .map(|v| format!("--{f}={}", js::string(Some(v))))
            .collect();
    }
    vec![format!("--{f}={}", js::string(Some(value)))]
}

/// `x !== undefined && x !== null && x !== ''`
fn present(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null() && v.as_str() != Some(""))
}

pub struct GenerateInput<'a> {
    pub collection: &'a str,
    pub schematic: &'a str,
    pub schema: &'a Schema,
    pub project: Option<&'a Value>,
    pub projects: Vec<String>,
    pub name: Option<&'a Value>,
    pub options: &'a Value,
    pub defaults: &'a Map<String, Value>,
    pub folder: Option<&'a Value>,
    pub base_folder: Option<String>,
}

/// Argomenti di "ng generate": solo le opzioni diverse dal predefinito (schema + angular.json),
/// che la CLI applica già da sola → (args, options validate da ricordare)
pub fn generate_args(g: GenerateInput) -> Result<(Vec<String>, Map<String, Value>)> {
    if !COLLECTION_RE.is_match(g.collection) {
        return fail("collection_invalid", json!({}));
    }
    if !SCHEMATIC_RE.is_match(g.schematic) {
        return fail("schematic_invalid", json!({}));
    }
    let Some(options) = g.options.as_object() else {
        return fail("options_invalid", json!({}));
    };
    let mut args = vec![
        "generate".to_string(),
        format!("{}:{}", g.collection, g.schematic),
    ];
    if let Some(pos) = &g.schema.positional {
        let name = present(g.name);
        if name.is_none() && pos["required"] == true {
            return fail("name_required", json!({}));
        }
        if let Some(name) = name {
            if pos["type"] == "string" && pos["name"] == "name" {
                args.push(check_name(name)?);
            } else {
                let given = if pos["type"] == "boolean" {
                    name.clone()
                } else {
                    json!(js::string(Some(name)))
                };
                let v = js::string(Some(&check_value(pos, &given)?));
                if v.starts_with('-') {
                    return fail("option_invalid", json!({ "option": pos["name"] }));
                }
                args.push(v);
            }
        }
    }
    // progetto del workspace: solo per gli schematic che hanno l'opzione (le migrazioni no)
    if let (Some(project), Some(opt)) = (present(g.project), &g.schema.project_option) {
        let s = js::string(Some(project));
        if !PROJECT_RE.is_match(&s)
            || !project
                .as_str()
                .is_some_and(|p| g.projects.iter().any(|x| x == p))
        {
            return fail("project_invalid", json!({ "project": s }));
        }
        args.push(format!("--{}={s}", flag(opt)));
    }
    // cartella diversa da quella predefinita del progetto: --path (solo se lo schematic ce l'ha)
    if let Some(folder) = present(g.folder) {
        let f = check_folder(folder)?;
        let Some(opt) = &g.schema.path_option else {
            return fail("folder_unsupported", json!({}));
        };
        if Some(&f) != g.base_folder.as_ref() {
            args.push(format!("--{opt}={f}"));
        }
    }
    let mut chosen = Map::new();
    for (key, raw) in options {
        let Some(field) = g.schema.fields.iter().find(|f| f["name"] == key.as_str()) else {
            return fail("option_unknown", json!({ "option": key }));
        };
        if present(Some(raw)).is_none() {
            continue;
        }
        let value = check_value(field, raw)?;
        let def = if g.defaults.contains_key(key) {
            g.defaults.get(key)
        } else {
            field.get("default")
        };
        let same = def.is_some_and(|d| js_json(d) == js_json(&value));
        if same || (field["type"] == "boolean" && !js::truthy(Some(&value)) && def.is_none()) {
            continue;
        }
        args.extend(option_args(field, &value));
        chosen.insert(key.clone(), value);
    }
    Ok((args, chosen))
}

// ---- output di ng ----

pub fn strip_ansi(s: &str) -> String {
    ANSI_RE.replace_all(s, "").to_string()
}

/// Righe CREATE/UPDATE/DELETE/RENAME e conflitti → `{ files, conflicts, nothing }`
pub fn parse_changes(text: &str, dir: Option<&Path>) -> Map<String, Value> {
    let clean = strip_ansi(text);
    let mut files: Vec<Map<String, Value>> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    for line in LINE_END.split(&clean) {
        if let Some(m) = CHANGE_RE.captures(js::trim(line)) {
            let mut f = Map::new();
            f.insert("action".into(), json!(m[1].to_lowercase()));
            f.insert("path".into(), json!(&m[2]));
            if let Some(b) = m.get(3) {
                f.insert(
                    "bytes".into(),
                    js::num(b.as_str().parse::<f64>().unwrap_or(0.0)),
                );
            }
            files.push(f);
            continue;
        }
        if let Some(m) = CONFLICT_RE
            .captures(line)
            .or_else(|| EXISTS_RE.captures(line))
        {
            let c = m[1].to_string();
            if !conflicts.contains(&c) {
                conflicts.push(c);
            }
        }
    }
    if let Some(dir) = dir {
        for f in files.iter_mut() {
            let path = f["path"].as_str().unwrap_or("").to_string();
            if f["action"] == "create" && join(dir, &path.split('/').collect::<Vec<_>>()).exists() {
                f.insert("exists".into(), json!(true));
            }
        }
    }
    for c in &conflicts {
        match files.iter_mut().find(|x| x["path"] == c.as_str()) {
            Some(f) => {
                f.insert("conflict".into(), json!(true));
            }
            None => {
                let mut f = Map::new();
                f.insert("action".into(), json!("update"));
                f.insert("path".into(), json!(c));
                f.insert("conflict".into(), json!(true));
                files.push(f);
            }
        }
    }
    let mut out = Map::new();
    out.insert("files".into(), json!(files));
    out.insert("conflicts".into(), json!(conflicts));
    out.insert("nothing".into(), json!(NOTHING_RE.is_match(&clean)));
    out
}

/// Tabella di "ng update" senza argomenti → `[{ name, current, latest, target }]`
pub fn parse_updates(text: &str) -> Vec<Value> {
    let clean = strip_ansi(text);
    let mut out = Vec::new();
    for line in LINE_END.split(&clean) {
        let Some(m) = UPDATE_RE.captures(line) else {
            continue;
        };
        let target = SPACES.split(&m[4]).next().unwrap_or("").to_string();
        if PACKAGE_RE.is_match(&target) {
            out.push(json!({ "name": &m[1], "current": &m[2], "latest": &m[3], "target": target }));
        }
    }
    out
}

pub fn check_package(value: Option<&Value>) -> Result<String> {
    match value {
        Some(Value::String(s)) if PACKAGE_RE.is_match(js::trim(s)) => Ok(js::trim(s).to_string()),
        v => fail("package_invalid", json!({ "package": js::string(v) })),
    }
}

/// senza versione o tag
pub fn package_name(pkg: &str) -> String {
    VERSION_TAIL.replace(pkg, "$1").to_string()
}

/// `JSON.stringify(a)` con `/[\s"'\\]/`: gli argomenti mostrati nella riga di comando
pub fn needs_quotes(a: &str) -> bool {
    a.chars().any(|c| {
        c == '"'
            || c == '\''
            || c == '\\'
            || c == '\u{feff}'
            || (c.is_whitespace() && c != '\u{85}')
    })
}

/// `text.slice(-n)` (unità UTF-16 come in JavaScript)
pub fn tail(text: &str, n: usize) -> String {
    let total = js::length(text);
    if total <= n {
        return text.to_string();
    }
    let mut skip = total - n;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if skip == 0 {
            start = i;
            break;
        }
        skip = skip.saturating_sub(c.len_utf16());
        start = i + c.len_utf8();
    }
    text[start..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regole_come_in_javascript() {
        assert_eq!(flag("skipTests"), "skip-tests");
        assert_eq!(flag("aBcD"), "a-bc-d");
        assert_eq!(package_name("@angular/material@19"), "@angular/material");
        assert_eq!(package_name("lodash"), "lodash");
        for ok in [
            "@angular/material",
            "@ngrx/store@19",
            "lodash@^4.17.0",
            "tailwindcss@latest",
        ] {
            assert_eq!(check_package(Some(&json!(ok))).unwrap(), ok);
        }
        for bad in ["--registry=x", "a b", "@x", "pkg@1;rm", ""] {
            assert!(check_package(Some(&json!(bad))).is_err(), "{bad}");
        }
        assert_eq!(check_name(&json!(" a\\b ")).unwrap(), "a/b");
        assert!(check_name(&json!("../x")).is_err());
        assert_eq!(check_folder(&json!("./src/x/")).unwrap(), "src/x");
        assert!(check_folder(&json!("C:/x")).is_err());
        assert_eq!(tail("abc😀", 2), "😀");
        assert_eq!(tail("abc", 5), "abc");
    }

    #[test]
    fn output_di_ng() {
        let out = "\x1b[32mCREATE\x1b[39m src/app/a/a.ts (201 bytes)\nUPDATE angular.json (2615 bytes)\nA merge conflicted on path \"/src/app/b/b.ts\".\n";
        let r = parse_changes(out, None);
        assert_eq!(
            serde_json::to_string(&r["files"]).unwrap(),
            r#"[{"action":"create","path":"src/app/a/a.ts","bytes":201},{"action":"update","path":"angular.json","bytes":2615},{"action":"update","path":"src/app/b/b.ts","conflict":true}]"#
        );
        assert_eq!(
            parse_changes("Nothing to be done.\n", None)["nothing"],
            true
        );
        assert_eq!(
            parse_updates(
                "      @angular/cli                 20.3.43 -> 21.2.9        ng update @angular/cli@21\n"
            ),
            vec![
                json!({ "name": "@angular/cli", "current": "20.3.43", "latest": "21.2.9", "target": "@angular/cli@21" })
            ]
        );
    }

    #[test]
    fn jsonc() {
        let dir = std::env::temp_dir().join(format!("kelbo-ng-jsonc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.json");
        std::fs::write(&f, "{\n // c\n \"a\": \"x // y\", /* b */ \"b\": [1,],\n}").unwrap();
        assert_eq!(read_jsonc(&f), Some(json!({ "a": "x // y", "b": [1] })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
