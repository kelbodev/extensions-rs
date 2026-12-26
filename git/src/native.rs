//! Interfaccia nativa di Git (`ui.json`, `widget.json`): le viste mettono insieme le rotte di
//! sempre (stato, branch, log, diff, conflitti) nella forma che serve ai componenti; le azioni
//! git girano come prima (stessi controlli, stessi passi) con l'output raccolto in un job per
//! repository, che il dialog legge finché non finisce.

use crate::{Git, Repo};
use kelbo_ext::{Error, Extension, Request, Result, Sse, Value, js, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const LOG_LIMIT: usize = 100;
const MAX_DIFF_ROWS: usize = 4000;

/// Output di un'azione git in corso o finita, per repository
#[derive(Default, Clone)]
struct Job {
    title: String,
    action: String,
    text: String,
    code: Option<i64>,
    done: bool,
}

static JOBS: Mutex<Option<HashMap<String, Job>>> = Mutex::new(None);
/// File scelti per il commit, per repository (nessuno scelto: tutti)
static PICKED: Mutex<Option<HashMap<String, HashSet<String>>>> = Mutex::new(None);
/// Scelte dell'editor dei conflitti: (repo, file) → una scelta per conflitto
type Choices = HashMap<(String, String), Vec<String>>;
static CHOICES: Mutex<Option<Choices>> = Mutex::new(None);

fn with_jobs<T>(f: impl FnOnce(&mut HashMap<String, Job>) -> T) -> T {
    f(JOBS.lock().expect("jobs").get_or_insert_with(HashMap::new))
}

fn with_picked<T>(f: impl FnOnce(&mut HashMap<String, HashSet<String>>) -> T) -> T {
    f(PICKED
        .lock()
        .expect("picked")
        .get_or_insert_with(HashMap::new))
}

fn with_choices<T>(f: impl FnOnce(&mut Choices) -> T) -> T {
    f(CHOICES
        .lock()
        .expect("choices")
        .get_or_insert_with(HashMap::new))
}

struct JobSse {
    repo: String,
    ctx: Arc<dyn kelbo_ext::Ctx>,
}

impl Sse for JobSse {
    fn send(&self, kind: &str, data: Value) -> bool {
        let line = match kind {
            "stdout" => js::string(Some(&data)),
            "error" | "notice" => format!("{}\n", js::string_or_empty(data.get("error"))),
            _ => String::new(),
        };
        with_jobs(|j| {
            if let Some(job) = j.get_mut(&self.repo) {
                job.text.push_str(&line);
                if kind == "exit" {
                    job.code = data.as_i64();
                }
                if kind == "error" && job.code.is_none() {
                    job.code = Some(1);
                }
            }
        });
        true
    }
    fn comment(&self, _text: &str) -> bool {
        true
    }
    fn closed(&self) -> bool {
        false
    }
    fn end(&self) {
        with_jobs(|j| {
            if let Some(job) = j.get_mut(&self.repo) {
                job.done = true;
            }
        });
        self.ctx.emit("git-changed", json!({ "repo": self.repo }));
    }
}

/// La sorveglianza del repository mostrato: "changed" diventa l'evento `git-changed`
struct WatchSse {
    repo: String,
    ctx: Arc<dyn kelbo_ext::Ctx>,
    stop: Arc<Mutex<bool>>,
}

impl Sse for WatchSse {
    fn send(&self, kind: &str, _data: Value) -> bool {
        if kind == "changed" {
            self.ctx.emit("git-changed", json!({ "repo": self.repo }));
        }
        !*self.stop.lock().expect("watch")
    }
    fn comment(&self, _text: &str) -> bool {
        !*self.stop.lock().expect("watch")
    }
    fn closed(&self) -> bool {
        *self.stop.lock().expect("watch")
    }
    fn end(&self) {}
}

static WATCHING: Mutex<Option<(String, Arc<Mutex<bool>>)>> = Mutex::new(None);

fn request(params: &[(&str, &str)], query: &[(&str, &str)], body: Value) -> Request {
    let map = |l: &[(&str, &str)]| -> HashMap<String, String> {
        l.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    Request {
        params: map(params),
        query: map(query),
        body,
        headers: HashMap::new(),
    }
}

fn q<'a>(req: &'a Request, k: &str) -> &'a str {
    req.query.get(k).map(String::as_str).unwrap_or("")
}

/// Lettera di git status → (etichetta, tono)
fn xy(xy: &str) -> (String, &'static str) {
    let x = xy.chars().next().unwrap_or(' ');
    let y = xy.chars().nth(1).unwrap_or(' ');
    if xy == "??" {
        return ("U".into(), "accent");
    }
    if matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
        return ("!".into(), "danger");
    }
    let c = if y != ' ' { y } else { x };
    let tone = match c {
        'A' => "success",
        'D' => "danger",
        'R' | 'C' => "accent",
        _ => "warning",
    };
    (c.to_string(), tone)
}

