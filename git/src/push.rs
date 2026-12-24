//! Parametri di push per progetto: `{ <progetto>: [{ id, label, args: ['-o', 'promote'] }] }`.
//! Solo parametri noti: -o/--push-option con un valore e alcune opzioni senza valore. Niente
//! remote, refspec o opzioni che fanno eseguire programmi (--receive-pack, --exec…): con un
//! remote locale verrebbero eseguiti su questa macchina.

use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Error, Map, Result, Value, js, json};
use regex::Regex;
use std::sync::LazyLock;

const PUSH_FLAGS: [&str; 17] = [
    "--tags",
    "--follow-tags",
    "--no-verify",
    "--force-with-lease",
    "--set-upstream",
    "-u",
    "--atomic",
    "--dry-run",
    "-n",
    "--signed",
    "--no-signed",
    "--verbose",
    "-v",
    "--quiet",
    "-q",
    "--no-follow-tags",
    "--prune",
];
pub const MAX_PRESETS: usize = 20;
const MAX_ARGS: usize = 20;
static REMOTE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,99}$").unwrap());

/// `/^[^\u0000-\u001f\u007f]{1,200}$/`
fn push_option_ok(v: &str) -> bool {
    let n = js::length(v);
    (1..=200).contains(&n) && !v.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}')
}

/// `s.slice(0, n)` in unità UTF-16 (senza spezzare una coppia surrogata)
pub fn slice16(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

/// `\s` di JavaScript
fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// `/"([^"]*)"|'([^']*)'|(\S+)/g`: parole, con le virgolette per i valori con spazi
fn tokenize(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if js_space(c) {
            i += 1;
            continue;
        }
        if (c == '"' || c == '\'')
            && let Some(end) = chars[i + 1..].iter().position(|&x| x == c)
        {
            out.push(chars[i + 1..i + 1 + end].iter().collect());
            i += end + 2;
            continue;
        }
        let start = i;
        while i < chars.len() && !js_space(chars[i]) {
            i += 1;
        }
        out.push(chars[start..i].iter().collect());
    }
    out
}

/// Parametri normalizzati: `{ args, remote?, branch? }`
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub args: Vec<String>,
    pub remote: Option<String>,
    pub branch: Option<String>,
}

impl Parsed {
    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("args".into(), json!(self.args));
        if let Some(r) = &self.remote {
            m.insert("remote".into(), json!(r));
        }
        if let Some(b) = &self.branch {
            m.insert("branch".into(), json!(b));
        }
        m
    }
}

/// `parsePushArgs`: un array (già diviso) o una riga di testo
pub fn parse(input: Option<&Value>) -> Result<Parsed> {
    match input {
        Some(Value::Array(a)) => {
            check(a.iter().map(|v| js::string_or_undefined(Some(v))).collect())
        }
        None | Some(Value::Null) => check(tokenize("")),
        v => check(tokenize(&js::string(v))),
    }
}

/// "git push -o promote origin dev" → { args: ['-o', 'promote'], remote: 'origin', branch: 'dev' }.
/// Le parole che non sono opzioni sono remote e poi branch (al massimo due)
pub fn check(tokens: Vec<String>) -> Result<Parsed> {
    let mut tokens = tokens;
    if tokens.first().is_some_and(|t| t == "git") && tokens.get(1).is_some_and(|t| t == "push") {
        tokens.drain(..2);
    } else if tokens.first().is_some_and(|t| t == "push") {
        tokens.remove(0);
    }
    let (mut args, mut positional): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if !tok.starts_with('-') {
            if positional.len() >= 2 {
                return Err(Error::new(
                    400,
                    "push_arg_invalid",
                    json!({ "arg": slice16(tok, 80) }),
                ));
            }
            let ok = if positional.is_empty() {
                REMOTE_NAME_RE.is_match(tok)
            } else {
                crate::is_valid_branch_name(&json!(tok))
            };
            if !ok {
                let name = if positional.is_empty() {
                    "push_remote_invalid"
                } else {
                    "push_branch_invalid"
                };
                return Err(Error::new(400, name, json!({ "value": slice16(tok, 80) })));
            }
            positional.push(tok.clone());
            i += 1;
            continue;
        }
        if tok == "-o" || tok == "--push-option" {
            let value = tokens.get(i + 1);
            i += 1;
            match value {
                Some(v) if push_option_ok(v) && !v.starts_with('-') => {
                    args.push("-o".into());
                    args.push(v.clone());
                }
                _ => {
                    return Err(Error::new(
                        400,
                        "push_option_value",
                        json!({ "option": tok }),
                    ));
                }
            }
        } else if let Some(v) = tok.strip_prefix("--push-option=") {
            if !push_option_ok(v) {
                return Err(Error::new(
                    400,
                    "push_option_value",
                    json!({ "option": "--push-option" }),
                ));
            }
            args.push("-o".into());
            args.push(v.to_string());
        } else if tok.len() > 2
            && tok.starts_with("-o")
            && !tok.starts_with("-o-")
            && !tok[2..].starts_with(['\n', '\r', '\u{2028}', '\u{2029}'])
        {
            let v = &tok[2..];
            if !push_option_ok(v) {
                return Err(Error::new(
                    400,
                    "push_option_value",
                    json!({ "option": "-o" }),
                ));
            }
            args.push("-o".into());
            args.push(v.to_string());
        } else if PUSH_FLAGS.contains(&tok.as_str()) {
            args.push(tok.clone());
        } else {
            return Err(Error::new(
                400,
                "push_arg_invalid",
                json!({ "arg": slice16(tok, 80) }),
            ));
        }
        i += 1;
    }
    if args.is_empty() && positional.is_empty() {
        return Err(Error::new(400, "push_args_empty", json!({})));
    }
    if args.len() > MAX_ARGS * 2 {
        return Err(Error::new(400, "push_args_too_many", json!({})));
    }
    let mut pos = positional.into_iter();
    Ok(Parsed {
        args,
        remote: pos.next(),
        branch: pos.next(),
    })
}

