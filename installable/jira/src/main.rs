//! Jira Cloud per i progetti (solo Kelbo 3). I siti (`jiraSites`) con email e token API cifrato
//! con la master password; per progetto (`jiraProjects`) il sito, la chiave del progetto Jira o
//! una JQL, il modello del nome del branch e le transizioni di inizio e fine lavoro. Le chiamate a
//! Jira passano dal backend (il token non arriva mai alla pagina); git gira nella cartella del
//! progetto con argomenti validati.
#![allow(clippy::result_large_err)]
mod client;
mod repo;

use client::{Conn, adf_text, site_url, text_adf};
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use regex::Regex;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

const SITES: &str = "jiraSites";
const PROJECTS: &str = "jiraProjects";
const DEFAULT_PATTERN: &str = "features/{key}-{title}";
const MAX_SITES: usize = 20;
const MAX_IGNORED: usize = 200;
const MAX_JQL: usize = 2000;
const MAX_COMMENT: usize = 20000;
const FIELDS: &str = "summary,status,assignee,issuetype,priority,updated";

static ISSUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]{0,49}-[1-9][0-9]{0,9}$").unwrap());
static PROJECT_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]{0,49}$").unwrap());
static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^\s@]{1,64}@[^\s@]{1,190}$").unwrap());
static ISO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d{1,3})?)?(Z|[+-]\d{2}:?\d{2})$").unwrap()
});

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

fn text_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Testo breve (nomi di transizioni, branch): una riga, al massimo `max` caratteri
fn short(v: Option<&Value>, max: usize, name: &str) -> Result<String> {
    let s = text_of(v);
    if s.chars().count() > max || s.chars().any(char::is_control) {
        return Err(Error::new(400, name, json!({ "max": max })));
    }
    Ok(s)
}

// ---- validazione delle sezioni ----

fn valid_site(s: &Value) -> Result<()> {
    let id = s["id"].as_str().unwrap_or("");
    if !KEY_RE.is_match(id) {
        return Err(Error::new(400, "site_id", json!({ "id": id })));
    }
    if s["url"].as_str().and_then(site_url).as_deref() != s["url"].as_str() {
        return Err(Error::new(
            400,
            "site_url",
            json!({ "url": js::string(s.get("url")) }),
        ));
    }
    if !s["email"].as_str().is_some_and(|e| EMAIL_RE.is_match(e)) {
        return Err(err(400, "email_invalid"));
    }
    if !kelbo_ext::is_box(&s["token"]) {
        return Err(Error::new(400, "site_token", json!({ "id": id })));
    }
    Ok(())
}

fn valid_settings(p: &Value) -> Result<()> {
    let project = p["project"].as_str().unwrap_or("");
    if !KEY_RE.is_match(project) {
        return Err(Error::new(400, "project_id", json!({ "id": project })));
    }
    if !p["site"].as_str().is_some_and(|s| KEY_RE.is_match(s)) {
        return Err(err(400, "site_required"));
    }
    let key = p["key"].as_str().unwrap_or("");
    let jql = p["jql"].as_str().unwrap_or("");
    if !key.is_empty() && !PROJECT_KEY_RE.is_match(key) {
        return Err(Error::new(400, "project_key", json!({ "key": key })));
    }
    if key.is_empty() && jql.trim().is_empty() {
        return Err(err(400, "key_or_jql"));
    }
    if jql.chars().count() > MAX_JQL || jql.to_ascii_lowercase().contains("order by") {
        return Err(err(400, "jql_invalid"));
    }
    let pattern = p["branchPattern"].as_str().unwrap_or("");
    if !pattern.contains("{key}") || pattern.len() > 200 || pattern.starts_with('-') {
        return Err(err(400, "pattern_invalid"));
    }
    for k in ["startTransition", "doneTransition", "mainBranch"] {
        if p[k]
            .as_str()
            .is_some_and(|s| s.chars().count() > 100 || s.chars().any(char::is_control))
        {
            return Err(Error::new(400, "text_too_long", json!({ "max": 100 })));
        }
    }
    if !p["ignored"].as_array().is_some_and(|a| {
        a.len() <= MAX_IGNORED
            && a.iter()
                .all(|k| k.as_str().is_some_and(|k| ISSUE_RE.is_match(k)))
    }) {
        return Err(err(400, "ignored_invalid"));
    }
    Ok(())
}

