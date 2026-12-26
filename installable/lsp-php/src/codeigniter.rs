//! CodeIgniter per Intelephense (riscrittura di `codeigniter.js`): riconosce la versione del
//! progetto e scrive le dichiarazioni che mancano al language server per le parti "magiche" del
//! framework.
//! - CodeIgniter 3: modelli, librerie e classi del core sono proprietà di $this create a runtime
//!   ($this->load->model('user_model'); $this->user_model->find()): uno stub ridichiara
//!   CI_Controller e CI_Model con un @property per ognuno (Intelephense unisce le due
//!   dichiarazioni della classe).
//! - CodeIgniter 4: model('UserModel'), service('session') e config('App') con il nome breve
//!   restituiscono una classe scelta a runtime: lo stub ridichiara le tre funzioni con un tipo di
//!   ritorno condizionale per ogni nome del progetto (il nome della classe, ::class, resta
//!   generico).
//!
//! Si leggono solo file del progetto, con limiti di numero e dimensione; nello stub finiscono solo
//! identificatori PHP validi.

use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

const MAX_FILES: usize = 5000;
const MAX_SIZE: u64 = 512 * 1024;
const SKIP_DIRS: [&str; 7] = [
    ".git",
    "node_modules",
    "vendor",
    "cache",
    "logs",
    "writable",
    "third_party",
];

