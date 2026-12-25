//! Rotte HTTP dei progetti PHP con CodeIgniter, per analisi statica (niente codice eseguito): dove
//! sono definite e quale metodo di quale controller le gestisce (`routes.js` della versione
//! JavaScript, stesse espressioni regolari, in UTF-16 come JavaScript).
//! - CodeIgniter 4: app/Config/Routes.php ($routes->get/post/…/add/match, group con il prefisso,
//!   resource) e i controller sotto app/Controllers secondo il namespace.
//! - CodeIgniter 3: application/config/routes.php ($route['from'] = 'controller/metodo', anche per
//!   verbo) più l'instradamento automatico /controller/metodo dei metodi pubblici dei controller.
use crate::jsre::{exec, text, utf16};
use kelbo_ext::{Value, json};
use regress::Regex;
use std::path::{Component, Path, PathBuf};

const MAX_FILES: usize = 2000;
const MAX_SIZE: u64 = 512 * 1024;
const MAX_ROUTES: usize = 3000;
const VERBS: &str = "get|post|put|patch|delete|options|head|add|cli";

fn re(source: &str, flags: &str) -> Regex {
    Regex::with_flags(source, flags).expect("espressione")
}

/// Tutte le corrispondenze (matchAll)
fn all(r: &Regex, s: &[u16]) -> Vec<regress::Match> {
    let mut out = vec![];
    let mut last = 0;
    while let Some(m) = exec(r, s, last) {
        last = if m.range.is_empty() {
            m.range.end + 1
        } else {
            m.range.end
        };
        out.push(m);
    }
    out
}
fn group(m: &regress::Match, s: &[u16], i: usize) -> Option<String> {
    m.group(i).map(|r| text(&s[r]))
}