/// `isText(v, max)`
pub fn is_text(v: Option<&Value>, max: usize) -> bool {
    match v {
        Some(Value::String(s)) => !js::trim(s).is_empty() && js::length(s) <= max,
        _ => false,
    }
}

/// Un profilo salvato: già nella forma normalizzata (-o valore, opzioni ammesse, remote e
/// branch a parte)
fn valid_preset(p: &Value) -> bool {
    if !js::truthy(Some(p)) {
        return false;
    }
    let id = match p.get("id") {
        v if js::truthy(v) => js::string(v),
        _ => String::new(),
    };
    if !KEY_RE.is_match(&id) || !is_text(p.get("label"), 60) {
        return false;
    }
    let Some(args) = p.get("args").and_then(Value::as_array) else {
        return false;
    };
    let nullish = |v: Option<&Value>| v.is_none_or(Value::is_null);
    if !nullish(p.get("branch")) && nullish(p.get("remote")) {
        return false;
    }
    let mut tokens: Vec<String> = args
        .iter()
        .map(|a| js::string_or_undefined(Some(a)))
        .collect();
    for k in ["remote", "branch"] {
        if js::truthy(p.get(k)) {
            // un valore che non è una stringa fa fallire il controllo (tok.startsWith)
            match p.get(k) {
                Some(Value::String(s)) => tokens.push(s.clone()),
                _ => return false,
            }
        }
    }
    let Ok(n) = check(tokens) else { return false };
    let same_args =
        Value::Array(n.args.iter().map(|a| json!(a)).collect()) == Value::Array(args.clone());
    let as_opt = |v: Option<&Value>| match v {
        None | Some(Value::Null) => Value::Null,
        Some(v) => v.clone(),
    };
    same_args
        && n.remote.map(Value::String).unwrap_or(Value::Null) == as_opt(p.get("remote"))
        && n.branch.map(Value::String).unwrap_or(Value::Null) == as_opt(p.get("branch"))
}

/// Regole della sezione `gitPushPresets`
pub fn validate(value: &Value) -> Result<()> {
    let Some(m) = value.as_object() else {
        return Err(Error::new(400, "push_presets_invalid", json!({ "id": "" })));
    };
    for (project, list) in m {
        let ok = KEY_RE.is_match(project)
            && list.as_array().is_some_and(|l| {
                let ids: Vec<Option<&Value>> = l.iter().map(|p| p.get("id")).collect();
                l.len() <= MAX_PRESETS
                    && l.iter().all(valid_preset)
                    && ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id))
            });
        if !ok {
            return Err(Error::new(
                400,
                "push_presets_invalid",
                json!({ "id": project }),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parole_e_parametri() {
        assert_eq!(
            tokenize(r#"-o "a b" 'c d' x"y z""#),
            vec!["-o", "a b", "c d", "x\"y", "z\""]
        );
        assert_eq!(tokenize("\"open"), vec!["\"open"]);
        let p = check(tokenize(
            "git push -o promote --push-option=ci.skip -oX --tags origin",
        ))
        .unwrap();
        assert_eq!(
            p.args,
            vec!["-o", "promote", "-o", "ci.skip", "-o", "X", "--tags"]
        );
        assert_eq!(p.remote.as_deref(), Some("origin"));
        assert_eq!(check(vec![]).unwrap_err().name, "push_args_empty");
        assert_eq!(
            check(vec!["--exec=x".into()]).unwrap_err().name,
            "push_arg_invalid"
        );
        assert_eq!(check(vec!["-o".into()]).unwrap_err().params["option"], "-o");
        assert_eq!(
            check(vec!["-o-x".into()]).unwrap_err().name,
            "push_arg_invalid"
        );
        assert_eq!(
            check(vec!["-x".into(), "y".into()]).unwrap_err().name,
            "push_arg_invalid"
        );
        assert_eq!(
            check(vec!["_bad".into()]).unwrap_err().name,
            "push_remote_invalid"
        );
        assert_eq!(slice16("a😀b", 2), "a");
    }
}