/// Le righe di una patch per la tabella del diff: numeri delle due parti, segno, tono e, sulla
/// prima riga di ogni modifica, l'indice del blocco da annullare
fn diff_rows(patch: &str) -> (Vec<Value>, Vec<String>) {
    let mut rows = vec![];
    let mut raws: Vec<String> = vec![];
    let (mut on, mut nn) = (0usize, 0usize);
    let (mut hunk, mut block) = (-1i64, -1i64);
    let mut in_block = false;
    let mut raw: Vec<&str> = vec![];
    let flush = |raw: &mut Vec<&str>, raws: &mut Vec<String>| {
        if !raw.is_empty() {
            raws.push(raw.join("\n"));
            raw.clear();
        }
    };
    for line in patch.split('\n') {
        if let Some(rest) = line.strip_prefix("@@ -") {
            flush(&mut raw, &mut raws);
            let nums: Vec<usize> = rest
                .split(['+', ' ', ','])
                .filter_map(|p| p.parse().ok())
                .collect();
            on = nums.first().copied().unwrap_or(0);
            // -a,b +c,d: il terzo numero quando c'è la lunghezza, altrimenti il secondo
            nn = if rest.split(' ').next().is_some_and(|p| p.contains(',')) {
                nums.get(2).copied().unwrap_or(0)
            } else {
                nums.get(1).copied().unwrap_or(0)
            };
            hunk += 1;
            block = -1;
            in_block = false;
            rows.push(json!({ "hunk": true, "text": line, "tone": "", "sign": "", "ln": "", "rn": "", "revert": false }));
            continue;
        }
        if hunk < 0 || line.is_empty() {
            continue;
        }
        raw.push(line);
        let (sign, text) = line.split_at(line.chars().next().map_or(0, char::len_utf8));
        let (ln, rn, tone, first) = match sign {
            " " => {
                in_block = false;
                on += 1;
                nn += 1;
                ((on - 1).to_string(), (nn - 1).to_string(), "", false)
            }
            "-" | "+" => {
                let first = !in_block;
                if first {
                    block += 1;
                    in_block = true;
                }
                if sign == "-" {
                    on += 1;
                    ((on - 1).to_string(), String::new(), "danger", first)
                } else {
                    nn += 1;
                    (String::new(), (nn - 1).to_string(), "success", first)
                }
            }
            _ => continue,
        };
        if rows.len() < MAX_DIFF_ROWS {
            rows.push(json!({ "hunk": false, "text": text, "sign": if sign == "-" { "−" } else { sign }, "tone": tone,
                "ln": ln, "rn": rn, "revert": first, "h": hunk, "b": block }));
        }
    }
    flush(&mut raw, &mut raws);
    (rows, raws)
}

/// Le parti di un file con i marcatori di conflitto: comuni e conflitti (nostra, base, loro)
struct Conflict {
    ours: Vec<String>,
    base: Option<Vec<String>>,
    theirs: Vec<String>,
    raw: Vec<String>,
}

enum Part {
    Common(Vec<String>),
    Conflict(Conflict),
}

fn parse_conflicts(text: &str) -> (Vec<Part>, &'static str) {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut parts = vec![];
    let mut common: Vec<String> = vec![];
    let mut cur: Option<(Conflict, u8)> = None;
    let marker = |l: &str, c: char| {
        l.len() >= 7 && l[..7].chars().all(|x| x == c) && (l.len() == 7 || l[7..].starts_with(' '))
    };
    for line in text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if cur.is_none() && marker(line, '<') {
            if !common.is_empty() {
                parts.push(Part::Common(std::mem::take(&mut common)));
            }
            cur = Some((
                Conflict {
                    ours: vec![],
                    base: None,
                    theirs: vec![],
                    raw: vec![line.into()],
                },
                0,
            ));
            continue;
        }
        if let Some((c, where_)) = cur.as_mut() {
            c.raw.push(line.into());
            if *where_ == 0 && marker(line, '|') {
                c.base = Some(vec![]);
                *where_ = 1;
                continue;
            }
            if *where_ < 2 && line == "=======" {
                *where_ = 2;
                continue;
            }
            if *where_ == 2 && marker(line, '>') {
                let (c, _) = cur.take().expect("conflitto");
                parts.push(Part::Conflict(c));
                continue;
            }
            match where_ {
                0 => c.ours.push(line.into()),
                1 => c.base.get_or_insert_with(Vec::new).push(line.into()),
                _ => c.theirs.push(line.into()),
            }
            continue;
        }
        common.push(line.into());
    }
    if let Some((c, _)) = cur {
        let mut raw = c.raw;
        raw.append(&mut common);
        common = raw;
    }
    if !common.is_empty() {
        parts.push(Part::Common(common));
    }
    (parts, eol)
}

