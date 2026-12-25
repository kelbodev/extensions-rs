//! Diagramma ER (Kelbo 3): le posizioni delle tabelle di ogni diagramma (connessione +
//! database) in config.json (sezione dbDiagrams, esportabile). Lo schema lo legge il frontend
//! dal db-client. Stesse rotte, risposte, errori e regole della sezione di server.js della 1.2.0.
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use std::sync::Arc;

const MAX_DIAGRAMS: usize = 300;
const MAX_TABLES: usize = 3000;
const SECTION: &str = "dbDiagrams";

fn bad(name: &str) -> Error {
    Error::new(400, name, json!({}))
}

/// `connessione/database`, validati
fn key_of(connection: Option<&Value>, database: Option<&Value>) -> Result<String> {
    let Some(c) = connection
        .and_then(Value::as_str)
        .filter(|c| KEY_RE.is_match(c))
    else {
        return Err(bad("connection_invalid"));
    };
    // /^[^\u0000-\u001f]{1,128}$/
    let Some(d) = database
        .and_then(Value::as_str)
        .filter(|d| (1..=128).contains(&js::length(d)) && !d.chars().any(|ch| (ch as u32) < 0x20))
    else {
        return Err(bad("database_invalid"));
    };
    Ok(format!("{c}/{d}"))
}

/// `Number.isFinite(v) && Math.abs(v) < 1e6`
fn coord(v: Option<&Value>) -> Option<f64> {
    v.filter(|v| v.is_number())
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && n.abs() < 1e6)
}

fn valid_positions(p: Option<&Value>) -> bool {
    let Some(m) = p.and_then(Value::as_object) else {
        return false;
    };
    m.len() <= MAX_TABLES
        && m.iter().all(|(k, v)| {
            js::length(k) <= 256 && coord(v.get("x")).is_some() && coord(v.get("y")).is_some()
        })
}

/// `Math.round` (le metà verso l'alto), come intero (niente -0 nel JSON)
fn round(x: f64) -> Value {
    let f = x.floor();
    json!((if x - f >= 0.5 { f + 1.0 } else { f }) as i64)
}

fn validate(v: &Value) -> Result<()> {
    let Some(m) = v.as_object().filter(|m| m.len() <= MAX_DIAGRAMS) else {
        return Err(bad("layouts_invalid"));
    };
    for (k, d) in m {
        if js::length(k) > 300
            || !(d.is_object() || d.is_array())
            || !valid_positions(d.get("positions"))
        {
            return Err(bad("layouts_invalid"));
        }
    }
    Ok(())
}

/// import in unione: i diagrammi di qui restano, quelli nuovi si aggiungono
/// (`{ ...inc, ...cur }`: le chiavi nell'ordine di inc, poi quelle solo di qui)
fn merge(cur: Option<&Value>, inc: Value) -> Result<Value> {
    let mut out = match inc {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Some(Value::Object(c)) = cur {
        for (k, v) in c {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

struct Diagram {
    ctx: Arc<dyn Ctx>,
}

impl Diagram {
    fn all(&self) -> Map<String, Value> {
        match self.ctx.config_get(SECTION) {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    fn set(&self, next: Map<String, Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert(SECTION.into(), Value::Object(next));
        self.ctx.config_update(m)
    }

    fn layout(&self, req: &Request) -> Result<Value> {
        let q = |k| req.query(k).map(|v| json!(v));
        let key = key_of(q("connection").as_ref(), q("database").as_ref())?;
        let positions = self
            .all()
            .get(&key)
            .and_then(|d| d.get("positions"))
            .filter(|p| js::truthy(Some(p)))
            .cloned()
            .unwrap_or_else(|| json!({}));
        Ok(json!({ "positions": positions }))
    }

    fn save(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let key = key_of(b.get("connection"), b.get("database"))?;
        let positions = b.get("positions");
        if !valid_positions(positions) {
            return Err(bad("layouts_invalid"));
        }
        let rounded: Map<String, Value> = positions
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                let c = |a| round(v[a].as_f64().unwrap_or(0.0));
                (k.clone(), json!({ "x": c("x"), "y": c("y") }))
            })
            .collect();
        let mut next = self.all();
        next.insert(
            key,
            json!({ "positions": rounded, "updatedAt": kelbo_ext::iso_now() }),
        );
        // i diagrammi meno recenti escono oltre il limite
        let when = |k: &String| js::string_or_undefined(next[k].get("updatedAt"));
        let mut keys: Vec<String> = next.keys().cloned().collect();
        keys.sort_by(|a, b| js::locale_compare(&when(b), &when(a)));
        for k in keys.iter().skip(MAX_DIAGRAMS) {
            next.shift_remove(k);
        }
        self.set(next)?;
        Ok(json!({ "ok": true }))
    }

    fn reset(&self, req: &Request) -> Result<Value> {
        let key = key_of(req.body.get("connection"), req.body.get("database"))?;
        let mut next = self.all();
        next.shift_remove(&key);
        self.set(next)?;
        Ok(json!({ "ok": true }))
    }
}

impl Extension for Diagram {
    fn handlers(&self) -> &'static [&'static str] {
        &["layout", "saveLayout", "resetLayout"]
    }
    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: SECTION.into(),
            empty: Some(json!({})),
            validate: Some(Arc::new(|v, _| validate(v))),
            merge: Some(Arc::new(merge)),
            ..Default::default()
        }]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            "layout" => self.layout(req),
            "saveLayout" => self.save(req),
            "resetLayout" => self.reset(req),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Diagram { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrotondamento_come_math_round() {
        let r = |x: f64| round(x).to_string();
        assert_eq!(r(2.5), "3");
        assert_eq!(r(-2.5), "-2");
        assert_eq!(r(-0.4), "0");
        assert_eq!(r(0.49999999999999994), "0");
        assert_eq!(r(-1.6), "-2");
    }

    #[test]
    fn chiavi_e_posizioni() {
        assert_eq!(
            key_of(Some(&json!("db1")), Some(&json!("main"))).unwrap(),
            "db1/main"
        );
        assert!(key_of(Some(&json!("a b")), Some(&json!("main"))).is_err());
        assert!(key_of(Some(&json!("a")), Some(&json!("x\ny"))).is_err());
        assert!(valid_positions(Some(&json!({ "t": { "x": 1, "y": 2.5 } }))));
        assert!(!valid_positions(Some(
            &json!({ "t": { "x": "1", "y": 2 } })
        )));
        assert!(!valid_positions(Some(
            &json!({ "t": { "x": 1e6, "y": 2 } })
        )));
        let m = merge(Some(&json!({ "a": 1, "c": 3 })), json!({ "b": 2, "a": 9 })).unwrap();
        assert_eq!(m.to_string(), r#"{"b":2,"a":1,"c":3}"#);
    }
}
