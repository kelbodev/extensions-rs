//! La sezione nativa di Kelbo 3 (ui.json): dati pronti da mostrare e risposte con `ui`

use crate::kube::{self, KubeError};
use crate::{Inner, params, s};
use kelbo_ext::{Request, Result, Value, js, json};

/// Un errore di kubectl come lo legge la shell (`{ "error": "$…" }` nei testi)
fn error_view(e: &KubeError) -> Value {
    json!({ "code": format!("kubectl.{}", e.key), "params": e.params })
}

/// Da quanto esiste una risorsa, come kubectl: `45s`, `12m`, `5h`, `3d`
fn age_text(iso: &Value) -> String {
    let Some(at) = iso.as_str().and_then(kelbo_ext::ms_from_iso) else {
        return "—".into();
    };
    let s = ((kelbo_ext::now_ms() - at) / 1000).max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// Lo stato di un pod come tono: in esecuzione o finito, in attesa, in errore
fn pod_tone(status: &str) -> &'static str {
    let wait = [
        "Pending",
        "ContainerCreating",
        "PodInitializing",
        "Terminating",
    ];
    if ["Running", "Completed", "Succeeded"].contains(&status) {
        "success"
    } else if wait.contains(&status) || status.starts_with("Init:") {
        "warning"
    } else {
        "danger"
    }
}

/// Un nome per il server del tunnel: lettere minuscole, numeri e `_`, al massimo 40
fn suggest_key(namespace: &str, target: &str) -> String {
    let raw = format!("k8s_{namespace}_{target}").to_lowercase();
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').chars().take(40).collect()
}

fn pod_view(p: &Value, context: &str, namespace: &str) -> Value {
    let status = js::string_or_empty(p.get("status"));
    let name = js::string_or_empty(p.get("name"));
    let labels: Vec<String> = p["labels"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", js::string_or_empty(Some(v))))
                .collect()
        })
        .unwrap_or_default();
    let port = p["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["ports"].as_array().cloned().unwrap_or_default())
        .find_map(|x| x["port"].as_u64());
    let deployment = p["deployment"].as_str().map(str::to_string);
    let target = deployment.clone().unwrap_or_else(|| name.clone());
    // la porta locale: quella del container se non è privilegiata, altrimenti 10000 + porta
    let local = match port {
        Some(n) if n > 1024 => n,
        Some(n) => 10000 + n,
        None => 18080,
    };
    let mut forward = json!({ "context": context, "namespace": namespace });
    match &deployment {
        Some(d) => {
            forward["kind"] = json!("deployment");
            forward["resource"] = json!(d);
        }
        None => {
            forward["kind"] = json!("pod");
            forward["resource"] = json!(name);
        }
    }
    if let Some(n) = port {
        forward["port"] = json!(n);
    }
    json!({
        "name": name, "deployment": p["deployment"], "status": status, "tone": pod_tone(&status),
        "ready": p["ready"], "restarts": p["restarts"], "age": age_text(&p["createdAt"]),
        "node": p["node"].as_str().unwrap_or("—"), "labels": labels.join("\n"),
        "labelsText": labels.join(" "),
        "forward": {
            "key": suggest_key(namespace, &target), "label": format!("{target} ({namespace})"),
            "port": local.to_string(), "params": forward,
        },
    })
}

fn workload_view(w: &Value) -> Value {
    let (ready, replicas) = (
        js::number(w.get("ready")).unwrap_or(0.0),
        js::number(w.get("replicas")).unwrap_or(0.0),
    );
    json!({
        "kind": w["kind"],
        "kindText": if w["kind"] == "statefulset" { "StatefulSet" } else { "Deployment" },
        "name": w["name"], "replicas": w["replicas"],
        "readyText": format!("{}/{}", js::number_to_string(ready), js::number_to_string(replicas)),
        "tone": if ready >= replicas { "success" } else { "warning" },
        "updated": w["updated"], "age": age_text(&w["createdAt"]),
    })
}

