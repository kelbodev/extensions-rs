//! Monitor (Kelbo 3): layout salvati in config.json (sezione monitorLayouts, viaggia con
//! l'export). Un layout è la griglia scelta più i riquadri, ognuno legato a sorgente, progetto e
//! script. Stesse rotte, risposte, errori e regole della sezione di server.js della 1.1.1.
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Section, Value, js, json};
use serde_json::Map;
use std::sync::{Arc, Mutex};

mod native;

/// 1, 2, 3 colonne; 4 = due colonne e due righe
const GRIDS: [f64; 4] = [1.0, 2.0, 3.0, 4.0];
const SOURCES: [&str; 2] = ["npm", "script"];
const MAX_LAYOUTS: usize = 50;
const MAX_PANES: usize = 24;
const MAX_ARGS: usize = 50;
const SECTION: &str = "monitorLayouts";

fn key_ok(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| KEY_RE.is_match(s))
}

/// `String(l?.name ?? '')`
fn name_param(l: &Value) -> String {
    match l.get("name") {
        None | Some(Value::Null) => String::new(),
        v => js::string(v),
    }
}

fn pane_ok(p: &Value) -> bool {
    if !js::truthy(Some(p)) {
        return false;
    }
    if !p
        .get("src")
        .and_then(Value::as_str)
        .is_some_and(|s| SOURCES.contains(&s))
        || !key_ok(p.get("projectId"))
    {
        return false;
    }
    match p.get("script") {
        Some(Value::String(s)) if !s.is_empty() && js::length(s) <= 300 => {}
        _ => return false,
    }
    match p.get("args") {
        None => true,
        Some(Value::Array(a)) => {
            a.len() <= MAX_ARGS
                && a.iter()
                    .all(|x| x.as_str().is_some_and(|s| js::length(s) <= 1000))
        }
        Some(_) => false,
    }
}

/// Il nome dell'errore di validazione di un layout, se non va
fn check(l: &Value) -> Option<&'static str> {
    if !l.is_object() {
        return Some("layout_invalid");
    }
    if !key_ok(l.get("id")) {
        return Some("layout_id");
    }
    match l.get("name") {
        Some(Value::String(n)) if !js::trim(n).is_empty() && js::length(n) <= 80 => {}
        _ => return Some("layout_name"),
    }
    if !l
        .get("grid")
        .and_then(Value::as_f64)
        .is_some_and(|g| GRIDS.contains(&g))
    {
        return Some("layout_grid");
    }
    match l.get("panes") {
        Some(Value::Array(p)) if p.len() <= MAX_PANES => {
            if !p.iter().all(pane_ok) {
                return Some("layout_pane");
            }
        }
        _ => return Some("layout_panes"),
    }
    None
}

/// `clean(l)`: i campi del layout, nell'ordine, con il nome senza spazi ai lati
fn clean(l: &Value, name: &str) -> Value {
    let grid = l.get("grid").cloned().map(|g| match g.as_f64() {
        Some(n) => js::num(n),
        None => g,
    });
    let panes: Vec<Value> = l["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let mut m = Map::new();
            for k in ["src", "projectId", "script"] {
                if let Some(v) = p.get(k) {
                    m.insert(k.into(), v.clone());
                }
            }
            if p.get("src").and_then(Value::as_str) == Some("script") {
                let args = p.get("args").filter(|a| js::truthy(Some(a)));
                m.insert("args".into(), args.cloned().unwrap_or_else(|| json!([])));
            }
            Value::Object(m)
        })
        .collect();
    let mut m = Map::new();
    if let Some(id) = l.get("id") {
        m.insert("id".into(), id.clone());
    }
    m.insert("name".into(), json!(js::trim(name)));
    if let Some(g) = grid {
        m.insert("grid".into(), g);
    }
    m.insert("panes".into(), Value::Array(panes));
    Value::Object(m)
}

struct Monitor {
    ctx: Arc<dyn Ctx>,
    ws: Mutex<native::Workspace>,
}

