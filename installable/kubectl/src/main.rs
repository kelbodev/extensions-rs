//! kubectl (Kelbo 3): context del kubeconfig dell'utente (mai copiato), namespace, pod in
//! diretta, describe, log, eliminazione, rollout restart e scale dei workload con conferma (i
//! context "protetti" chiedono di scriverne il nome), e il trasporto "Kubernetes port-forward"
//! per la sezione Tunnel (capacità tunnel-transport). Riscrittura in Rust di `server.js` e
//! `kube.js` (1.0.0): stesse rotte, risposte, errori, sezione kubectl e strumenti MCP.

#![allow(clippy::result_large_err)]

mod kube;
mod native;

use kelbo_ext::process::Proc;
use kelbo_ext::{
    Ctx, Error, Extension, Map, ProviderEvent, ProviderEvents, Request, Result, Section, Sse,
    Value, js, json,
};
use kube::{Data, JsonStream, KResult, Kube};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const MAX_TAIL: f64 = 5000.0;
const CONTEXTS_TTL: Duration = Duration::from_secs(10);

/// selettore di etichette (`\s` di JavaScript compreso)
static SELECTOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9._/=!,\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}()-]+$")
        .expect("regex")
});
static FORWARDING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Forwarding from 127\.0\.0\.1:").expect("regex"));
static NOT_FOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)not ?found").expect("regex"));

fn kerr<T>(key: &str, params: Value) -> KResult<T> {
    kube::fail(key, params)
}

fn s(v: &str) -> Value {
    Value::String(v.into())
}

struct Inner {
    ctx: Arc<dyn Ctx>,
    k: Kube,
    contexts_cache: Mutex<Option<(Instant, Value)>>,
    /// tunnel di un pod sparito che ora puntano al deployment
    followed: Arc<Mutex<HashSet<String>>>,
    /// processi del trasporto port-forward per handle
    forwards: Arc<Mutex<HashMap<u64, Proc>>>,
}

impl Inner {
    // ---- impostazioni: context protetti (sezione kubectl di config.json, esportabile) ----

    fn protected(&self) -> Vec<Value> {
        let v = self.ctx.config_get("kubectl");
        let v = if js::truthy(Some(&v)) {
            v
        } else {
            json!({ "protected": [] })
        };
        match v.get("protected") {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        }
    }

    fn is_protected(&self, c: &str) -> bool {
        self.protected().iter().any(|x| x == c)
    }

    // ---- letture ----

    fn contexts(&self, fresh: bool) -> KResult<Value> {
        if !fresh
            && let Some((at, data)) = self.contexts_cache.lock().expect("cache").as_ref()
            && at.elapsed() < CONTEXTS_TTL
        {
            return Ok(data.clone());
        }
        let out = self.k.run(&[
            "config".into(),
            "get-contexts".into(),
            "-o".into(),
            "name".into(),
        ])?;
        let names: Vec<String> = out
            .split('\n')
            .map(|l| js::trim(l).to_string())
            .filter(|c| kube::CONTEXT_RE.is_match(c))
            .collect();
        let current = self
            .k
            .run(&["config".into(), "current-context".into()])
            .ok()
            .map(|c| js::trim(&c).to_string())
            .filter(|c| !c.is_empty());
        let list: Vec<Value> = names
            .iter()
            .map(|n| json!({ "name": n, "current": Some(n) == current.as_ref(), "protected": self.is_protected(n) }))
            .collect();
        let data = json!({ "current": current, "contexts": list });
        *self.contexts_cache.lock().expect("cache") = Some((Instant::now(), data.clone()));
        Ok(data)
    }

