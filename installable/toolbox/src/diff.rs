//! JSON (formattazione, compressione, chiavi ordinate, errori con riga e colonna) e confronto
//! (Myers per righe, JSON per percorsi), come `view.js` 1.x

use serde_json::{Map, Value, json};

pub const MAX_DIFF_LINES: usize = 20000;

pub fn sort_keys(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.into_iter().map(sort_keys).collect()),
        Value::Object(m) => {
            let mut keys: Vec<(String, Value)> = m.into_iter().collect();
            keys.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                keys.into_iter()
                    .map(|(k, v)| (k, sort_keys(v)))
                    .collect::<Map<_, _>>(),
            )
        }
        v => v,
    }
}

/// Errore di sintassi: messaggio, riga e colonna (da 1)
pub struct JsonError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

pub fn parse(text: &str) -> Result<Value, JsonError> {
    serde_json::from_str(text).map_err(|e| {
        let full = e.to_string();
        let message = full.split(" at line ").next().unwrap_or(&full).to_string();
        JsonError {
            message,
            line: e.line(),
            col: e.column(),
        }
    })
}

/// Testo con il rientro scelto ("2", "4", "tab")
pub fn pretty(v: &Value, indent: &str) -> String {
    let ind: Vec<u8> = match indent {
        "tab" => b"\t".to_vec(),
        "4" => b"    ".to_vec(),
        _ => b"  ".to_vec(),
    };
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(&ind);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    serde::Serialize::serialize(v, &mut ser).expect("json");
    String::from_utf8(out).unwrap_or_default()
}

pub fn type_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    Eq(usize, usize),
    Del(usize),
    Ins(usize),
}

/// Myers O(ND): le operazioni per passare da a a b
pub fn myers<T: PartialEq>(a: &[T], b: &[T]) -> Vec<Op> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (n + m) as usize;
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    let mut trace: Vec<Vec<isize>> = vec![];
    'outer: for d in 0..=max as isize {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let i = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) {
                v[i + 1]
            } else {
                v[i - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                break 'outer;
            }
            k += 2;
        }
    }
    let mut ops = vec![];
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        if x <= 0 && y <= 0 {
            break;
        }
        let vv = &trace[d as usize];
        let k = x - y;
        let i = |k: isize| (k + off) as usize;
        let prev_k = if k == -d || (k != d && vv[i(k - 1)] < vv[i(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = vv[i(prev_k)];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Eq(x as usize, y as usize));
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                ops.push(Op::Ins(y as usize));
            } else {
                x -= 1;
                ops.push(Op::Del(x as usize));
            }
        }
    }
    ops.reverse();
    ops
}

/// Una riga del confronto: tipo (eq, rem, ins), numeri di riga dei due lati, testo
pub struct Row {
    pub kind: &'static str,
    pub ln: Option<usize>,
    pub rn: Option<usize>,
    pub text: String,
}

pub struct TextDiff {
    pub rows: Vec<Row>,
    pub added: usize,
    pub removed: usize,
}

/// Differenze per riga (vista unificata: le tolte prima delle aggiunte di ogni blocco)
pub fn diff_text(left: &str, right: &str, ws: bool, case: bool) -> Option<TextDiff> {
    let split = |s: &str| -> Vec<String> {
        s.split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect()
    };
    let (la, lb) = (split(left), split(right));
    if la.len() + lb.len() > MAX_DIFF_LINES * 2 {
        return None;
    }
    let key = |l: &String| {
        let mut s = if ws {
            l.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            l.clone()
        };
        if case {
            s = s.to_lowercase();
        }
        s
    };
    let ka: Vec<String> = la.iter().map(key).collect();
    let kb: Vec<String> = lb.iter().map(key).collect();
    let ops = myers(&ka, &kb);
    let (mut rows, mut added, mut removed) = (vec![], 0, 0);
    let mut i = 0;
    while i < ops.len() {
        if let Op::Eq(a, b) = ops[i] {
            rows.push(Row {
                kind: "eq",
                ln: Some(a + 1),
                rn: Some(b + 1),
                text: la[a].clone(),
            });
            i += 1;
            continue;
        }
        let (mut dels, mut ins) = (vec![], vec![]);
        while i < ops.len() && !matches!(ops[i], Op::Eq(..)) {
            match ops[i] {
                Op::Del(a) => dels.push(a),
                Op::Ins(b) => ins.push(b),
                Op::Eq(..) => {}
            }
            i += 1;
        }
        removed += dels.len();
        added += ins.len();
        for a in dels {
            rows.push(Row {
                kind: "rem",
                ln: Some(a + 1),
                rn: None,
                text: la[a].clone(),
            });
        }
        for b in ins {
            rows.push(Row {
                kind: "ins",
                ln: None,
                rn: Some(b + 1),
                text: lb[b].clone(),
            });
        }
    }
    Some(TextDiff {
        rows,
        added,
        removed,
    })
}

