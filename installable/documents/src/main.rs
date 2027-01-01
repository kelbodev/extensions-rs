//! Documenti: per ogni progetto (più lo spazio "Generale") cartelle virtuali di collegamenti a
//! file del disco (mai copiati), con anteprima, modifica di Markdown e testo e ricerca full-text
//! sul testo estratto. Tutto in un database SQLite nella cartella dati dell'estensione: niente in
//! config.json, quindi niente nell'esportazione. Il testo si estrae in background; un file
//! cambiato si vede quando si apre e con un controllo periodico dei soli file collegati.
#![allow(clippy::result_large_err)]
mod db;
mod extract;
mod fsys;

use extract::{MAX_EDIT, MAX_FILE, kind_of, mime_of};
use fsys::err;
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Body, Ctx, Error, Extension, Request, Result, Value, json};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const GENERAL: &str = "@general";
const MAX_FOLDER_NAME: usize = 120;
const MAX_DESCRIPTION: usize = 4000;
const MAX_ADD: usize = 1000;
const SCAN_EVERY: Duration = Duration::from_secs(30 * 60);

/// File di vendor/ serviti alla pagina (anteprime di PDF e docx)
const VENDOR: [(&str, &str); 5] = [
    ("marked.esm.js", "text/javascript; charset=utf-8"),
    ("pdf.min.mjs", "text/javascript; charset=utf-8"),
    ("pdf.worker.min.mjs", "text/javascript; charset=utf-8"),
    ("docx-preview.min.js", "text/javascript; charset=utf-8"),
    ("jszip.min.js", "text/javascript; charset=utf-8"),
];

struct Shared {
    ctx: Arc<dyn Ctx>,
    db: Mutex<Option<Connection>>,
    queue: Mutex<VecDeque<i64>>,
    /// in coda o in lavorazione: per l'interfaccia sono "pending" finché non hanno finito
    busy: Mutex<std::collections::HashSet<i64>>,
    wake: Condvar,
    tmp: PathBuf,
}

fn db_err(e: rusqlite::Error) -> Error {
    Error::internal(format!("database: {e}"))
}

fn hash_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn stat(p: &Path) -> Option<(i64, i64)> {
    let m = std::fs::metadata(p).ok().filter(|m| m.is_file())?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some((m.len() as i64, mtime))
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Shared {
    fn with_db<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T> {
        let mut g = self.db.lock().expect("db");
        let c = g
            .as_mut()
            .ok_or_else(|| err(500, "db_unavailable", json!({})))?;
        f(c).map_err(db_err)
    }

    fn enqueue(&self, id: i64) {
        // prima la coda, poi busy (anche nel worker): le due cose cambiano insieme
        let mut q = self.queue.lock().expect("queue");
        self.busy.lock().expect("busy").insert(id);
        if !q.contains(&id) {
            q.push_back(id);
        }
        self.wake.notify_one();
    }

    /// Dove sta il file adesso: per i collegamenti di progetto sotto la cartella attuale del progetto
    fn resolve(&self, d: &db::Doc) -> std::result::Result<PathBuf, &'static str> {
        if d.base == "abs" {
            return Ok(PathBuf::from(&d.path));
        }
        let p = self.ctx.project(&d.space).ok_or("project_missing")?;
        let root = fsys::canon(&p.path).map_err(|_| "project_missing")?;
        fsys::under(&root, &d.path).ok_or("path_invalid")
    }

    fn set_status(&self, id: i64, status: &str, error: Option<&str>) -> Result<()> {
        self.with_db(|c| {
            c.execute(
                "UPDATE docs SET status = ?2, error = ?3 WHERE id = ?1",
                params![id, status, error],
            )
            .map(|_| ())
        })
    }

    /// Indicizza un collegamento: stato, dimensione, data, hash e testo (se il contenuto è nuovo)
    fn index(&self, id: i64) -> Result<()> {
        let Some(d) = self.with_db(|c| db::doc(c, id))? else {
            return Ok(());
        };
        let path = match self.resolve(&d) {
            Ok(p) => p,
            Err(e) => return self.set_status(id, "missing", Some(e)),
        };
        let Some((size, mtime)) = stat(&path) else {
            return self.set_status(id, "missing", None);
        };
        if size as u64 > MAX_FILE {
            self.with_db(|c| {
                c.execute(
                    "UPDATE docs SET status='error', error='too_large', size=?2, mtime=?3, hash=NULL WHERE id=?1",
                    params![id, size, mtime],
                )
            })?;
            return Ok(());
        }
        let unchanged = d.status == "ok" && d.size == Some(size) && d.mtime == Some(mtime);
        if unchanged
            && let Some(h) = &d.hash
            && self.with_db(|c| db::has_content(c, h))?
        {
            return Ok(());
        }
        let Ok(hash) = hash_file(&path) else {
            return self.set_status(id, "error", Some("unreadable"));
        };
        let mut error: Option<String> = None;
        if !self.with_db(|c| db::has_content(c, &hash))? {
            // estrazione senza tenere il database
            match extract::extract(&d.kind, &path, &self.tmp) {
                Ok(parts) => self.with_db(|c| db::store_content(c, &hash, &parts))?,
                Err(e) => error = Some(e),
            }
        }
        let now = kelbo_ext::iso_now();
        self.with_db(|c| {
            match &error {
                Some(e) => c.execute(
                    "UPDATE docs SET status='error', error=?2, size=?3, mtime=?4, hash=NULL, indexed=?5 WHERE id=?1",
                    params![id, e, size, mtime, now],
                )?,
                None => c.execute(
                    "UPDATE docs SET status='ok', error=NULL, size=?2, mtime=?3, hash=?4, indexed=?5 WHERE id=?1",
                    params![id, size, mtime, hash, now],
                )?,
            };
            db::gc(c)
        })
    }

    fn worker(self: Arc<Self>) {
        loop {
            let id = {
                let mut q = self.queue.lock().expect("queue");
                loop {
                    if let Some(id) = q.pop_front() {
                        break id;
                    }
                    q = self.wake.wait(q).expect("queue");
                }
            };
            let space = self
                .with_db(|c| {
                    c.query_row("SELECT space FROM docs WHERE id = ?1", [id], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()
                })
                .ok()
                .flatten();
            let _ = self.index(id);
            // di nuovo in coda nel frattempo: resta in lavorazione
            {
                let q = self.queue.lock().expect("queue");
                if !q.contains(&id) {
                    self.busy.lock().expect("busy").remove(&id);
                }
            }
            if let Some(space) = space {
                self.ctx
                    .emit("changed", json!({ "space": space, "doc": id }));
            }
        }
    }

    /// Controllo dei file collegati (solo la data e la dimensione): i cambiati si reindicizzano
    fn scan(&self) {
        let Ok(docs) = self.with_db(|c| db::docs_where(c, "1", &[])) else {
            return;
        };
        for d in docs {
            let now = self.resolve(&d).ok().and_then(|p| stat(&p));
            let changed = match now {
                None => d.status != "missing",
                Some((size, mtime)) => {
                    d.status == "missing"
                        || d.status == "pending"
                        || d.size != Some(size)
                        || d.mtime != Some(mtime)
                }
            };
            if changed {
                self.enqueue(d.id);
            }
        }
    }
}

struct Documents {
    s: Arc<Shared>,
}

fn param<'a>(req: &'a Request, k: &str) -> &'a str {
    req.params.get(k).map(String::as_str).unwrap_or("")
}

