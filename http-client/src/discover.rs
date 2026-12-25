//! Rotte Express di un progetto per analisi statica (JS e TS), senza eseguire il codice.
//! Parte dal "main" di package.json o dallo script di avvio, segue i require/import relativi
//! e compone i prefissi di app.use / router.use tra i file, costanti comprese. I prefissi
//! che non si possono ricavare (env, config, auto-loader con readdirSync) restano "da
//! completare": il pezzo mancante è «espressione» nel percorso. NestJS, Fastify e Koa no.
//!
//! Porta di `discover.js` di Kelbo 2: stesse espressioni regolari (fancy-regex, con `\w`, `\d`
//! e `\b` ASCII come in JavaScript), stessi risultati.

use fancy_regex::{Captures, Regex};
use indexmap::{IndexMap, IndexSet};
use kelbo_ext::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

const EXTENSIONS: [&str; 6] = [".js", ".ts", ".mjs", ".cjs", ".jsx", ".tsx"];
const SKIP_DIRS: [&str; 11] = [
    "node_modules",
    ".git",
    "dist",
    "build",
    "coverage",
    ".next",
    "out",
    "test",
    "tests",
    "__tests__",
    "__mocks__",
];
const MAX_FILES: usize = 3000;
const MAX_FILE_SIZE: u64 = 512 * 1024;
const MAX_PREFIXES: usize = 20;
const METHODS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "options", "head", "all",
];
const ID: &str = r"[A-Za-z_$][\w$]*";
const REL: &str = r#"(\.{1,2}/[^'"`]+)"#;

/// Un'espressione regolare JavaScript: `\w`, `\d` e `\b` ASCII come in JavaScript
fn js_re(src: &str) -> Regex {
    let mut out = String::new();
    let mut in_class = false;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let n = chars.next().unwrap_or('\\');
                match (n, in_class) {
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('d', true) => out.push_str("0-9"),
                    ('d', false) => out.push_str("[0-9]"),
                    ('b', false) => out.push_str(
                        r"(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))",
                    ),
                    _ => {
                        out.push('\\');
                        out.push(n);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                // "[]" o "[^]" iniziali: la parentesi fa parte della classe
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().expect("^"));
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    Regex::new(&out).unwrap_or_else(|e| panic!("regex {src}: {e}"))
}

/// Tutte le corrispondenze (come `matchAll`)
fn all_caps<'t>(re: &Regex, text: &'t str) -> Vec<Captures<'t>> {
    re.captures_iter(text).filter_map(Result::ok).collect()
}

fn first_caps<'t>(re: &Regex, text: &'t str) -> Option<Captures<'t>> {
    re.captures(text).ok().flatten()
}

fn is_match(re: &Regex, text: &str) -> bool {
    re.is_match(text).unwrap_or(false)
}

fn group<'a>(c: &Captures<'a>, i: usize) -> Option<&'a str> {
    c.get(i).map(|m| m.as_str())
}

// ---- testo sorgente ----

fn is_quote(c: u8) -> bool {
    c == b'"' || c == b'\'' || c == b'`'
}

/// Indice dopo la stringa che inizia in i (template con ${…} annidati compresi)
pub fn skip_string(src: &[u8], i: usize) -> usize {
    let q = src[i];
    let mut j = i + 1;
    while j < src.len() {
        if src[j] == b'\\' {
            j += 2;
            continue;
        }
        if q != b'`' && src[j] == b'\n' {
            return j;
        }
        if q == b'`' && src[j] == b'$' && src.get(j + 1) == Some(&b'{') {
            j = skip_balanced(src, j + 1);
            continue;
        }
        if src[j] == q {
            return j + 1;
        }
        j += 1;
    }
    src.len()
}

/// Indice dopo la parentesi che chiude quella in i ( ( [ { )
pub fn skip_balanced(src: &[u8], i: usize) -> usize {
    let mut depth = 0i32;
    let mut j = i;
    while j < src.len() {
        let c = src[j];
        if is_quote(c) {
            j = skip_string(src, j);
            continue;
        }
        if c == b'(' || c == b'[' || c == b'{' {
            depth += 1;
        } else if c == b')' || c == b']' || c == b'}' {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        }
        j += 1;
    }
    src.len()
}

/// Commenti sostituiti da spazi (righe invariate), stringhe intatte
pub fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let n = b.get(i + 1).copied();
        if c == b'/' && n == Some(b'/') {
            while i < b.len() && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            if i < b.len() {
                out.push(b[i]);
            }
            i += 1;
            continue;
        }
        if c == b'/' && n == Some(b'*') {
            out.extend_from_slice(b"  ");
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            out.extend_from_slice(b"  ");
            i += 2;
            continue;
        }
        if is_quote(c) {
            let end = skip_string(b, i);
            out.extend_from_slice(&b[i..end]);
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // commento non chiuso: gli spazi in più di JavaScript non contano
    String::from_utf8_lossy(&out).into_owned()
}

