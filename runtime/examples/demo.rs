//! Estensione d'esempio per i test del contratto di processo (`runtime/tests/process.test.js`):
//! rotte, errori dal catalogo, risposte scelte dal gestore, config con una sezione validata,
//! eventi, stream SSE, download, strumento MCP, servizio, `running`, uscita improvvisa.
#![allow(clippy::result_large_err)]
use kelbo_ext::{Body, Ctx, Error, Extension, Request, Result, Section, Service, Sse, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

struct Demo {
    ctx: Arc<dyn Ctx>,
    calls: AtomicU64,
}

impl Extension for Demo {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "info", "echo", "fail", "confirm", "items", "setItems", "emit", "crash", "projects",
            "events", "file",
        ]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["twice"]
    }
    fn services(&self) -> &'static [Service] {
        &[Service {
            name: "twice",
            is_async: false,
        }]
    }
    fn has_running(&self) -> bool {
        true
    }
    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "demoItems".into(),
            empty: Some(json!([])),
            validate: Some(Arc::new(|v, _| {
                if v.is_array() {
                    Ok(())
                } else {
                    Err(Error::new(400, "items_invalid", json!({})))
                }
            })),
            normalize: Some(Arc::new(|v| match v {
                Value::Array(a) => Value::Array(
                    a.into_iter()
                        .map(|x| match x {
                            Value::String(s) => Value::String(s.trim().to_string()),
                            o => o,
                        })
                        .collect(),
                ),
                o => o,
            })),
            ..Default::default()
        }]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match handler {
            "info" => Ok(json!({
                "code": self.ctx.code(),
                "dir": self.ctx.dir().join("setting.json").is_file(),
                "dataDir": self.ctx.data_dir().ends_with(self.ctx.code()),
                "pid": std::process::id(),
                "message": self.ctx.text("items_invalid", &Default::default()),
            })),
            "echo" => Ok(json!({ "params": req.params, "query": req.query, "body": req.body })),
            "fail" => Err(
                Error::new(404, "item_missing", json!({ "id": req.params.get("id") }))
                    .with_extra(json!({ "hint": "x" })),
            ),
            "confirm" => Err(Error::reply(
                428,
                json!({ "needsConfirmation": true, "token": "t" }),
            )),
            "items" => Ok(self.ctx.config_get("demoItems")),
            "setItems" => {
                let mut m = serde_json::Map::new();
                m.insert("demoItems".into(), req.body["items"].clone());
                self.ctx.config_update(m)?;
                Ok(self.ctx.config_get("demoItems"))
            }
            "emit" => {
                self.ctx.emit("ping", json!({ "n": 1 }));
                Ok(json!({ "ok": true }))
            }
            "projects" => Ok(json!(
                self.ctx
                    .projects(&[])
                    .iter()
                    .map(|p| p.id.clone())
                    .collect::<Vec<_>>()
            )),
            "crash" => std::process::exit(3),
            _ => Err(Error::internal("gestore sconosciuto")),
        }
    }
    fn stream(&self, _h: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        // `?later=1`: lo stream resta aperto dopo il ritorno, si scrive da un altro thread
        if req.query("later").is_some() {
            sse.send("now", json!(0));
            std::thread::spawn(move || {
                for i in 1..=2 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    sse.send("later", json!(i));
                }
                sse.end();
            });
            return Ok(());
        }
        for i in 0..3 {
            sse.send_id("tick", json!({ "i": i }), &format!("e{i}"));
        }
        sse.end();
        Ok(())
    }
    fn download(&self, _h: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        body.head(
            200,
            vec![
                ("Content-Type".into(), "text/plain".into()),
                (
                    "Content-Disposition".into(),
                    "attachment; filename=\"demo.txt\"".into(),
                ),
            ],
        );
        for i in 0..3 {
            body.write(format!("riga {i}\n").as_bytes());
        }
        if req.query.contains_key("broken") {
            return Err(Error::internal("interrotto"));
        }
        Ok(())
    }
    fn tool(&self, _h: &str, args: &Value) -> Result<Value> {
        Ok(json!({ "value": args["n"].as_i64().unwrap_or(0) * 2 }))
    }
    fn service(&self, _name: &str, args: &[Value]) -> Result<Value> {
        Ok(json!(args.first().and_then(Value::as_i64).unwrap_or(0) * 2))
    }
    fn running(&self) -> Vec<Value> {
        vec![json!({ "id": "demo", "calls": self.calls.load(Ordering::SeqCst) })]
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Demo {
            ctx,
            calls: AtomicU64::new(0),
        })
    })
}