fn id_param(req: &Request, k: &str, missing: &str) -> Result<i64> {
    param(req, k)
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| err(404, missing, json!({})))
}

/// `folder` del corpo: null/assente = radice, altrimenti l'id di una cartella dello spazio
fn folder_of(
    c: &Connection,
    space: &str,
    v: Option<&Value>,
) -> rusqlite::Result<std::result::Result<Option<i64>, ()>> {
    match v {
        None | Some(Value::Null) => Ok(Ok(None)),
        Some(v) => {
            let Some(id) = v.as_i64() else {
                return Ok(Err(()));
            };
            let found = c
                .query_row(
                    "SELECT 1 FROM folders WHERE id = ?1 AND space = ?2",
                    params![id, space],
                    |_| Ok(()),
                )
                .optional()?;
            Ok(if found.is_some() {
                Ok(Some(id))
            } else {
                Err(())
            })
        }
    }
}

fn folder_name(v: Option<&Value>) -> Result<String> {
    let s = v.and_then(Value::as_str).map(str::trim).unwrap_or("");
    if s.is_empty() {
        return Err(err(400, "folder_name_required", json!({})));
    }
    if s.chars().count() > MAX_FOLDER_NAME || s.chars().any(char::is_control) {
        return Err(err(
            400,
            "folder_name_invalid",
            json!({ "max": MAX_FOLDER_NAME }),
        ));
    }
    Ok(s.to_string())
}

fn doc_json(c: &Connection, d: &db::Doc) -> rusqlite::Result<Value> {
    let info = match &d.hash {
        Some(h) => db::content_info(c, h)?,
        None => None,
    };
    Ok(json!({
        "id": d.id, "folder": d.folder, "name": d.name, "description": d.description, "path": d.path, "base": d.base,
        "kind": d.kind, "size": d.size, "mtime": d.mtime, "status": d.status, "error": d.error,
        "added": d.added, "indexed": d.indexed,
        "chars": info.as_ref().map(|i| i.0),
        "parts": info.as_ref().map(|i| i.1.len()),
    }))
}

impl Documents {
    fn space(&self, req: &Request) -> Result<String> {
        let id = param(req, "space").to_string();
        if id != GENERAL && !KEY_RE.is_match(&id) {
            return Err(err(400, "space_invalid", json!({ "id": id })));
        }
        if id != GENERAL && self.s.ctx.project(&id).is_none() {
            // progetto tolto da Kelbo: lo spazio resta leggibile finché ha qualcosa
            let used = self.s.with_db(|c| {
                c.query_row(
                    "SELECT 1 FROM docs WHERE space=?1 UNION SELECT 1 FROM folders WHERE space=?1 LIMIT 1",
                    [&id],
                    |_| Ok(()),
                )
                .optional()
            })?;
            if used.is_none() {
                return Err(err(404, "project_not_found", json!({ "id": id })));
            }
        }
        Ok(id)
    }

