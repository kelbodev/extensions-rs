//! Valori JSON con la semantica di JavaScript che serve ai porting: `===`, `JSON.stringify`,
//! ordinamento predefinito degli array di stringhe, Map con chiavi qualunque.

use kelbo_ext::js;
use serde_json::{Map, Value};

/// `a === b` (undefined = None; oggetti e array sono uguali solo a se stessi: qui mai)
pub fn strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Object(_) | Value::Array(_)), _)
        | (_, Some(Value::Object(_) | Value::Array(_))) => false,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Numeri come li scrive JavaScript (1.0 → 1), ricorsivamente
pub fn js_numbers(v: &Value) -> Value {
    match v {
        Value::Number(n) => n.as_f64().map_or(v.clone(), js::num),
        Value::Array(a) => Value::Array(a.iter().map(js_numbers).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), js_numbers(x))).collect())
        }
        _ => v.clone(),
    }
}

/// `JSON.stringify(v)` (undefined → "undefined", come confronto)
pub fn stringify(v: Option<&Value>) -> String {
    v.map_or("undefined".into(), |v| {
        serde_json::to_string(&js_numbers(v)).unwrap_or_default()
    })
}

/// Confronto di `Array.prototype.sort()` senza funzione: per unità UTF-16 del testo
pub fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `Object.keys(o).sort()`
pub fn sorted_keys(o: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<String> = o.keys().cloned().collect();
    keys.sort_by(|a, b| js_cmp(a, b));
    keys
}

/// `new Map(list.map(x => [key(x), x]))`: chiave ripetuta → resta al primo posto, valore ultimo
#[derive(Clone, Debug, Default)]
pub struct JsMap {
    pub entries: Vec<(Option<Value>, Value)>,
}

impl JsMap {
    pub fn from_list(list: Option<&Value>, key: &str) -> JsMap {
        let mut m = JsMap::default();
        for x in list.and_then(Value::as_array).into_iter().flatten() {
            m.set(x.get(key).cloned(), x.clone());
        }
        m
    }
    pub fn set(&mut self, k: Option<Value>, v: Value) {
        match self
            .entries
            .iter_mut()
            .find(|(x, _)| strict_eq(x.as_ref(), k.as_ref()))
        {
            Some(e) => e.1 = v,
            None => self.entries.push((k, v)),
        }
    }
    pub fn get(&self, k: Option<&Value>) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(x, _)| strict_eq(x.as_ref(), k))
            .map(|(_, v)| v)
    }
    pub fn has(&self, k: Option<&Value>) -> bool {
        self.get(k).is_some()
    }
    pub fn keys(&self) -> Vec<Option<Value>> {
        self.entries.iter().map(|(k, _)| k.clone()).collect()
    }
}

/// Valore opzionale come JSON: undefined → chiave assente
pub fn put(out: &mut Map<String, Value>, k: &str, v: Option<Value>) {
    if let Some(v) = v {
        out.insert(k.to_string(), v);
    }
}

/// `String(v)` con undefined
pub fn string(v: Option<&Value>) -> String {
    js::string_or_undefined(v)
}

/// `String(n)` di JavaScript (Number::toString): cifre più brevi, notazione esponenziale
/// sotto 1e-6 e da 1e21 in su ("1e+21")
pub fn num_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == 0.0 {
        return "0".into();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // cifre più brevi che rileggono lo stesso numero: "d.ddddde±x"
    let e = format!("{:e}", n.abs());
    let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i64;
    let n_exp = exp.parse::<i64>().unwrap_or(0) + 1; // posizione del punto decimale
    let body = if k <= n_exp && n_exp <= 21 {
        format!("{digits}{}", "0".repeat((n_exp - k) as usize))
    } else if 0 < n_exp && n_exp <= 21 {
        format!(
            "{}.{}",
            &digits[..n_exp as usize],
            &digits[n_exp as usize..]
        )
    } else if -6 < n_exp && n_exp <= 0 {
        format!("0.{}{digits}", "0".repeat((-n_exp) as usize))
    } else {
        let e = n_exp - 1;
        let es = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{es}")
        } else {
            format!("{}.{}e{es}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// Chiave che JavaScript mette per prima negli oggetti (indice di array: intero canonico < 2³²−1)
fn index_key(k: &str) -> Option<u32> {
    let n: u32 = k.parse().ok()?;
    (n < u32::MAX && n.to_string() == k).then_some(n)
}

/// Oggetto con le chiavi nell'ordine di JavaScript: prima gli indici in ordine crescente
pub fn js_key_order(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut idx: Vec<(u32, String, Value)> = vec![];
            let mut rest: Vec<(String, Value)> = vec![];
            for (k, x) in o {
                match index_key(&k) {
                    Some(i) => idx.push((i, k, js_key_order(x))),
                    None => rest.push((k, js_key_order(x))),
                }
            }
            idx.sort_by_key(|(i, _, _)| *i);
            let mut out = Map::new();
            for (_, k, x) in idx {
                out.insert(k, x);
            }
            for (k, x) in rest {
                out.insert(k, x);
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(js_key_order).collect()),
        other => other,
    }
}

/// `JSON.stringify(v)` con i numeri scritti da JavaScript e le chiavi nell'ordine di JavaScript
pub fn js_stringify(v: &Value) -> String {
    let mut out = String::new();
    write_js(&js_key_order(v.clone()), &mut out);
    out
}

fn write_js(v: &Value, out: &mut String) {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => out.push_str(&if f.is_finite() {
                num_to_string(f)
            } else {
                "null".into()
            }),
            _ => out.push_str(&n.to_string()),
        },
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_js(x, out);
            }
            out.push('}');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeri_e_chiavi_come_javascript() {
        for (n, s) in [
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1.5e-7, "1.5e-7"),
            (1e-6, "0.000001"),
            (0.1, "0.1"),
            (-2.5, "-2.5"),
            (123.456, "123.456"),
            (1e16, "10000000000000000"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
        ] {
            assert_eq!(num_to_string(n), s);
        }
        let v: Value =
            serde_json::from_str(r#"{"b":1,"10":2.0,"9":[1.5e300,{"x":0}],"01":3}"#).unwrap();
        assert_eq!(
            js_stringify(&v),
            r#"{"9":[1.5e+300,{"x":0}],"10":2,"b":1,"01":3}"#
        );
        assert_eq!(stringify(Some(&json!({"a": 1.0}))), r#"{"a":1}"#);
    }
}
