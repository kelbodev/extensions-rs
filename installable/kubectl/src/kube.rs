//! kubectl della macchina (`kube.js` di Kelbo 2): esecuzione senza shell con --context e -n
//! sempre espliciti, nomi controllati prima di arrivare al comando, lettura del JSON di kubectl
//! (pod, workload, servizi, porte) e degli eventi di "get -w -o json --output-watch-events".

use kelbo_ext::process::{self, Options, Proc, Stream};
use kelbo_ext::{Error, Map, Value, js, json};
use regex::Regex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BUFFER: usize = 64 * 1024 * 1024;

/// nomi dei context: quelli di kind, minikube, GKE (gke_…), EKS (arn:aws:eks:…:cluster/x), AKS
pub static CONTEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:@/+-]{0,252}$").expect("regex"));
/// nomi delle risorse Kubernetes (DNS-1123 subdomain) e dei container/namespace (label)
static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?$").expect("regex"));
static LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$").expect("regex"));
static NOT_FOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)not found").expect("regex"));
pub const KINDS: [&str; 4] = ["pod", "service", "deployment", "statefulset"];

/// Errore di kubectl o di un controllo (`KubeError`): nome del catalogo e parametri
#[derive(Debug, Clone)]
pub struct KubeError {
    pub key: String,
    pub params: Value,
}

pub type KResult<T> = std::result::Result<T, KubeError>;

pub fn fail<T>(key: &str, params: Value) -> KResult<T> {
    Err(KubeError {
        key: key.into(),
        params,
    })
}

impl From<KubeError> for Error {
    /// `fromKube`: 404 per not_found, 503 senza kubectl, 400 per i nomi non validi, 502 il resto
    fn from(e: KubeError) -> Self {
        let status = if e.key == "not_found" {
            404
        } else if e.key == "kubectl_missing" {
            503
        } else if e.key.ends_with("_invalid") {
            400
        } else {
            502
        };
        Error::new(status, &e.key, e.params)
    }
}

/// `String(v ?? '')`
pub fn shown(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        other => js::string(other),
    }
}

fn check(v: Option<&Value>, re: &Regex, key: &str, param: &str) -> KResult<String> {
    match v {
        Some(Value::String(s)) if re.is_match(s) => Ok(s.clone()),
        _ => {
            let mut p = Map::new();
            p.insert(param.into(), json!(shown(v)));
            fail(key, Value::Object(p))
        }
    }
}

pub fn check_context(v: Option<&Value>) -> KResult<String> {
    check(v, &CONTEXT_RE, "context_invalid", "context")
}
pub fn check_namespace(v: Option<&Value>) -> KResult<String> {
    check(v, &LABEL_RE, "namespace_invalid", "namespace")
}
pub fn check_name(v: Option<&Value>) -> KResult<String> {
    check(v, &NAME_RE, "name_invalid", "name")
}
pub fn check_container(v: Option<&Value>) -> KResult<String> {
    check(v, &LABEL_RE, "container_invalid", "container")
}
pub fn check_kind(v: Option<&Value>) -> KResult<String> {
    match v.and_then(Value::as_str).filter(|k| KINDS.contains(k)) {
        Some(k) => Ok(k.into()),
        None => fail("kind_invalid", json!({ "kind": shown(v) })),
    }
}
pub fn check_port(v: Option<&Value>) -> KResult<f64> {
    match js::number(v) {
        Some(n) if n.fract() == 0.0 && (1.0..=65535.0).contains(&n) => Ok(n),
        _ => fail("port_invalid", json!({ "port": shown(v) })),
    }
}

/// argomenti comuni: context e namespace sempre espliciti (mai quelli correnti del kubeconfig)
pub fn scope(context: Option<&Value>, namespace: Option<&Value>) -> KResult<Vec<String>> {
    let mut a = vec!["--context".to_string(), check_context(context)?];
    if js::truthy(namespace) {
        a.push("-n".into());
        a.push(check_namespace(namespace)?);
    }
    Ok(a)
}