/// Contenuto delle stringhe sostituito da spazi: le corrispondenze trovate qui non sono testo
fn mask_strings(src: &str) -> Vec<u8> {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if is_quote(c) {
            let end = skip_string(b, i);
            out.push(c);
            if end > i + 1 {
                for &x in &b[i + 1..end - 1] {
                    out.push(if x == b'\n' { b'\n' } else { b' ' });
                }
                out.push(b[end - 1]);
            }
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Divide al livello più esterno (fuori da stringhe e parentesi) sul separatore
pub fn split_top(text: &str, sep: u8) -> Vec<String> {
    let b = text.as_bytes();
    let mut parts = vec![];
    let (mut depth, mut start, mut j) = (0i32, 0usize, 0usize);
    while j < b.len() {
        let c = b[j];
        if is_quote(c) {
            j = skip_string(b, j);
            continue;
        }
        if c == b'(' || c == b'[' || c == b'{' {
            depth += 1;
        } else if c == b')' || c == b']' || c == b'}' {
            depth -= 1;
        } else if c == sep && depth == 0 {
            parts.push(text[start..j].to_string());
            start = j + 1;
        }
        j += 1;
    }
    parts.push(text[start..].to_string());
    let n = parts.len();
    parts
        .into_iter()
        .map(|s| kelbo_ext::js::trim(&s).to_string())
        .filter(|s| !s.is_empty() || n > 1)
        .collect()
}

/// Argomenti della chiamata che apre in src[open] == '(' → (args, end)
fn call_args(src: &str, open: usize) -> (Vec<String>, usize) {
    let end = skip_balanced(src.as_bytes(), open);
    let inner = src
        .get(open + 1..end.saturating_sub(1).max(open + 1))
        .unwrap_or("");
    let args = if kelbo_ext::js::trim(inner).is_empty() {
        vec![]
    } else {
        split_top(inner, b',')
    };
    (args, end)
}

fn line_at(src: &str, index: usize) -> usize {
    src.as_bytes()[..index.min(src.len())]
        .iter()
        .filter(|&&c| c == b'\n')
        .count()
        + 1
}

fn unquote(s: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| js_re(r"\\(.)"));
    let inner = slice_chars(s, 1, -1);
    RE.replace_all(&inner, "$1").into_owned()
}

/// `s.slice(from, -to)` in caratteri (qui solo per togliere le virgolette)
fn slice_chars(s: &str, from: usize, to_end: isize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let end = (chars.len() as isize + to_end).max(0) as usize;
    if from >= end {
        return String::new();
    }
    chars[from..end].iter().collect()
}

// ---- analisi di un file ----

#[derive(Clone, Debug)]
struct Import {
    spec: String,
    name: String,
}

#[derive(Clone, Debug, Default)]
struct Export {
    local: Option<String>,
    spec: Option<String>,
    name: Option<String>,
    fn_param: Option<String>,
}

struct RouteDecl {
    receiver: String,
    method: String,
    path_expr: String,
    line: usize,
}

struct Mount {
    receiver: String,
    args: Vec<String>,
}

struct Call {
    callee: String,
    arg: String,
}

pub struct FileInfo {
    file: PathBuf,
    text: String,
    express_names: HashSet<String>,
    routers: IndexMap<String, &'static str>,
    imports: IndexMap<String, Import>,
    namespaces: IndexMap<String, String>,
    consts: IndexMap<String, String>,
    exports: IndexMap<String, Export>,
    reexports: Vec<String>,
    fn_params: HashSet<String>,
    default_fn: Option<String>,
    routes: Vec<RouteDecl>,
    mounts: Vec<Mount>,
    calls: Vec<Call>,
    autoload: bool,
}

macro_rules! re {
    ($name:ident, $src:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| js_re($src.as_ref()));
    };
}