    /// il context deve esistere nel kubeconfig
    fn known_context(&self, c: Option<&Value>) -> KResult<Value> {
        let name = kube::check_context(c)?;
        let has = |d: &Value| {
            d["contexts"]
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x["name"] == name.as_str()))
        };
        if !has(&self.contexts(false)?) && !has(&self.contexts(true)?) {
            return kerr("context_unknown", json!({ "context": name }));
        }
        Ok(s(&name))
    }

    fn items(&self, args: Vec<String>) -> KResult<Vec<Value>> {
        let data = self.k.json(&args)?;
        Ok(match data.get("items") {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        })
    }

    fn scoped(
        &self,
        mut head: Vec<String>,
        c: Option<&Value>,
        ns: Option<&Value>,
    ) -> KResult<Vec<String>> {
        let c = self.known_context(c)?;
        head.extend(kube::scope(Some(&c), ns)?);
        Ok(head)
    }

    fn namespaces(&self, c: Option<&Value>) -> KResult<Vec<Value>> {
        let args = self.scoped(vec!["get".into(), "namespaces".into()], c, None)?;
        let mut names: Vec<Value> = self
            .items(args)?
            .iter()
            .filter_map(|n| n.get("metadata").and_then(|m| m.get("name")))
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .collect();
        names.sort_by_key(|a| js::string(Some(a)));
        Ok(names)
    }

    fn pods(
        &self,
        c: Option<&Value>,
        ns: Option<&Value>,
        selector: Option<&Value>,
    ) -> KResult<Vec<Value>> {
        if let Some(sel) = selector.filter(|v| !v.is_null()) {
            let ok = sel
                .as_str()
                .is_some_and(|t| js::length(t) <= 300 && SELECTOR_RE.is_match(t));
            if !ok {
                return kerr("selector_invalid", json!({}));
            }
        }
        let mut args = self.scoped(vec!["get".into(), "pods".into()], c, ns)?;
        if let Some(sel) = selector.filter(|v| js::truthy(Some(v))) {
            args.extend(["-l".to_string(), js::string(Some(sel))]);
        }
        Ok(self.items(args)?.iter().map(kube::pod_summary).collect())
    }

    fn workloads(&self, c: Option<&Value>, ns: Option<&Value>) -> KResult<Vec<Value>> {
        let args = self.scoped(vec!["get".into(), "deployments,statefulsets".into()], c, ns)?;
        Ok(self
            .items(args)?
            .iter()
            .map(kube::workload_summary)
            .collect())
    }

    fn services(&self, c: Option<&Value>, ns: Option<&Value>) -> KResult<Vec<Value>> {
        let args = self.scoped(vec!["get".into(), "services".into()], c, ns)?;
        Ok(self
            .items(args)?
            .iter()
            .map(kube::service_summary)
            .collect())
    }

    /// Modifiche: nel context protetto serve il suo nome scritto per conferma
    fn check_confirm(&self, c: &str, confirm: Option<&Value>) -> Result<()> {
        if self.is_protected(c) && confirm.and_then(Value::as_str) != Some(c) {
            return Err(Error::new(428, "confirm_context", json!({ "context": c })));
        }
        Ok(())
    }

    /// deployment o statefulset del percorso, con il context e il namespace controllati
    fn workload_target(&self, req: &Request) -> KResult<String> {
        let p = params(req);
        self.known_context(p.get("context"))?;
        kube::check_namespace(p.get("namespace"))?;
        let kind = req.param("kind");
        if !["deployment", "statefulset"].contains(&kind) {
            return kerr("kind_invalid", json!({ "kind": kind }));
        }
        Ok(format!("{kind}/{}", kube::check_name(p.get("name"))?))
    }

    // ---- trasporto "Kubernetes port-forward" per la sezione Tunnel ----

    /// context → namespace → tipo → risorsa → porta; ogni lista dipende dai campi prima
    fn fields(&self, v: &Value) -> Value {
        let g = |k: &str| v.get(k).filter(|x| js::truthy(Some(x)));
        let label = |port: Option<&Value>, name: Option<&Value>| {
            let name = name
                .filter(|n| js::truthy(Some(n)))
                .map(|n| format!(" ({})", js::string(Some(n))))
                .unwrap_or_default();
            format!("{}{name}", js::string_or_undefined(port))
        };
        let opt = |value: Option<&Value>, label: String| {
            let mut m = Map::new();
            if let Some(v) = value {
                m.insert("value".into(), v.clone());
            }
            m.insert("label".into(), json!(label));
            Value::Object(m)
        };
        let ctxs: Vec<Value> = self
            .contexts(false)
            .ok()
            .and_then(|d| d["contexts"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|c| {
                let n = c["name"].as_str().unwrap_or("");
                json!({ "value": n, "label": if c["protected"] == true { format!("{n} 🔒") } else { n.into() } })
            })
            .collect();
        let nss: Vec<Value> = match g("context") {
            Some(c) => self
                .namespaces(Some(c))
                .unwrap_or_default()
                .iter()
                .map(|n| json!({ "value": n, "label": js::string(Some(n)) }))
                .collect(),
            None => vec![],
        };
        let (mut resources, mut ports) = (vec![], vec![]);
        if let (Some(c), Some(ns), Some(kind)) = (g("context"), g("namespace"), g("kind")) {
            let resource = v.get("resource");
            let is = |x: &Value| Some(&x["name"]) == resource;
            if kind == "pod" {
                let items = self.pods(Some(c), Some(ns), None).unwrap_or_default();
                resources = items
                    .iter()
                    .map(|p| {
                        opt(
                            p.get("name"),
                            format!(
                                "{} ({})",
                                js::string_or_undefined(p.get("name")),
                                js::string(p.get("status"))
                            ),
                        )
                    })
                    .collect();
                if let Some(pod) = items.iter().find(|p| is(p)) {
                    for c in pod["containers"].as_array().into_iter().flatten() {
                        for x in c["ports"].as_array().into_iter().flatten() {
                            ports.push(opt(
                                x.get("port"),
                                format!(
                                    "{} · {}",
                                    label(x.get("port"), x.get("name")),
                                    js::string_or_undefined(c.get("name"))
                                ),
                            ));
                        }
                    }
                }
            } else if kind == "service" {
                let items = self.services(Some(c), Some(ns)).unwrap_or_default();
                resources = items
                    .iter()
                    .map(|x| {
                        opt(
                            x.get("name"),
                            format!(
                                "{} ({})",
                                js::string_or_undefined(x.get("name")),
                                js::string(x.get("type"))
                            ),
                        )
                    })
                    .collect();
                if let Some(svc) = items.iter().find(|x| is(x)) {
                    ports = svc["ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|x| opt(x.get("port"), label(x.get("port"), x.get("name"))))
                        .collect();
                }
            } else {
                let items: Vec<Value> = self
                    .workloads(Some(c), Some(ns))
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| Some(&w["kind"]) == Some(kind))
                    .collect();
                resources = items
                    .iter()
                    .map(|w| {
                        opt(
                            w.get("name"),
                            format!(
                                "{} ({}/{})",
                                js::string_or_undefined(w.get("name")),
                                js::string(w.get("ready")),
                                js::string(w.get("replicas"))
                            ),
                        )
                    })
                    .collect();
                if let Some(w) = items.iter().find(|x| is(x)) {
                    ports = w["ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|x| {
                            opt(
                                x.get("port"),
                                format!(
                                    "{} · {}",
                                    label(x.get("port"), x.get("name")),
                                    js::string_or_undefined(x.get("container"))
                                ),
                            )
                        })
                        .collect();
                }
            }
        }
        let port_type = if ports.is_empty() { "number" } else { "select" };
        json!([
            { "key": "context", "label": { "it": "Context", "en": "Context" }, "type": "select", "required": true, "options": ctxs, "empty": { "it": "kubectl non risponde", "en": "kubectl does not answer" } },
            { "key": "namespace", "label": { "it": "Namespace", "en": "Namespace" }, "type": "select", "required": true, "dependsOn": ["context"], "options": nss },
            { "key": "kind", "label": { "it": "Tipo", "en": "Kind" }, "type": "select", "required": true, "dependsOn": ["context", "namespace"],
              "options": [{ "value": "service", "label": "Service" }, { "value": "deployment", "label": "Deployment" }, { "value": "statefulset", "label": "StatefulSet" }, { "value": "pod", "label": "Pod" }],
              "hint": { "it": "Service o deployment sopravvivono alla sostituzione dei pod", "en": "A service or deployment survives pod replacement" } },
            { "key": "resource", "label": { "it": "Risorsa", "en": "Resource" }, "type": "select", "required": true, "dependsOn": ["context", "namespace", "kind"], "options": resources },
            { "key": "port", "label": { "it": "Porta remota", "en": "Remote port" }, "type": port_type, "required": true, "dependsOn": ["resource"], "options": ports },
        ])
    }

    fn validate(&self, p: &Value) -> KResult<Value> {
        let context = self.known_context(p.get("context"))?;
        let namespace = kube::check_namespace(p.get("namespace"))?;
        let kind = kube::check_kind(p.get("kind"))?;
        let resource = kube::check_name(p.get("resource"))?;
        let port = kube::check_port(p.get("port"))?;
        let mut out = Map::new();
        out.insert("context".into(), context.clone());
        out.insert("namespace".into(), json!(namespace));
        out.insert("kind".into(), json!(kind));
        out.insert("resource".into(), json!(resource));
        out.insert("port".into(), js::num(port));
        // pod di un deployment: si ricorda il deployment, per seguirlo quando il pod viene sostituito
        if kind == "pod" {
            let args = kube::scope(Some(&context), Some(&json!(namespace))).map(|sc| {
                let mut a = vec!["get".to_string(), "pod".into(), resource.clone()];
                a.extend(sc);
                a
            });
            if let Some(d) = args
                .ok()
                .and_then(|a| self.k.json(&a).ok())
                .and_then(|p| kube::deployment_of(&p))
            {
                out.insert("owner".into(), json!(d));
            }
        }
        Ok(Value::Object(out))
    }

    fn describe(p: &Value) -> String {
        let f = |k: &str| js::string_or_undefined(p.get(k));
        format!(
            "{}/{}:{} · {}/{}",
            f("kind"),
            f("resource"),
            f("port"),
            f("context"),
            f("namespace")
        )
    }

    fn start(&self, handle: u64, args: &[Value], events: ProviderEvents) -> Result<Value> {
        let p = args.first().cloned().unwrap_or(Value::Null);
        let local = js::number(args.get(1)).map_or("NaN".into(), js::number_to_string);
        let remote = js::number(p.get("port")).map_or("NaN".into(), js::number_to_string);
        let key = format!(
            "{}\0{}\0{}",
            js::string_or_undefined(p.get("context")),
            js::string_or_undefined(p.get("namespace")),
            js::string_or_undefined(p.get("resource"))
        );
        let owner = p
            .get("owner")
            .filter(|o| js::truthy(Some(o)))
            .map(|o| js::string(Some(o)));
        let is_pod = p.get("kind") == Some(&json!("pod"));
        let target = match &owner {
            Some(o) if is_pod && self.followed.lock().expect("followed").contains(&key) => {
                format!("deployment/{o}")
            }
            _ => format!(
                "{}/{}",
                js::string_or_undefined(p.get("kind")),
                js::string_or_undefined(p.get("resource"))
            ),
        };
        let mut a = vec!["port-forward".to_string()];
        a.extend(kube::scope(p.get("context"), p.get("namespace")).map_err(Error::from)?);
        a.extend([
            target,
            format!("{local}:{remote}"),
            "--address".into(),
            "127.0.0.1".into(),
        ]);
        let output = Arc::new(Mutex::new(String::new()));
        let (o, ev) = (output.clone(), events.clone());
        let followed = self.followed.clone();
        let forwards = self.forwards.clone();
        let child = self.k.stream(
            &a,
            move |d| {
                let text = match d {
                    Data::Out(t) | Data::Err(t) => t,
                };
                {
                    let mut o = o.lock().expect("output");
                    *o = kube::tail(&format!("{o}{text}"), 4000);
                }
                ev(ProviderEvent::Output(text.clone()));
                if FORWARDING.is_match(&text) {
                    ev(ProviderEvent::Ready);
                }
            },
            move |code| {
                forwards.lock().expect("forwards").remove(&handle);
                // pod sparito (sostituito dal deployment): i tentativi dopo vanno al deployment
                if let Some(o) = owner.filter(|_| is_pod) {
                    let mut f = followed.lock().expect("followed");
                    if !f.contains(&key) && NOT_FOUND.is_match(&output.lock().expect("output")) {
                        f.insert(key);
                        events(ProviderEvent::Output(format!("→ deployment/{o}\n")));
                    }
                }
                events(ProviderEvent::Exit(code));
            },
        );
        Ok(match child {
            Some(c) => {
                let pid = c.pid();
                self.forwards.lock().expect("forwards").insert(handle, c);
                json!(pid)
            }
            None => Value::Null,
        })
    }

    // ---- rotte ----

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let p = params(req);
        let (c, ns) = (p.get("context"), p.get("namespace"));
        match handler {
            "contexts" => {
                let fresh = req.query("refresh").is_some_and(|r| !r.is_empty());
                Ok(self.contexts(fresh)?)
            }
            "setProtected" => {
                let c = self.known_context(c)?;
                let name = c.as_str().unwrap_or("").to_string();
                let on = req.body.get("protected") == Some(&Value::Bool(true));
                let mut list = self.protected();
                let mut seen = vec![];
                list.retain(|x| {
                    let keep = !seen.contains(x);
                    seen.push(x.clone());
                    keep
                });
                if on {
                    if !list.contains(&c) {
                        list.push(c.clone());
                    }
                } else {
                    list.retain(|x| x != &c);
                }
                let mut m = Map::new();
                m.insert("kubectl".into(), json!({ "protected": list }));
                self.ctx.config_update(m)?;
                *self.contexts_cache.lock().expect("cache") = None;
                Ok(json!({ "context": name, "protected": on }))
            }
            "namespaces" => Ok(json!({ "namespaces": self.namespaces(c)? })),
            "pods" => {
                let selector = req.query("selector").filter(|s| !s.is_empty()).map(s);
                Ok(json!({ "pods": self.pods(c, ns, selector.as_ref())? }))
            }
            "workloads" => Ok(json!({ "workloads": self.workloads(c, ns)? })),
            "services" => Ok(json!({ "services": self.services(c, ns)? })),
            "describe" => {
                let kind = kube::check_kind(p.get("kind"))?;
                let name = kube::check_name(p.get("name"))?;
                let args = self.scoped(vec!["describe".into(), kind, name], c, ns)?;
                Ok(json!({ "text": self.k.run(&args)? }))
            }
            "deletePod" => {
                let ctx = self.known_context(c)?;
                let ns = kube::check_namespace(ns)?;
                let name = kube::check_name(p.get("name"))?;
                let ctx = ctx.as_str().unwrap_or("").to_string();
                self.check_confirm(&ctx, req.body.get("confirm"))?;
                let args = [
                    "delete",
                    "pod",
                    &name,
                    "--context",
                    &ctx,
                    "-n",
                    &ns,
                    "--wait=false",
                ]
                .map(String::from);
                let out = self.k.run(&args)?;
                Ok(json!({ "ok": true, "output": js::trim(&out) }))
            }
            "restart" => {
                let target = self.workload_target(req)?;
                let ctx = req.param("context").to_string();
                self.check_confirm(&ctx, req.body.get("confirm"))?;
                let args = [
                    "rollout",
                    "restart",
                    &target,
                    "--context",
                    &ctx,
                    "-n",
                    req.param("namespace"),
                ]
                .map(String::from);
                let out = self.k.run(&args)?;
                Ok(json!({ "ok": true, "output": js::trim(&out) }))
            }
            "scale" => {
                let replicas = js::number(req.body.get("replicas"));
                let Some(replicas) =
                    replicas.filter(|n| n.fract() == 0.0 && (0.0..=1000.0).contains(n))
                else {
                    return Err(Error::new(400, "replicas_invalid", json!({})));
                };
                let target = self.workload_target(req)?;
                let ctx = req.param("context").to_string();
                self.check_confirm(&ctx, req.body.get("confirm"))?;
                let r = format!("--replicas={}", js::number_to_string(replicas));
                let args = [
                    "scale",
                    &target,
                    &r,
                    "--context",
                    &ctx,
                    "-n",
                    req.param("namespace"),
                ]
                .map(String::from);
                let out = self.k.run(&args)?;
                Ok(json!({ "ok": true, "output": js::trim(&out) }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    /// Processo lungo in SSE, fermato quando la pagina se ne va
    fn follow(&self, sse: &Arc<dyn Sse>, child: Option<Proc>, done: Arc<AtomicBool>) {
        let Some(child) = child else { return };
        let sse = sse.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                if sse.closed() {
                    child.kill(false);
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    }

    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        let p = params(req);
        let (c, ns) = (p.get("context"), p.get("namespace"));
        match handler {
            // Pod in diretta: eventi ADDED/MODIFIED/DELETED di kubectl get -w, già riassunti
            "watch" => {
                let c = self.known_context(c)?;
                kube::check_namespace(ns).map_err(|e| Error::new(400, &e.key, e.params))?;
                let mut args = vec!["get".to_string(), "pods".into()];
                args.extend(kube::scope(Some(&c), ns)?);
                args.extend(["-w", "-o", "json", "--output-watch-events"].map(String::from));
                let parser = Mutex::new(JsonStream::default());
                let err_text = Arc::new(Mutex::new(String::new()));
                let (out, e2, end) = (sse.clone(), err_text.clone(), sse.clone());
                let done = Arc::new(AtomicBool::new(false));
                let d2 = done.clone();
                let child = self.k.stream(
                    &args,
                    move |d| match d {
                        Data::Out(t) => parser.lock().expect("parser").feed(&t, |ev| {
                            if js::truthy(ev.get("type")) && ev.get("object").and_then(|o| o.get("kind")) == Some(&s("Pod")) {
                                out.send("pod", json!({ "type": ev["type"], "pod": kube::pod_summary(&ev["object"]) }));
                            }
                        }),
                        Data::Err(t) => {
                            let mut e = e2.lock().expect("err");
                            *e = kube::tail(&format!("{e}{t}"), 2000);
                        }
                    },
                    move |code| {
                        d2.store(true, Ordering::SeqCst);
                        let failed = code.as_ref().is_some_and(|c| js::truthy(Some(c)));
                        let error = if failed { json!(js::trim(&err_text.lock().expect("err"))) } else { Value::Null };
                        end.send("end", json!({ "code": code, "error": error }));
                        end.end();
                    },
                );
                self.follow(&sse, child, done);
                Ok(())
            }
            // Log: ?container=&tail=&previous=1&follow=1 (follow: in streaming finché la pagina ascolta)
            "logs" => {
                let name = kube::check_name(p.get("name"))?;
                let mut args = self.scoped(vec!["logs".into(), name], c, ns)?;
                if let Some(cont) = req.query("container").filter(|x| !x.is_empty()) {
                    args.extend(["-c".to_string(), kube::check_container(Some(&s(cont)))?]);
                }
                let tail = match js::parse_int(req.query("tail").map(s).as_ref()) {
                    Some(n) if n != 0.0 => n,
                    _ => 200.0,
                };
                args.push(format!(
                    "--tail={}",
                    js::number_to_string(tail.clamp(1.0, MAX_TAIL))
                ));
                if req.query("previous") == Some("1") {
                    args.push("--previous".into());
                }
                if req.query("follow") == Some("1") {
                    args.push("-f".into());
                }
                let (out, end) = (sse.clone(), sse.clone());
                let done = Arc::new(AtomicBool::new(false));
                let d2 = done.clone();
                let child = self.k.stream(
                    &args,
                    move |d| {
                        match d {
                            Data::Out(t) => out.send("stdout", json!(t)),
                            Data::Err(t) => out.send("stderr", json!(t)),
                        };
                    },
                    move |code| {
                        d2.store(true, Ordering::SeqCst);
                        end.send("exit", json!(code));
                        end.end();
                    },
                );
                self.follow(&sse, child, done);
                Ok(())
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    // ---- strumenti MCP in sola lettura: niente secret né valori dell'ambiente dei container ----

    fn tool(&self, handler: &str, a: &Value) -> Result<Value> {
        let (c, ns) = (a.get("context"), a.get("namespace"));
        let head = |m: &mut Map<String, Value>, keys: &[&str]| {
            for k in keys {
                if let Some(v) = a.get(*k) {
                    m.insert((*k).into(), v.clone());
                }
            }
        };
        match handler {
            "contexts" => Ok(self.contexts(true)?),
            "namespaces" => {
                let list = self.namespaces(c)?;
                let mut m = Map::new();
                head(&mut m, &["context"]);
                m.insert("namespaces".into(), Value::Array(list));
                Ok(Value::Object(m))
            }
            "pods" => {
                let selector = a.get("selector").filter(|v| js::truthy(Some(v)));
                let list: Vec<Value> = self
                    .pods(c, ns, selector)?
                    .into_iter()
                    .map(|mut p| {
                        let o = p.as_object_mut().expect("pod");
                        o.shift_remove("labels");
                        let containers: Vec<Value> = o
                            .shift_remove("containers")
                            .and_then(|c| c.as_array().cloned())
                            .unwrap_or_default()
                            .iter()
                            .map(|c| {
                                let mut x = Map::new();
                                if let Some(n) = c.get("name") {
                                    x.insert("name".into(), n.clone());
                                }
                                if let Some(i) = c.get("image") {
                                    x.insert("image".into(), i.clone());
                                }
                                Value::Object(x)
                            })
                            .collect();
                        o.insert("containers".into(), Value::Array(containers));
                        p
                    })
                    .collect();
                let mut m = Map::new();
                head(&mut m, &["context", "namespace"]);
                m.insert("pods".into(), Value::Array(list));
                Ok(Value::Object(m))
            }
            "logs" => {
                let lines = a.get("lines").cloned().unwrap_or(json!(100));
                let n = match js::parse_int(Some(&lines)) {
                    Some(n) if n != 0.0 => n,
                    _ => 100.0,
                }
                .clamp(1.0, 1000.0);
                let pod = kube::check_name(a.get("pod"))?;
                let mut args = self.scoped(vec!["logs".into(), pod], c, ns)?;
                if let Some(cont) = a.get("container").filter(|v| js::truthy(Some(v))) {
                    args.extend(["-c".to_string(), kube::check_container(Some(cont))?]);
                }
                args.push(format!("--tail={}", js::number_to_string(n)));
                if js::truthy(a.get("previous")) {
                    args.push("--previous".into());
                }
                let out = self.k.run(&args)?;
                let mut m = Map::new();
                head(&mut m, &["context", "namespace", "pod"]);
                m.insert("lines".into(), js::num(n));
                m.insert("output".into(), json!(out));
                Ok(Value::Object(m))
            }
            _ => Err(Error::internal(format!("strumento sconosciuto: {handler}"))),
        }
    }
}

/// `req.params` come valori JSON
fn params(req: &Request) -> Map<String, Value> {
    req.params.iter().map(|(k, v)| (k.clone(), s(v))).collect()
}

fn valid_settings(v: &Value) -> bool {
    match v.get("protected") {
        Some(Value::Array(a)) if v.is_object() && a.len() <= 200 => a
            .iter()
            .all(|c| c.as_str().is_some_and(|c| kube::CONTEXT_RE.is_match(c))),
        _ => false,
    }
}

struct Kubectl(Arc<Inner>);

impl Extension for Kubectl {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "contexts",
            "view",
            "logText",
            "setProtected",
            "namespaces",
            "pods",
            "watch",
            "logs",
            "deletePod",
            "workloads",
            "services",
            "describe",
            "restart",
            "scale",
        ]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["contexts", "namespaces", "pods", "logs"]
    }
    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "kubectl".into(),
            empty: Some(json!({ "protected": [] })),
            id_field: None,
            local: None,
            validate: Some(Arc::new(|v, _| {
                if valid_settings(v) {
                    Ok(())
                } else {
                    Err(Error::new(400, "settings_invalid", json!({})))
                }
            })),
            normalize: None,
            merge: Some(Arc::new(|cur, inc| {
                let mut out: Vec<Value> = vec![];
                let list = |v: Option<&Value>| {
                    v.and_then(|v| v.get("protected"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                };
                for c in list(cur).into_iter().chain(list(Some(&inc))) {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                Ok(json!({ "protected": out }))
            })),
        }]
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        if let Some(r) = self.0.native_route(handler, req) {
            return r;
        }
        let out = self.0.route(handler, req)?;
        Ok(native::with_ui(handler, req, out))
    }
    fn stream(&self, handler: &str, req: &Request, sse: Arc<dyn Sse>) -> Result<()> {
        self.0.stream(handler, req, sse)
    }
    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        self.0.tool(handler, args)
    }
    fn serves_providers(&self) -> bool {
        true
    }
    fn served_call(&self, handler: &str, method: &str, args: &[Value]) -> Result<Option<Value>> {
        if handler != "portForward" {
            return Ok(None);
        }
        let first = args.first().cloned().unwrap_or(Value::Null);
        match method {
            "fields" => Ok(Some(self.0.fields(&first))),
            "validate" => Ok(Some(self.0.validate(&first)?)),
            "describe" => Ok(Some(json!(Inner::describe(&first)))),
            _ => Ok(None),
        }
    }
    fn served_start(
        &self,
        handler: &str,
        handle: u64,
        args: &[Value],
        events: ProviderEvents,
    ) -> Result<Value> {
        if handler != "portForward" {
            return Err(Error::internal(format!("provider {handler} senza start")));
        }
        self.0.start(handle, args, events)
    }
    fn served_stop(&self, handle: u64, force: bool) {
        if let Some(p) = self.0.forwards.lock().expect("forwards").get(&handle) {
            p.kill(force);
        }
    }
    fn shutdown(&self) {
        self.0.k.stop_all();
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        let bin = std::env::var("KELBO_KUBECTL")
            .ok()
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "kubectl".into());
        Box::new(Kubectl(Arc::new(Inner {
            ctx,
            k: Kube::new(bin),
            contexts_cache: Mutex::new(None),
            followed: Arc::default(),
            forwards: Arc::default(),
        })))
    })
}