/// `text.slice(-n)` in unità UTF-16
pub fn tail(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= n {
        return text.to_string();
    }
    String::from_utf16_lossy(&units[units.len() - n..])
}

/// Cosa arriva da un processo lungo
pub enum Data {
    Out(String),
    Err(String),
}

/// kubectl: comandi brevi (`run`) e processi lunghi (`stream`), questi fermati allo spegnimento
pub struct Kube {
    pub bin: String,
    children: Arc<Mutex<HashMap<u64, Proc>>>,
    next: AtomicU64,
}

const ENV: [(&str, &str); 1] = [("KUBECTL_EXTERNAL_DIFF", "")];

impl Kube {
    pub fn new(bin: String) -> Self {
        Kube {
            bin,
            children: Arc::default(),
            next: AtomicU64::new(1),
        }
    }

    /// kubectl args → stdout; errori con l'output di kubectl (stderr) come parametro
    pub fn run(&self, args: &[String]) -> KResult<String> {
        let out = Arc::new(Mutex::new((Vec::<u8>::new(), String::new(), false)));
        let (tx, rx) = channel::<Option<Value>>();
        let o = out.clone();
        let opts = Options {
            env: &ENV,
            ..Options::default()
        };
        let spawned = process::spawn_streams(
            &self.bin,
            args,
            opts,
            move |s, t| {
                let mut o = o.lock().expect("out");
                match s {
                    Stream::Stdout => {
                        o.0.extend_from_slice(t.as_bytes());
                        if o.0.len() > MAX_BUFFER {
                            o.2 = true;
                        }
                    }
                    Stream::Stderr => o.1.push_str(&t),
                }
            },
            move |code| {
                let _ = tx.send(code);
            },
        );
        let proc = match spawned {
            Ok(p) => p,
            Err(e) if e.code == "ENOENT" => return fail("kubectl_missing", json!({})),
            Err(e) => {
                let msg = format!("spawn {} {}", self.bin, e.code);
                return fail("kubectl_failed", json!({ "output": tail(&msg, 2000) }));
            }
        };
        let code = match rx.recv_timeout(TIMEOUT) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => {
                proc.kill(false);
                let _ = rx.recv();
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        };
        let (stdout, stderr, overflow) = {
            let o = out.lock().expect("out");
            (String::from_utf8_lossy(&o.0).to_string(), o.1.clone(), o.2)
        };
        if code == Some(json!(0)) && !overflow {
            return Ok(stdout);
        }
        let output = match js::trim(&stderr) {
            "" if overflow => "stdout maxBuffer length exceeded".to_string(),
            "" => format!("Command failed: {} {}\n{stderr}", self.bin, args.join(" ")),
            s => s.to_string(),
        };
        let key = if NOT_FOUND.is_match(&output) {
            "not_found"
        } else {
            "kubectl_failed"
        };
        fail(key, json!({ "output": tail(&output, 2000) }))
    }

    pub fn json(&self, args: &[String]) -> KResult<Value> {
        let mut a = args.to_vec();
        a.extend(["-o".to_string(), "json".to_string()]);
        let out = self.run(&a)?;
        serde_json::from_str(&out).map_err(|_| KubeError {
            key: "kubectl_failed".into(),
            params: json!({ "output": "JSON non valido" }),
        })
    }