re!(AUTOLOAD_A, r"\breaddir(Sync)?\s*\(".to_string());
re!(
    AUTOLOAD_B,
    r#"\b(require|import)\s*\(\s*(?!(['"])[^'"]*\2\s*\))"#.to_string()
);
re!(
    EXPRESS_REQ,
    format!(r#"\b({ID})\s*=\s*require\(\s*['"]express['"]\s*\)"#)
);
re!(
    EXPRESS_IMPORT,
    format!(r#"\bimport\s+(?:\*\s+as\s+)?({ID})\s*(?:,|\s+from)[^;\n]*['"]express['"]"#)
);
const DECL: &str =
    r"(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)(?:\s*:\s*[\w$.<>\[\]]+)?\s*=\s*";
re!(
    ROUTER_DECL,
    format!(
        r#"{DECL}(?:new\s+)?(?:(?:{ID}|require\(\s*['"]express['"]\s*\))\s*\.\s*)?Router\s*\("#
    )
);
re!(APP_DECL, format!(r"{DECL}({ID})\s*\(\s*\)"));
re!(
    REQ_DECL,
    format!(
        r#"\b(?:const|let|var)\s+({ID})\s*=\s*require\(\s*['"`]{REL}['"`]\s*\)(\s*\.\s*({ID}))?"#
    )
);
re!(
    REQ_DESTRUCT,
    format!(r#"\b(?:const|let|var)\s*\{{([^}}]*)\}}\s*=\s*require\(\s*['"`]{REL}['"`]\s*\)"#)
);
re!(
    IMPORT_FROM,
    format!(r#"\bimport\s+(?:type\s+)?({ID})?\s*,?\s*(?:\{{([^}}]*)\}})?\s*from\s*['"]{REL}['"]"#)
);
re!(
    IMPORT_NS,
    format!(r#"\bimport\s*\*\s*as\s+({ID})\s+from\s*['"]{REL}['"]"#)
);
re!(
    IMPORT_EQ,
    format!(r#"\bimport\s+({ID})\s*=\s*require\(\s*['"]{REL}['"]\s*\)"#)
);
re!(
    CONST_DECL,
    format!(
        r#"(?:^|[;\n{{}}])\s*(?:export\s+)?(?:const|let|var)\s+({ID})(?:\s*:\s*[\w$]+)?\s*=\s*(?=['"`]|{ID}\s*\+|{ID}\s*[;\n])"#
    )
);
re!(PLUS_END, r"[+]\s*$".to_string());
re!(
    EXP_MODULE,
    format!(r"\bmodule\.exports\s*=\s*({ID})\s*(?=[;\n]|$)")
);
re!(
    EXP_DEFAULT,
    format!(r"\bexport\s+default\s+({ID})\s*(?=[;\n]|$)")
);
re!(EXP_EQ, format!(r"\bexport\s*=\s*({ID})\s*(?=[;\n]|$)"));
re!(
    EXP_REQ,
    format!(r#"\bmodule\.exports\s*=\s*require\(\s*['"]{REL}['"]\s*\)"#)
);
re!(EXP_OBJ, r"\bmodule\.exports\s*=\s*\{".to_string());
re!(EXP_OBJ_PART, format!(r"^({ID})\s*(?::\s*({ID}))?$"));
re!(
    EXP_PROP,
    format!(r"\b(?:module\.)?exports\.({ID})\s*=\s*({ID})\s*(?=[;\n]|$)")
);
re!(EXP_CONST, format!(r"\bexport\s+(?:const|let|var)\s+({ID})"));
re!(
    EXP_LIST,
    r#"\bexport\s*\{([^}]*)\}\s*(?:from\s*['"](\.{1,2}/[^'"]+)['"])?"#.to_string()
);
re!(
    EXP_STAR,
    r#"\bexport\s*\*\s*from\s*['"](\.{1,2}/[^'"]+)['"]"#.to_string()
);
re!(AS_SPLIT, r"\s+as\s+".to_string());
re!(TYPE_PREFIX, r"^\s*type\s+".to_string());
re!(FN_DECL, format!(r"\bfunction\s+({ID})\s*\(\s*({ID})"));
re!(
    FN_VAR,
    format!(
        r"\b(?:const|let|var)\s+({ID})\s*=\s*(?:async\s+)?(?:function\s*(?:{ID})?\s*\(\s*({ID})|\(?\s*({ID})\s*(?::[^,)=]+)?[,)]?\s*(?:=>|\)\s*=>))"
    )
);
re!(
    INLINE_FN,
    format!(
        r"\b(?:module\.exports|export\s+default)\s*=?\s*(?:async\s+)?(?:function\s*(?:{ID})?\s*\(\s*({ID})|\(?\s*({ID})\s*(?::[^,)=]+)?[,)]?\s*(?:=>|\)\s*=>))"
    )
);
re!(
    CALL_RE,
    format!(
        r"(?<![\w$.])({ID})\s*\.\s*({}|use|route)\s*\(",
        METHODS.join("|")
    )
);
re!(CHAIN_RE, format!(r"^\s*\.\s*({})\s*\(", METHODS.join("|")));
re!(
    FN_CALL,
    format!(r#"(?<![\w$.])(require\(\s*['"]{REL}['"]\s*\)|{ID})\s*\(\s*({ID})\s*[,)]"#)
);
re!(
    DYN_IMPORT,
    r#"\b(?:require|import)\(\s*['"](\.{1,2}/[^'"]+)['"]\s*\)"#.to_string()
);

fn parse_file(file: &Path, src: &str) -> FileInfo {
    let text = strip_comments(src);
    let code = mask_strings(&text);
    let tb = text.as_bytes();
    // corrispondenze che iniziano dentro una stringa (es. "router.get('/x')" in un testo) ignorate
    let in_code = |c: &Captures| {
        let m = c.get(0).expect("match");
        if m.start() == m.end() {
            return code.get(m.start()) == tb.get(m.start());
        }
        code[m.start()] == tb[m.start()] && code[m.end() - 1] == tb[m.end() - 1]
    };
    let all = |re: &Regex| -> Vec<Captures> {
        all_caps(re, &text)
            .into_iter()
            .filter(|c| in_code(c))
            .collect()
    };
    let mut f = FileInfo {
        file: file.to_path_buf(),
        text: String::new(),
        express_names: HashSet::new(),
        routers: IndexMap::new(),
        imports: IndexMap::new(),
        namespaces: IndexMap::new(),
        consts: IndexMap::new(),
        exports: IndexMap::new(),
        reexports: vec![],
        fn_params: HashSet::new(),
        default_fn: None,
        routes: vec![],
        mounts: vec![],
        calls: vec![],
        autoload: is_match(&AUTOLOAD_A, &text) && is_match(&AUTOLOAD_B, &text),
    };
    for m in all(&EXPRESS_REQ) {
        f.express_names.insert(m[1].to_string());
    }
    for m in all(&EXPRESS_IMPORT) {
        f.express_names.insert(m[1].to_string());
    }

    // app e router creati nel file
    for m in all(&ROUTER_DECL) {
        f.routers.insert(m[1].to_string(), "router");
    }
    for m in all(&APP_DECL) {
        if f.express_names.contains(&m[2]) {
            f.routers.insert(m[1].to_string(), "app");
        }
    }

    // import relativi
    for m in all(&REQ_DECL) {
        let name = group(&m, 4).unwrap_or("default").to_string();
        f.imports.insert(
            m[1].to_string(),
            Import {
                spec: m[2].to_string(),
                name,
            },
        );
    }
    for m in all(&REQ_DESTRUCT) {
        for part in m[1].split(',') {
            let mut it = part.split(':').map(|s| kelbo_ext::js::trim(s).to_string());
            let name = it.next().unwrap_or_default();
            let local = it.next().filter(|l| !l.is_empty());
            if !name.is_empty() {
                f.imports.insert(
                    local.unwrap_or_else(|| name.clone()),
                    Import {
                        spec: m[2].to_string(),
                        name,
                    },
                );
            }
        }
    }
    for m in all(&IMPORT_FROM) {
        let spec = m[3].to_string();
        if let Some(d) = group(&m, 1).filter(|d| *d != "type") {
            f.imports.insert(
                d.to_string(),
                Import {
                    spec: spec.clone(),
                    name: "default".into(),
                },
            );
        }
        for part in group(&m, 2).unwrap_or("").split(',') {
            let cleaned = TYPE_PREFIX.replace(part, "").into_owned();
            let pieces: Vec<String> = AS_SPLIT
                .split(&cleaned)
                .filter_map(Result::ok)
                .map(|s| kelbo_ext::js::trim(s).to_string())
                .collect();
            let name = pieces.first().cloned().unwrap_or_default();
            let local = pieces.get(1).cloned().filter(|l| !l.is_empty());
            if !name.is_empty() {
                f.imports.insert(
                    local.unwrap_or_else(|| name.clone()),
                    Import {
                        spec: spec.clone(),
                        name,
                    },
                );
            }
        }
    }
    for m in all(&IMPORT_NS) {
        f.namespaces.insert(m[1].to_string(), m[2].to_string());
    }
    for m in all(&IMPORT_EQ) {
        f.imports.insert(
            m[1].to_string(),
            Import {
                spec: m[2].to_string(),
                name: "default".into(),
            },
        );
    }

    // costanti (prefissi): il valore è l'espressione fino a fine istruzione
    for m in all(&CONST_DECL) {
        let start = m.get(0).expect("m").end();
        let mut end = start;
        let mut depth = 0i32;
        while end < tb.len() {
            let c = tb[end];
            if is_quote(c) {
                end = skip_string(tb, end);
                continue;
            }
            if c == b'(' || c == b'[' || c == b'{' {
                depth += 1;
            } else if c == b')' || c == b']' || c == b'}' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if (c == b';' || c == b',' || c == b'\n') && depth == 0 {
                if c == b'\n' && is_match(&PLUS_END, &text[start..end]) {
                    end += 1;
                    continue; // concatenazione su più righe
                }
                break;
            }
            end += 1;
        }
        let end = end.min(tb.len());
        if !f.consts.contains_key(&m[1]) {
            f.consts.insert(
                m[1].to_string(),
                kelbo_ext::js::trim(&text[start..end]).to_string(),
            );
        }
    }

    // export
    let set_export = |f: &mut FileInfo, name: &str, e: Export| {
        f.exports.insert(name.to_string(), e);
    };
    let local = |l: &str| Export {
        local: Some(l.to_string()),
        ..Default::default()
    };
    for m in all(&EXP_MODULE) {
        set_export(&mut f, "default", local(&m[1]));
    }
    for m in all(&EXP_DEFAULT) {
        set_export(&mut f, "default", local(&m[1]));
    }
    for m in all(&EXP_EQ) {
        set_export(&mut f, "default", local(&m[1]));
    }
    for m in all(&EXP_REQ) {
        set_export(
            &mut f,
            "default",
            Export {
                spec: Some(m[1].to_string()),
                name: Some("default".into()),
                ..Default::default()
            },
        );
    }
    for m in all(&EXP_OBJ) {
        let m0 = m.get(0).expect("m");
        let end = skip_balanced(tb, m0.end() - 1);
        let inner = text
            .get(m0.end()..end.saturating_sub(1).max(m0.end()))
            .unwrap_or("");
        for part in split_top(inner, b',') {
            if let Some(pm) = first_caps(&EXP_OBJ_PART, &part) {
                let l = group(&pm, 2).unwrap_or(&pm[1]).to_string();
                set_export(&mut f, &pm[1], local(&l));
            }
        }
    }
    for m in all(&EXP_PROP) {
        set_export(&mut f, &m[1], local(&m[2]));
    }
    for m in all(&EXP_CONST) {
        set_export(&mut f, &m[1], local(&m[1]));
    }
    for m in all(&EXP_LIST) {
        for part in m[1].split(',') {
            let pieces: Vec<String> = AS_SPLIT
                .split(part)
                .filter_map(Result::ok)
                .map(|s| kelbo_ext::js::trim(s).to_string())
                .collect();
            let name = pieces.first().cloned().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let alias = pieces
                .get(1)
                .cloned()
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| name.clone());
            let e = match group(&m, 2) {
                Some(spec) => Export {
                    spec: Some(spec.to_string()),
                    name: Some(name),
                    ..Default::default()
                },
                None => local(&name),
            };
            set_export(&mut f, &alias, e);
        }
    }
    for m in all(&EXP_STAR) {
        f.reexports.push(m[1].to_string());
    }

    // funzione esportata (module.exports = function (app) {…}, export default (router) => …):
    // i suoi parametri sono app/router passati da chi la chiama
    let mut fn_decls: HashMap<String, String> = HashMap::new();
    for m in all(&FN_DECL) {
        fn_decls.insert(m[1].to_string(), m[2].to_string());
    }
    for m in all(&FN_VAR) {
        if let Some(p) = group(&m, 2).or(group(&m, 3)) {
            fn_decls.insert(m[1].to_string(), p.to_string());
        } else {
            fn_decls.remove(&m[1]); // undefined
        }
    }
    // primo match nel testo, anche dentro una stringa (text.match di Kelbo 2)
    if let Some(m) = first_caps(&INLINE_FN, &text) {
        f.default_fn = group(&m, 1).or(group(&m, 2)).map(str::to_string);
    }
    let names: Vec<String> = f.exports.keys().cloned().collect();
    for name in names {
        let l = f.exports[&name].local.clone();
        if let Some(l) = l
            && let Some(p) = fn_decls.get(&l)
            && !f.routers.contains_key(&l)
        {
            if name == "default" {
                f.default_fn = Some(p.clone());
            }
            f.exports.get_mut(&name).expect("export").fn_param = Some(p.clone());
        }
    }
    if let Some(d) = f.default_fn.clone() {
        f.fn_params.insert(d);
    }
    let params: Vec<String> = f
        .exports
        .values()
        .filter_map(|e| e.fn_param.clone())
        .collect();
    f.fn_params.extend(params);

    // rotte e mount: <oggetto>.<metodo>( … ), con .route('/x').get(…).post(…)
    for m in all(&CALL_RE) {
        let receiver = m[1].to_string();
        let method = m[2].to_string();
        let m0 = m.get(0).expect("m");
        let open = m0.end() - 1;
        let (args, end) = call_args(&text, open);
        let line = line_at(&text, m0.start());
        if method == "use" {
            f.mounts.push(Mount { receiver, args });
            continue;
        }
        if method == "route" {
            if args.is_empty() {
                continue;
            }
            let mut pos = end;
            while let Some(cm) = first_caps(&CHAIN_RE, &text[pos.min(text.len())..]) {
                let cm0 = cm.get(0).expect("m");
                let (_, next_end) = call_args(&text, pos + cm0.end() - 1);
                f.routes.push(RouteDecl {
                    receiver: receiver.clone(),
                    method: cm[1].to_string(),
                    path_expr: args[0].clone(),
                    line,
                });
                pos = next_end;
            }
            continue;
        }
        if args.len() >= 2 {
            f.routes.push(RouteDecl {
                receiver,
                method,
                path_expr: args[0].clone(),
                line,
            }); // app.get('setting') ha un solo argomento
        }
    }

    // chiamate a funzioni con app/router come primo argomento: require('./routes')(app), routes(app)
    for m in all(&FN_CALL) {
        f.calls.push(Call {
            callee: m[1].to_string(),
            arg: m[3].to_string(),
        });
    }
    f.text = text;
    f
}

// ---- progetto ----

fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// `path.resolve(dir, spec)` senza toccare il disco
fn resolve_path(dir: &Path, spec: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in dir.join(spec).components() {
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

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn resolve_module(from_file: &Path, spec: &str) -> Option<PathBuf> {
    let base = resolve_path(from_file.parent().unwrap_or(Path::new("/")), spec);
    let mut candidates = vec![base.clone()];
    candidates.extend(EXTENSIONS.iter().map(|e| with_suffix(&base, e)));
    candidates.extend(EXTENSIONS.iter().map(|e| base.join(format!("index{e}"))));
    // import './x.js' di un sorgente TS
    let b = base.to_string_lossy().to_string();
    for js in [".cjs", ".mjs", ".js"] {
        if let Some(stem) = b.strip_suffix(js) {
            candidates.extend(
                [".ts", ".tsx", ".mts", ".cts"]
                    .iter()
                    .map(|e| PathBuf::from(format!("{stem}{e}"))),
            );
            break;
        }
    }
    candidates.into_iter().find(|c| is_file(c))
}

re!(
    RUNNER_RE,
    r"^(node|nodemon|ts-node|ts-node-dev|tsx|npx|cross-env|[A-Z_]+=.*)$".to_string()
);

/// File di avvio: main di package.json, script start/dev, poi i nomi più comuni
fn entry_file(root: &Path) -> Option<(PathBuf, &'static str)> {
    let pkg: Value = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(json!({}));
    let exists = |rel: &str| {
        let f = resolve_path(root, rel);
        is_file(&f).then_some(f)
    };
    let try_module = |rel: &str| {
        exists(rel).or_else(|| {
            let spec = if rel.starts_with('.') {
                rel.to_string()
            } else {
                format!("./{rel}")
            };
            resolve_module(&root.join("x"), &spec)
        })
    };
    if let Some(main) = pkg
        .get("main")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        && let Some(f) = try_module(main)
    {
        return Some((f, "main"));
    }
    for script in ["start", "dev", "serve"] {
        let Some(cmd) = pkg
            .get("scripts")
            .and_then(|s| s.get(script))
            .and_then(Value::as_str)
        else {
            continue;
        };
        for token in cmd.split(|c: char| c.is_whitespace()) {
            if token.is_empty() || token.starts_with('-') || is_match(&RUNNER_RE, token) {
                continue;
            }
            if token.contains(['\\', '/', '.'])
                && let Some(f) = try_module(token)
            {
                let from = match script {
                    "start" => "start",
                    "dev" => "dev",
                    _ => "serve",
                };
                return Some((f, from));
            }
        }
    }
    for rel in [
        "server.js",
        "app.js",
        "index.js",
        "src/server.ts",
        "src/index.ts",
        "src/app.ts",
        "src/main.ts",
        "src/server.js",
        "src/index.js",
        "src/app.js",
        "bin/www",
    ] {
        if let Some(f) = exists(rel) {
            return Some((f, "default"));
        }
    }
    None
}

re!(TEST_FILE_RE, r"\.(test|spec|d)\.[cm]?[jt]sx?$".to_string());

fn project_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        // readdirSync di Node (libuv) ordina i nomi byte per byte
        let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= MAX_FILES {
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if name.starts_with('.') && ft.is_dir() {
                continue;
            }
            let p = dir.join(&name);
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    walk(&p, out);
                }
                continue;
            }
            if EXTENSIONS.contains(&crate::mime::extname(&name)) && !is_match(&TEST_FILE_RE, &name)
            {
                out.push(p);
            }
        }
    }
    let mut out = vec![];
    walk(root, &mut out);
    out
}

// ---- percorsi: parti di testo e parti sconosciute ----

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Part {
    Text(String),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Node {
    id: String,
    file: PathBuf,
    kind: &'static str,
}

struct Discover {
    cache: RefCell<HashMap<PathBuf, Option<Rc<FileInfo>>>>,
    nodes: RefCell<IndexMap<String, Rc<Node>>>,
}

re!(SINGLE_ID, format!(r"^({ID})$"));
re!(
    REQ_EXPR,
    format!(r#"^require\(\s*['"]{REL}['"]\s*\)(?:\s*\.\s*({ID}))?$"#)
);
re!(MEMBER_EXPR, format!(r"^({ID})\s*\.\s*({ID})$"));
re!(
    CALL_EXPR,
    format!(r#"^(require\(\s*['"]{REL}['"]\s*\)|{ID})\s*\("#)
);
re!(REQ_CALLEE, r#"^require\(\s*['"](.+)['"]\s*\)$"#.to_string());
re!(AS_CONST, r"\s+as\s+const$".to_string());
re!(QUOTED, r#"(?s)^(['"]).*\1$"#.to_string());
re!(TEMPLATE, r"^`[\s\S]*`$".to_string());
re!(PARENS, r"(?s)^\((.*)\)$".to_string());
re!(STARTS_BRACKET, r"^\[".to_string());
re!(ENDS_CALL, r"\(\s*\)?$".to_string());
re!(ARROW, r"=>".to_string());
re!(FUNCTION_KW, r"^function\b".to_string());

impl Discover {
    fn load(&self, file: &Path) -> Option<Rc<FileInfo>> {
        if let Some(f) = self.cache.borrow().get(file) {
            return f.clone();
        }
        let f = std::fs::metadata(file)
            .ok()
            .filter(|m| m.is_file() && m.len() <= MAX_FILE_SIZE)
            .and_then(|_| std::fs::read(file).ok())
            .map(|b| Rc::new(parse_file(file, &String::from_utf8_lossy(&b))));
        self.cache
            .borrow_mut()
            .insert(file.to_path_buf(), f.clone());
        f
    }

    fn node(&self, f: &FileInfo, name: &str, kind: &'static str) -> Rc<Node> {
        let id = format!("{}#{name}", f.file.to_string_lossy());
        self.nodes
            .borrow_mut()
            .entry(id.clone())
            .or_insert_with(|| {
                Rc::new(Node {
                    id,
                    file: f.file.clone(),
                    kind,
                })
            })
            .clone()
    }

    fn export_node(&self, file: &Path, name: &str, seen: &mut HashSet<String>) -> Option<Rc<Node>> {
        let f = self.load(file)?;
        let key = format!("{}:{name}", file.to_string_lossy());
        if !seen.insert(key) {
            return None;
        }
        let spec = f.exports.get(name);
        if let Some(l) = spec.and_then(|s| s.local.clone()) {
            return self.local_node(&f, &l, seen);
        }
        if let Some(s) = spec.and_then(|s| s.spec.clone()) {
            let t = resolve_module(file, &s)?;
            return self.export_node(
                &t,
                spec.and_then(|s| s.name.as_deref()).unwrap_or("default"),
                seen,
            );
        }
        if name != "default" {
            for r in &f.reexports {
                if let Some(t) = resolve_module(file, r)
                    && let Some(n) = self.export_node(&t, name, seen)
                {
                    return Some(n);
                }
            }
        }
        None
    }

    /// Router restituito da una funzione esportata (factory): l'unico router creato nel file
    fn factory_node(&self, file: &Path, name: &str) -> Option<Rc<Node>> {
        let f = self.load(file)?;
        let spec = f.exports.get(name);
        let fn_param = spec.and_then(|s| s.fn_param.clone());
        let ok = if name == "default" {
            f.default_fn.is_some() || fn_param.is_some()
        } else {
            fn_param.is_some()
        };
        if !ok {
            return None;
        }
        let routers: Vec<&String> = f
            .routers
            .iter()
            .filter(|(_, k)| **k == "router")
            .map(|(n, _)| n)
            .collect();
        (routers.len() == 1).then(|| self.node(&f, routers[0], "router"))
    }

    fn local_node(&self, f: &FileInfo, name: &str, seen: &mut HashSet<String>) -> Option<Rc<Node>> {
        if let Some(kind) = f.routers.get(name) {
            return Some(self.node(f, name, kind));
        }
        if f.fn_params.contains(name) {
            return Some(self.node(f, &format!("({name})"), "param"));
        }
        let imp = f.imports.get(name)?;
        let t = resolve_module(&f.file, &imp.spec)?;
        self.export_node(&t, &imp.name, seen)
    }

    fn default_import_spec(f: &FileInfo, name: &str) -> Option<String> {
        f.namespaces.get(name).cloned().or_else(|| {
            f.imports
                .get(name)
                .filter(|i| i.name == "default")
                .map(|i| i.spec.clone())
        })
    }

    /// Espressione usata come router in app.use(…): nome, require('./x'), x.y, chiamata di factory
    fn expr_node(&self, f: &FileInfo, expr: &str) -> Option<Rc<Node>> {
        if let Some(m) = first_caps(&SINGLE_ID, expr) {
            return self.local_node(f, &m[1], &mut HashSet::new());
        }
        if let Some(m) = first_caps(&REQ_EXPR, expr) {
            let t = resolve_module(&f.file, &m[1])?;
            return self.export_node(&t, group(&m, 2).unwrap_or("default"), &mut HashSet::new());
        }
        if let Some(m) = first_caps(&MEMBER_EXPR, expr) {
            let target = Self::default_import_spec(f, &m[1])?;
            let t = resolve_module(&f.file, &target)?;
            return self.export_node(&t, &m[2], &mut HashSet::new());
        }
        if let Some(m) = first_caps(&CALL_EXPR, expr) {
            let (file, name) = self.callee_export(f, &m[1])?;
            return self.factory_node(&file, &name);
        }
        None
    }

    /// File e nome dell'export chiamato come funzione
    fn callee_export(&self, f: &FileInfo, callee: &str) -> Option<(PathBuf, String)> {
        if let Some(r) = first_caps(&REQ_CALLEE, callee) {
            let t = resolve_module(&f.file, &r[1])?;
            return Some((t, "default".into()));
        }
        let imp = f.imports.get(callee)?;
        let t = resolve_module(&f.file, &imp.spec)?;
        Some((t, imp.name.clone()))
    }

    fn eval_path(&self, f: &FileInfo, expr: &str, depth: usize) -> Vec<Part> {
        let trimmed = kelbo_ext::js::trim(expr);
        let expr = AS_CONST.replace(trimmed, "").into_owned();
        let expr = expr.as_str();
        if depth > 8 {
            return vec![Part::Unknown(expr.to_string())];
        }
        if is_match(&QUOTED, expr) {
            return vec![Part::Text(unquote(expr))];
        }
        let eb = expr.as_bytes();
        if is_match(&TEMPLATE, expr) && skip_string(eb, 0) == eb.len() {
            let mut parts = vec![];
            let body = &expr[1..expr.len() - 1];
            let bb = body.as_bytes();
            let mut buf: Vec<u8> = vec![];
            let mut i = 0;
            while i < bb.len() {
                if bb[i] == b'\\' {
                    if let Some(&n) = bb.get(i + 1) {
                        buf.push(n);
                    }
                    i += 2;
                    continue;
                }
                if bb[i] == b'$' && bb.get(i + 1) == Some(&b'{') {
                    let end = skip_balanced(bb, i + 1);
                    if !buf.is_empty() {
                        parts.push(Part::Text(String::from_utf8_lossy(&buf).into_owned()));
                    }
                    buf.clear();
                    let inner = body
                        .get(i + 2..end.saturating_sub(1).max(i + 2))
                        .unwrap_or("");
                    parts.extend(self.eval_path(f, inner, depth + 1));
                    i = end;
                    continue;
                }
                buf.push(bb[i]);
                i += 1;
            }
            if !buf.is_empty() {
                parts.push(Part::Text(String::from_utf8_lossy(&buf).into_owned()));
            }
            return parts;
        }
        let sum = split_top(expr, b'+');
        if sum.len() > 1 {
            return sum
                .iter()
                .flat_map(|p| self.eval_path(f, p, depth + 1))
                .collect();
        }
        if is_match(&PARENS, expr) && skip_balanced(eb, 0) == eb.len() {
            return self.eval_path(f, &expr[1..expr.len() - 1], depth + 1);
        }
        if let Some(m) = first_caps(&SINGLE_ID, expr) {
            if let Some(c) = f.consts.get(&m[1]) {
                return self.eval_path(f, c, depth + 1);
            }
            if let Some(imp) = f.imports.get(&m[1])
                && let Some(t) = resolve_module(&f.file, &imp.spec)
                && let Some(v) = self.exported_const(&t, &imp.name, depth)
            {
                return v;
            }
        }
        if let Some(m) = first_caps(&MEMBER_EXPR, expr)
            && let Some(target) = Self::default_import_spec(f, &m[1])
            && let Some(t) = resolve_module(&f.file, &target)
            && let Some(v) = self.exported_const(&t, &m[2], depth)
        {
            return v;
        }
        vec![Part::Unknown(expr.to_string())]
    }

    fn exported_const(&self, file: &Path, name: &str, depth: usize) -> Option<Vec<Part>> {
        let f = self.load(file)?;
        let l = f.exports.get(name)?.local.clone()?;
        let c = f.consts.get(&l)?.clone();
        let v = self.eval_path(&f, &c, depth + 1);
        (!v.iter().any(|p| matches!(p, Part::Unknown(_)))).then_some(v)
    }

    /// Un argomento di use() è un percorso se è un testo (anche da costanti) o un'espressione
    /// seguita da un router (es. app.use(config.prefix, router))
    fn looks_like_path(&self, f: &FileInfo, expr: &str, rest: &[String]) -> Option<Vec<Part>> {
        let v = self.eval_path(f, expr, 0);
        if !v.iter().any(|p| matches!(p, Part::Unknown(_))) {
            return Some(v);
        }
        if is_match(&STARTS_BRACKET, expr)
            || is_match(&ENDS_CALL, expr)
            || is_match(&ARROW, expr)
            || is_match(&FUNCTION_KW, expr)
        {
            return None;
        }
        (rest.iter().any(|a| self.expr_node(f, a).is_some()) && self.expr_node(f, expr).is_none())
            .then_some(v)
    }
}

/// Percorso completo: "/" tra i pezzi, niente doppie barre, le parti sconosciute come «espressione»
fn join_path(parts: &[Part]) -> String {
    let text: String = parts
        .iter()
        .map(|p| match p {
            Part::Unknown(u) => format!("/«{u}»/"),
            Part::Text(t) => t.clone(),
        })
        .collect();
    let mut joined = String::from("/");
    for c in text.chars() {
        if c == '/' && joined.ends_with('/') {
            continue;
        }
        joined.push(c);
    }
    if joined.chars().count() > 1 && joined.ends_with('/') {
        joined.pop();
    }
    joined
}

// ---- ordine di localeCompare (collazione ICU di base) ----

const ASCII_ORDER: &[&str] = &[
    " ", "_", "-", ",", ";", ":", "!", "?", ".", "'", "\"", "«", "»", "(", ")", "[", "]", "{", "}",
    "@", "*", "/", "\\", "&", "#", "%", "`", "^", "+", "<", "=", ">", "|", "~", "$", "0", "1", "2",
    "3", "4", "5", "6", "7", "8", "9", "aA", "bB", "cC", "dD", "eE", "fF", "gG", "hH", "iI", "jJ",
    "kK", "lL", "mM", "nN", "oO", "pP", "qQ", "rR", "sS", "tT", "uU", "vV", "wW", "xX", "yY", "zZ",
];

fn primary(c: char) -> u32 {
    for (i, g) in ASCII_ORDER.iter().enumerate() {
        if g.contains(c) {
            return i as u32;
        }
    }
    1000 + c as u32
}

/// `a.localeCompare(b)`: prima le lettere senza distinzione di maiuscole (con l'ordine della
/// punteggiatura di ICU), poi le minuscole prima delle maiuscole
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let pa: Vec<u32> = a.chars().map(primary).collect();
    let pb: Vec<u32> = b.chars().map(primary).collect();
    pa.cmp(&pb).then_with(|| {
        let ta: Vec<bool> = a.chars().map(|c| c.is_ascii_uppercase()).collect();
        let tb: Vec<bool> = b.chars().map(|c| c.is_ascii_uppercase()).collect();
        ta.cmp(&tb)
    })
}

/// Rotte del progetto: { entry, routes, autoloaders, files }
pub fn discover(root: &Path) -> Value {
    let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let root = root_abs.as_path();
    let d = Discover {
        cache: RefCell::new(HashMap::new()),
        nodes: RefCell::new(IndexMap::new()),
    };
    let entry = entry_file(root);
    let mut files: IndexSet<PathBuf> = project_files(root).into_iter().collect();
    if let Some((e, _)) = &entry {
        files.insert(e.clone());
    }

    // file raggiungibili dall'avvio seguendo gli import relativi
    let mut reached: HashSet<PathBuf> = HashSet::new();
    if let Some((e, _)) = &entry {
        let mut stack = vec![e.clone()];
        while let Some(file) = stack.pop() {
            if reached.contains(&file) {
                continue;
            }
            let Some(f) = d.load(&file) else { continue };
            reached.insert(file.clone());
            let mut specs: Vec<String> = f.imports.values().map(|i| i.spec.clone()).collect();
            specs.extend(f.namespaces.values().cloned());
            specs.extend(f.reexports.iter().cloned());
            specs.extend(f.exports.values().filter_map(|e| e.spec.clone()));
            specs.extend(
                all_caps(&DYN_IMPORT, &f.text)
                    .iter()
                    .map(|m| m[1].to_string()),
            );
            for spec in specs {
                if let Some(t) = resolve_module(&file, &spec) {
                    files.insert(t.clone());
                    stack.push(t);
                }
            }
        }
    }

    // ---- grafo: mount (padre → figlio, prefisso) ----
    struct Edge {
        from: Rc<Node>,
        to: Rc<Node>,
        prefix: Vec<Part>,
    }
    struct Route {
        node: Rc<Node>,
        method: String,
        parts: Vec<Part>,
        file: PathBuf,
        line: usize,
    }
    let mut edges: Vec<Edge> = vec![];
    let mut routes: Vec<Route> = vec![];
    let mut autoloaders: Vec<PathBuf> = vec![];
    for file in files.iter() {
        let Some(f) = d.load(file) else { continue };
        if f.autoload {
            autoloaders.push(file.clone());
        }
        for mt in &f.mounts {
            let Some(from) = d.local_node(&f, &mt.receiver, &mut HashSet::new()) else {
                continue;
            };
            if mt.args.is_empty() {
                continue;
            }
            let prefix = d.looks_like_path(&f, &mt.args[0], &mt.args[1..]);
            let targets = if prefix.is_some() {
                &mt.args[1..]
            } else {
                &mt.args[..]
            };
            for a in targets {
                if let Some(to) = d.expr_node(&f, a)
                    && !Rc::ptr_eq(&to, &from)
                {
                    edges.push(Edge {
                        from: from.clone(),
                        to,
                        prefix: prefix.clone().unwrap_or_default(),
                    });
                }
            }
        }
        for c in &f.calls {
            let Some((tfile, tname)) = d.callee_export(&f, &c.callee) else {
                continue;
            };
            let Some(tf) = d.load(&tfile) else { continue };
            let param = if tname == "default" {
                tf.default_fn.clone()
            } else {
                tf.exports.get(&tname).and_then(|e| e.fn_param.clone())
            };
            let Some(param) = param else { continue };
            if let Some(from) = d.local_node(&f, &c.arg, &mut HashSet::new()) {
                let to = d.node(&tf, &format!("({param})"), "param");
                edges.push(Edge {
                    from,
                    to,
                    prefix: vec![],
                });
            }
        }
        for r in &f.routes {
            if let Some(n) = d.local_node(&f, &r.receiver, &mut HashSet::new()) {
                routes.push(Route {
                    node: n,
                    method: r.method.clone(),
                    parts: d.eval_path(&f, &r.path_expr, 0),
                    file: file.clone(),
                    line: r.line,
                });
            }
        }
    }

    // radici: le app raggiungibili dall'avvio (tutte le app se non ce ne sono)
    let nodes: Vec<Rc<Node>> = d.nodes.borrow().values().cloned().collect();
    let mut roots: Vec<Rc<Node>> = nodes
        .iter()
        .filter(|n| n.kind == "app" && reached.contains(&n.file))
        .cloned()
        .collect();
    if roots.is_empty() {
        roots = nodes.iter().filter(|n| n.kind == "app").cloned().collect();
    }
    let mut prefixes: HashMap<String, Vec<Vec<Part>>> =
        roots.iter().map(|r| (r.id.clone(), vec![vec![]])).collect();
    let mut queue: std::collections::VecDeque<Rc<Node>> = roots.iter().cloned().collect();
    let mut steps = 0;
    while let Some(n) = queue.pop_front() {
        if steps >= 10000 {
            break;
        }
        steps += 1;
        for e in edges.iter().filter(|x| Rc::ptr_eq(&x.from, &n)) {
            let mut list = prefixes.get(&e.to.id).cloned().unwrap_or_default();
            let mut known: HashSet<Vec<Part>> = list.iter().cloned().collect();
            let mut added = false;
            for p in prefixes.get(&n.id).cloned().unwrap_or_default() {
                let mut next = p.clone();
                next.extend(e.prefix.iter().cloned());
                if list.len() >= MAX_PREFIXES || known.contains(&next) {
                    continue;
                }
                list.push(next.clone());
                known.insert(next);
                added = true;
            }
            prefixes.insert(e.to.id.clone(), list);
            if added {
                queue.push_back(e.to.clone());
            }
        }
    }

    let rel = |file: &Path| -> String {
        let r = file
            .strip_prefix(root)
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|_| file.to_path_buf());
        r.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut out: Vec<(String, String, Value)> = vec![];
    let mut seen = HashSet::new();
    for r in &routes {
        let attached = prefixes.get(&r.node.id);
        let unknown_root = vec![vec![Part::Unknown("?".into())]]; // router mai montato su un'app trovata
        let list = attached.unwrap_or(&unknown_root);
        for prefix in list {
            let mut parts = prefix.clone();
            parts.extend(r.parts.iter().cloned());
            let unresolved: Vec<String> = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Unknown(u) => Some(u.clone()),
                    _ => None,
                })
                .collect();
            let full = join_path(&parts);
            let id = format!(
                "{} {full} {}:{}",
                r.method,
                r.file.to_string_lossy(),
                r.line
            );
            if !seen.insert(id) {
                continue;
            }
            let method = if r.method == "all" {
                "ALL".to_string()
            } else {
                r.method.to_uppercase()
            };
            out.push((
                full.clone(),
                method.clone(),
                json!({
                    "method": method, "path": full, "complete": unresolved.is_empty(), "unresolved": unresolved,
                    "file": rel(&r.file), "line": r.line, "attached": attached.is_some(),
                }),
            ));
        }
    }
    out.sort_by(|a, b| locale_compare(&a.0, &b.0).then_with(|| locale_compare(&a.1, &b.1)));
    json!({
        "entry": entry.as_ref().map(|(f, from)| json!({ "file": rel(f), "from": from })),
        "routes": out.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>(),
        "autoloaders": autoloaders.iter().map(|f| rel(f)).collect::<Vec<_>>(),
        "files": files.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testo_e_percorsi() {
        assert_eq!(
            strip_comments("a // x\nb /* y\nz */ c 'd//e'"),
            "a     \nb     \n     c 'd//e'"
        );
        assert_eq!(
            split_top("a, f(b, c), 'd,e'", b','),
            vec!["a", "f(b, c)", "'d,e'"]
        );
        assert_eq!(split_top("", b','), Vec::<String>::new());
        assert_eq!(
            join_path(&[
                Part::Text("/api/".into()),
                Part::Unknown("x".into()),
                Part::Text("/u/".into())
            ]),
            "/api/«x»/u"
        );
        assert_eq!(join_path(&[]), "/");
        let mut v = vec![
            "/xa", "/x/y", "/x-y", "/X", "/x/«a»", "/x/:id", "/x_y", "/x",
        ];
        v.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            v,
            vec![
                "/x", "/X", "/x_y", "/x-y", "/x/:id", "/x/«a»", "/x/y", "/xa"
            ]
        );
    }
}