    fn space_json(&self, space: &str) -> Result<Value> {
        let busy = self.s.busy.lock().expect("busy").clone();
        self.s.with_db(|c| {
            let mut st = c.prepare("SELECT id, parent, name FROM folders WHERE space = ?1 ORDER BY name COLLATE NOCASE, id")?;
            let folders = st
                .query_map([space], |r| {
                    Ok(json!({ "id": r.get::<_, i64>(0)?, "parent": r.get::<_, Option<i64>>(1)?, "name": r.get::<_, String>(2)? }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let docs = db::docs_where(c, "space = ?1", &[&space])?
                .iter()
                .map(|d| {
                    let mut j = doc_json(c, d)?;
                    if busy.contains(&d.id) {
                        j["status"] = json!("pending");
                    }
                    Ok(j)
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({ "space": space, "folders": folders, "docs": docs }))
        })
    }

    fn doc_in(&self, req: &Request, space: &str) -> Result<db::Doc> {
        let id = id_param(req, "doc", "doc_not_found")?;
        self.s
            .with_db(|c| db::doc(c, id))?
            .filter(|d| d.space == space)
            .ok_or_else(|| err(404, "doc_not_found", json!({})))
    }

    /// Percorso esistente del documento, o 404 (non trovato)
    fn doc_path(&self, d: &db::Doc) -> Result<PathBuf> {
        let p = self
            .s
            .resolve(d)
            .map_err(|e| err(404, e, json!({ "path": d.path })))?;
        if stat(&p).is_none() {
            return Err(err(404, "file_missing", json!({ "path": d.path })));
        }
        Ok(p)
    }

    /// Collegamento nuovo (o già presente nella stessa cartella: nessuno)
    fn link(&self, space: &str, folder: Option<i64>, p: &Path) -> Result<Option<i64>> {
        let name = file_name(p);
        let Some(kind) = kind_of(&name) else {
            return Err(err(400, "type_unsupported", json!({ "name": name })));
        };
        let (base, path) = match self
            .s
            .ctx
            .project(space)
            .and_then(|pr| fsys::relative(&pr.path, p))
        {
            Some(rel) => ("project", rel),
            None => ("abs", p.to_string_lossy().into_owned()),
        };
        let now = kelbo_ext::iso_now();
        let id = self.s.with_db(|c| {
            let dup = c
                .query_row(
                    "SELECT id FROM docs WHERE space=?1 AND folder IS ?2 AND base=?3 AND path=?4",
                    params![space, folder, base, path],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            if dup.is_some() {
                return Ok(None);
            }
            c.execute(
                "INSERT INTO docs(space, folder, base, path, name, kind, status, added) VALUES (?1,?2,?3,?4,?5,?6,'pending',?7)",
                params![space, folder, base, path, name, kind, now],
            )?;
            Ok(Some(c.last_insert_rowid()))
        })?;
        if let Some(id) = id {
            self.s.enqueue(id);
        }
        Ok(id)
    }

    /// Cartella figlia con quel nome (creata se manca)
    fn child_folder(&self, space: &str, parent: Option<i64>, name: &str) -> Result<i64> {
        self.s.with_db(|c| {
            if let Some(id) = c
                .query_row(
                    "SELECT id FROM folders WHERE space=?1 AND parent IS ?2 AND name=?3",
                    params![space, parent, name],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                return Ok(id);
            }
            c.execute(
                "INSERT INTO folders(space, parent, name, created) VALUES (?1,?2,?3,?4)",
                params![space, parent, name, kelbo_ext::iso_now()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    fn add_docs(&self, space: &str, body: &Value) -> Result<Value> {
        let folder = self
            .s
            .with_db(|c| folder_of(c, space, body.get("folder")))?
            .map_err(|_| err(404, "folder_not_found", json!({})))?;
        let (mut added, mut skipped) = (0, 0);
        if let Some(dir) = body.get("dir").and_then(Value::as_str) {
            let dir = fsys::absolute(dir)?;
            if !dir.is_dir() {
                return Err(err(
                    400,
                    "not_a_dir",
                    json!({ "path": dir.to_string_lossy() }),
                ));
            }
            let (files, over) = fsys::walk(&dir, body["hidden"] == true, MAX_ADD);
            if over {
                return Err(err(400, "too_many_files", json!({ "max": MAX_ADD })));
            }
            // le sottocartelle del disco diventano cartelle virtuali, sotto una col nome della cartella
            let top = self.child_folder(
                space,
                folder,
                &file_name(&dir)
                    .chars()
                    .take(MAX_FOLDER_NAME)
                    .collect::<String>(),
            )?;
            let mut made: HashMap<Vec<String>, i64> = HashMap::new();
            for (rel, p) in files {
                let mut f = top;
                for i in 0..rel.len() {
                    let key = rel[..=i].to_vec();
                    f = match made.get(&key) {
                        Some(id) => *id,
                        None => {
                            let name: String = rel[i].chars().take(MAX_FOLDER_NAME).collect();
                            let id = self.child_folder(space, Some(f), &name)?;
                            made.insert(key, id);
                            id
                        }
                    };
                }
                match self.link(space, Some(f), &p)? {
                    Some(_) => added += 1,
                    None => skipped += 1,
                }
            }
        } else {
            let Some(paths) = body.get("paths").and_then(Value::as_array) else {
                return Err(err(400, "paths_required", json!({})));
            };
            if paths.len() > MAX_ADD {
                return Err(err(400, "too_many_files", json!({ "max": MAX_ADD })));
            }
            // tutti validati prima di aggiungerne uno
            let mut ok = vec![];
            for v in paths {
                let p = fsys::absolute(v.as_str().unwrap_or(""))?;
                let Some((size, _)) = stat(&p) else {
                    return Err(err(
                        400,
                        "not_a_file",
                        json!({ "path": p.to_string_lossy() }),
                    ));
                };
                if kind_of(&file_name(&p)).is_none() {
                    return Err(err(
                        400,
                        "type_unsupported",
                        json!({ "name": file_name(&p) }),
                    ));
                }
                if size as u64 > MAX_FILE {
                    return Err(err(
                        413,
                        "file_too_large",
                        json!({ "name": file_name(&p), "max": MAX_FILE / 1024 / 1024 }),
                    ));
                }
                ok.push(p);
            }
            for p in ok {
                match self.link(space, folder, &p)? {
                    Some(_) => added += 1,
                    None => skipped += 1,
                }
            }
        }
        let mut out = self.space_json(space)?;
        out["added"] = json!(added);
        out["skipped"] = json!(skipped);
        Ok(out)
    }

    fn descendants(c: &Connection, space: &str, root: i64) -> rusqlite::Result<HashSet<i64>> {
        let mut st = c.prepare("SELECT id, parent FROM folders WHERE space = ?1")?;
        let all: Vec<(i64, Option<i64>)> = st
            .query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = HashSet::from([root]);
        loop {
            let before = out.len();
            for (id, parent) in &all {
                if parent.is_some_and(|p| out.contains(&p)) {
                    out.insert(*id);
                }
            }
            if out.len() == before {
                return Ok(out);
            }
        }
    }

    fn search(&self, req: &Request) -> Result<Value> {
        let q = req.query("q").unwrap_or("");
        let words = db::fts_words(q);
        let Some(fts) = db::fts_any(&words) else {
            return Ok(json!({ "results": [] }));
        };
        let space = req
            .query("space")
            .filter(|s| !s.is_empty())
            .map(String::from);
        let kind = req
            .query("kind")
            .filter(|s| !s.is_empty())
            .map(String::from);
        let folder = req.query("folder").and_then(|f| f.parse::<i64>().ok());
        self.s.with_db(|c| {
            let allowed = match (&space, folder) {
                (Some(s), Some(f)) => Some(Self::descendants(c, s, f)?),
                _ => None,
            };
            // per ogni parola: i contenuti e i documenti (nome, percorso, descrizione) che la hanno;
            // un documento deve averle tutte, in una parte qualunque o nel nome
            let mut per_word: Vec<(HashSet<String>, HashSet<i64>)> = vec![];
            for w in &words {
                let mut st = c.prepare_cached(
                    "SELECT DISTINCT p.hash FROM parts_fts JOIN parts p ON p.id = parts_fts.rowid WHERE parts_fts MATCH ?1",
                )?;
                let hashes = st.query_map([w], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
                let mut st = c.prepare_cached("SELECT rowid FROM docs_fts WHERE docs_fts MATCH ?1")?;
                let ids = st.query_map([w], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<_>>()?;
                per_word.push((hashes, ids));
            }
            // parti che contengono le parole: per contenuto, le tre migliori
            let mut st = c.prepare(
                "SELECT p.hash, p.label, snippet(parts_fts, 0, char(1), char(2), '…', 16), bm25(parts_fts)
                 FROM parts_fts JOIN parts p ON p.id = parts_fts.rowid
                 WHERE parts_fts MATCH ?1 ORDER BY bm25(parts_fts) LIMIT 3000",
            )?;
            let mut by_hash: HashMap<String, (f64, Vec<Value>)> = HashMap::new();
            for row in st.query_map([&fts], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?))
            })? {
                let (h, label, snip, rank) = row?;
                let e = by_hash.entry(h).or_insert((rank, vec![]));
                e.0 = e.0.min(rank);
                if e.1.len() < 3 {
                    e.1.push(json!({ "label": label, "snippet": snip }));
                }
            }
            // nome, percorso e descrizione; della descrizione l'estratto, se è lì che si trova
            let mut st = c.prepare(
                "SELECT rowid, snippet(docs_fts, 2, char(1), char(2), '…', 16) FROM docs_fts WHERE docs_fts MATCH ?1 LIMIT 1000",
            )?;
            let by_name: HashMap<i64, String> = st
                .query_map([&fts], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut out: Vec<(i32, f64, Value)> = vec![];
            for d in db::docs_where(c, "1", &[])? {
                if space.as_ref().is_some_and(|s| *s != d.space)
                    || kind.as_ref().is_some_and(|k| *k != d.kind)
                    || allowed.as_ref().is_some_and(|a| !d.folder.is_some_and(|f| a.contains(&f)))
                {
                    continue;
                }
                if !per_word.iter().all(|(hs, ids)| {
                    ids.contains(&d.id) || d.hash.as_ref().is_some_and(|h| hs.contains(h))
                }) {
                    continue;
                }
                let content = d.hash.as_ref().and_then(|h| by_hash.get(h));
                let named = by_name.get(&d.id);
                // nel nome: tutte le parole lì, non una sola
                let all_named = per_word.iter().all(|(_, ids)| ids.contains(&d.id));
                let mut v = doc_json(c, &d)?;
                v["space"] = json!(d.space);
                v["nameMatch"] = json!(all_named);
                let mut hits = vec![];
                if let Some(snip) = named.filter(|s| s.contains('\u{1}')) {
                    hits.push(json!({ "label": "description", "snippet": snip }));
                }
                hits.extend(content.map(|x| x.1.clone()).unwrap_or_default());
                v["hits"] = json!(hits);
                let named = all_named;
                out.push((if named { 0 } else { 1 }, content.map(|x| x.0).unwrap_or(0.0), v));
            }
            out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
            let total = out.len();
            let results: Vec<Value> = out.into_iter().take(200).map(|x| x.2).collect();
            Ok(json!({ "results": results, "total": total }))
        })
    }

    /// File con lo stesso nome (e lo stesso contenuto, se si sa) dentro il progetto: dove può
    /// essere finito un documento spostato
    fn candidates(&self, d: &db::Doc) -> Result<Value> {
        let Some(project) = self.s.ctx.project(&d.space) else {
            return Ok(json!({ "candidates": [] }));
        };
        let Ok(root) = fsys::canon(&project.path) else {
            return Ok(json!({ "candidates": [] }));
        };
        let (files, _) = fsys::walk(&root, false, 20_000);
        let mut out = vec![];
        for (_, p) in files {
            if file_name(&p) != d.name && stat(&p).map(|s| s.0) != d.size {
                continue;
            }
            let same =
                d.hash.is_some() && stat(&p).map(|s| s.0) == d.size && hash_file(&p).ok() == d.hash;
            if file_name(&p) == d.name || same {
                out.push((same, p));
            }
            if out.len() >= 20 {
                break;
            }
        }
        out.sort_by_key(|x| std::cmp::Reverse(x.0));
        Ok(json!({ "candidates": out.iter().map(|(same, p)| json!({
            "path": p.to_string_lossy(), "sameContent": same,
            "rel": fsys::relative(&root, p),
        })).collect::<Vec<_>>() }))
    }

    /// md e txt: testo (con `\n`), codifica, fine riga e versione (dimensione-data) da rimandare al salvataggio
    fn text_of(&self, p: &Path) -> Result<Value> {
        let (size, mtime) = stat(p).ok_or_else(|| err(404, "file_missing", json!({})))?;
        if size as u64 > MAX_EDIT {
            return Ok(
                json!({ "editable": false, "reason": "too_large", "max": MAX_EDIT / 1024 / 1024 }),
            );
        }
        let bytes = std::fs::read(p)?;
        let (text, encoding) = extract::decode(&bytes);
        let eol = extract::line_ending(&text);
        Ok(json!({
            "editable": true, "text": text.replace("\r\n", "\n"), "encoding": encoding, "eol": eol,
            "version": format!("{size}-{mtime}"),
        }))
    }

    fn save_text(&self, d: &db::Doc, body: &Value) -> Result<Value> {
        if d.kind != "md" && d.kind != "txt" {
            return Err(err(400, "not_editable", json!({})));
        }
        let p = self.doc_path(d)?;
        let Some(text) = body.get("text").and_then(Value::as_str) else {
            return Err(err(400, "text_required", json!({})));
        };
        if text.len() as u64 > MAX_EDIT {
            return Err(err(
                413,
                "text_too_large",
                json!({ "max": MAX_EDIT / 1024 / 1024 }),
            ));
        }
        let cur = self.text_of(&p)?;
        if cur["editable"] != true {
            return Err(err(400, "not_editable", json!({})));
        }
        // cambiato sul disco da quando la pagina l'ha letto: non si sovrascrive
        if body.get("version") != cur.get("version") {
            return Err(err(409, "file_changed", json!({})));
        }
        let encoding = cur["encoding"].as_str().unwrap_or("utf-8");
        let text = text.replace("\r\n", "\n");
        let text = if cur["eol"] == "crlf" {
            text.replace('\n', "\r\n")
        } else {
            text
        };
        let bytes = extract::encode(&text, encoding)
            .ok_or_else(|| err(400, "encoding_lost", json!({ "encoding": encoding })))?;
        // file temporaneo accanto e rinomina: niente file a metà se qualcosa va storto
        let dir = p
            .parent()
            .ok_or_else(|| err(500, "save_failed", json!({})))?;
        let tmp = dir.join(format!(".{}.kelbo-{}", file_name(&p), std::process::id()));
        let perms = std::fs::metadata(&p).map(|m| m.permissions()).ok();
        std::fs::write(&tmp, &bytes)
            .map_err(|_| err(403, "save_failed", json!({ "path": p.to_string_lossy() })))?;
        if let Some(perms) = perms {
            let _ = std::fs::set_permissions(&tmp, perms);
        }
        if std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(err(
                403,
                "save_failed",
                json!({ "path": p.to_string_lossy() }),
            ));
        }
        self.s.index(d.id)?;
        let mut out = self.text_of(&p)?;
        out["doc"] = self
            .s
            .with_db(|c| doc_json(c, &db::doc(c, d.id)?.expect("doc")))?;
        Ok(out)
    }
}

impl Extension for Documents {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listSpaces",
            "getSpace",
            "addFolder",
            "updateFolder",
            "deleteFolder",
            "addDocs",
            "getDoc",
            "updateDoc",
            "deleteDoc",
            "reindexDoc",
            "relinkDoc",
            "candidates",
            "saveText",
            "openDoc",
            "browse",
            "countDir",
            "search",
            "raw",
            "vendor",
            "vendorFont",
            "asset",
        ]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        let s = &self.s;
        match handler {
            "listSpaces" => s.with_db(|c| {
                let mut st = c.prepare("SELECT space, count(*) FROM docs GROUP BY space")?;
                let rows = st
                    .query_map([], |r| {
                        Ok(json!({ "space": r.get::<_, String>(0)?, "docs": r.get::<_, i64>(1)? }))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(json!({ "spaces": rows }))
            }),
            "getSpace" => {
                let space = self.space(req)?;
                self.space_json(&space)
            }
            "addFolder" => {
                let space = self.space(req)?;
                let name = folder_name(req.body.get("name"))?;
                s.with_db(|c| {
                    let Ok(parent) = folder_of(c, &space, req.body.get("parent"))? else {
                        return Ok(Err(err(404, "folder_not_found", json!({}))));
                    };
                    if c.query_row(
                        "SELECT 1 FROM folders WHERE space=?1 AND parent IS ?2 AND name=?3",
                        params![space, parent, name],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some()
                    {
                        return Ok(Err(err(409, "folder_exists", json!({ "name": name }))));
                    }
                    c.execute(
                        "INSERT INTO folders(space, parent, name, created) VALUES (?1,?2,?3,?4)",
                        params![space, parent, name, kelbo_ext::iso_now()],
                    )?;
                    Ok(Ok(c.last_insert_rowid()))
                })??;
                self.space_json(&space)
            }
            "updateFolder" => {
                let space = self.space(req)?;
                let id = id_param(req, "folder", "folder_not_found")?;
                let name = match req.body.get("name") {
                    Some(v) => Some(folder_name(Some(v))?),
                    None => None,
                };
                s.with_db(|c| {
                    let cur = c
                        .query_row(
                            "SELECT parent, name FROM folders WHERE id=?1 AND space=?2",
                            params![id, space],
                            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?;
                    let Some((parent, old)) = cur else {
                        return Ok(Err(err(404, "folder_not_found", json!({}))));
                    };
                    let parent = if req.body.get("parent").is_some() {
                        match folder_of(c, &space, req.body.get("parent"))? {
                            Ok(p) => p,
                            Err(()) => return Ok(Err(err(404, "folder_not_found", json!({})))),
                        }
                    } else {
                        parent
                    };
                    // dentro sé stessa o una sua sottocartella: no
                    if let Some(p) = parent
                        && Self::descendants(c, &space, id)?.contains(&p)
                    {
                        return Ok(Err(err(400, "folder_cycle", json!({}))));
                    }
                    let name = name.clone().unwrap_or(old);
                    if c.query_row(
                        "SELECT 1 FROM folders WHERE space=?1 AND parent IS ?2 AND name=?3 AND id<>?4",
                        params![space, parent, name, id],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some()
                    {
                        return Ok(Err(err(409, "folder_exists", json!({ "name": name }))));
                    }
                    c.execute(
                        "UPDATE folders SET parent=?2, name=?3 WHERE id=?1",
                        params![id, parent, name],
                    )?;
                    Ok(Ok(()))
                })??;
                self.space_json(&space)
            }
            // con le sottocartelle e i collegamenti; i file restano dove sono
            "deleteFolder" => {
                let space = self.space(req)?;
                let id = id_param(req, "folder", "folder_not_found")?;
                let n = s.with_db(|c| {
                    let n = c.execute(
                        "DELETE FROM folders WHERE id=?1 AND space=?2",
                        params![id, space],
                    )?;
                    db::gc(c)?;
                    Ok(n)
                })?;
                if n == 0 {
                    return Err(err(404, "folder_not_found", json!({})));
                }
                self.space_json(&space)
            }
            "addDocs" => {
                let space = self.space(req)?;
                self.add_docs(&space, &req.body)
            }
            // dettagli; md e txt con il testo da modificare, fogli e slide con il testo estratto
            "getDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                // cambiato o sparito da quando si è indicizzato: di nuovo in coda
                let now = s.resolve(&d).ok().and_then(|p| stat(&p));
                let changed = match now {
                    None => d.status != "missing",
                    Some((size, mtime)) => {
                        d.status == "missing" || d.size != Some(size) || d.mtime != Some(mtime)
                    }
                };
                if changed {
                    s.enqueue(d.id);
                }
                let mut out = s.with_db(|c| doc_json(c, &d))?;
                if let Ok(p) = s.resolve(&d) {
                    out["fullPath"] = json!(p.to_string_lossy());
                    if now.is_some() && (d.kind == "md" || d.kind == "txt") {
                        out["content"] = self.text_of(&p)?;
                    }
                }
                if (d.kind == "sheet" || d.kind == "slides")
                    && let Some(h) = &d.hash
                {
                    out["extracted"] = json!(s.with_db(|c| db::parts(c, h))?);
                }
                if changed || s.busy.lock().expect("busy").contains(&d.id) {
                    out["status"] = json!("pending");
                }
                Ok(out)
            }
            // { description } scritta a mano e/o { folder } (spostato in un'altra cartella)
            "updateDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                if let Some(v) = req.body.get("description") {
                    let Some(text) = v.as_str() else {
                        return Err(err(
                            400,
                            "description_invalid",
                            json!({ "max": MAX_DESCRIPTION }),
                        ));
                    };
                    let text = text.trim();
                    if text.chars().count() > MAX_DESCRIPTION {
                        return Err(err(
                            400,
                            "description_invalid",
                            json!({ "max": MAX_DESCRIPTION }),
                        ));
                    }
                    s.with_db(|c| {
                        c.execute(
                            "UPDATE docs SET description=?2 WHERE id=?1",
                            params![d.id, text],
                        )
                    })?;
                }
                if req.body.get("folder").is_none() {
                    return self.space_json(&space);
                }
                s.with_db(|c| {
                    let Ok(folder) = folder_of(c, &space, req.body.get("folder"))? else {
                        return Ok(Err(err(404, "folder_not_found", json!({}))));
                    };
                    let dup = c
                        .query_row(
                            "SELECT 1 FROM docs WHERE space=?1 AND folder IS ?2 AND base=?3 AND path=?4 AND id<>?5",
                            params![space, folder, d.base, d.path, d.id],
                            |_| Ok(()),
                        )
                        .optional()?;
                    // già lì: si tiene quello, con la descrizione di questo se lui non ne ha
                    if dup.is_some() {
                        c.execute(
                            "UPDATE docs SET description=?2 WHERE space=?1 AND folder IS ?3 AND base=?4 AND path=?5 AND id<>?6 AND description=''",
                            params![space, d.description, folder, d.base, d.path, d.id],
                        )?;
                        c.execute("DELETE FROM docs WHERE id=?1", [d.id])?;
                    } else {
                        c.execute("UPDATE docs SET folder=?2 WHERE id=?1", params![d.id, folder])?;
                    }
                    Ok(Ok(()))
                })??;
                self.space_json(&space)
            }
            "deleteDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                s.with_db(|c| {
                    c.execute("DELETE FROM docs WHERE id=?1", [d.id])?;
                    db::gc(c)
                })?;
                self.space_json(&space)
            }
            "reindexDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                s.with_db(|c| {
                    c.execute(
                        "UPDATE docs SET status='pending', size=NULL WHERE id=?1",
                        [d.id],
                    )
                })?;
                s.enqueue(d.id);
                self.space_json(&space)
            }
            // il file è stato spostato: { path } nuovo (assoluto)
            "relinkDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                let p = fsys::absolute(req.body.get("path").and_then(Value::as_str).unwrap_or(""))?;
                if stat(&p).is_none() {
                    return Err(err(
                        400,
                        "not_a_file",
                        json!({ "path": p.to_string_lossy() }),
                    ));
                }
                let name = file_name(&p);
                let Some(kind) = kind_of(&name) else {
                    return Err(err(400, "type_unsupported", json!({ "name": name })));
                };
                let (base, path) = match s
                    .ctx
                    .project(&space)
                    .and_then(|pr| fsys::relative(&pr.path, &p))
                {
                    Some(rel) => ("project", rel),
                    None => ("abs", p.to_string_lossy().into_owned()),
                };
                s.with_db(|c| {
                    c.execute(
                        "UPDATE docs SET base=?2, path=?3, name=?4, kind=?5, status='pending', error=NULL, size=NULL WHERE id=?1",
                        params![d.id, base, path, name, kind],
                    )
                })?;
                s.enqueue(d.id);
                self.space_json(&space)
            }
            "candidates" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                self.candidates(&d)
            }
            "saveText" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                self.save_text(&d, &req.body)
            }
            "openDoc" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                let p = self.doc_path(&d)?;
                fsys::open_with_system(&p)
            }
            // navigatore: senza path le radici (e le scorciatoie)
            "browse" => {
                let path = req.query("path").unwrap_or("");
                let hidden = req.query("hidden") == Some("1");
                if path.is_empty() {
                    let mut shortcuts = vec![];
                    if let Some(id) = req.query("project").filter(|s| !s.is_empty())
                        && let Some(p) = s.ctx.project(id)
                        && let Ok(c) = fsys::canon(&p.path)
                    {
                        shortcuts.push(json!({ "kind": "project", "name": p.label, "path": c.to_string_lossy() }));
                    }
                    if let Some(h) = fsys::home() {
                        shortcuts.push(json!({ "kind": "home", "path": h }));
                    }
                    return Ok(
                        json!({ "path": null, "roots": fsys::roots(), "shortcuts": shortcuts }),
                    );
                }
                let dir = fsys::absolute(path)?;
                if !dir.is_dir() {
                    return Err(err(400, "not_a_dir", json!({ "path": path })));
                }
                fsys::list(&dir, hidden)
            }
            "countDir" => {
                let dir = fsys::absolute(req.query("path").unwrap_or(""))?;
                if !dir.is_dir() {
                    return Err(err(
                        400,
                        "not_a_dir",
                        json!({ "path": dir.to_string_lossy() }),
                    ));
                }
                let (files, over) = fsys::walk(&dir, req.query("hidden") == Some("1"), MAX_ADD);
                Ok(json!({ "count": files.len(), "over": over, "max": MAX_ADD }))
            }
            "search" => self.search(req),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }

    fn download(&self, handler: &str, req: &Request, body: Arc<dyn Body>) -> Result<()> {
        match handler {
            // il file originale, per le anteprime (PDF, docx, immagini) e "Scarica"; senza
            // script nemmeno aperto da solo (un SVG o un HTML travestito)
            "raw" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                let p = self.doc_path(&d)?;
                let (size, _) = stat(&p).ok_or_else(|| err(404, "file_missing", json!({})))?;
                if size as u64 > MAX_FILE {
                    return Err(err(
                        413,
                        "file_too_large",
                        json!({ "name": d.name, "max": MAX_FILE / 1024 / 1024 }),
                    ));
                }
                let mut f = std::fs::File::open(&p)?;
                let disp = if req.query("download") == Some("1") {
                    "attachment"
                } else {
                    "inline"
                };
                let enc: String = d
                    .name
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect();
                body.head(
                    200,
                    vec![
                        ("Content-Type".into(), mime_of(&d.name).into()),
                        ("Content-Length".into(), size.to_string()),
                        ("Cache-Control".into(), "no-store".into()),
                        ("X-Content-Type-Options".into(), "nosniff".into()),
                        ("Content-Security-Policy".into(), "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'".into()),
                        ("Content-Disposition".into(), format!("{disp}; filename*=UTF-8''{enc}")),
                    ],
                );
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 || !body.write(&buf[..n]) {
                        break;
                    }
                }
                Ok(())
            }
            // immagine citata da un Markdown con un percorso relativo al file (![](img/x.png))
            "asset" => {
                let space = self.space(req)?;
                let d = self.doc_in(req, &space)?;
                if d.kind != "md" {
                    return Err(err(400, "not_markdown", json!({})));
                }
                let md = self.doc_path(&d)?;
                let rel = req.query("path").unwrap_or("");
                if rel.is_empty()
                    || rel.len() > 1024
                    || Path::new(rel).is_absolute()
                    || rel.contains('\0')
                {
                    return Err(err(400, "path_invalid", json!({ "path": rel })));
                }
                let p = md
                    .parent()
                    .map(|dir| dir.join(rel))
                    .and_then(|p| fsys::canon(&p).ok())
                    .ok_or_else(|| err(404, "file_missing", json!({ "path": rel })))?;
                let name = file_name(&p);
                if kind_of(&name) != Some("image") {
                    return Err(err(400, "type_unsupported", json!({ "name": name })));
                }
                let (size, _) =
                    stat(&p).ok_or_else(|| err(404, "file_missing", json!({ "path": rel })))?;
                if size > 20 * 1024 * 1024 {
                    return Err(err(
                        413,
                        "file_too_large",
                        json!({ "name": name, "max": 20 }),
                    ));
                }
                let bytes = std::fs::read(&p)?;
                body.head(
                    200,
                    vec![
                        ("Content-Type".into(), mime_of(&name).into()),
                        ("Content-Length".into(), bytes.len().to_string()),
                        ("Cache-Control".into(), "no-store".into()),
                        ("X-Content-Type-Options".into(), "nosniff".into()),
                        (
                            "Content-Security-Policy".into(),
                            "sandbox; default-src 'none'; style-src 'unsafe-inline'".into(),
                        ),
                    ],
                );
                body.write(&bytes);
                Ok(())
            }
            // font standard di pdf.js (PDF che non incorporano i loro)
            "vendorFont" => {
                let name = param(req, "file");
                let ok = !name.is_empty()
                    && name.len() < 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && !name.starts_with('.');
                let path = self.s.ctx.dir().join("vendor").join("fonts").join(name);
                if !ok || !path.is_file() {
                    return Err(err(404, "not_found", json!({})));
                }
                let bytes = std::fs::read(path)?;
                body.head(
                    200,
                    vec![
                        ("Content-Type".into(), "application/octet-stream".into()),
                        ("Content-Length".into(), bytes.len().to_string()),
                        ("Cache-Control".into(), "public, max-age=86400".into()),
                    ],
                );
                body.write(&bytes);
                Ok(())
            }
            "vendor" => {
                let name = param(req, "file");
                let Some((_, ty)) = VENDOR.iter().find(|(n, _)| *n == name) else {
                    return Err(err(404, "not_found", json!({})));
                };
                let bytes = std::fs::read(self.s.ctx.dir().join("vendor").join(name))?;
                body.head(
                    200,
                    vec![
                        ("Content-Type".into(), (*ty).into()),
                        ("Content-Length".into(), bytes.len().to_string()),
                        ("Cache-Control".into(), "public, max-age=86400".into()),
                    ],
                );
                body.write(&bytes);
                Ok(())
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    // processo figlio dell'estrazione: kelbo-documents --extract <tipo> <file> <uscita>
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 5 && args[1] == "--extract" {
        std::process::exit(extract::child_main(
            &args[2],
            Path::new(&args[3]),
            Path::new(&args[4]),
        ));
    }
    kelbo_ext_process::run(|ctx| {
        let dir = ctx.data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let conn = db::open(&dir.join("documents.sqlite")).ok();
        let s = Arc::new(Shared {
            ctx,
            db: Mutex::new(conn),
            queue: Mutex::new(VecDeque::new()),
            busy: Mutex::new(Default::default()),
            wake: Condvar::new(),
            tmp: dir.join("tmp"),
        });
        let _ = std::fs::remove_dir_all(&s.tmp);
        {
            let s = s.clone();
            std::thread::spawn(move || s.worker());
        }
        {
            // all'avvio i collegamenti da indicizzare e quelli cambiati, poi ogni mezz'ora
            let s = s.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                loop {
                    s.scan();
                    std::thread::sleep(SCAN_EVERY);
                }
            });
        }
        Box::new(Documents { s })
    })
}