    /// Processo lungo (watch, log -f, port-forward): stdout/stderr a pezzi, chiuso allo
    /// spegnimento. None se non parte (gli eventi di errore e d'uscita arrivano comunque)
    pub fn stream(
        &self,
        args: &[String],
        on_data: impl Fn(Data) + Send + Sync + 'static,
        on_exit: impl FnOnce(Option<Value>) + Send + 'static,
    ) -> Option<Proc> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let on_data = Arc::new(on_data);
        let on_exit = Arc::new(Mutex::new(Some(on_exit)));
        let d = on_data.clone();
        let exit = on_exit.clone();
        let children = self.children.clone();
        let opts = Options {
            env: &ENV,
            ..Options::default()
        };
        // come Node: l'uscita arriva dopo che il processo è registrato
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().expect("gate");
        let g = gate.clone();
        let spawned = process::spawn_streams(
            &self.bin,
            args,
            opts,
            move |s, t| match s {
                Stream::Stdout => d(Data::Out(t)),
                Stream::Stderr => d(Data::Err(t)),
            },
            move |code| {
                drop(g.lock());
                children.lock().expect("children").remove(&id);
                if let Some(f) = exit.lock().expect("exit").take() {
                    f(code);
                }
            },
        );
        match spawned {
            Ok(p) => {
                self.children
                    .lock()
                    .expect("children")
                    .insert(id, p.clone());
                drop(held);
                Some(p)
            }
            Err(e) => {
                drop(held);
                // evento "error" di Node, poi "close" con il codice negativo
                let text = if e.code == "ENOENT" {
                    "kubectl non trovato\n".to_string()
                } else {
                    format!("spawn {} {}\n", self.bin, e.code)
                };
                let errno = e.errno;
                on_data(Data::Err(text));
                if let Some(f) = on_exit.lock().expect("exit").take() {
                    f(Some(json!(errno)));
                }
                None
            }
        }
    }

    pub fn stop_all(&self) {
        for p in self.children.lock().expect("children").values() {
            p.kill(false);
        }
    }
}

// ---- lettura del JSON di kubectl ----

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(k))
}

/// `a || b`
fn or(v: Option<&Value>, b: Value) -> Value {
    v.filter(|v| js::truthy(Some(v))).cloned().unwrap_or(b)
}

/// `a ?? b`
fn nn(v: Option<&Value>, b: Value) -> Value {
    v.filter(|v| !v.is_null()).cloned().unwrap_or(b)
}

/// un campo che in JavaScript può essere undefined (e allora sparisce dal JSON)
fn put(m: &mut Map<String, Value>, k: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v.clone());
    }
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// "x/y" pronti, riavvii, stato come lo mostra kubectl get pods (CrashLoopBackOff, Completed…)
pub fn pod_summary(p: &Value) -> Value {
    let empty = json!({});
    let st = match p.get("status") {
        Some(s) if js::truthy(Some(s)) => s,
        _ => &empty,
    };
    let statuses = arr(st.get("containerStatuses"));
    let containers = arr(get(p, &["spec", "containers"]));
    let total = containers.len();
    let ready = statuses
        .iter()
        .filter(|c| js::truthy(c.get("ready")))
        .count();
    let restarts: f64 = statuses
        .iter()
        .map(|c| {
            if js::truthy(c.get("restartCount")) {
                js::number(c.get("restartCount")).unwrap_or(f64::NAN)
            } else {
                0.0
            }
        })
        .sum();
    let mut status = or(st.get("reason"), or(st.get("phase"), json!("Unknown")));
    for c in statuses {
        let reason = or(
            get(c, &["state", "waiting", "reason"]),
            or(get(c, &["state", "terminated", "reason"]), Value::Null),
        );
        let terminated = js::truthy(get(c, &["state", "terminated"]));
        if js::truthy(Some(&reason))
            && !(terminated && reason == "Completed" && st.get("phase") == Some(&json!("Running")))
        {
            status = reason;
            break;
        }
    }
    if js::truthy(get(p, &["metadata", "deletionTimestamp"])) {
        status = json!("Terminating");
    }
    let owner = arr(get(p, &["metadata", "ownerReferences"]))
        .first()
        .filter(|o| js::truthy(Some(o)));
    let mut m = Map::new();
    put(&mut m, "name", get(p, &["metadata", "name"]));
    put(&mut m, "namespace", get(p, &["metadata", "namespace"]));
    m.insert("status".into(), status);
    m.insert("phase".into(), or(st.get("phase"), Value::Null));
    m.insert("ready".into(), json!(format!("{ready}/{total}")));
    m.insert("readyCount".into(), json!(ready));
    m.insert("total".into(), json!(total));
    m.insert("restarts".into(), js::num(restarts));
    m.insert(
        "createdAt".into(),
        or(get(p, &["metadata", "creationTimestamp"]), Value::Null),
    );
    m.insert(
        "node".into(),
        or(get(p, &["spec", "nodeName"]), Value::Null),
    );
    m.insert("ip".into(), or(st.get("podIP"), Value::Null));
    m.insert(
        "labels".into(),
        or(get(p, &["metadata", "labels"]), json!({})),
    );
    let list: Vec<Value> = containers
        .iter()
        .map(|c| {
            let mut x = Map::new();
            put(&mut x, "name", c.get("name"));
            put(&mut x, "image", c.get("image"));
            let ports: Vec<Value> = arr(c.get("ports"))
                .iter()
                .map(|p| {
                    let mut y = Map::new();
                    put(&mut y, "port", p.get("containerPort"));
                    y.insert("name".into(), or(p.get("name"), Value::Null));
                    y.insert("protocol".into(), or(p.get("protocol"), json!("TCP")));
                    Value::Object(y)
                })
                .collect();
            x.insert("ports".into(), Value::Array(ports));
            Value::Object(x)
        })
        .collect();
    m.insert("containers".into(), Value::Array(list));
    m.insert(
        "owner".into(),
        owner.map_or(Value::Null, |o| {
            let mut x = Map::new();
            put(&mut x, "kind", o.get("kind"));
            put(&mut x, "name", o.get("name"));
            Value::Object(x)
        }),
    );
    m.insert(
        "deployment".into(),
        deployment_of(p).map_or(Value::Null, |d| json!(d)),
    );
    Value::Object(m)
}