impl Monitor {
    fn layouts(&self) -> Vec<Value> {
        self.ctx
            .config_get(SECTION)
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn set(&self, list: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert(SECTION.into(), Value::Array(list));
        self.ctx.config_update(m)
    }

    /// crea (id "new") o aggiorna un layout: { name, grid, panes }
    fn save(&self, req: &Request) -> Result<Value> {
        let id = req.param("id").to_string();
        let is_new = id == "new";
        let all = self.layouts();
        if !is_new && !all.iter().any(|l| l["id"] == id.as_str()) {
            return Err(Error::new(404, "layout_not_found", json!({})));
        }
        if is_new && all.len() >= MAX_LAYOUTS {
            return Err(Error::new(400, "layouts_invalid", json!({})));
        }
        let mut l = match &req.body {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        l.insert(
            "id".into(),
            json!(if is_new { kelbo_ext::random_uuid() } else { id }),
        );
        let l = Value::Object(l);
        if let Some(name) = check(&l) {
            return Err(Error::new(400, name, json!({ "name": name_param(&l) })));
        }
        let saved = clean(&l, l["name"].as_str().unwrap_or_default());
        let list = if is_new {
            let mut a = all;
            a.push(saved.clone());
            a
        } else {
            all.into_iter()
                .map(|x| {
                    if x["id"] == saved["id"] {
                        saved.clone()
                    } else {
                        x
                    }
                })
                .collect()
        };
        self.set(list)?;
        Ok(saved)
    }

    fn remove(&self, req: &Request) -> Result<Value> {
        let id = req.param("id");
        let all = self.layouts();
        if !all.iter().any(|l| l["id"] == id) {
            return Err(Error::new(404, "layout_not_found", json!({})));
        }
        self.set(all.into_iter().filter(|l| l["id"] != id).collect())?;
        Ok(json!({ "ok": true }))
    }
}

impl Extension for Monitor {
    fn handlers(&self) -> &'static [&'static str] {
        &["list", "save", "remove", "view", "op"]
    }
    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: SECTION.into(),
            empty: Some(json!([])),
            id_field: Some("id".into()),
            validate: Some(Arc::new(|value, _| {
                let list = match value {
                    Value::Array(a) if a.len() <= MAX_LAYOUTS => a,
                    _ => return Err(Error::new(400, "layouts_invalid", json!({}))),
                };
                for l in list {
                    if let Some(name) = check(l) {
                        return Err(Error::new(400, name, json!({ "name": name_param(l) })));
                    }
                }
                let mut ids: Vec<&Value> = list.iter().map(|l| &l["id"]).collect();
                ids.sort_by_key(|v| v.to_string());
                ids.dedup();
                if ids.len() != list.len() {
                    return Err(Error::new(400, "layout_duplicate", json!({})));
                }
                Ok(())
            })),
            normalize: Some(Arc::new(|v| match v {
                Value::Array(a) => Value::Array(
                    a.into_iter()
                        .map(|l| {
                            if l.is_object() && l.get("panes").is_some_and(Value::is_array) {
                                let name = name_param(&l);
                                clean(&l, &name)
                            } else {
                                l
                            }
                        })
                        .collect(),
                ),
                o => o,
            })),
            ..Default::default()
        }]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.native_route(handler, req) {
            return r;
        }
        match handler {
            "list" => {
                // `ctx.config.get(…) || []`
                let v = self.ctx.config_get(SECTION);
                let v = if js::truthy(Some(&v)) { v } else { json!([]) };
                Ok(json!({ "layouts": v }))
            }
            "save" => self.save(req),
            "remove" => self.remove(req),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Monitor {
            ctx,
            ws: native::new_workspace(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_validi_e_puliti() {
        let l = json!({ "id": "a", "name": " Uno ", "grid": 2.0, "x": 1,
            "panes": [{ "src": "script", "projectId": "p", "script": "s", "extra": 1 }, { "src": "npm", "projectId": "p", "script": "dev", "args": ["x"] }] });
        assert_eq!(check(&l), None);
        assert_eq!(
            serde_json::to_string(&clean(&l, " Uno ")).unwrap(),
            r#"{"id":"a","name":"Uno","grid":2,"panes":[{"src":"script","projectId":"p","script":"s","args":[]},{"src":"npm","projectId":"p","script":"dev"}]}"#
        );
        assert_eq!(check(&json!([])), Some("layout_invalid"));
        assert_eq!(
            check(&json!({ "id": "a", "name": "  ", "grid": 1, "panes": [] })),
            Some("layout_name")
        );
        assert_eq!(
            check(&json!({ "id": "a", "name": "x", "grid": 5, "panes": [] })),
            Some("layout_grid")
        );
        assert_eq!(
            check(
                &json!({ "id": "a", "name": "x", "grid": 1, "panes": [{ "src": "npm", "projectId": "p", "script": "s", "args": null }] })
            ),
            Some("layout_pane")
        );
    }
}