impl Inner {
    /// Le rotte della sezione nativa (None: non è una di queste)
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "view" => Ok(self.view(req)),
            "logText" => Ok(self.log_text(req)),
            _ => return None,
        })
    }

    /// Context, namespace (quello chiesto se c'è, altrimenti `default` o il primo) e la lista
    /// della scheda; un errore di kubectl è nella risposta, non un errore della rotta
    fn view(&self, req: &Request) -> Value {
        let c = req.query("context").unwrap_or("");
        if c.is_empty() {
            return json!({ "context": null });
        }
        let cv = s(c);
        let namespaces = match self.namespaces(Some(&cv)) {
            Ok(l) => l,
            Err(e) => return json!({ "context": c, "error": error_view(&e), "namespaces": [] }),
        };
        let has = |n: &str| namespaces.iter().any(|x| x == n);
        let asked = req.query("namespace").unwrap_or("");
        let ns = if has(asked) {
            asked.to_string()
        } else if has("default") {
            "default".into()
        } else {
            namespaces
                .first()
                .map(|n| js::string(Some(n)))
                .unwrap_or_default()
        };
        let options: Vec<Value> = namespaces
            .iter()
            .map(|n| json!({ "value": n, "label": n }))
            .collect();
        let mut out = json!({
            "context": c, "protected": self.is_protected(c), "namespace": ns,
            "namespaces": options, "pods": [], "workloads": [],
        });
        if ns.is_empty() {
            return out;
        }
        let nsv = s(&ns);
        if req.query("tab") == Some("workloads") {
            match self.workloads(Some(&cv), Some(&nsv)) {
                Ok(l) => out["workloads"] = json!(l.iter().map(workload_view).collect::<Vec<_>>()),
                Err(e) => out["error"] = error_view(&e),
            }
        } else {
            match self.pods(Some(&cv), Some(&nsv), None) {
                Ok(mut l) => {
                    l.sort_by(|a, b| {
                        js::locale_compare(
                            &js::string_or_empty(a.get("name")),
                            &js::string_or_empty(b.get("name")),
                        )
                    });
                    out["pods"] = json!(l.iter().map(|p| pod_view(p, c, &ns)).collect::<Vec<_>>());
                }
                Err(e) => out["error"] = error_view(&e),
            }
        }
        out
    }

    /// Le ultime righe dei log di un pod come testo, con i suoi container per la scelta
    fn log_text(&self, req: &Request) -> Value {
        let p = params(req);
        let (c, ns) = (p.get("context"), p.get("namespace"));
        let run = || -> kube::KResult<Value> {
            let name = kube::check_name(p.get("name"))?;
            let pods = self.pods(c, ns, None)?;
            let containers: Vec<Value> = pods
                .iter()
                .find(|x| x["name"] == name.as_str())
                .and_then(|x| x["containers"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .map(|x| json!({ "value": x["name"], "label": x["name"] }))
                .collect();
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
                js::number_to_string(tail.clamp(1.0, crate::MAX_TAIL))
            ));
            if req.query("previous") == Some("true") {
                args.push("--previous".into());
            }
            let text = self.k.run(&args)?;
            Ok(json!({ "text": js::trim(&text), "containers": containers }))
        };
        run().unwrap_or_else(|e| json!({ "text": "", "error": error_view(&e), "containers": [] }))
    }
}

/// La risposta di una modifica per l'interfaccia nativa: messaggio, liste da ricaricare, chiusura
pub(crate) fn with_ui(handler: &str, req: &Request, mut out: Value) -> Value {
    let name = req.param("name");
    let toast = |key: &str, params: Value| json!({ "text": { "key": key, "params": params }, "kind": "success" });
    let ui = match handler {
        "deletePod" => {
            json!({ "toast": toast("toast.deleted", json!({ "pod": name })), "reload": ["view"], "close": true })
        }
        "restart" => {
            json!({ "toast": toast("toast.restarted", json!({ "name": name })), "reload": ["view"], "close": true })
        }
        "scale" => json!({
            "toast": toast("toast.scaled", json!({ "name": name, "count": req.body.get("replicas") })),
            "reload": ["view"], "close": true,
        }),
        "setProtected" => json!({ "reload": ["contexts", "view"] }),
        _ => return out,
    };
    out["ui"] = ui;
    out
}