// \w e \d di JavaScript sono solo ASCII
macro_rules! re {
    ($name:ident, $src:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($src).expect("regex"));
    };
}
re!(IDENT, r"^[A-Za-z_][A-Za-z0-9_]*$");
re!(
    FQCN,
    r"^\\?[A-Za-z_][A-Za-z0-9_]*(\\[A-Za-z_][A-Za-z0-9_]*)*$"
);
re!(
    CI_VERSION,
    r#"CI_VERSION['"]?\s*(?:,|=)\s*['"]([0-9]+)\.([0-9]+)[^'"]*['"]"#
);
re!(QUOTED_VERSION, r#"['"]([0-9][^'"]*)['"]"#);
re!(SYSTEM_PATH, r#"\$system_path\s*=\s*['"]([^'"]+)['"]"#);
re!(APP_FOLDER, r#"\$application_folder\s*=\s*['"]([^'"]+)['"]"#);
re!(
    CLASS,
    r"(?m)^\s*(?:abstract\s+|final\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)"
);
re!(NAMESPACE, r"(?m)^\s*namespace\s+([A-Za-z0-9_\\]+)\s*;");
re!(
    SUBCLASS_PREFIX,
    r#"\$config\[\s*['"]subclass_prefix['"]\s*\]\s*=\s*['"]([A-Za-z0-9_]*)['"]"#
);
re!(
    MODEL_CALL,
    r#"->model\(\s*['"]([A-Za-z0-9_/]+)['"]\s*(?:,\s*['"]([A-Za-z0-9_]+)['"])?"#
);
re!(
    LIBRARY_CALL,
    r#"->library\(\s*['"]([A-Za-z0-9_/]+)['"]\s*(?:,\s*[^,)]*,\s*['"]([A-Za-z0-9_]+)['"])?"#
);
re!(
    USE,
    r"(?m)^\s*use\s+([A-Za-z0-9_\\]+)(?:\s+as\s+([A-Za-z0-9_]+))?\s*;"
);
re!(PLAIN_TYPE, r"(?i)^(self|static|object|mixed|null)$");
re!(OBJECT_MIXED, r"(?i)^(object|mixed)$");
// il blocco /** … */ prima del metodo: senza "*/" dentro, come (?:(?!\*\/)[\s\S])* di JavaScript
re!(
    STATIC_FUNCTION,
    r"(?:/\*\*((?:[^*]|\*+[^*/])*\**)\*/\s*)?public\s+static\s+function\s+([A-Za-z0-9_]+)\s*\(([^)]*(?:\([^)]*\)[^)]*)*)\)\s*(?::\s*\??([\\A-Za-z0-9_]+))?"
);
re!(
    SKIP_SERVICE,
    r"^(__|get|set|reset|inject|createRequest|serviceExists|buildServicesCache|discoverServices)"
);
re!(DOC_RETURN, r"@return\s+\??([\\A-Za-z0-9_]+)");

/// Un file del progetto non troppo grande (il testo, anche se non è UTF-8 valido)
fn read(file: &Path, max: u64) -> Option<String> {
    let st = std::fs::metadata(file).ok()?;
    if !st.is_file() || st.len() > max {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn is_dir(dir: &Path) -> bool {
    std::fs::metadata(dir).is_ok_and(|m| m.is_dir())
}

/// I file .php di una cartella, ricorsivo (senza cache, log, vendor…), fino a MAX_FILES in tutto
fn php_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut budget = MAX_FILES;
    walk(dir, &mut out, &mut budget);
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, budget: &mut usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if *budget == 0 {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let full = dir.join(&name);
        if ft.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                walk(&full, out, budget);
            }
        } else if ft.is_file() && name.ends_with(".php") {
            out.push(full);
            *budget -= 1;
        }
    }
}

/// `path.basename(file, '.php')`
fn basename_php(file: &Path) -> String {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.strip_suffix(".php") {
        Some(b) if !b.is_empty() => b.to_string(),
        _ => name,
    }
}

fn first_group(src: Option<&str>, re: &Regex) -> Option<String> {
    re.captures(src?).map(|c| c[1].to_string())
}

/// Versione di CodeIgniter scritta nel file del framework: (major, versione)
fn version_of(file: &Path) -> Option<(u32, String)> {
    let src = read(file, MAX_SIZE)?;
    let m = CI_VERSION.captures(&src)?;
    let major = m[1].parse().ok()?;
    let version = QUOTED_VERSION.captures(&m[0])?[1].to_string();
    Some((major, version))
}

/// Un progetto CodeIgniter
#[derive(Debug, Clone, PartialEq)]
pub struct Ci {
    pub major: u32,
    pub version: String,
    pub base: PathBuf,
    pub system: PathBuf,
    pub app: PathBuf,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn dirname(p: &Path) -> PathBuf {
    p.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map_or_else(|| p.to_path_buf(), Path::to_path_buf)
}

/// `path.resolve(base, p)`: `p` sopra `base`, senza `.` e `..`
fn resolve(base: &Path, p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(p).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Progetto CodeIgniter nella cartella o, partendo dal file, nelle cartelle sopra fino a root
pub fn detect(root: &Path, file: Option<&Path>) -> Option<Ci> {
    let root_s = s(root);
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(file) = file {
        let stop = dirname(root);
        let mut d = dirname(file);
        // d.startsWith(root) && d !== path.dirname(root), sui testi dei percorsi
        while s(&d).starts_with(&root_s) && d != stop {
            dirs.push(d.clone());
            let up = dirname(&d);
            if up == d {
                break;
            }
            d = up;
        }
    }
    if !dirs.iter().any(|d| d == root) {
        dirs.push(root.to_path_buf());
    }
    dirs.iter().find_map(|base| detect_in(base))
}

fn detect_in(base: &Path) -> Option<Ci> {
    // CodeIgniter 4: framework con Composer o nella cartella system
    for sys in [
        base.join("vendor")
            .join("codeigniter4")
            .join("framework")
            .join("system"),
        base.join("system"),
    ] {
        if let Some((4, version)) = version_of(&sys.join("CodeIgniter.php"))
            && is_dir(&base.join("app"))
        {
            return Some(Ci {
                major: 4,
                version,
                base: base.to_path_buf(),
                system: sys,
                app: base.join("app"),
            });
        }
    }
    // CodeIgniter 3: cartelle scritte in index.php ($system_path, $application_folder), poi quelle
    // solite
    let index = read(&base.join("index.php"), MAX_SIZE);
    let sys_name = first_group(index.as_deref(), &SYSTEM_PATH);
    let app_name = first_group(index.as_deref(), &APP_FOLDER);
    let base_s = s(base);
    let inside = |p: &str| {
        let r = resolve(base, p);
        s(&r).starts_with(&base_s).then_some(r)
    };
    let systems: Vec<PathBuf> = [
        sys_name.as_deref().and_then(inside),
        Some(base.join("system")),
        Some(
            base.join("vendor")
                .join("codeigniter")
                .join("framework")
                .join("system"),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    for sys in systems {
        let Some((3, version)) = version_of(&sys.join("core").join("CodeIgniter.php")) else {
            continue;
        };
        let app = app_name
            .as_deref()
            .and_then(inside)
            .unwrap_or_else(|| base.join("application"));
        if is_dir(&app) {
            return Some(Ci {
                major: 3,
                version,
                base: base.to_path_buf(),
                system: sys,
                app,
            });
        }
    }
    None
}

fn class_in(src: Option<&str>) -> Option<String> {
    first_group(src, &CLASS)
}

fn namespace_in(src: Option<&str>) -> String {
    first_group(src, &NAMESPACE).unwrap_or_default()
}

/// Una mappa che tiene l'ordine di inserimento, come `Map` di JavaScript
#[derive(Default, Debug)]
pub struct Ordered(Vec<(String, String)>);

impl Ordered {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
    }
    fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    /// `map.set(k, v)`: sostituisce il valore al suo posto
    fn set(&mut self, k: String, v: String) {
        match self.0.iter_mut().find(|(x, _)| *x == k) {
            Some(e) => e.1 = v,
            None => self.0.push((k, v)),
        }
    }
    fn iter(&self) -> impl DoubleEndedIterator<Item = &(String, String)> {
        self.0.iter()
    }
}

// ---------- CodeIgniter 3 ----------

const CI3_CORE: [(&str, &str); 12] = [
    ("benchmark", "Benchmark"),
    ("hooks", "Hooks"),
    ("config", "Config"),
    ("log", "Log"),
    ("utf8", "Utf8"),
    ("uri", "URI"),
    ("router", "Router"),
    ("output", "Output"),
    ("security", "Security"),
    ("input", "Input"),
    ("lang", "Lang"),
    ("load", "Loader"),
];

/// Proprietà di $this: nome → classe
pub fn ci3_properties(ci: &Ci) -> Ordered {
    let mut props = Ordered::default();
    let set = |props: &mut Ordered, name: &str, cls: &str| {
        if IDENT.is_match(name) && IDENT.is_match(cls) && !props.has(name) {
            props.set(name.to_string(), cls.to_string());
        }
    };
    let config = read(&ci.app.join("config").join("config.php"), MAX_SIZE);
    let prefix = first_group(config.as_deref(), &SUBCLASS_PREFIX).unwrap_or_else(|| "MY_".into());
    let extended = |dir: &str, name: &str| -> Option<String> {
        (!prefix.is_empty()
            && ci
                .app
                .join(dir)
                .join(format!("{prefix}{name}.php"))
                .exists())
        .then(|| format!("{prefix}{name}"))
    };

    for (prop, name) in CI3_CORE {
        let cls = extended("core", name).unwrap_or_else(|| format!("CI_{name}"));
        set(&mut props, prop, &cls);
    }
    if is_dir(&ci.system.join("database")) {
        set(&mut props, "db", "CI_DB_query_builder");
        set(&mut props, "dbforge", "CI_DB_forge");
        set(&mut props, "dbutil", "CI_DB_utility");
    }

    // librerie: quelle dell'applicazione prima di quelle di sistema con lo stesso nome
    let mut libs = Ordered::default(); // nome minuscolo → classe
    for file in php_files(&ci.app.join("libraries")) {
        let base = basename_php(&file);
        if !prefix.is_empty() && base.starts_with(&prefix) {
            continue;
        }
        let cls = class_in(read(&file, MAX_SIZE).as_deref()).unwrap_or_else(|| base.clone());
        let lower = base.to_lowercase();
        if !libs.has(&lower) {
            libs.set(lower, cls);
        }
    }
    let sys_libs = ci.system.join("libraries");
    if let Ok(entries) = std::fs::read_dir(&sys_libs) {
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let n = e.file_name().to_string_lossy().into_owned();
            // file (Email.php) o driver in una cartella con lo stesso nome (Session/Session.php)
            let name = if ft.is_file() && n.ends_with(".php") {
                Some(n[..n.len() - 4].to_string())
            } else if ft.is_dir() && sys_libs.join(&n).join(format!("{n}.php")).exists() {
                Some(n.clone())
            } else {
                None
            };
            let Some(name) = name.filter(|x| !x.is_empty()) else {
                continue;
            };
            if !IDENT.is_match(&name) || libs.has(&name.to_lowercase()) {
                continue;
            }
            let cls = extended("libraries", &name).unwrap_or_else(|| format!("CI_{name}"));
            libs.set(name.to_lowercase(), cls);
        }
    }

    // modelli: per nome del file, minuscolo (l'uso più comune) e com'è scritto
    let mut models = Ordered::default();
    for file in php_files(&ci.app.join("models")) {
        let base = basename_php(&file);
        let Some(cls) = class_in(read(&file, MAX_SIZE).as_deref()) else {
            continue;
        };
        let lower = base.to_lowercase();
        if !models.has(&lower) {
            models.set(lower, cls);
        }
    }
    for (name, cls) in models.iter() {
        set(&mut props, name, cls);
        set(&mut props, cls, cls);
    }
    for (name, cls) in libs.iter() {
        set(&mut props, name, cls);
    }

    // nomi usati nel codice: $this->load->model('admin/User_model', 'users'), ->library('x', null, 'y')
    for file in php_files(&ci.app) {
        let Some(src) = read(&file, MAX_SIZE) else {
            continue;
        };
        if !src.contains("->load->") {
            continue;
        }
        for m in MODEL_CALL.captures_iter(&src) {
            let base = m[1].rsplit('/').next().unwrap_or("").to_string();
            if let Some(cls) = models.get(&base.to_lowercase()) {
                let name = m.get(2).map_or(base.clone(), |x| x.as_str().to_string());
                set(&mut props, &name, cls);
            }
        }
        for m in LIBRARY_CALL.captures_iter(&src) {
            let base = m[1].rsplit('/').next().unwrap_or("").to_string();
            if let Some(cls) = libs.get(&base.to_lowercase()) {
                let name = m
                    .get(2)
                    .map_or_else(|| base.to_lowercase(), |x| x.as_str().to_string());
                set(&mut props, &name, cls);
            }
        }
    }
    props
}

fn ci3_stub(ci: &Ci) -> String {
    let owned = ci3_properties(ci);
    let mut props: Vec<&(String, String)> = owned.iter().collect();
    props.sort_by(|a, b| kelbo_ext::js::locale_compare(&a.0, &b.0));
    let doc = props
        .iter()
        .map(|(name, cls)| format!(" * @property {cls} ${name}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<?php
// Generato da Kelbo (lsp-php) per CodeIgniter {version}: proprietà che CodeIgniter crea a
// runtime, per il language server. Non è usato dal progetto e viene riscritto a ogni avvio.

/**
{doc}
 */
class CI_Controller {{}}

/**
{doc}
 */
class CI_Model {{}}
",
        version = ci.version
    )
}

// ---------- CodeIgniter 4 ----------

/// Classi di una cartella dell'app (senza sottocartelle): nome breve → nome completo
pub fn ci4_classes(dir: &Path) -> Ordered {
    let mut out = Ordered::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let n = e.file_name().to_string_lossy().into_owned();
        if !ft.is_file() || !n.ends_with(".php") {
            continue;
        }
        let src = read(&dir.join(&n), MAX_SIZE);
        let Some(cls) = class_in(src.as_deref()) else {
            continue;
        };
        if cls != n[..n.len() - 4] {
            continue;
        }
        let fq = format!("{}\\{cls}", namespace_in(src.as_deref()));
        let fq = fq.strip_prefix('\\').unwrap_or(&fq).to_string();
        if FQCN.is_match(&fq) {
            out.set(cls, fq);
        }
    }
    out
}

/// Servizi: metodi statici di Services (prima l'app, poi il framework) con il tipo di ritorno,
/// risolto con il namespace e gli use del file
pub fn ci4_services(ci: &Ci) -> Ordered {
    let mut out = Ordered::default();
    for file in [
        ci.app.join("Config").join("Services.php"),
        ci.system.join("Config").join("Services.php"),
    ] {
        let Some(src) = read(&file, 2 * MAX_SIZE) else {
            continue;
        };
        let ns = namespace_in(Some(&src));
        let mut uses = Ordered::default();
        for m in USE.captures_iter(&src) {
            let alias = m.get(2).map_or_else(
                || m[1].rsplit('\\').next().unwrap_or("").to_string(),
                |a| a.as_str().to_string(),
            );
            uses.set(alias, m[1].to_string());
        }
        let resolve_type = |t: Option<&str>| -> Option<String> {
            let t = t.filter(|t| !t.is_empty())?;
            if PLAIN_TYPE.is_match(t) {
                return None;
            }
            if let Some(r) = t.strip_prefix('\\') {
                return Some(r.to_string());
            }
            let mut parts = t.split('\\');
            let head = parts.next().unwrap_or("");
            if let Some(full) = uses.get(head) {
                let mut all = vec![full.to_string()];
                all.extend(parts.map(str::to_string));
                return Some(all.join("\\"));
            }
            Some(if ns.is_empty() {
                t.to_string()
            } else {
                format!("{ns}\\{t}")
            })
        };
        for m in STATIC_FUNCTION.captures_iter(&src) {
            let doc = m.get(1).map(|d| d.as_str());
            let name = &m[2];
            let ret = m.get(4).map(|r| r.as_str());
            if out.has(name) || SKIP_SERVICE.is_match(name) {
                continue;
            }
            let from_doc = doc
                .filter(|d| !d.is_empty())
                .and_then(|d| DOC_RETURN.captures(d))
                .map(|c| c[1].to_string());
            let chosen = match ret {
                Some(r) if !r.is_empty() && !OBJECT_MIXED.is_match(r) => Some(r.to_string()),
                _ => from_doc,
            };
            if let Some(cls) = resolve_type(chosen.as_deref())
                && FQCN.is_match(&cls)
                && IDENT.is_match(name)
            {
                out.set(name.to_string(), cls);
            }
        }
    }
    out
}

/// Tipo di ritorno condizionale: ($name is 'A' ? \X\A : ($name is 'B' ? \X\B : fallback))
fn conditional(map: &Ordered, fallback: &str) -> String {
    let mut out = fallback.to_string();
    for (name, cls) in map.iter().rev() {
        out = format!("($name is '{name}' ? \\{cls} : {out})");
    }
    out
}

fn ci4_stub(ci: &Ci) -> String {
    let models = ci4_classes(&ci.app.join("Models"));
    let configs = ci4_classes(&ci.app.join("Config"));
    let services = ci4_services(ci);
    format!(
        r"<?php
// Generato da Kelbo (lsp-php) per CodeIgniter {version}: tipi di model(), service() e config()
// con il nome breve, per il language server. Non è usato dal progetto e viene riscritto a ogni avvio.

/**
 * @template T of \CodeIgniter\Model
 * @param class-string<T>|string $name
 * @return {models}
 */
function model(string $name, bool $getShared = true, ?\CodeIgniter\Database\ConnectionInterface &$conn = null) {{}}

/**
 * @param array|bool|float|int|object|string|null ...$params
 * @return {services}
 */
function service(string $name, ...$params): ?object {{}}

/**
 * @template T of \CodeIgniter\Config\BaseConfig
 * @param class-string<T>|string $name
 * @return {configs}
 */
function config(string $name, bool $getShared = true) {{}}
",
        version = ci.version,
        models = conditional(&models, "($name is class-string<T> ? T : object|null)"),
        services = conditional(&services, "object|null"),
        configs = conditional(&configs, "($name is class-string<T> ? T : object|null)"),
    )
}

pub fn stub(ci: &Ci) -> String {
    if ci.major == 3 {
        ci3_stub(ci)
    } else {
        ci4_stub(ci)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kelbo-lspphp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (rel, text) in files {
            let f = dir.join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        dir
    }

    #[test]
    fn stub_di_codeigniter_3() {
        let dir = project(
            "ci3",
            &[
                (
                    "index.php",
                    "<?php\n$system_path = 'system';\n$application_folder = 'application';\n",
                ),
                (
                    "system/core/CodeIgniter.php",
                    "<?php\ndefine('CI_VERSION', '3.1.13');\n",
                ),
                (
                    "system/libraries/Session/Session.php",
                    "<?php\nclass CI_Session {}\n",
                ),
                (
                    "system/database/DB_query_builder.php",
                    "<?php\nclass CI_DB_query_builder {}\n",
                ),
                (
                    "application/config/config.php",
                    "<?php\n$config['subclass_prefix'] = 'MY_';\n",
                ),
                (
                    "application/core/MY_Input.php",
                    "<?php\nclass MY_Input extends CI_Input {}\n",
                ),
                (
                    "application/models/User_model.php",
                    "<?php\nclass User_model extends CI_Model {}\n",
                ),
                (
                    "application/models/admin/Role_model.php",
                    "<?php\nclass Role_model extends CI_Model {}\n",
                ),
                (
                    "application/controllers/Users.php",
                    "<?php\nclass Users extends CI_Controller {\n\tpublic function index() {\n\t\t$this->load->model('user_model');\n\t\t$this->load->model('admin/role_model', 'roles');\n\t}\n}\n",
                ),
            ],
        );
        let ci = detect(&dir, Some(&dir.join("application/controllers/Users.php"))).unwrap();
        assert_eq!((ci.major, ci.version.as_str()), (3, "3.1.13"));
        let props = ci3_properties(&ci);
        assert_eq!(props.get("input"), Some("MY_Input"));
        assert_eq!(props.get("load"), Some("CI_Loader"));
        assert_eq!(props.get("session"), Some("CI_Session"));
        assert_eq!(props.get("db"), Some("CI_DB_query_builder"));
        assert_eq!(props.get("user_model"), Some("User_model"));
        assert_eq!(props.get("roles"), Some("Role_model"));
        let stub = stub(&ci);
        assert!(stub.contains("class CI_Controller {}"));
        assert!(stub.contains(" * @property User_model $user_model\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stub_di_codeigniter_4() {
        let dir = project(
            "ci4",
            &[
                (
                    "vendor/codeigniter4/framework/system/CodeIgniter.php",
                    "<?php\nnamespace CodeIgniter;\nclass CodeIgniter {\n    public const CI_VERSION = '4.6.3';\n}\n",
                ),
                (
                    "vendor/codeigniter4/framework/system/Config/Services.php",
                    "<?php\nnamespace CodeIgniter\\Config;\nuse CodeIgniter\\Session\\Session;\nclass Services {\n    public static function session(?\\Config\\Session $config = null, bool $getShared = true): Session { return new Session(); }\n}\n",
                ),
                (
                    "app/Config/App.php",
                    "<?php\nnamespace Config;\nclass App extends BaseConfig {}\n",
                ),
                (
                    "app/Models/UserModel.php",
                    "<?php\nnamespace App\\Models;\nclass UserModel extends Model {}\n",
                ),
                ("src/main.php", "<?php\n"),
            ],
        );
        let ci = detect(&dir, Some(&dir.join("app/Controllers/Users.php"))).unwrap();
        assert_eq!(ci.major, 4);
        let stub = stub(&ci);
        assert!(stub.contains(
            r"($name is 'UserModel' ? \App\Models\UserModel : ($name is class-string<T> ? T : object|null))"
        ));
        assert!(
            stub.contains(r"($name is 'session' ? \CodeIgniter\Session\Session : object|null)")
        );
        assert!(stub.contains(r"($name is 'App' ? \Config\App :"));
        let plain = project("plain", &[("src/main.php", "<?php\n")]);
        assert_eq!(detect(&plain, Some(&plain.join("src/main.php"))), None);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&plain).unwrap();
    }
}
