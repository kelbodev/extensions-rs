//! Le chiamate alla REST API v3 di Jira Cloud (`https://<sito>.atlassian.net`), con email e token
//! API in Basic auth, e la conversione del formato dei testi di Jira (ADF) da e verso testo.

use kelbo_ext::{Error, Result, Value, json};
use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

/// `https://<nome>.atlassian.net`: solo il cloud di Atlassian
static SITE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https://[a-z0-9][a-z0-9-]{0,62}\.atlassian\.net$").unwrap());
static URL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[^\s<>]+").unwrap());
const MAX_BODY: u64 = 8 << 20;

/// L'indirizzo del sito ripulito (minuscole, senza "/" finale), se è di Atlassian
pub fn site_url(raw: &str) -> Option<String> {
    let mut u = raw.trim().to_ascii_lowercase();
    if !u.contains("://") {
        u = format!("https://{u}");
    }
    let u = u.trim_end_matches('/').to_string();
    SITE_RE.is_match(&u).then_some(u)
}

/// Solo per i test: `KELBO_JIRA_TEST_URL=http://127.0.0.1:<porta>` manda tutte le chiamate a un
/// finto Jira locale (indirizzi diversi da 127.0.0.1 e localhost sono ignorati)
fn test_base() -> Option<String> {
    let v = std::env::var("KELBO_JIRA_TEST_URL").ok()?;
    let ok = Regex::new(r"^http://(127\.0\.0\.1|localhost):[0-9]{1,5}$").unwrap();
    ok.is_match(&v).then_some(v)
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub struct Conn {
    site: String,
    base: String,
    auth: String,
}

impl Conn {
    pub fn new(site: &str, email: &str, token: &str) -> Conn {
        Conn {
            site: site.to_string(),
            base: test_base().unwrap_or_else(|| site.to_string()),
            auth: format!("Basic {}", base64(format!("{email}:{token}").as_bytes())),
        }
    }

    /// `path` comincia con `/rest/`; la risposta JSON (null se vuota)
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        let url = format!("{}{path}", self.base);
        let text = body.map(|b| b.to_string()).unwrap_or_default();
        let sent = match method {
            "GET" => agent
                .get(&url)
                .header("Authorization", &self.auth)
                .header("Accept", "application/json")
                .call(),
            "DELETE" => agent
                .delete(&url)
                .header("Authorization", &self.auth)
                .header("Accept", "application/json")
                .call(),
            m => {
                let req = if m == "PUT" {
                    agent.put(&url)
                } else {
                    agent.post(&url)
                };
                req.header("Authorization", &self.auth)
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json")
                    .send(text.as_str())
            }
        };
        let mut res =
            sent.map_err(|_| Error::new(502, "jira_unreachable", json!({ "site": self.site })))?;
        let status = res.status().as_u16();
        let raw = res
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .unwrap_or_default();
        let data: Value = if raw.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&raw).unwrap_or(Value::Null)
        };
        match status {
            200..=299 => Ok(data),
            401 | 403 => Err(Error::new(
                status,
                "jira_auth",
                json!({ "site": self.site }),
            )),
            404 => Err(Error::new(404, "jira_not_found", json!({}))),
            400 | 409 | 422 => Err(Error::new(
                400,
                "jira_rejected",
                json!({ "message": reason(&data) }),
            )),
            429 => Err(Error::new(429, "jira_rate_limited", json!({}))),
            s => Err(Error::new(502, "jira_status", json!({ "status": s }))),
        }
    }
}

/// Il motivo di un rifiuto di Jira: `errorMessages` e `errors` (campo → messaggio)
fn reason(data: &Value) -> String {
    let mut parts: Vec<String> = data["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str().map(str::to_string))
        .collect();
    if let Some(o) = data["errors"].as_object() {
        parts.extend(
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}: {v}"))),
        );
    }
    let s = parts.join("; ");
    s.chars().take(500).collect()
}

/// Il testo di un documento ADF (descrizioni e commenti), con un minimo di markdown: titoli,
/// elenchi, blocchi di codice, link come "testo (indirizzo)"
pub fn adf_text(doc: &Value) -> String {
    let mut out = String::new();
    block(doc, &mut out, "");
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    // al massimo una riga vuota di fila
    let mut text = String::new();
    let mut blank = 0;
    for l in lines {
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(l);
        text.push('\n');
    }
    text.trim().to_string()
}

fn children(n: &Value) -> impl Iterator<Item = &Value> {
    n["content"].as_array().into_iter().flatten()
}

fn inline(n: &Value, out: &mut String) {
    match n["type"].as_str().unwrap_or("") {
        "text" => {
            let t = n["text"].as_str().unwrap_or("");
            out.push_str(t);
            let href = n["marks"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["type"] == "link")
                .and_then(|m| m["attrs"]["href"].as_str());
            if let Some(h) = href.filter(|h| *h != t) {
                out.push_str(&format!(" ({h})"));
            }
        }
        "hardBreak" => out.push('\n'),
        "mention" | "emoji" | "status" => {
            out.push_str(n["attrs"]["text"].as_str().unwrap_or(""));
        }
        "inlineCard" | "blockCard" => out.push_str(n["attrs"]["url"].as_str().unwrap_or("")),
        "date" => out.push_str(n["attrs"]["timestamp"].as_str().unwrap_or("")),
        _ => children(n).for_each(|c| inline(c, out)),
    }
}

