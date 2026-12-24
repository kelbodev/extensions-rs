//! Sezioni "groups" e "servers" di config.json: normalizzazione, validazione e unione in import,
//! come `config` di server.js (Kelbo 2)

use kelbo_ext::validate::{ALIAS_RE, COLOR_RE, KEY_RE, REMOTE_RE, is_port, is_text};
use kelbo_ext::{Error, Map, Result, Section, Value, js, json};
use regex::Regex;
use std::sync::{Arc, LazyLock};

pub const SERVER_FIELDS: [&str; 9] = [
    "key",
    "label",
    "port",
    "remote",
    "alias",
    "type",
    "transport",
    "transportFrom",
    "params",
];
const GROUP_FIELDS: [&str; 4] = ["key", "label", "color", "servers"];
static TRANSPORT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,39}$").unwrap());
static CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,39}$").unwrap());
static PARAM_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_-]{0,39}$").unwrap());

/// `pick(srv || {}, SERVER_FIELDS)` con la porta come numero
pub fn normalize_server(srv: &Value) -> Value {
    let mut out = js::pick(srv, &SERVER_FIELDS);
    if let Some(p) = out.get("port").cloned() {
        out.insert(
            "port".into(),
            js::num(js::number(Some(&p)).unwrap_or(f64::NAN)),
        );
    }
    Value::Object(out)
}

/// Parametri di un trasporto: un oggetto piatto di testi, numeri e booleani
pub fn is_params(v: Option<&Value>) -> bool {
    let Some(Value::Object(o)) = v else {
        return false;
    };
    o.len() <= 30
        && o.iter().all(|(k, x)| {
            PARAM_KEY_RE.is_match(k)
                && match x {
                    Value::Bool(_) => true,
                    Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
                    Value::String(s) => js::length(s) <= 500 && !s.contains(['\0', '\r', '\n']),
                    _ => false,
                }
        })
}

fn config_error(name: &str, params: Value) -> Error {
    Error::new(400, name, params)
}

/// `x != null` di JavaScript
fn present(v: Option<&Value>) -> bool {
    v.is_some_and(|v| !v.is_null())
}

fn validate_server(srv: &Value) -> Result<()> {
    if !srv.is_object() && !srv.is_array() {
        return Err(Error::new(400, "server_invalid", json!({})));
    }
    let bad = |name: &str| config_error(name, json!({ "key": js::string(srv.get("key")) }));
    if !KEY_RE.is_match(&js::string_or_empty(srv.get("key"))) {
        return Err(bad("server_key"));
    }
    if !is_text(srv.get("label"), 200) {
        return Err(bad("server_label"));
    }
    if !srv.get("port").is_some_and(is_port) {
        return Err(bad("server_port"));
    }
    if present(srv.get("type")) && !is_text(srv.get("type"), 40) {
        return Err(bad("server_type"));
    }
    // tunnel di un altro trasporto: niente alias né remote, i parametri del provider
    if present(srv.get("transport")) {
        let t = srv.get("transport");
        if !TRANSPORT_RE.is_match(&js::string(t)) || t == Some(&json!("ssh")) {
            return Err(bad("server_transport"));
        }
        if present(srv.get("transportFrom"))
            && !CODE_RE.is_match(&js::string(srv.get("transportFrom")))
        {
            return Err(bad("server_transport"));
        }
        if !is_params(srv.get("params")) {
            return Err(bad("server_params"));
        }
        return Ok(());
    }
    let remote = js::string_or_empty(srv.get("remote"));
    let ok = REMOTE_RE.captures(&remote).is_some_and(|m| {
        is_port(&js::num(
            js::number(Some(&json!(&m[2]))).unwrap_or(f64::NAN),
        ))
    });
    if !ok {
        return Err(bad("server_remote"));
    }
    if !ALIAS_RE.is_match(&js::string_or_empty(srv.get("alias"))) {
        return Err(bad("server_alias"));
    }
    Ok(())
}

fn validate_group(g: &Value, server_keys: &[Option<Value>]) -> Result<()> {
    if !g.is_object() && !g.is_array() {
        return Err(Error::new(400, "group_invalid", json!({})));
    }
    let bad = |name: &str, extra: Value| {
        let mut p = Map::new();
        p.insert("key".into(), json!(js::string(g.get("key"))));
        if let Value::Object(e) = extra {
            p.extend(e);
        }
        config_error(name, Value::Object(p))
    };
    if !KEY_RE.is_match(&js::string_or_empty(g.get("key"))) {
        return Err(bad("group_key", Value::Null));
    }
    if !is_text(g.get("label"), 200) {
        return Err(bad("group_label", Value::Null));
    }
    if !COLOR_RE.is_match(&js::string_or_empty(g.get("color"))) {
        return Err(bad("group_color", Value::Null));
    }
    let Some(servers) = g.get("servers").and_then(Value::as_array) else {
        return Err(bad("group_servers", Value::Null));
    };
    let missing: Vec<String> = servers
        .iter()
        .filter(|k| !server_keys.contains(&Some((*k).clone())))
        .map(|k| js::string(Some(k)))
        .collect();
    if !missing.is_empty() {
        return Err(bad(
            "group_missing_servers",
            json!({ "servers": missing.join(", ") }),
        ));
    }
    Ok(())
}