/// Solo i campi conosciuti, nell'ordine
fn pick(v: &Value, keys: &[&str]) -> Value {
    let mut m = Map::new();
    for k in keys {
        if let Some(x) = v.get(*k) {
            m.insert((*k).into(), x.clone());
        }
    }
    Value::Object(m)
}
const SITE_KEYS: &[&str] = &["id", "url", "email", "token"];
const SETTING_KEYS: &[&str] = &[
    "project",
    "site",
    "key",
    "jql",
    "branchPattern",
    "startTransition",
    "doneTransition",
    "mainBranch",
    "ignored",
];

fn list_section(
    key: &str,
    keys: &'static [&'static str],
    check: fn(&Value) -> Result<()>,
    id: &'static str,
) -> Section {
    Section {
        key: key.into(),
        empty: Some(json!([])),
        id_field: Some(id.into()),
        normalize: Some(Arc::new(move |v| match v {
            Value::Array(a) => Value::Array(a.iter().map(|x| pick(x, keys)).collect()),
            o => o,
        })),
        validate: Some(Arc::new(move |list, cfg| {
            let Value::Array(list) = list else {
                return Err(err(400, "not_a_list"));
            };
            let mut seen = HashSet::new();
            for x in list {
                check(x)?;
                if !seen.insert(js::string(x.get(id))) {
                    return Err(Error::new(
                        400,
                        "duplicate",
                        json!({ "id": js::string(x.get(id)) }),
                    ));
                }
            }
            if id == "id" && !list.is_empty() && !js::truthy(cfg.get("vault")) {
                return Err(err(400, "sites_without_vault"));
            }
            Ok(())
        })),
        ..Default::default()
    }
}

// ---- issue ----

/// Una issue nella forma della pagina
fn issue_row(i: &Value) -> Value {
    let f = &i["fields"];
    json!({
        "key": i["key"],
        "summary": f["summary"],
        "status": f["status"]["name"],
        "category": f["status"]["statusCategory"]["key"],
        "type": f["issuetype"]["name"],
        "priority": f["priority"]["name"],
        "assignee": f["assignee"]["displayName"],
        "assigneeId": f["assignee"]["accountId"],
        "updated": f["updated"],
    })
}

fn is_done(issue: &Value) -> bool {
    issue["category"] == "done"
}

/// La transizione con quel nome (o con quello del suo stato di arrivo), senza badare alle maiuscole
fn find_transition<'a>(list: &'a Value, name: &str) -> Option<&'a Value> {
    let n = name.to_lowercase();
    let all = list["transitions"].as_array()?;
    all.iter()
        .find(|t| t["name"].as_str().is_some_and(|x| x.to_lowercase() == n))
        .or_else(|| {
            all.iter().find(|t| {
                t["to"]["name"]
                    .as_str()
                    .is_some_and(|x| x.to_lowercase() == n)
            })
        })
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

struct Jira {
    ctx: Arc<dyn Ctx>,
}

impl Jira {
    fn list(&self, key: &str) -> Vec<Value> {
        match self.ctx.config_get(key) {
            Value::Array(a) => a,
            _ => vec![],
        }
    }
    fn save(&self, key: &str, list: Vec<Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert(key.into(), Value::Array(list));
        self.ctx.config_update(m)
    }
    fn site(&self, id: &str) -> Result<Value> {
        self.list(SITES)
            .into_iter()
            .find(|s| s["id"] == id)
            .ok_or_else(|| Error::new(404, "site_not_found", json!({ "id": id })))
    }
    fn conn(&self, id: &str) -> Result<Conn> {
        let s = self.site(id)?;
        let token = self.ctx.vault_decrypt(&s["token"])?;
        Ok(Conn::new(
            s["url"].as_str().unwrap_or(""),
            s["email"].as_str().unwrap_or(""),
            &token,
        ))
    }
    fn settings(&self, project: &str) -> Option<Value> {
        self.list(PROJECTS)
            .into_iter()
            .find(|p| p["project"] == project)
    }