fn block(n: &Value, out: &mut String, indent: &str) {
    let kind = n["type"].as_str().unwrap_or("");
    match kind {
        "doc" | "blockquote" | "panel" | "expand" | "nestedExpand" | "layoutSection"
        | "layoutColumn" | "mediaSingle" | "mediaGroup" => {
            if let Some(t) = n["attrs"]["title"].as_str() {
                out.push_str(&format!("{indent}{t}\n"));
            }
            children(n).for_each(|c| block(c, out, indent));
        }
        "paragraph" => {
            let mut line = String::new();
            children(n).for_each(|c| inline(c, &mut line));
            for l in line.split('\n') {
                out.push_str(&format!("{indent}{l}\n"));
            }
            out.push('\n');
        }
        "heading" => {
            let level = n["attrs"]["level"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
            let mut line = String::new();
            children(n).for_each(|c| inline(c, &mut line));
            out.push_str(&format!("{indent}{} {line}\n\n", "#".repeat(level)));
        }
        "bulletList" | "orderedList" | "taskList" => {
            for (i, item) in children(n).enumerate() {
                let mark = match kind {
                    "orderedList" => format!("{}. ", i + 1),
                    "taskList" if item["attrs"]["state"] == "DONE" => "[x] ".into(),
                    "taskList" => "[ ] ".into(),
                    _ => "- ".into(),
                };
                let mut inner = String::new();
                if kind == "taskList" {
                    children(item).for_each(|c| inline(c, &mut inner));
                    inner.push('\n');
                } else {
                    children(item).for_each(|c| block(c, &mut inner, ""));
                }
                let pad = " ".repeat(mark.len());
                for (j, l) in inner
                    .trim_end()
                    .lines()
                    .filter(|l| !l.is_empty())
                    .enumerate()
                {
                    let lead = if j == 0 { mark.as_str() } else { pad.as_str() };
                    out.push_str(&format!("{indent}{lead}{l}\n"));
                }
            }
            out.push('\n');
        }
        "codeBlock" => {
            let mut code = String::new();
            children(n).for_each(|c| inline(c, &mut code));
            out.push_str(&format!("{indent}```\n{code}\n{indent}```\n\n"));
        }
        "rule" => out.push_str(&format!("{indent}---\n\n")),
        "table" => {
            for row in children(n) {
                let cells: Vec<String> = children(row)
                    .map(|cell| {
                        let mut t = String::new();
                        children(cell).for_each(|c| block(c, &mut t, ""));
                        t.split_whitespace().collect::<Vec<_>>().join(" ")
                    })
                    .collect();
                out.push_str(&format!("{indent}| {} |\n", cells.join(" | ")));
            }
            out.push('\n');
        }
        "media" => {}
        _ => {
            let mut line = String::new();
            inline(n, &mut line);
            if !line.is_empty() {
                out.push_str(&format!("{indent}{line}\n\n"));
            }
        }
    }
}

/// Un testo come documento ADF: un paragrafo per riga, gli indirizzi come link
pub fn text_adf(text: &str) -> Value {
    let paras: Vec<Value> = text
        .lines()
        .map(|line| {
            let mut content = vec![];
            let mut last = 0;
            for m in URL_RE.find_iter(line) {
                if m.start() > last {
                    content.push(json!({ "type": "text", "text": &line[last..m.start()] }));
                }
                content.push(json!({ "type": "text", "text": m.as_str(),
                    "marks": [{ "type": "link", "attrs": { "href": m.as_str() } }] }));
                last = m.end();
            }
            if last < line.len() {
                content.push(json!({ "type": "text", "text": &line[last..] }));
            }
            json!({ "type": "paragraph", "content": content })
        })
        .collect();
    json!({ "type": "doc", "version": 1, "content": paras })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn siti() {
        assert_eq!(
            site_url("Acme.atlassian.net/").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            site_url("https://acme.atlassian.net").as_deref(),
            Some("https://acme.atlassian.net")
        );
        for bad in [
            "http://acme.atlassian.net",
            "https://acme.atlassian.net.evil.com",
            "https://evil.com",
            "https://acme.atlassian.net/x",
            "https://a_b.atlassian.net",
            "https://user@acme.atlassian.net",
        ] {
            assert_eq!(site_url(bad), None, "{bad}");
        }
        assert_eq!(base64(b"a@b.c:tok"), "YUBiLmM6dG9r");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn adf() {
        let doc = json!({ "type": "doc", "content": [
            { "type": "heading", "attrs": { "level": 2 }, "content": [{ "type": "text", "text": "Criteri" }] },
            { "type": "bulletList", "content": [
                { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "uno" }] }] },
                { "type": "listItem", "content": [{ "type": "paragraph", "content": [
                    { "type": "text", "text": "vedi", "marks": [{ "type": "link", "attrs": { "href": "https://x.invalid" } }] }] }] }] },
            { "type": "codeBlock", "content": [{ "type": "text", "text": "npm test" }] },
            { "type": "paragraph", "content": [{ "type": "mention", "attrs": { "text": "@Ada" } }, { "type": "text", "text": " ciao" }] }] });
        assert_eq!(
            adf_text(&doc),
            "## Criteri\n\n- uno\n- vedi (https://x.invalid)\n\n```\nnpm test\n```\n\n@Ada ciao"
        );
        let a = text_adf("Branch: https://h.invalid/b x\nfine");
        assert_eq!(
            a["content"][0]["content"][1]["marks"][0]["attrs"]["href"],
            "https://h.invalid/b"
        );
        assert_eq!(a["content"][1]["content"][0]["text"], "fine");
        assert_eq!(adf_text(&a), "Branch: https://h.invalid/b x\n\nfine");
    }
}
