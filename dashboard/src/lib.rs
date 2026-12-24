//! Estensione `dashboard`: per ogni progetto i widget scelti (chiave "estensione/widget"), in
//! ordine, con la loro dimensione. Senza scelta salvata la dashboard mostra tutti i widget.
//! Riscrittura in Rust di `server.js` (Kelbo 2): stesse rotte, risposte ed errori.

#![allow(clippy::result_large_err)]

use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use regex::Regex;
use std::sync::{Arc, LazyLock};

static WIDGET_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,39}/[a-z0-9][a-z0-9-]{0,39}$").unwrap());
const SIZES: [&str; 3] = ["s", "m", "l"];
const MAX_WIDGETS: usize = 50;

pub fn create(ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    Box::new(Dashboard { ctx })
}

struct Dashboard {
    ctx: Arc<dyn Ctx>,
}

/// `[{ key, size }]` validato; `bad(name, params)` crea l'errore giusto per chi chiama
fn check_widgets(
    list: Option<&Value>,
    bad: &dyn Fn(&str, Map<String, Value>) -> Error,
) -> Result<Value> {
    let params = |v: Value| match v {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let list = match list {
        Some(Value::Array(a)) if a.len() <= MAX_WIDGETS => a,
        _ => {
            return Err(bad(
                "widgets_invalid",
                params(json!({ "max": MAX_WIDGETS })),
            ));
        }
    };
    let mut seen: Vec<&Value> = vec![];
    for w in list {
        let key = w.get("key").filter(|_| w.is_object());
        if !w.is_object() || !WIDGET_KEY_RE.is_match(&js::string_or_empty(key)) {
            let k = match key {
                None | Some(Value::Null) => String::new(),
                k => js::string(k),
            };
            return Err(bad("widget_key", params(json!({ "key": k }))));
        }
        let key = key.unwrap_or(&Value::Null);
        if !w["size"].as_str().is_some_and(|s| SIZES.contains(&s)) {
            return Err(bad("widget_size", params(json!({ "key": key }))));
        }
        if seen.contains(&key) {
            return Err(bad("widget_duplicate", params(json!({ "key": key }))));
        }
        seen.push(key);
    }
    Ok(Value::Array(
        list.iter()
            .map(|w| json!({ "key": w["key"], "size": w["size"] }))
            .collect(),
    ))
}

fn validate(value: &Value) -> Result<()> {
    let Value::Object(m) = value else {
        return Err(Error::new(400, "not_an_object", json!({})));
    };
    for (project, layout) in m {
        if !KEY_RE.is_match(project) {
            return Err(Error::new(400, "project_id", json!({ "id": project })));
        }
        check_widgets(layout.get("widgets"), &|name, mut p| {
            p.insert("project".into(), json!(project));
            Error::new(400, name, Value::Object(p))
        })?;
    }
    Ok(())
}

/// `{ widgets: [{ key: w?.key, size: w?.size }] }` per progetto (i campi che mancano restano fuori)
fn normalize(v: Value) -> Value {
    let Value::Object(m) = v else { return v };
    Value::Object(
        m.into_iter()
            .map(|(k, l)| {
                let widgets = match l.get("widgets") {
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|w| Value::Object(js::pick(w, &["key", "size"])))
                        .collect(),
                    _ => vec![],
                };
                (k, json!({ "widgets": widgets }))
            })
            .collect(),
    )
}

impl Dashboard {
    fn layouts(&self) -> Map<String, Value> {
        match self.ctx.config_get("dashboards") {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    fn project_or_404(&self, req: &Request) -> Result<String> {
        let id = req.param("project");
        if !KEY_RE.is_match(id) || self.ctx.project(id).is_none() {
            return Err(Error::new(404, "project_not_found", json!({ "id": id })));
        }
        Ok(id.to_string())
    }

    fn save(&self, layouts: Map<String, Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("dashboards".into(), Value::Object(layouts));
        self.ctx.config_update(m)
    }
}

impl Extension for Dashboard {
    fn handlers(&self) -> &'static [&'static str] {
        &["getLayout", "saveLayout", "resetLayout"]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "dashboards".into(),
            empty: Some(json!({})),
            validate: Some(Arc::new(|v, _| validate(v))),
            normalize: Some(Arc::new(normalize)),
            ..Default::default()
        }]
    }

    fn has_project_links(&self) -> bool {
        true
    }

    // dati collegati a un progetto (pannello 📁 del core, prima di rimuoverlo)
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = js::string(project.get("id"));
        if js::truthy(self.layouts().get(&id)) {
            vec![json!({ "key": "links.layout" })]
        } else {
            vec![]
        }
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            // { widgets: [...] } o { widgets: null } se il progetto non ha una scelta salvata
            "getLayout" => {
                let id = self.project_or_404(req)?;
                let w = self
                    .layouts()
                    .get(&id)
                    .and_then(|l| l.get("widgets"))
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok(json!({ "widgets": w }))
            }
            "saveLayout" => {
                let id = self.project_or_404(req)?;
                let widgets = check_widgets(req.body.get("widgets"), &|name, p| {
                    Error::new(400, name, Value::Object(p))
                })?;
                // `{ ...layouts(), [id]: ... }`: un progetto già presente resta al suo posto
                let mut all = self.layouts();
                all.insert(id, json!({ "widgets": widgets }));
                self.save(all)?;
                Ok(json!({ "widgets": widgets }))
            }
            // di nuovo tutti i widget disponibili
            "resetLayout" => {
                let id = self.project_or_404(req)?;
                let mut all = self.layouts();
                all.shift_remove(&id);
                self.save(all)?;
                Ok(json!({ "widgets": null }))
            }
            other => Err(Error::internal(format!("gestore sconosciuto: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_e_sezione() {
        let bad = |n: &str, p: Map<String, Value>| Error::new(400, n, Value::Object(p));
        let ok = json!([{ "key": "git/status", "size": "m", "x": 1 }]);
        assert_eq!(
            check_widgets(Some(&ok), &bad).unwrap(),
            json!([{ "key": "git/status", "size": "m" }])
        );
        let e = check_widgets(Some(&json!([{ "key": 5, "size": "m" }])), &bad).unwrap_err();
        assert_eq!(
            (e.name.as_str(), &e.params["key"]),
            ("widget_key", &json!("5"))
        );
        let e = check_widgets(Some(&json!([null])), &bad).unwrap_err();
        assert_eq!(e.params["key"], json!(""));
        let dup = json!([{ "key": "a/b", "size": "s" }, { "key": "a/b", "size": "l" }]);
        assert_eq!(
            check_widgets(Some(&dup), &bad).unwrap_err().name,
            "widget_duplicate"
        );
        assert_eq!(
            check_widgets(None, &bad).unwrap_err().params["max"],
            json!(50)
        );
        let e =
            validate(&json!({ "p": { "widgets": [{ "key": "a/b", "size": "x" }] } })).unwrap_err();
        assert_eq!(
            Value::Object(e.params),
            json!({ "key": "a/b", "project": "p" })
        );
        assert_eq!(
            normalize(json!({ "p": { "widgets": [{ "key": "a/b", "z": 1 }, null] }, "q": 3 })),
            json!({ "p": { "widgets": [{ "key": "a/b" }, {}] }, "q": { "widgets": [] } })
        );
    }
}