/// Differenze tra due valori JSON per percorso ($.a.b[2])
pub fn diff_json(a: &Value, b: &Value, path: &str, out: &mut Vec<Value>) {
    let key = |k: &str| {
        let ident = k
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
        if ident {
            format!(".{k}")
        } else {
            format!("[{}]", Value::String(k.into()))
        }
    };
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            for i in 0..x.len().max(y.len()) {
                let p = format!("{path}[{i}]");
                match (x.get(i), y.get(i)) {
                    (None, Some(v)) => out.push(json!({ "path": p, "kind": "added", "after": v.to_string() })),
                    (Some(v), None) => out.push(json!({ "path": p, "kind": "removed", "before": v.to_string() })),
                    (Some(u), Some(v)) => diff_json(u, v, &p, out),
                    _ => {}
                }
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))).collect();
            keys.sort();
            for k in keys {
                let p = format!("{path}{}", key(k));
                match (x.get(k), y.get(k)) {
                    (Some(v), None) => out.push(json!({ "path": p, "kind": "removed", "before": v.to_string() })),
                    (None, Some(v)) => out.push(json!({ "path": p, "kind": "added", "after": v.to_string() })),
                    (Some(u), Some(v)) => diff_json(u, v, &p, out),
                    _ => {}
                }
            }
        }
        _ if a != b => out.push(json!({ "path": path, "kind": "changed", "before": a.to_string(), "after": b.to_string() })),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn righe_e_percorsi() {
        let d = diff_text("a\nb\nc\nd", "a\nB\nc\nd\ne", false, false).unwrap();
        let kinds: Vec<&str> = d.rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, ["eq", "rem", "ins", "eq", "eq", "ins"]);
        assert_eq!((d.added, d.removed), (2, 1));
        let d = diff_text("a\nb", "A\nb", false, true).unwrap();
        assert_eq!(d.added, 0);
        let d = diff_text("", "", false, false).unwrap();
        assert_eq!(d.added + d.removed, 0);
        let mut out = vec![];
        diff_json(
            &json!({"a": 1, "b": [1, 2], "c": {"x y": 1}}),
            &json!({"a": 2, "b": [1], "d": true, "c": {}}),
            "$",
            &mut out,
        );
        let paths: Vec<String> = out
            .iter()
            .map(|c| {
                format!(
                    "{} {}",
                    c["kind"].as_str().unwrap(),
                    c["path"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(
            paths,
            [
                "changed $.a",
                "removed $.b[1]",
                "removed $.c[\"x y\"]",
                "added $.d"
            ]
        );
    }

    #[test]
    fn json_con_errori_e_rientri() {
        let e = parse("{\n  \"a\": 1,\n  b: 2}").err().unwrap();
        assert_eq!((e.line, e.col), (3, 3));
        let v = sort_keys(parse(r#"{"b":1,"a":[1]}"#).ok().unwrap());
        assert_eq!(pretty(&v, "2"), "{\n  \"a\": [\n    1\n  ],\n  \"b\": 1\n}");
        assert_eq!(
            pretty(&v, "tab"),
            "{\n\t\"a\": [\n\t\t1\n\t],\n\t\"b\": 1\n}"
        );
    }
}