/// Deployment di un pod: il ReplicaSet proprietario senza il suffisso pod-template-hash
pub fn deployment_of(p: &Value) -> Option<String> {
    let owner = arr(get(p, &["metadata", "ownerReferences"]))
        .iter()
        .find(|o| o.get("kind") == Some(&json!("ReplicaSet")))?;
    let hash =
        get(p, &["metadata", "labels", "pod-template-hash"]).filter(|h| js::truthy(Some(h)))?;
    let hash = js::string(Some(hash));
    let name = owner.get("name")?.as_str()?;
    let suffix = format!("-{hash}");
    name.strip_suffix(&suffix).map(str::to_string)
}

pub fn workload_summary(w: &Value) -> Value {
    let empty = json!({});
    let spec = w
        .get("spec")
        .filter(|s| js::truthy(Some(s)))
        .unwrap_or(&empty);
    let st = w
        .get("status")
        .filter(|s| js::truthy(Some(s)))
        .unwrap_or(&empty);
    let mut m = Map::new();
    let kind = if w.get("kind") == Some(&json!("StatefulSet")) {
        "statefulset"
    } else {
        "deployment"
    };
    m.insert("kind".into(), json!(kind));
    put(&mut m, "name", get(w, &["metadata", "name"]));
    m.insert("replicas".into(), nn(spec.get("replicas"), json!(0)));
    m.insert("ready".into(), or(st.get("readyReplicas"), json!(0)));
    m.insert("updated".into(), or(st.get("updatedReplicas"), json!(0)));
    m.insert(
        "available".into(),
        or(st.get("availableReplicas"), json!(0)),
    );
    m.insert(
        "createdAt".into(),
        or(get(w, &["metadata", "creationTimestamp"]), Value::Null),
    );
    let ports: Vec<Value> = arr(get(spec, &["template", "spec", "containers"]))
        .iter()
        .flat_map(|c| {
            arr(c.get("ports")).iter().map(move |x| {
                let mut y = Map::new();
                put(&mut y, "port", x.get("containerPort"));
                y.insert("name".into(), or(x.get("name"), Value::Null));
                put(&mut y, "container", c.get("name"));
                Value::Object(y)
            })
        })
        .collect();
    m.insert("ports".into(), Value::Array(ports));
    Value::Object(m)
}