    /// Progetto di Kelbo (404 se non c'è) con le sue impostazioni (409 se non configurato)
    fn project(&self, req: &Request) -> Result<(PathBuf, Value)> {
        let id = req.param("project");
        if !KEY_RE.is_match(id) {
            return Err(Error::new(400, "project_id", json!({ "id": id })));
        }
        let p = self
            .ctx
            .project(id)
            .ok_or_else(|| Error::new(404, "project_not_found", json!({ "id": id })))?;
        let s = self
            .settings(id)
            .ok_or_else(|| err(409, "not_configured"))?;
        Ok((p.path, s))
    }
    fn issue_key(req: &Request) -> Result<String> {
        let k = req.param("key");
        if !ISSUE_RE.is_match(k) {
            return Err(Error::new(400, "issue_key", json!({ "key": k })));
        }
        Ok(k.to_string())
    }

    fn myself(&self, c: &Conn) -> Result<Value> {
        c.call("GET", "/rest/api/3/myself", None)
    }

    fn search(&self, c: &Conn, jql: &str, max: u32) -> Result<Vec<Value>> {
        let fields: Vec<&str> = FIELDS.split(',').collect();
        let r = c.call(
            "POST",
            "/rest/api/3/search/jql",
            Some(&json!({ "jql": jql, "fields": fields, "maxResults": max })),
        )?;
        Ok(r["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .map(issue_row)
            .collect())
    }

    fn base_jql(s: &Value) -> String {
        let jql = s["jql"].as_str().unwrap_or("").trim();
        if !jql.is_empty() {
            format!("({jql})")
        } else {
            format!("project = {}", quote(s["key"].as_str().unwrap_or("")))
        }
    }

    fn issue(&self, c: &Conn, key: &str) -> Result<Value> {
        let r = c.call(
            "GET",
            &format!("/rest/api/3/issue/{key}?fields={FIELDS},description,labels,reporter"),
            None,
        )?;
        let mut row = issue_row(&r);
        row["description"] = json!(adf_text(&r["fields"]["description"]));
        row["labels"] = r["fields"]["labels"].clone();
        row["reporter"] = r["fields"]["reporter"]["displayName"].clone();
        Ok(row)
    }

    fn comments(&self, c: &Conn, key: &str) -> Result<Vec<Value>> {
        let r = c.call(
            "GET",
            &format!("/rest/api/3/issue/{key}/comment?orderBy=-created&maxResults=50"),
            None,
        )?;
        Ok(r["comments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| json!({ "author": x["author"]["displayName"], "created": x["created"], "text": adf_text(&x["body"]) }))
            .collect())
    }

    fn transitions(&self, c: &Conn, key: &str) -> Result<Value> {
        c.call("GET", &format!("/rest/api/3/issue/{key}/transitions"), None)
    }

    /// Applica la transizione chiamata `name`: il suo nome se c'era, None se il flusso non la offre
    fn transition_named(&self, c: &Conn, key: &str, name: &str) -> Result<Option<String>> {
        if name.is_empty() {
            return Ok(None);
        }
        let list = self.transitions(c, key)?;
        let Some(t) = find_transition(&list, name) else {
            return Ok(None);
        };
        c.call(
            "POST",
            &format!("/rest/api/3/issue/{key}/transitions"),
            Some(&json!({ "transition": { "id": t["id"] } })),
        )?;
        Ok(Some(js::string(t.get("name"))))
    }

    fn assign_me(&self, c: &Conn, key: &str) -> Result<()> {
        let me = self.myself(c)?;
        c.call(
            "PUT",
            &format!("/rest/api/3/issue/{key}/assignee"),
            Some(&json!({ "accountId": me["accountId"] })),
        )?;
        Ok(())
    }

    /// Branch corrente, la sua issue e i link web
    fn branch_info(dir: &std::path::Path) -> Value {
        if !repo::is_repo(dir) {
            return json!({ "repo": false });
        }
        let branch = repo::current(dir);
        let links = branch.as_deref().and_then(|b| repo::web_links(dir, b));
        json!({
            "repo": true,
            "branch": branch,
            "key": branch.as_deref().and_then(repo::key_of),
            "branchUrl": links.as_ref().map(|l| l.0.clone()),
            "pullRequestUrl": links.as_ref().map(|l| l.1.clone()),
        })
    }

    fn update_settings(&self, project: &str, f: impl FnOnce(&mut Value)) -> Result<Value> {
        let mut list = self.list(PROJECTS);
        let i = list
            .iter()
            .position(|p| p["project"] == project)
            .ok_or_else(|| err(409, "not_configured"))?;
        f(&mut list[i]);
        let out = list[i].clone();
        self.save(PROJECTS, list)?;
        Ok(out)
    }

    fn route_inner(&self, handler: &str, req: &Request) -> Result<Value> {
        let b = &req.body;
        match handler {
            "listSites" => Ok(
                json!({ "sites": self.list(SITES).iter().map(|s| json!({ "id": s["id"], "url": s["url"], "email": s["email"] })).collect::<Vec<_>>() }),
            ),
            "saveSite" => {
                let url = site_url(&text_of(b.get("url"))).ok_or_else(|| {
                    Error::new(400, "site_url", json!({ "url": text_of(b.get("url")) }))
                })?;
                let email = text_of(b.get("email"));
                if !EMAIL_RE.is_match(&email) {
                    return Err(err(400, "email_invalid"));
                }
                let mut list = self.list(SITES);
                let id = match req.params.get("site") {
                    Some(id) => id.clone(),
                    None => url
                        .trim_start_matches("https://")
                        .trim_end_matches(".atlassian.net")
                        .to_string(),
                };
                if !KEY_RE.is_match(&id) {
                    return Err(Error::new(400, "site_id", json!({ "id": id })));
                }
                let pos = list.iter().position(|s| s["id"] == id.as_str());
                if req.params.contains_key("site") && pos.is_none() {
                    return Err(Error::new(404, "site_not_found", json!({ "id": id })));
                }
                if !req.params.contains_key("site") && pos.is_some() {
                    return Err(Error::new(409, "site_exists", json!({ "id": id })));
                }
                let token = text_of(b.get("token"));
                if token.chars().count() > 2000 || token.chars().any(char::is_control) {
                    return Err(err(400, "token_invalid"));
                }
                let boxed = match (token.is_empty(), pos) {
                    (false, _) => self.ctx.vault_encrypt(&token)?,
                    (true, Some(i)) => list[i]["token"].clone(),
                    (true, None) => return Err(err(400, "token_required")),
                };
                let site = json!({ "id": id, "url": url, "email": email, "token": boxed });
                match pos {
                    Some(i) => list[i] = site,
                    None => {
                        if list.len() >= MAX_SITES {
                            return Err(Error::new(
                                400,
                                "too_many_sites",
                                json!({ "max": MAX_SITES }),
                            ));
                        }
                        list.push(site)
                    }
                }
                self.save(SITES, list)?;
                Ok(json!({ "id": id, "url": url, "email": email }))
            }
            "deleteSite" => {
                let id = req.param("site");
                self.site(id)?;
                let users: Vec<Value> = self
                    .list(PROJECTS)
                    .into_iter()
                    .filter(|p| p["site"] == id)
                    .map(|p| p["project"].clone())
                    .collect();
                if !users.is_empty() {
                    return Err(Error::new(
                        409,
                        "site_in_use",
                        json!({ "count": users.len() }),
                    ));
                }
                self.save(
                    SITES,
                    self.list(SITES)
                        .into_iter()
                        .filter(|s| s["id"] != id)
                        .collect(),
                )?;
                Ok(json!({ "ok": true }))
            }
            "testSite" => {
                let c = self.conn(req.param("site"))?;
                let me = self.myself(&c)?;
                Ok(json!({ "displayName": me["displayName"], "email": me["emailAddress"] }))
            }
            "getProject" => {
                let id = req.param("project");
                let p = self
                    .ctx
                    .project(id)
                    .ok_or_else(|| Error::new(404, "project_not_found", json!({ "id": id })))?;
                Ok(
                    json!({ "settings": self.settings(id), "git": Self::branch_info(&p.path), "defaultPattern": DEFAULT_PATTERN }),
                )
            }
            "saveProject" => {
                let id = req.param("project");
                if self.ctx.project(id).is_none() {
                    return Err(Error::new(404, "project_not_found", json!({ "id": id })));
                }
                let site = text_of(b.get("site"));
                self.site(&site)?;
                let old = self.settings(id);
                let pattern = match text_of(b.get("branchPattern")) {
                    p if p.is_empty() => DEFAULT_PATTERN.to_string(),
                    p => p,
                };
                let s = json!({
                    "project": id,
                    "site": site,
                    "key": text_of(b.get("key")).to_ascii_uppercase(),
                    "jql": b.get("jql").and_then(Value::as_str).unwrap_or("").trim(),
                    "branchPattern": pattern,
                    "startTransition": short(b.get("startTransition"), 100, "text_too_long")?,
                    "doneTransition": short(b.get("doneTransition"), 100, "text_too_long")?,
                    "mainBranch": match short(b.get("mainBranch"), 100, "text_too_long")? { m if m.is_empty() => "main".to_string(), m => m },
                    "ignored": old.as_ref().map(|o| o["ignored"].clone()).unwrap_or(json!([])),
                });
                valid_settings(&s)?;
                let mut list: Vec<Value> = self
                    .list(PROJECTS)
                    .into_iter()
                    .filter(|p| p["project"] != id)
                    .collect();
                list.push(s.clone());
                self.save(PROJECTS, list)?;
                Ok(json!({ "settings": s }))
            }
            "deleteProject" => {
                let id = req.param("project");
                self.save(
                    PROJECTS,
                    self.list(PROJECTS)
                        .into_iter()
                        .filter(|p| p["project"] != id)
                        .collect(),
                )?;
                Ok(json!({ "ok": true }))
            }
            "listIssues" => {
                let (_, s) = self.project(req)?;
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                let who = match req.query("scope") {
                    Some("unassigned") => "assignee is EMPTY",
                    _ => "assignee = currentUser()",
                };
                let jql = format!(
                    "{} AND {who} AND statusCategory != Done ORDER BY updated DESC",
                    Self::base_jql(&s)
                );
                Ok(json!({ "issues": self.search(&c, &jql, 100)? }))
            }
            "getIssue" => {
                let (dir, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                let mut issue = self.issue(&c, &key)?;
                let pattern = s["branchPattern"].as_str().unwrap_or(DEFAULT_PATTERN);
                issue["branchName"] = json!(repo::branch_name(
                    pattern,
                    &key,
                    issue["summary"].as_str().unwrap_or("")
                ));
                issue["comments"] = json!(self.comments(&c, &key)?);
                issue["transitions"] = json!(
                    self.transitions(&c, &key)?["transitions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|t| json!({ "id": t["id"], "name": t["name"], "to": t["to"]["name"] }))
                        .collect::<Vec<_>>()
                );
                issue["git"] = Self::branch_info(&dir);
                Ok(issue)
            }
            "assign" => {
                let (_, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                self.assign_me(&c, &key)?;
                Ok(json!({ "ok": true }))
            }
            "transition" => {
                let (_, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let id = text_of(b.get("id"));
                if id.is_empty() || id.len() > 20 || !id.bytes().all(|x| x.is_ascii_digit()) {
                    return Err(err(400, "transition_invalid"));
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                c.call(
                    "POST",
                    &format!("/rest/api/3/issue/{key}/transitions"),
                    Some(&json!({ "transition": { "id": id } })),
                )?;
                Ok(json!({ "ok": true }))
            }
            "startWork" => {
                let (dir, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                if !repo::is_repo(&dir) {
                    return Err(err(409, "not_a_repo"));
                }
                let branch = text_of(b.get("branch"));
                if !repo::valid_branch(&dir, &branch) {
                    return Err(Error::new(
                        400,
                        "branch_invalid",
                        json!({ "branch": branch }),
                    ));
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                // la issue prima di toccare git: chiave sbagliata o token scaduto non creano branch
                c.call(
                    "GET",
                    &format!("/rest/api/3/issue/{key}?fields=summary"),
                    None,
                )?;
                let created = repo::switch(&dir, &branch)?;
                self.assign_me(&c, &key)?;
                let wanted = s["startTransition"].as_str().unwrap_or("");
                let applied = self.transition_named(&c, &key, wanted)?;
                Ok(
                    json!({ "branch": branch, "created": created, "transition": applied, "transitionMissing": !wanted.is_empty() && applied.is_none() }),
                )
            }
            "finished" => {
                let (dir, s) = self.project(req)?;
                if !repo::is_repo(&dir) {
                    return Ok(json!({ "branches": [] }));
                }
                let main = s["mainBranch"].as_str().unwrap_or("main");
                let ignored: Vec<String> = s["ignored"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect();
                let found: Vec<_> = repo::finished(&dir, main)?
                    .into_iter()
                    .filter(|(_, k, _)| !ignored.contains(k))
                    .collect();
                if found.is_empty() {
                    return Ok(json!({ "branches": [] }));
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                let keys: Vec<String> = found
                    .iter()
                    .map(|(_, k, _)| quote(k))
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let issues = self.search(&c, &format!("key in ({})", keys.join(", ")), 100)?;
                let out: Vec<Value> = found
                    .iter()
                    .filter_map(|(branch, key, why)| {
                        let i = issues.iter().find(|i| i["key"] == key.as_str())?;
                        (!is_done(i)).then(|| json!({ "branch": branch, "key": key, "reason": why, "summary": i["summary"], "status": i["status"] }))
                    })
                    .collect();
                Ok(json!({ "branches": out }))
            }
            "finish" => {
                let (_, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let wanted = s["doneTransition"].as_str().unwrap_or("");
                if wanted.is_empty() {
                    return Err(err(409, "done_not_set"));
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                match self.transition_named(&c, &key, wanted)? {
                    Some(name) => Ok(json!({ "transition": name })),
                    None => Err(Error::new(
                        409,
                        "transition_missing",
                        json!({ "name": wanted }),
                    )),
                }
            }
            "ignore" => {
                let id = req.param("project").to_string();
                self.project(req)?;
                let key = Self::issue_key(req)?;
                self.update_settings(&id, |s| {
                    let mut list: Vec<Value> = s["ignored"].as_array().cloned().unwrap_or_default();
                    if !list.iter().any(|k| k == key.as_str()) {
                        list.push(json!(key));
                    }
                    let n = list.len();
                    s["ignored"] = Value::Array(
                        list.into_iter()
                            .skip(n.saturating_sub(MAX_IGNORED))
                            .collect(),
                    );
                })?;
                Ok(json!({ "ok": true }))
            }
            "comment" => {
                let (_, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let text = b
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if text.is_empty() {
                    return Err(err(400, "comment_required"));
                }
                if text.chars().count() > MAX_COMMENT {
                    return Err(Error::new(
                        400,
                        "comment_too_long",
                        json!({ "max": MAX_COMMENT }),
                    ));
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                c.call(
                    "POST",
                    &format!("/rest/api/3/issue/{key}/comment"),
                    Some(&json!({ "body": text_adf(&text) })),
                )?;
                Ok(json!({ "comments": self.comments(&c, &key)? }))
            }
            "worklog" => {
                let (_, s) = self.project(req)?;
                let key = Self::issue_key(req)?;
                let minutes = b["minutes"]
                    .as_f64()
                    .filter(|m| m.fract() == 0.0 && (1.0..=10080.0).contains(m))
                    .ok_or_else(|| err(400, "minutes_invalid"))?;
                let started = match b.get("started").and_then(Value::as_str) {
                    Some(x) if ISO_RE.is_match(x) => x.to_string(),
                    Some(_) => return Err(err(400, "started_invalid")),
                    None => kelbo_ext::iso_now(),
                };
                let note = b
                    .get("comment")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if note.chars().count() > MAX_COMMENT {
                    return Err(Error::new(
                        400,
                        "comment_too_long",
                        json!({ "max": MAX_COMMENT }),
                    ));
                }
                let mut body = json!({ "timeSpentSeconds": minutes as i64 * 60, "started": jira_time(&started) });
                if !note.is_empty() {
                    body["comment"] = text_adf(&note);
                }
                let c = self.conn(s["site"].as_str().unwrap_or(""))?;
                c.call(
                    "POST",
                    &format!("/rest/api/3/issue/{key}/worklog"),
                    Some(&body),
                )?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(err(404, "not_found")),
        }
    }
}

/// `2026-12-31T10:00:00.000+0000`, il formato che Jira accetta per `started`
fn jira_time(iso: &str) -> String {
    let (main, zone) = if let Some(m) = iso.strip_suffix('Z') {
        (m.to_string(), "+0000".to_string())
    } else {
        let at = iso.rfind(['+', '-']).unwrap_or(iso.len());
        (iso[..at].to_string(), iso[at..].replace(':', ""))
    };
    let (hm, frac) = match main.split_once('.') {
        Some((a, f)) => (a.to_string(), format!("{f:0<3}")),
        None => (main.clone(), "000".into()),
    };
    let hms = if hm.len() == 16 {
        format!("{hm}:00")
    } else {
        hm
    };
    format!("{hms}.{frac}{zone}")
}

impl Extension for Jira {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listSites",
            "saveSite",
            "deleteSite",
            "testSite",
            "getProject",
            "saveProject",
            "deleteProject",
            "listIssues",
            "getIssue",
            "assign",
            "transition",
            "startWork",
            "finished",
            "finish",
            "ignore",
            "comment",
            "worklog",
        ]
    }
    fn tools(&self) -> &'static [&'static str] {
        &["issue"]
    }
    fn sections(&self) -> Vec<Section> {
        vec![
            list_section(SITES, SITE_KEYS, valid_site, "id"),
            list_section(PROJECTS, SETTING_KEYS, valid_settings, "project"),
        ]
    }
    fn has_project_links(&self) -> bool {
        true
    }
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = js::string(project.get("id"));
        match self.settings(&id) {
            Some(s) => vec![json!({ "key": "links.settings", "params": { "site": s["site"] } })],
            None => vec![],
        }
    }
    // i token sono persi con il reset: i siti restano da completare con un token nuovo
    fn vault_reset(&self, _cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        let mut m = Map::new();
        m.insert(SITES.into(), json!([]));
        m.insert(PROJECTS.into(), json!([]));
        Ok(m)
    }
    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        self.route_inner(handler, req)
    }
    fn tool(&self, handler: &str, args: &Value) -> Result<Value> {
        if handler != "issue" {
            return Err(err(404, "not_found"));
        }
        let key = text_of(args.get("key")).to_ascii_uppercase();
        if !ISSUE_RE.is_match(&key) {
            return Err(Error::new(400, "issue_key", json!({ "key": key })));
        }
        // il sito del progetto Kelbo con quella chiave Jira, o l'unico configurato
        let prefix = key.rsplit_once('-').map(|x| x.0).unwrap_or("");
        let projects = self.list(PROJECTS);
        let site = match args.get("project").and_then(Value::as_str) {
            Some(p) => self.settings(p).map(|s| js::string(s.get("site"))),
            None => projects
                .iter()
                .find(|p| p["key"] == prefix)
                .map(|p| js::string(p.get("site"))),
        }
        .or_else(|| {
            let sites = self.list(SITES);
            (sites.len() == 1).then(|| js::string(sites[0].get("id")))
        })
        .ok_or_else(|| err(400, "site_unknown"))?;
        let c = self.conn(&site)?;
        let mut issue = self.issue(&c, &key)?;
        issue["comments"] = json!(
            self.comments(&c, &key)?
                .into_iter()
                .take(20)
                .collect::<Vec<_>>()
        );
        Ok(issue)
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Jira { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impostazioni() {
        let ok = json!({ "project": "shop", "site": "acme", "key": "ABC", "jql": "", "branchPattern": DEFAULT_PATTERN, "startTransition": "In corso", "doneTransition": "Fatto", "mainBranch": "main", "ignored": ["ABC-1"] });
        assert!(valid_settings(&ok).is_ok());
        let with = |k: &str, v: Value| {
            let mut x = ok.clone();
            x[k] = v;
            valid_settings(&x).err().map(|e| e.name)
        };
        assert_eq!(with("key", json!("abc")).as_deref(), Some("project_key"));
        assert_eq!(
            with("branchPattern", json!("features/{title}")).as_deref(),
            Some("pattern_invalid")
        );
        assert_eq!(
            with("jql", json!("project = X ORDER BY rank")).as_deref(),
            Some("jql_invalid")
        );
        assert_eq!(
            with("ignored", json!(["x"])).as_deref(),
            Some("ignored_invalid")
        );
        let mut noj = ok.clone();
        noj["key"] = json!("");
        assert_eq!(
            valid_settings(&noj).err().map(|e| e.name).as_deref(),
            Some("key_or_jql")
        );
        assert_eq!(quote("a\"b\\"), "\"a\\\"b\\\\\"");
        assert_eq!(
            jira_time("2026-12-31T10:05Z"),
            "2026-12-31T10:05:00.000+0000"
        );
        assert_eq!(
            jira_time("2026-12-31T10:05:07.5+01:00"),
            "2026-12-31T10:05:07.500+0100"
        );
        let t = json!({ "transitions": [{ "id": "11", "name": "Start", "to": { "name": "In Progress" } }] });
        assert_eq!(find_transition(&t, "in progress").unwrap()["id"], "11");
        assert_eq!(find_transition(&t, "start").unwrap()["id"], "11");
        assert!(find_transition(&t, "Done").is_none());
    }
}