fn merge_result(parts: &[Part], eol: &str, choices: &[String]) -> String {
    let mut out: Vec<&str> = vec![];
    let mut k = 0;
    for p in parts {
        match p {
            Part::Common(l) => out.extend(l.iter().map(String::as_str)),
            Part::Conflict(c) => {
                let ch = choices.get(k).map(String::as_str).unwrap_or("");
                k += 1;
                let (o, t) = (
                    c.ours.iter().map(String::as_str),
                    c.theirs.iter().map(String::as_str),
                );
                match ch {
                    "ours" => out.extend(o),
                    "theirs" => out.extend(t),
                    "ours-theirs" => out.extend(o.chain(t)),
                    "theirs-ours" => out.extend(t.chain(o)),
                    "none" => {}
                    _ => out.extend(c.raw.iter().map(String::as_str)),
                }
            }
        }
    }
    out.join(eol)
}

const CHOICE_KINDS: [&str; 5] = ["ours", "theirs", "ours-theirs", "theirs-ours", "none"];

impl Git {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeRepos" => Ok(self.native_repos()),
            "nativeView" => self.native_view(req),
            "nativeLog" => self.native_log(req),
            "nativeCommit" => self.native_commit(req),
            "nativeBranches" => self.native_branches(req),
            "nativeDiff" => self.native_diff(req),
            "nativeConflict" => self.native_conflict(req),
            "nativeMergePreview" => self.native_merge_preview(req),
            "nativeJob" => Ok(self.native_job(req)),
            "nativeWidget" => self.native_widget(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn repo_of(&self, id: &str) -> Option<Repo> {
        let all = self.0.repos();
        all.iter()
            .find(|r| r.id == id)
            .or_else(|| all.first())
            .cloned()
    }

    fn get(
        &self,
        handler: &str,
        repo: &str,
        extra: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let mut params = vec![("id", repo)];
        params.extend_from_slice(extra);
        self.route(handler, &request(&params, query, Value::Null))
    }

    fn native_repos(&self) -> Value {
        let repos: Vec<Value> = self
            .0
            .repos()
            .iter()
            .map(|r| json!({ "id": r.id, "label": r.label, "path": r.path.to_string_lossy() }))
            .collect();
        json!({ "repos": repos, "none": repos.is_empty() })
    }

    /// Sorveglia il repository mostrato (uno alla volta): i cambiamenti ricaricano la vista
    fn watch(&self, repo: &Repo) {
        let mut w = WATCHING.lock().expect("watch");
        if w.as_ref().is_some_and(|(id, _)| *id == repo.id) {
            return;
        }
        if let Some((_, stop)) = w.take() {
            *stop.lock().expect("watch") = true;
        }
        let stop = Arc::new(Mutex::new(false));
        crate::watch::start(
            &repo.path,
            Arc::new(WatchSse {
                repo: repo.id.clone(),
                ctx: self.0.ctx.clone(),
                stop: stop.clone(),
            }),
        );
        *w = Some((repo.id.clone(), stop));
    }

    fn native_view(&self, req: &Request) -> Result<Value> {
        let Some(repo) = self.repo_of(q(req, "repo")) else {
            return Ok(json!({ "none": true }));
        };
        self.watch(&repo);
        let st = self.get("status", &repo.id, &[], &[])?;
        let picked = with_picked(|p| p.get(&repo.id).cloned().unwrap_or_default());
        let names: Vec<String> = st["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["name"].as_str().map(String::from))
            .collect();
        // scelte di file che non ci sono più: tolte
        let picked: HashSet<String> = picked.into_iter().filter(|n| names.contains(n)).collect();
        with_picked(|p| p.insert(repo.id.clone(), picked.clone()));
        let conflicts: Vec<String> = st["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(String::from))
            .collect();
        let files: Vec<Value> = st["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                let name = f["name"].as_str().unwrap_or("");
                let (label, tone) = xy(f["xy"].as_str().unwrap_or(""));
                json!({ "name": name, "xy": f["xy"], "label": label, "tone": tone,
                    "picked": picked.contains(name), "untracked": f["xy"] == "??",
                    "conflicted": conflicts.iter().any(|c| c == name) })
            })
            .collect();
        let presets = self
            .get("pushPresets", &repo.id, &[], &[])
            .map(|p| p["presets"].clone())
            .unwrap_or(json!([]));
        let job = with_jobs(|j| j.get(&repo.id).cloned());
        let ahead = st["ahead"].as_i64().unwrap_or(0);
        let behind = st["behind"].as_i64().unwrap_or(0);
        let stash = st["stashCount"].as_i64().unwrap_or(0);
        Ok(json!({
            "repo": repo.id, "label": repo.label, "path": repo.path.to_string_lossy(),
            "branch": st["branch"], "detached": st["branch"].is_null() || st["branch"] == "",
            "ahead": ahead, "behind": behind, "stash": stash,
            "aheadText": format!("↑{ahead}"), "behindText": format!("↓{behind}"),
            "files": files, "hasFiles": !files.is_empty(), "count": files.len(),
            "picked": picked.len(), "allPicked": picked.is_empty() || picked.len() == files.len(),
            "merging": st["merging"], "conflicts": conflicts, "hasConflicts": !conflicts.is_empty(),
            "presets": presets, "hasPresets": presets.as_array().is_some_and(|a| !a.is_empty()),
            "running": job.as_ref().is_some_and(|j| !j.done),
        }))
    }

    fn native_log(&self, req: &Request) -> Result<Value> {
        let Some(repo) = self.repo_of(q(req, "repo")) else {
            return Ok(json!({ "entries": [] }));
        };
        let limit = LOG_LIMIT.to_string();
        let log = self.get("log", &repo.id, &[], &[("limit", &limit)])?;
        let entries: Vec<Value> = log["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                let refs: Vec<Value> = e["refs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|r| {
                        let head = r.starts_with("HEAD -> ");
                        let name = r.trim_start_matches("HEAD -> ").trim_start_matches("tag: ");
                        json!({ "name": name, "tone": if head { "success" } else if r.starts_with("tag: ") { "warning" } else if name.contains('/') { "accent" } else { "neutral" } })
                    })
                    .collect();
                json!({ "hash": e["hash"], "short": e["short"], "subject": e["subject"], "author": e["author"],
                    "date": e["date"].as_str().unwrap_or("").get(..16).unwrap_or("").replace('T', " "),
                    "refs": refs, "merge": e["parents"].as_array().is_some_and(|p| p.len() > 1) })
            })
            .collect();
        Ok(json!({ "entries": entries, "none": entries.is_empty() }))
    }