pub fn service_summary(s: &Value) -> Value {
    let mut m = Map::new();
    put(&mut m, "name", get(s, &["metadata", "name"]));
    m.insert(
        "type".into(),
        or(get(s, &["spec", "type"]), json!("ClusterIP")),
    );
    let ports: Vec<Value> = arr(get(s, &["spec", "ports"]))
        .iter()
        .map(|x| {
            let mut y = Map::new();
            put(&mut y, "port", x.get("port"));
            y.insert("name".into(), or(x.get("name"), Value::Null));
            y.insert("protocol".into(), or(x.get("protocol"), json!("TCP")));
            y.insert("targetPort".into(), nn(x.get("targetPort"), Value::Null));
            Value::Object(y)
        })
        .collect();
    m.insert("ports".into(), Value::Array(ports));
    Value::Object(m)
}

/// Oggetti JSON concatenati (kubectl get -w -o json): li restituisce appena sono completi
#[derive(Default)]
pub struct JsonStream {
    buf: Vec<char>,
    depth: i64,
    in_str: bool,
    esc: bool,
    start: Option<usize>,
}

impl JsonStream {
    pub fn feed(&mut self, chunk: &str, mut on_object: impl FnMut(Value)) {
        for ch in chunk.chars() {
            self.buf.push(ch);
            if self.in_str {
                if self.esc {
                    self.esc = false;
                } else if ch == '\\' {
                    self.esc = true;
                } else if ch == '"' {
                    self.in_str = false;
                }
                continue;
            }
            if ch == '"' {
                self.in_str = true;
                continue;
            }
            if ch == '{' {
                if self.depth == 0 {
                    self.start = Some(self.buf.len() - 1);
                }
                self.depth += 1;
            } else if ch == '}' {
                self.depth -= 1;
                if self.depth == 0
                    && let Some(start) = self.start.take()
                {
                    let text: String = self.buf[start..].iter().collect();
                    self.buf.clear();
                    if let Ok(v) = serde_json::from_str(&text) {
                        on_object(v);
                    }
                }
            }
            if self.depth == 0 && self.buf.len() > 1024 * 1024 {
                self.buf.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_concatenato_e_controlli() {
        let mut objs = vec![];
        let mut p = JsonStream::default();
        p.feed(
            "{\"type\":\"ADDED\",\"object\":{\"a\":\"}{\"}}\n{\"ty",
            |o| objs.push(o),
        );
        p.feed("pe\":\"DELETED\"}", |o| objs.push(o));
        assert_eq!(
            objs,
            vec![
                json!({ "type": "ADDED", "object": { "a": "}{" } }),
                json!({ "type": "DELETED" })
            ]
        );
        assert_eq!(
            check_name(Some(&json!("Bad_Name"))).unwrap_err().key,
            "name_invalid"
        );
        assert_eq!(
            check_context(Some(&json!("--kubeconfig=/x")))
                .unwrap_err()
                .key,
            "context_invalid"
        );
        assert_eq!(
            check_namespace(Some(&json!("-n"))).unwrap_err().key,
            "namespace_invalid"
        );
        assert_eq!(
            scope(
                Some(&json!("arn:aws:eks:eu-west-1:1:cluster/prod")),
                Some(&json!("shop"))
            )
            .unwrap(),
            [
                "--context",
                "arn:aws:eks:eu-west-1:1:cluster/prod",
                "-n",
                "shop"
            ]
        );
        assert_eq!(check_port(Some(&json!("8080"))).unwrap(), 8080.0);
        assert!(check_port(Some(&json!(0))).is_err());
        assert_eq!(tail("abc", 2), "bc");
    }

    #[test]
    fn riassunti() {
        let p = json!({
            "metadata": { "name": "api-7d4b9c-abcde", "labels": { "pod-template-hash": "7d4b9c" }, "ownerReferences": [{ "kind": "ReplicaSet", "name": "api-7d4b9c" }] },
            "spec": { "containers": [{ "name": "app" }] },
            "status": { "phase": "Running", "containerStatuses": [{ "ready": false, "restartCount": 7, "state": { "waiting": { "reason": "CrashLoopBackOff" } } }] }
        });
        let s = pod_summary(&p);
        assert_eq!(s["status"], "CrashLoopBackOff");
        assert_eq!(s["ready"], "0/1");
        assert_eq!(s["deployment"], "api");
        assert_eq!(s["restarts"], 7);
    }
}