fn read(file: &Path) -> Option<Vec<u16>> {
    let st = std::fs::metadata(file).ok()?;
    if !st.is_file() || st.len() > MAX_SIZE {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    Some(utf16(&String::from_utf8_lossy(&bytes)))
}
fn line_at(s: &[u16], index: usize) -> usize {
    s[..index.min(s.len())]
        .iter()
        .filter(|c| **c == b'\n' as u16)
        .count()
        + 1
}

/// commenti PHP sostituiti da spazi (righe e posizioni invariate), stringhe intatte
fn strip_comments(src: &[u16]) -> Vec<u16> {
    let (sp, nl) = (b' ' as u16, b'\n' as u16);
    let ch = |c: u8| c as u16;
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        let n = src.get(i + 1).copied();
        if (c == ch(b'/') && n == Some(ch(b'/'))) || c == ch(b'#') {
            while i < src.len() && src[i] != nl {
                out.push(sp);
                i += 1;
            }
            if let Some(&c) = src.get(i) {
                out.push(c);
            }
            i += 1;
            continue;
        }
        if c == ch(b'/') && n == Some(ch(b'*')) {
            out.extend([sp, sp]);
            i += 2;
            while i < src.len() && !(src[i] == ch(b'*') && src.get(i + 1) == Some(&ch(b'/'))) {
                out.push(if src[i] == nl { nl } else { sp });
                i += 1;
            }
            out.extend([sp, sp]);
            i += 2;
            continue;
        }
        if c == ch(b'"') || c == ch(b'\'') {
            let mut j = i + 1;
            while j < src.len() && src[j] != c {
                j += if src[j] == ch(b'\\') { 2 } else { 1 };
            }
            out.extend_from_slice(&src[i..(j + 1).min(src.len())]);
            i = j + 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// testo senza stringhe (per contare le graffe)
fn blank_strings(src: &[u16]) -> Vec<u16> {
    let r = re(r#"'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*""#, "g");
    let mut out = src.to_vec();
    for m in all(&r, src) {
        for c in &mut out[m.range] {
            if *c != b'\n' as u16 {
                *c = b' ' as u16;
            }
        }
    }
    out
}

fn join_path(parts: &[String]) -> String {
    let parts: Vec<&str> = parts
        .iter()
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty())
        .collect();
    format!("/{}", parts.join("/"))
}

/// riga di "function nome(" in un file (None se non c'è)
fn method_line(file: &Path, name: &str) -> Option<usize> {
    let src = read(file)?;
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let r = re(&format!(r"function\s+{clean}\s*\("), "i");
    exec(&r, &src, 0).map(|m| line_at(&src, m.range.start))
}

fn rel(root: &Path, f: &Path) -> String {
    f.strip_prefix(root)
        .unwrap_or(f)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn route(
    method: &str,
    path: String,
    file: &str,
    line: usize,
    handler: Value,
    source: &str,
) -> Value {
    json!({ "method": method, "path": path, "file": file, "line": line, "handler": handler, "source": source })
}

// ---------- CodeIgniter 4 ----------

struct Group {
    from: usize,
    to: usize,
    prefix: String,
    ns: Option<String>,
}

fn ci4(root: &Path) -> Option<Value> {
    let routes_file = root.join("app").join("Config").join("Routes.php");
    let raw = read(&routes_file)?;
    let src = strip_comments(&raw);
    let plain = blank_strings(&src);
    let routes_rel = rel(root, &routes_file);
    let mut default_ns = "App\\Controllers".to_string();
    if let Some(m) = exec(
        &re(r#"setDefaultNamespace\(\s*['"]([\\\w]+)['"]"#, ""),
        &src,
        0,
    ) {
        default_ns = group(&m, &src, 1).unwrap_or_default();
        if let Some(s) = default_ns.strip_prefix('\\') {
            default_ns = s.to_string();
        }
    }

    // gruppi: prefisso e namespace dentro la loro funzione (dalla graffa che la apre a quella che la chiude)
    let mut groups = vec![];
    let group_re = re(
        r#"->group\(\s*['"]([^'"]*)['"]\s*,\s*(?:(\[[^\]]*\])\s*,\s*)?(?:static\s+)?function\s*\([^)]*\)\s*(?:use\s*\([^)]*\)\s*)?\{"#,
        "g",
    );
    let ns_re = re(r#"['"]namespace['"]\s*=>\s*['"]([\\\w]+)['"]"#, "");
    for m in all(&group_re, &src) {
        let open = m.range.end - 1;
        let mut depth = 0i64;
        let mut close = plain.len();
        for (i, c) in plain.iter().enumerate().skip(open) {
            if *c == b'{' as u16 {
                depth += 1;
            } else if *c == b'}' as u16 {
                depth -= 1;
                if depth == 0 {
                    close = i;
                    break;
                }
            }
        }
        let ns = m.group(2).and_then(|r| {
            let opts = src[r].to_vec();
            exec(&ns_re, &opts, 0).and_then(|g| group(&g, &opts, 1))
        });
        groups.push(Group {
            from: open,
            to: close,
            prefix: group(&m, &src, 1).unwrap_or_default(),
            ns: ns.map(|n| n.strip_prefix('\\').map(String::from).unwrap_or(n)),
        });
    }
    let scope_at = |index: usize| -> (Vec<String>, String) {
        let mut mine: Vec<&Group> = groups
            .iter()
            .filter(|g| g.from < index && index < g.to)
            .collect();
        mine.sort_by_key(|g| g.from);
        let ns = mine
            .iter()
            .filter_map(|g| g.ns.clone())
            .rfind(|n| !n.is_empty())
            .unwrap_or_else(|| default_ns.clone());
        (mine.iter().map(|g| g.prefix.clone()).collect(), ns)
    };

    // controller (nome com'è scritto nella rotta) → file sotto app/Controllers
    let controller_file = |name: &str, ns_here: &str| -> Option<PathBuf> {
        let mut fq = name.strip_prefix('\\').unwrap_or(name).to_string();
        if !fq.contains('\\') {
            fq = format!("{ns_here}\\{fq}");
        }
        let rest = fq
            .strip_prefix("App\\Controllers\\")
            .filter(|r| !r.is_empty())?;
        let mut file = root.join("app").join("Controllers");
        for p in rest.split('\\') {
            file.push(p);
        }
        let file = PathBuf::from(format!("{}.php", file.to_string_lossy()));
        file.exists().then_some(file)
    };
    let h1 = re(r#"^\s*['"]([\\\w]+)::(\w+)[^'"]*['"]"#, "");
    let h2 = re(r#"^\s*\[\s*\\?([\\\w]+)::class\s*,\s*['"](\w+)['"]"#, "");
    let handler_of = |t: &[u16], ns_here: &str| -> Value {
        // 'Users::show/$1', '\App\Controllers\Users::show', [Users::class, 'show']
        let Some(m) = exec(&h1, t, 0).or_else(|| exec(&h2, t, 0)) else {
            return Value::Null;
        };
        let (ctl, method) = (
            group(&m, t, 1).unwrap_or_default(),
            group(&m, t, 2).unwrap_or_default(),
        );
        match controller_file(&ctl, ns_here) {
            None => json!({ "name": format!("{ctl}::{method}"), "file": null, "line": null }),
            Some(file) => json!({
                "name": format!("{}::{method}", ctl.rsplit('\\').next().unwrap_or("")),
                "file": rel(root, &file), "line": method_line(&file, &method),
            }),
        }
    };

    let mut routes: Vec<Value> = vec![];
    let mut add = |method: String, from: String, index: usize, handler: Option<Vec<u16>>| {
        if routes.len() >= MAX_ROUTES {
            return;
        }
        let (mut prefix, ns) = scope_at(index);
        prefix.push(from);
        let h = handler.map_or(Value::Null, |h| handler_of(&h, &ns));
        routes.push(route(
            &method,
            join_path(&prefix),
            &routes_rel,
            line_at(&src, index),
            h,
            "codeigniter4",
        ));
    };
    let verb_re = re(
        &format!(r#"->({VERBS})\(\s*['"]([^'"]*)['"]\s*,\s*([^;]*)"#),
        "g",
    );
    for m in all(&verb_re, &src) {
        let verb = group(&m, &src, 1).unwrap_or_default();
        if verb == "cli" {
            continue;
        }
        let method = if verb == "add" {
            "ALL".into()
        } else {
            verb.to_uppercase()
        };
        add(
            method,
            group(&m, &src, 2).unwrap_or_default(),
            m.range.start,
            m.group(3).map(|r| src[r].to_vec()),
        );
    }
    let match_re = re(
        r#"->match\(\s*\[([^\]]*)\]\s*,\s*['"]([^'"]*)['"]\s*,\s*([^;]*)"#,
        "g",
    );
    let word_re = re(r#"['"](\w+)['"]"#, "g");
    for m in all(&match_re, &src) {
        let verbs = m.group(1).map(|r| src[r].to_vec()).unwrap_or_default();
        for v in all(&word_re, &verbs) {
            add(
                group(&v, &verbs, 1).unwrap_or_default().to_uppercase(),
                group(&m, &src, 2).unwrap_or_default(),
                m.range.start,
                m.group(3).map(|r| src[r].to_vec()),
            );
        }
    }
    // resource('photos', ['controller' => 'Gallery']): le sette rotte REST
    let res_re = re(
        r#"->resource\(\s*['"]([^'"]+)['"]\s*(?:,\s*(\[[^\]]*\]))?"#,
        "g",
    );
    let ctl_re = re(r#"['"]controller['"]\s*=>\s*['"]([\\\w]+)['"]"#, "");
    for m in all(&res_re, &src) {
        let name = group(&m, &src, 1).unwrap_or_default();
        let given = m.group(2).and_then(|r| {
            let o = src[r].to_vec();
            exec(&ctl_re, &o, 0).and_then(|g| group(&g, &o, 1))
        });
        let ctl = given.filter(|c| !c.is_empty()).unwrap_or_else(|| {
            let last = name.rsplit('/').next().unwrap_or("").to_string();
            let mut cs = last.chars();
            match cs.next() {
                Some(c) if c.is_ascii_alphanumeric() || c == '_' => {
                    format!("{}{}", c.to_ascii_uppercase(), cs.as_str())
                }
                _ => last,
            }
        });
        for (verb, tail, method) in [
            ("GET", "", "index"),
            ("GET", "new", "new"),
            ("POST", "", "create"),
            ("GET", "(:segment)", "show"),
            ("GET", "(:segment)/edit", "edit"),
            ("PUT", "(:segment)", "update"),
            ("PATCH", "(:segment)", "update"),
            ("DELETE", "(:segment)", "delete"),
        ] {
            add(
                verb.into(),
                join_path(&[name.clone(), tail.into()]),
                m.range.start,
                Some(utf16(&format!("'{ctl}::{method}'"))),
            );
        }
    }
    routes.sort_by_key(|r| r["line"].as_u64().unwrap_or(0));
    Some(json!({ "framework": "codeigniter4", "routes": routes }))
}

// ---------- CodeIgniter 3 ----------

type Each<'a> = dyn Fn(&Path, &str, &[String], &mut Vec<Value>) + 'a;

/// path.resolve(root, p): assoluto e senza "." e ".."
fn resolve(root: &Path, p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in root.join(p).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

fn sorted_dir(dir: &Path) -> Vec<std::fs::DirEntry> {
    let mut v: Vec<_> = match std::fs::read_dir(dir) {
        Ok(r) => r.flatten().collect(),
        Err(_) => vec![],
    };
    if cfg!(unix) {
        v.sort_by_key(|e| e.file_name());
    }
    v
}

fn ci3(root: &Path) -> Option<Value> {
    let index = read(&root.join("index.php")).unwrap_or_default();
    let app_re = re(r#"\$application_folder\s*=\s*['"]([^'"]+)['"]"#, "");
    let app_name = exec(&app_re, &index, 0)
        .and_then(|m| group(&m, &index, 1))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application".into());
    let app = resolve(root, &app_name);
    if app != root && !app.starts_with(root) {
        return None;
    }
    let routes_file = app.join("config").join("routes.php");
    let raw = read(&routes_file)?;
    let ctl_dir = app.join("controllers");
    if !ctl_dir.exists() {
        return None;
    }
    let routes_rel = rel(root, &routes_file);

    // controller e metodo da "dir/controller/metodo/$1": il file è Controller.php (anche in sottocartelle)
    let handler_of = |target: &str| -> Value {
        let segs: Vec<&str> = target
            .split('/')
            .filter(|s| !s.is_empty() && !s.starts_with('$'))
            .collect();
        for i in (1..=segs.len()).rev() {
            let name = segs[i - 1];
            let mut file = ctl_dir.clone();
            for d in &segs[..i - 1] {
                file.push(d);
            }
            let mut cs = name.chars();
            let cap = cs
                .next()
                .map(|c| format!("{}{}", c.to_uppercase(), cs.as_str()))
                .unwrap_or_default();
            file.push(format!("{cap}.php"));
            if file.exists() {
                let method = segs.get(i).copied().unwrap_or("index");
                return json!({ "name": format!("{name}::{method}"), "file": rel(root, &file),
                    "line": method_line(&file, method) });
            }
        }
        Value::Null
    };

    let mut routes: Vec<Value> = vec![];
    let src = strip_comments(&raw);
    let route_re = re(
        r#"\$route\[\s*['"]([^'"]+)['"]\s*\](?:\[\s*['"](\w+)['"]\s*\])?\s*=\s*['"]([^'"]*)['"]"#,
        "g",
    );
    for m in all(&route_re, &src) {
        if routes.len() >= MAX_ROUTES {
            break;
        }
        let from = group(&m, &src, 1).unwrap_or_default();
        let verb = group(&m, &src, 2);
        let to = group(&m, &src, 3).unwrap_or_default();
        if from == "404_override" || from == "translate_uri_dashes" {
            continue;
        }
        let path = if from == "default_controller" {
            "/".into()
        } else {
            join_path(&[from])
        };
        let method = verb.map_or("ALL".into(), |v| v.to_uppercase());
        routes.push(route(
            &method,
            path,
            &routes_rel,
            line_at(&src, m.range.start),
            handler_of(&to),
            "codeigniter3",
        ));
    }
    // instradamento automatico: /controller/metodo per i metodi pubblici (index anche senza metodo)
    let class_re = re(r"\bclass\s+\w+\s+extends\b", "");
    let fn_re = re(
        r"^[ \t]*(?:public\s+)?(?:static\s+)?function\s+([A-Za-z]\w*)\s*\(",
        "gm",
    );
    fn walk(dir: &Path, prefix: &[String], st: &mut (usize, &mut Vec<Value>), f: &Each) {
        for e in sorted_dir(dir) {
            if st.0 >= MAX_FILES || st.1.len() >= MAX_ROUTES {
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let full = dir.join(&name);
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                let mut p = prefix.to_vec();
                p.push(name);
                walk(&full, &p, st, f);
                continue;
            }
            if !ft.is_file() || !name.ends_with(".php") {
                continue;
            }
            st.0 += 1;
            f(&full, &name, prefix, st.1);
        }
    }
    let each = |full: &Path, name: &str, prefix: &[String], routes: &mut Vec<Value>| {
        let Some(t) = read(full) else { return };
        if t.is_empty() || exec(&class_re, &t, 0).is_none() {
            return;
        }
        let ctl = name[..name.len() - 4].to_lowercase();
        let clean = strip_comments(&t);
        for m in all(&fn_re, &clean) {
            let method = group(&m, &clean, 1).unwrap_or_default();
            if method.starts_with('_') {
                continue; // _nome è nascosto da CodeIgniter
            }
            let line = line_at(&t, m.range.start);
            let file = rel(root, full);
            let handler = json!({ "name": format!("{ctl}::{method}"), "file": file, "line": line });
            let mut parts = prefix.to_vec();
            parts.push(ctl.clone());
            parts.push(if method == "index" {
                String::new()
            } else {
                method.to_lowercase()
            });
            routes.push(route(
                "ALL",
                join_path(&parts),
                &file,
                line,
                handler,
                "codeigniter3-auto",
            ));
        }
    };
    walk(&ctl_dir, &[], &mut (0, &mut routes), &each);
    Some(json!({ "framework": "codeigniter3", "routes": routes }))
}

pub fn discover(root: &Path) -> Value {
    ci4(root)
        .or_else(|| ci3(root))
        .unwrap_or_else(|| json!({ "framework": null, "routes": [] }))
}