    fn native_commit(&self, req: &Request) -> Result<Value> {
        let (Some(repo), hash) = (self.repo_of(q(req, "repo")), q(req, "hash")) else {
            return Ok(Value::Null);
        };
        if hash.is_empty() {
            return Ok(Value::Null);
        }
        let c = self.get("commitMessage", &repo.id, &[("hash", hash)], &[])?;
        let files: Vec<Value> = c["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                let (label, tone) = xy(&format!("{} ", f["status"].as_str().unwrap_or("M")));
                json!({ "name": f["name"], "label": label, "tone": tone })
            })
            .collect();
        Ok(
            json!({ "hash": hash, "short": hash.get(..7).unwrap_or(hash), "body": c["body"],
            "parent": c["parent"], "files": files, "truncated": c["filesTruncated"] }),
        )
    }

    fn native_branches(&self, req: &Request) -> Result<Value> {
        let Some(repo) = self.repo_of(q(req, "repo")) else {
            return Ok(json!({ "local": [], "remote": [] }));
        };
        let b = self.get("branches", &repo.id, &[], &[])?;
        let current = b["current"].as_str().unwrap_or("").to_string();
        let local: Vec<Value> = b["local"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| {
                let name = l["name"].as_str().unwrap_or("");
                let mut track = vec![];
                if let Some(u) = l["upstream"].as_str() {
                    track.push(u.to_string());
                }
                if l["ahead"].as_i64().unwrap_or(0) > 0 {
                    track.push(format!("↑{}", l["ahead"]));
                }
                if l["behind"].as_i64().unwrap_or(0) > 0 {
                    track.push(format!("↓{}", l["behind"]));
                }
                json!({ "name": name, "current": name == current, "merged": l["merged"], "gone": l["gone"],
                    "track": track.join(" "), "subject": l["lastCommit"]["subject"], "hash": l["lastCommit"]["hash"],
                    "date": l["lastCommit"]["date"].as_str().unwrap_or("").get(..10).unwrap_or("") })
            })
            .collect();
        let remote: Vec<Value> = b["remote"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                json!({ "name": r["name"], "target": if r["hasLocal"] == true { r["branch"].clone() } else { r["name"].clone() }, "hasLocal": r["hasLocal"],
                    "subject": r["lastCommit"]["subject"], "hash": r["lastCommit"]["hash"] })
            })
            .collect();
        let options: Vec<Value> = local
            .iter()
            .filter(|l| l["current"] != true)
            .map(|l| json!({ "value": l["name"], "label": l["name"] }))
            .collect();
        Ok(
            json!({ "current": current, "local": local, "remote": remote, "hasRemote": !remote.is_empty(),
            "mergeOptions": options, "canMerge": !options.is_empty() }),
        )
    }

    fn native_diff(&self, req: &Request) -> Result<Value> {
        let (Some(repo), file) = (self.repo_of(q(req, "repo")), q(req, "file")) else {
            return Ok(Value::Null);
        };
        if file.is_empty() {
            return Ok(Value::Null);
        }
        let commit = q(req, "commit");
        let all = q(req, "all") == "true";
        let d = if commit.is_empty() {
            self.get(
                "diff",
                &repo.id,
                &[],
                &[("file", file), ("context", if all { "all" } else { "3" })],
            )?
        } else {
            self.get(
                "commitDiff",
                &repo.id,
                &[("hash", commit)],
                &[("file", file), ("context", if all { "all" } else { "3" })],
            )?
        };
        let (rows, _) = diff_rows(d["patch"].as_str().unwrap_or(""));
        let working = commit.is_empty();
        Ok(json!({
            "file": file, "commit": commit, "working": working, "rows": rows, "empty": rows.is_empty(),
            "binary": d["binary"], "truncated": d["truncated"],
            "untracked": d["xy"] == "??", "blocks": working && d["blocks"] == true,
        }))
    }

    fn native_conflict(&self, req: &Request) -> Result<Value> {
        let (Some(repo), file) = (self.repo_of(q(req, "repo")), q(req, "file")) else {
            return Ok(Value::Null);
        };
        if file.is_empty() {
            return Ok(Value::Null);
        }
        let d = self.get("conflict", &repo.id, &[], &[("file", file)])?;
        let textual = d["binary"] != true && d["tooLarge"] != true;
        let parsed = d["working"]
            .as_str()
            .filter(|_| textual)
            .map(parse_conflicts);
        let key = (repo.id.clone(), file.to_string());
        let n = parsed.as_ref().map_or(0, |(p, _)| {
            p.iter().filter(|x| matches!(x, Part::Conflict(_))).count()
        });
        let choices = with_choices(|c| {
            let v = c.entry(key).or_default();
            v.resize(n, String::new());
            v.clone()
        });
        let join = |l: &[String]| l.join("\n");
        let conflicts: Vec<Value> = parsed
            .as_ref()
            .map(|(parts, _)| {
                parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Conflict(c) => Some(c),
                        Part::Common(_) => None,
                    })
                    .enumerate()
                    .map(|(i, c)| {
                        json!({ "i": i, "n": i + 1, "ours": join(&c.ours), "theirs": join(&c.theirs),
                            "base": c.base.as_deref().map(join), "choice": choices[i], "done": !choices[i].is_empty() })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let result = parsed
            .as_ref()
            .map(|(p, eol)| merge_result(p, eol, &choices))
            .unwrap_or_default();
        let done = choices.iter().filter(|c| !c.is_empty()).count();
        Ok(json!({
            "file": file, "ours": d["oursLabel"], "theirs": d["theirsLabel"],
            "conflicts": conflicts, "count": n, "done": done, "allDone": n > 0 && done == n,
            "whole": n == 0, "binary": d["binary"], "tooLarge": d["tooLarge"], "textual": textual,
            "oursText": d["ours"], "theirsText": d["theirs"],
            "oursMissing": d["ours"].is_null(), "theirsMissing": d["theirs"].is_null(),
            "canDelete": textual && (d["ours"].is_null() || d["theirs"].is_null()),
            "result": result,
        }))
    }

    fn native_merge_preview(&self, req: &Request) -> Result<Value> {
        let (Some(repo), branch) = (self.repo_of(q(req, "repo")), q(req, "branch")) else {
            return Ok(Value::Null);
        };
        if branch.is_empty() {
            return Ok(Value::Null);
        }
        let mut p = self.get("mergePreview", &repo.id, &[], &[("branch", branch)])?;
        p["count"] = json!(p["commits"].as_array().map_or(0, Vec::len));
        p["fileCount"] = json!(p["files"].as_array().map_or(0, Vec::len));
        Ok(p)
    }

    fn native_job(&self, req: &Request) -> Value {
        let repo = q(req, "repo");
        match with_jobs(|j| j.get(repo).cloned()) {
            Some(j) => {
                let ok = j.done && j.code == Some(0);
                let failed = j.done && !ok;
                json!({ "title": j.title, "text": j.text, "done": j.done, "running": !j.done,
                    "code": j.code.unwrap_or(-1), "ok": ok, "failed": failed,
                    "rejected": failed && j.action == "push" && (j.text.contains("[rejected]") || j.text.contains("non-fast-forward") || j.text.contains("fetch first")) })
            }
            None => json!({ "none": true }),
        }
    }

    fn native_widget(&self, req: &Request) -> Result<Value> {
        let project = q(req, "project");
        let Some(repo) = self.0.repos().into_iter().find(|r| r.id == project) else {
            return Ok(json!({ "none": true }));
        };
        let v = self.native_view(&request(&[], &[("repo", &repo.id)], Value::Null))?;
        let sum = self
            .get("summary", &repo.id, &[], &[])
            .unwrap_or(Value::Null);
        let files: Vec<Value> = v["files"].as_array().cloned().unwrap_or_default();
        let more = files.len().saturating_sub(5);
        Ok(
            json!({ "repo": repo.id, "branch": v["branch"], "ahead": v["ahead"], "behind": v["behind"],
            "aheadText": v["aheadText"], "behindText": v["behindText"], "merging": v["merging"],
            "files": files.into_iter().take(5).collect::<Vec<_>>(), "more": more, "hasMore": more > 0,
            "count": v["count"], "clean": v["count"] == 0,
            "recent": sum["recent"].as_array().map(|r| r.iter().take(3).cloned().collect::<Vec<_>>()).unwrap_or_default(),
            "running": v["running"] }),
        )
    }

    /// Un'azione git nel job del repository; gli errori dei controlli arrivano subito
    fn start(&self, repo: &Repo, title: &str, body: Value) -> Result<Value> {
        let action = js::string_or_empty(body.get("action"));
        if with_jobs(|j| j.get(&repo.id).is_some_and(|x| !x.done)) {
            return Err(Error::new(409, "busy", json!({})));
        }
        with_jobs(|j| {
            j.insert(
                repo.id.clone(),
                Job {
                    title: title.into(),
                    action: action.clone(),
                    ..Default::default()
                },
            )
        });
        let sse = Arc::new(JobSse {
            repo: repo.id.clone(),
            ctx: self.0.ctx.clone(),
        });
        let r = request(&[("id", &repo.id)], &[], body);
        if let Err(e) = self.0.action(&r, sse) {
            with_jobs(|j| j.remove(&repo.id));
            return Err(e);
        }
        if action == "commit" {
            with_picked(|p| p.remove(&repo.id));
        }
        Ok(json!({ "ok": true, "ui": { "open": "job", "set": { "jobRepo": repo.id } } }))
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let s = |k: &str| js::string_or_empty(b.get(k));
        let Some(repo) = self.repo_of(&s("repo")) else {
            return Err(Error::new(404, "repo_not_found", json!({})));
        };
        let reload = json!(["view", "branches", "log"]);
        match req.param("op") {
            "pick" => {
                let file = s("file");
                with_picked(|p| {
                    let set = p.entry(repo.id.clone()).or_default();
                    if !set.remove(&file) {
                        set.insert(file);
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "pickNone" => {
                with_picked(|p| p.remove(&repo.id));
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "commit" => {
                let message = s("message");
                if message.trim().is_empty() {
                    return Err(Error::new(400, "message_required", json!({})));
                }
                let files: Vec<String> =
                    with_picked(|p| p.get(&repo.id).cloned().unwrap_or_default())
                        .into_iter()
                        .collect();
                let title = if b["push"] == true {
                    "git commit + push"
                } else {
                    "git commit"
                };
                let r = self.start(
                    &repo,
                    title,
                    json!({ "action": "commit", "message": message, "files": files }),
                )?;
                if b["push"] == true {
                    // il push dopo il commit, quando il job è finito bene
                    let me = Git(self.0.clone());
                    let id = repo.id.clone();
                    std::thread::spawn(move || {
                        loop {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            let j = with_jobs(|j| j.get(&id).cloned());
                            match j {
                                Some(j) if j.done => {
                                    if j.code == Some(0)
                                        && let Some(repo) = me.repo_of(&id)
                                    {
                                        let text = j.text.clone();
                                        if me
                                            .start(
                                                &repo,
                                                "git commit + push",
                                                json!({ "action": "push" }),
                                            )
                                            .is_ok()
                                        {
                                            with_jobs(|jobs| {
                                                if let Some(x) = jobs.get_mut(&id) {
                                                    x.text = format!("{text}{}", x.text);
                                                }
                                            });
                                        }
                                    }
                                    break;
                                }
                                Some(_) => {}
                                None => break,
                            }
                        }
                    });
                }
                let mut r = r;
                r["ui"]["set"]["message"] = json!("");
                Ok(r)
            }
            "action" => {
                let action = s("action");
                let allowed = [
                    "fetch",
                    "pull",
                    "push",
                    "push_force",
                    "pull_push",
                    "merge",
                    "merge_abort",
                    "merge_continue",
                    "checkout",
                    "checkout_new",
                    "branch_delete",
                    "stash",
                    "stash_pop",
                ];
                if !allowed.contains(&action.as_str()) {
                    return Err(Error::new(
                        400,
                        "action_unsupported",
                        json!({ "action": action }),
                    ));
                }
                let mut body = json!({ "action": action });
                for k in ["branch", "startPoint", "mode", "preset", "remote"] {
                    if b.get(k).is_some_and(|v| js::truthy(Some(v))) {
                        body[k] = b[k].clone();
                    }
                }
                for k in ["stash", "force"] {
                    if b[k] == true {
                        body[k] = json!(true);
                    }
                }
                let title = match action.as_str() {
                    "checkout_new" => format!("git checkout -b {}", s("branch")),
                    "branch_delete" => format!("git branch -d {}", s("branch")),
                    "merge_continue" => "git commit (merge)".into(),
                    a => format!("git {}", a.replace('_', " ")),
                };
                match self.start(&repo, &title, body.clone()) {
                    Ok(mut r) => {
                        if action.starts_with("checkout") || action == "branch_delete" {
                            r["ui"]["close"] = json!(true);
                        }
                        Ok(r)
                    }
                    // modifiche non committate: la domanda, poi lo stesso con lo stash
                    Err(e)
                        if e.status == 409
                            && e.name == "dirty"
                            && (action == "checkout" || action == "checkout_new") =>
                    {
                        let mut again = b.clone();
                        again["stash"] = json!(true);
                        let files: Vec<String> = e
                            .extra
                            .get("files")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|f| f.as_str().map(String::from))
                            .collect();
                        Ok(json!({ "ok": false, "ui": {
                            "confirm": { "title": "dirty.title", "text": { "key": "dirty.text", "params": e.params.clone() },
                                "code": files.join("\n"), "ok": "dirty.stash" },
                            "then": { "method": "POST", "path": "/native/:op", "params": { "op": "action" }, "body": again } } }))
                    }
                    Err(e) if e.status == 409 && e.name == "unmerged" => {
                        let mut again = b.clone();
                        again["force"] = json!(true);
                        Ok(json!({ "ok": false, "ui": {
                            "confirm": { "title": "pop.delete", "text": { "key": "delete.forceConfirm", "params": e.params.clone() },
                                "ok": "pop.delete", "variant": "danger" },
                            "then": { "method": "POST", "path": "/native/:op", "params": { "op": "action" }, "body": again } } }))
                    }
                    Err(e) => Err(e),
                }
            }
            "revert" => {
                let r = request(&[("id", &repo.id)], &[], json!({ "file": s("file") }));
                self.route("revertFile", &r)?;
                Ok(json!({ "ok": true, "ui": { "close": true, "reload": reload,
                    "toast": { "text": { "key": if b["untracked"] == true { "diff.deleted" } else { "diff.reverted" }, "params": { "file": s("file") } }, "kind": "success" } } }))
            }
            "revertBlock" => {
                let file = s("file");
                let all = b["all"] == true;
                let ctx = if all { "all" } else { "3" };
                let d = self.get("diff", &repo.id, &[], &[("file", &file), ("context", ctx)])?;
                let (_, raws) = diff_rows(d["patch"].as_str().unwrap_or(""));
                let hunk = b["h"].as_u64().unwrap_or(u64::MAX) as usize;
                let Some(expect) = raws.get(hunk) else {
                    return Err(Error::new(400, "block_invalid", json!({})));
                };
                let r = request(
                    &[("id", &repo.id)],
                    &[],
                    json!({ "file": file, "context": ctx, "hunk": hunk, "block": b["b"], "expect": expect }),
                );
                self.route("revertBlock", &r)?;
                Ok(json!({ "ok": true, "ui": { "reload": ["diff", "view"] } }))
            }
            "choose" => {
                let (file, i, choice) = (
                    s("file"),
                    b["i"].as_u64().unwrap_or(u64::MAX) as usize,
                    s("choice"),
                );
                if !CHOICE_KINDS.contains(&choice.as_str()) {
                    return Err(Error::new(400, "block_invalid", json!({})));
                }
                with_choices(|c| {
                    let v = c.entry((repo.id.clone(), file)).or_default();
                    if let Some(x) = v.get_mut(i) {
                        *x = if *x == choice { String::new() } else { choice };
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["conflict"] } }))
            }
            "chooseAll" => {
                let choice = s("choice");
                if !CHOICE_KINDS.contains(&choice.as_str()) {
                    return Err(Error::new(400, "block_invalid", json!({})));
                }
                with_choices(|c| {
                    if let Some(v) = c.get_mut(&(repo.id.clone(), s("file"))) {
                        v.iter_mut().for_each(|x| *x = choice.clone());
                    }
                });
                Ok(json!({ "ok": true, "ui": { "reload": ["conflict"] } }))
            }
            "resolve" => {
                let file = s("file");
                let body = match s("take").as_str() {
                    "delete" => json!({ "file": file, "delete": true }),
                    "ours" | "theirs" => {
                        let d = self.get("conflict", &repo.id, &[], &[("file", &file)])?;
                        json!({ "file": file, "content": d[if s("take") == "ours" { "ours" } else { "theirs" }] })
                    }
                    _ => {
                        let v = self.native_conflict(&request(
                            &[],
                            &[("repo", &repo.id), ("file", &file)],
                            Value::Null,
                        ))?;
                        json!({ "file": file, "content": v["result"] })
                    }
                };
                self.route("resolve", &request(&[("id", &repo.id)], &[], body))?;
                with_choices(|c| c.remove(&(repo.id.clone(), file.clone())));
                Ok(
                    json!({ "ok": true, "ui": { "close": true, "reload": ["view"],
                    "toast": { "text": { "key": "mergeEditor.saved", "params": { "file": file } }, "kind": "success" } } }),
                )
            }
            "savePresets" => {
                let r = request(&[("id", &repo.id)], &[], json!({ "presets": b["presets"] }));
                self.route("savePushPresets", &r)?;
                Ok(json!({ "ok": true, "ui": { "reload": ["view"] } }))
            }
            "addPreset" | "removePreset" => {
                let mut list = self.get("pushPresets", &repo.id, &[], &[])?["presets"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if req.param("op") == "removePreset" {
                    list.retain(|p| p["id"] != b["id"]);
                } else {
                    let args: Vec<Value> = s("args").split_whitespace().map(|a| json!(a)).collect();
                    list.push(json!({ "label": s("label"), "args": args }));
                }
                let r = request(&[("id", &repo.id)], &[], json!({ "presets": list }));
                self.route("savePushPresets", &r)?;
                Ok(
                    json!({ "ok": true, "ui": { "reload": ["view"], "set": { "presetLabel": "", "presetArgs": "" } } }),
                )
            }
            _ => Err(Error::new(
                404,
                "action_unsupported",
                json!({ "action": req.param("op") }),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn righe_del_diff_e_blocchi() {
        let patch = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,4 +1,5 @@ intro\n uno\n-due\n+DUE\n tre\n+x\n+y\n quattro\n";
        let (rows, raws) = diff_rows(patch);
        assert_eq!(raws.len(), 1);
        let s: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "{}|{}|{}|{}|{}",
                    r["ln"].as_str().unwrap(),
                    r["rn"].as_str().unwrap(),
                    r["sign"].as_str().unwrap(),
                    r["text"].as_str().unwrap(),
                    r["revert"]
                )
            })
            .collect();
        assert_eq!(
            s,
            [
                "|||@@ -1,4 +1,5 @@ intro|false",
                "1|1| |uno|false",
                "2||−|due|true",
                "|2|+|DUE|false",
                "3|3| |tre|false",
                "|4|+|x|true",
                "|5|+|y|false",
                "4|6| |quattro|false"
            ]
        );
        assert_eq!(rows[5]["b"], 1);
    }

    #[test]
    fn conflitti_e_scelte() {
        let text = "a\n<<<<<<< HEAD\nnostra\n=======\nloro\n>>>>>>> feature\nb\n<<<<<<< HEAD\nx\n||||||| base\nbase\n=======\ny\n>>>>>>> feature";
        let (parts, eol) = parse_conflicts(text);
        assert_eq!(
            parts
                .iter()
                .filter(|p| matches!(p, Part::Conflict(_)))
                .count(),
            2
        );
        assert_eq!(
            merge_result(&parts, eol, &["ours".into(), "theirs-ours".into()]),
            "a\nnostra\nb\ny\nx"
        );
        assert_eq!(
            merge_result(&parts, eol, &["".into(), "none".into()]),
            "a\n<<<<<<< HEAD\nnostra\n=======\nloro\n>>>>>>> feature\nb"
        );
        assert_eq!(xy("??"), ("U".into(), "accent"));
        assert_eq!(xy("UU").1, "danger");
        assert_eq!(xy(" M"), ("M".into(), "warning"));
    }
}
