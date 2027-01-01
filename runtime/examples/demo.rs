//! Estensione d'esempio per i test del contratto di processo (`runtime/tests/process.test.js`):
//! rotte, errori dal catalogo, risposte scelte dal gestore, config con una sezione validata,
//! eventi, stream SSE, download, strumento MCP, servizio, `running`, uscita improvvisa, un
//! provider (`demo-cap`) servito con `served_*` e usato attraverso il core con `provider_*`.
#![allow(clippy::result_large_err)]
use kelbo_ext::{
    Body, Ctx, Error, Extension, ProviderEvent, ProviderEvents, Request, Result, Section, Service,
    Sse, Value, json,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

struct Demo {
    ctx: Arc<dyn Ctx>,
    calls: AtomicU64,
    /// lato provider: oggetti tenuti (contatori) e processi avviati
    counters: Mutex<HashMap<u64, i64>>,
    next: AtomicU64,
    started: Mutex<HashMap<u64, ProviderEvents>>,
    /// lato chi usa il provider: gli eventi arrivati
    seen: Mutex<Vec<Value>>,
}

impl Extension for Demo {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "info",
            "echo",
            "fail",
            "confirm",
            "items",
            "setItems",
            "emit",
            "crash",
            "projects",
            "events",
            "file",
            "useProvider",
            "startProvider",
            "stopProvider",
            "seen",
            "mcp",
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
            "useProvider" => self.use_provider(),
            "startProvider" => {
                let pid = self
                    .ctx
                    .provider_start("demo-cap", "demo", 7, vec![json!("ciao")])?;
                Ok(json!({ "pid": pid }))
            }
            "stopProvider" => {
                self.ctx.provider_stop(7, req.body["force"] == true);
                Ok(json!({ "ok": true }))
            }
            "seen" => Ok(json!(*self.seen.lock().expect("seen"))),
            "mcp" => self.ctx.mcp_bridge(),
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
    fn provider_event(&self, handle: u64, event: ProviderEvent) {
        let ev = match event {
            ProviderEvent::Output(t) => json!({ "handle": handle, "output": t }),
            ProviderEvent::Ready => json!({ "handle": handle, "ready": true }),
            ProviderEvent::Exit(c) => json!({ "handle": handle, "exit": c }),
        };
        self.seen.lock().expect("seen").push(ev);
    }
    fn detect_trait(&self, id: &str, dir: &std::path::Path) -> bool {
        id == "demo-trait" && dir.join("demo.txt").is_file()
    }
    fn serves_providers(&self) -> bool {
        true
    }
    fn served_call(&self, handler: &str, method: &str, args: &[Value]) -> Result<Option<Value>> {
        match method {
            "describe" => Ok(Some(json!({ "handler": handler, "args": args }))),
            "fail" => Err(Error::new(409, "item_missing", json!({ "id": "x" }))),
            _ => Ok(None),
        }
    }
    fn served_invoke(&self, _handler: &str, request: &Value) -> Result<Value> {
        let path = request["path"].as_str().unwrap_or("");
        let args = request["args"].as_array();
        Ok(match (path, args) {
            ("add", Some(a)) => {
                json!({ "ok": a.iter().filter_map(Value::as_i64).sum::<i64>() })
            }
            ("name", None) => json!({ "ok": "demo" }),
            ("count", Some(a)) if request["handle"] == true => {
                let h = self.next.fetch_add(1, Ordering::SeqCst) + 1;
                let from = a.first().and_then(Value::as_i64).unwrap_or(0);
                self.counters.lock().expect("counters").insert(h, from);
                json!({ "ok": { "$handle": h } })
            }
            ("broken", Some(_)) => {
                json!({ "error": { "db": { "message": "rotto", "code": "E1" } } })
            }
            _ => json!({ "missing": true }),
        })
    }
    fn served_handle(&self, _handler: &str, op: &str, handle: u64) -> Result<Value> {
        let mut c = self.counters.lock().expect("counters");
        if op == "drop" {
            c.remove(&handle);
            return Ok(json!(true));
        }
        Ok(match c.get_mut(&handle) {
            Some(n) if *n < 3 => {
                *n += 1;
                json!({ "done": false, "value": *n })
            }
            _ => {
                c.remove(&handle);
                json!({ "done": true, "value": null })
            }
        })
    }
    fn served_start(
        &self,
        _handler: &str,
        handle: u64,
        args: &[Value],
        events: ProviderEvents,
    ) -> Result<Value> {
        events(ProviderEvent::Output(format!(
            "avvio {}",
            args.first().and_then(Value::as_str).unwrap_or("")
        )));
        events(ProviderEvent::Ready);
        self.started.lock().expect("started").insert(handle, events);
        Ok(json!(4242))
    }
    fn served_stop(&self, handle: u64, force: bool) {
        if let Some(events) = self.started.lock().expect("started").remove(&handle) {
            events(ProviderEvent::Exit(Some(json!(if force { 9 } else { 0 }))));
        }
    }
    fn running(&self) -> Vec<Value> {
        vec![json!({ "id": "demo", "calls": self.calls.load(Ordering::SeqCst) })]
    }
}

impl Demo {
    /// Il proprio provider usato come un'altra estensione lo userebbe: attraverso il core
    fn use_provider(&self) -> Result<Value> {
        let cap = "demo-cap";
        let list: Vec<Value> = self
            .ctx
            .providers(cap)
            .into_iter()
            .map(|p| json!({ "id": p.id, "title": p.title, "extension": p.extension, "native": p.native }))
            .collect();
        let call = self
            .ctx
            .provider_call(cap, "demo", "describe", vec![json!(1), json!("a")])?;
        let missing = self.ctx.provider_call(cap, "demo", "nope", vec![])?;
        let failed = match self.ctx.provider_call(cap, "demo", "fail", vec![]) {
            Err(e) => json!({ "status": e.status, "message": self.ctx.message(&e) }),
            Ok(v) => json!({ "unexpected": v }),
        };
        let inv = |r: Value| self.ctx.provider_invoke(cap, "demo", r);
        let add = inv(json!({ "path": "add", "args": [1, 2, 3] }))?;
        let name = inv(json!({ "path": "name" }))?;
        let broken = inv(json!({ "path": "broken", "args": [] }))?;
        let absent = inv(json!({ "path": "absent", "args": [] }))?;
        let held = inv(json!({ "path": "count", "args": [0], "handle": true }))?;
        let h = held["ok"]["$handle"].as_u64().unwrap_or(0);
        let mut steps = vec![];
        loop {
            let step = self.ctx.provider_handle(cap, "demo", "next", h)?;
            let done = step["done"] == true;
            steps.push(step);
            if done || steps.len() > 5 {
                break;
            }
        }
        let dropped = self.ctx.provider_handle(cap, "demo", "drop", h)?;
        let other = self.ctx.provider_call(cap, "nessuno", "describe", vec![]);
        Ok(json!({
            "providers": list, "call": call, "missing": missing, "failed": failed,
            "add": add, "name": name, "broken": broken, "absent": absent,
            "held": held["ok"].is_object(), "steps": steps, "dropped": dropped,
            "other": other.map_err(|e| e.status).ok(),
        }))
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Demo {
            ctx,
            calls: AtomicU64::new(0),
            counters: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            started: Mutex::new(HashMap::new()),
            seen: Mutex::new(vec![]),
        })
    })
}