fn assert_list<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| Error::new(400, "not_a_list", json!({ "section": key })))
}

fn assert_unique(list: &[Value], field: &str, what: &str) -> Result<()> {
    let mut seen: Vec<Option<&Value>> = vec![];
    for x in list {
        let v = x.get(field);
        if seen.contains(&v) {
            return Err(config_error(
                &format!("duplicate_{what}"),
                json!({ "key": js::string_or_undefined(v) }),
            ));
        }
        seen.push(v);
    }
    Ok(())
}

fn map_list(v: Value, f: impl Fn(&Value) -> Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(f).collect()),
        other => other,
    }
}

/// Le regole delle due sezioni per il core
pub fn sections() -> Vec<Section> {
    let servers = Section {
        key: "servers".into(),
        empty: Some(json!([])),
        id_field: Some("key".into()),
        normalize: Some(Arc::new(|v| map_list(v, normalize_server))),
        validate: Some(Arc::new(|list, _cfg| {
            let list = assert_list(list, "servers")?;
            list.iter().try_for_each(validate_server)?;
            assert_unique(list, "key", "server")
        })),
        ..Default::default()
    };
    let groups = Section {
        key: "groups".into(),
        empty: Some(json!([])),
        id_field: Some("key".into()),
        normalize: Some(Arc::new(|v| {
            map_list(v, |g| Value::Object(js::pick(g, &GROUP_FIELDS)))
        })),
        validate: Some(Arc::new(|list, cfg| {
            let list = assert_list(list, "groups")?;
            // `(cfg.servers || []).map(...)` di server.js
            if cfg
                .get("servers")
                .is_some_and(|s| js::truthy(Some(s)) && !s.is_array())
            {
                return Err(Error::internal("(cfg.servers || []).map is not a function"));
            }
            let keys: Vec<Option<Value>> = cfg
                .get("servers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|s| s.get("key").cloned())
                .collect();
            list.iter().try_for_each(|g| validate_group(g, &keys))?;
            assert_unique(list, "key", "group")
        })),
        // gruppi già esistenti: si uniscono le liste di server
        merge: Some(Arc::new(|current, incoming| {
            let mut out: Vec<Value> = current
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let Value::Array(incoming) = incoming else {
                return Err(Error::internal("incoming is not iterable"));
            };
            for g in incoming {
                let key = g.get("key").cloned();
                match out.iter_mut().find(|x| x.get("key").cloned() == key) {
                    None => out.push(g),
                    Some(cur) => {
                        if let Some(add) = g.get("servers").and_then(Value::as_array)
                            && let Some(list) = cur.get_mut("servers").and_then(Value::as_array_mut)
                        {
                            for sk in add {
                                if !list.contains(sk) {
                                    list.push(sk.clone());
                                }
                            }
                        }
                    }
                }
            }
            Ok(Value::Array(out))
        })),
        ..Default::default()
    };
    vec![groups, servers]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_e_gruppi() {
        assert_eq!(
            normalize_server(&json!({ "z": 1, "port": "3307", "key": "k" })),
            json!({ "key": "k", "port": 3307 })
        );
        assert_eq!(normalize_server(&json!("x")), json!({}));
        let ok = json!({ "key": "db", "label": "DB", "port": 3306, "remote": "10.0.0.1:3306", "alias": "bastion" });
        assert!(validate_server(&ok).is_ok());
        let mut bad = ok.clone();
        bad["alias"] = json!("-oProxyCommand=evil");
        assert_eq!(validate_server(&bad).unwrap_err().name, "server_alias");
        bad["alias"] = json!("b");
        bad["remote"] = json!("h:99999");
        assert_eq!(validate_server(&bad).unwrap_err().name, "server_remote");
        let tp = json!({ "key": "a", "label": "A", "port": 1, "transport": "ssh", "params": {} });
        assert_eq!(validate_server(&tp).unwrap_err().name, "server_transport");
        assert!(is_params(Some(&json!({ "a": 1, "b": "x", "c": true }))));
        assert!(!is_params(Some(&json!({ "a": { "b": 1 } }))));
        assert!(!is_params(Some(&json!({ "a": "x\ny" }))));
        let e = validate_group(
            &json!({ "key": "g", "label": "G", "color": "#fff", "servers": ["a", "b"] }),
            &[Some(json!("a"))],
        )
        .unwrap_err();
        assert_eq!(
            (e.name.as_str(), &e.params["servers"]),
            ("group_missing_servers", &json!("b"))
        );
        let dup = assert_unique(&[json!({}), json!({})], "key", "server").unwrap_err();
        assert_eq!(dup.params["key"], json!("undefined"));
        let merge = sections()[0].merge.clone().unwrap();
        let out = merge(
            Some(&json!([{ "key": "g", "servers": ["a"] }])),
            json!([{ "key": "g", "servers": ["a", "b"] }, { "key": "h", "servers": [] }]),
        )
        .unwrap();
        assert_eq!(
            out,
            json!([{ "key": "g", "servers": ["a", "b"] }, { "key": "h", "servers": [] }])
        );
    }
}
