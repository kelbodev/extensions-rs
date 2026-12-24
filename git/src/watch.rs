//! Sorveglianza di un repository al posto del polling (GET /repos/:id/watch, SSE): la pagina la
//! tiene aperta mentre mostra il repository e riceve "changed" quando cambia qualcosa: la
//! cartella di git (commit, checkout, add, fetch, stash) o le cartelle con file tracciati o nuovi
//! (non quelle ignorate). Una cartella alla volta, non ricorsiva, come `fs.watch` di Kelbo 2;
//! cartelle nuove aggiunte quando compaiono.

use kelbo_ext::{Sse, json};
use notify::event::{EventKind, ModifyKind};
use notify::{RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WATCH_DIRS: usize = 3000;
const WATCH_MS: u64 = 300;
const RESCAN_MS: u64 = 1000;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// cartella di git: i `.lock` non contano
    Git,
    /// cartella del repository: `.git` non conta, una cartella nuova fa ricontrollare
    Repo,
}

struct State {
    /// cartella → tipo (una cartella sola volta, al più WATCH_DIRS)
    dirs: HashMap<PathBuf, Kind>,
    /// cartelle sorvegliate (`dirs` può avere anche il percorso reale)
    watched: usize,
    timer: bool,
    rescan: u64,
    closed: bool,
}

struct Shared {
    st: Mutex<State>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    repo: PathBuf,
    sse: Arc<dyn Sse>,
}

impl Shared {
    fn watch_dir(&self, abs: PathBuf, kind: Kind) {
        let mut st = self.st.lock().expect("watch");
        if st.dirs.contains_key(&abs) || st.watched >= WATCH_DIRS {
            return;
        }
        let mut w = self.watcher.lock().expect("watch");
        let Some(w) = w.as_mut() else { return };
        // sparita o limite del sistema: niente
        if w.watch(&abs, RecursiveMode::NonRecursive).is_ok() {
            // gli eventi possono arrivare con il percorso reale (macOS: /var → /private/var)
            if let Ok(real) = std::fs::canonicalize(&abs)
                && real != abs
            {
                st.dirs.insert(real, kind);
            }
            st.dirs.insert(abs, kind);
            st.watched += 1;
        }
    }

    /// "changed" dopo WATCH_MS, una volta per gruppo di modifiche
    fn later(self: &Arc<Self>) {
        {
            let mut st = self.st.lock().expect("watch");
            if st.timer || st.closed {
                return;
            }
            st.timer = true;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(WATCH_MS));
            me.st.lock().expect("watch").timer = false;
            me.sse.send("changed", json!({}));
        });
    }

    fn rescan_later(self: &Arc<Self>) {
        let generation = {
            let mut st = self.st.lock().expect("watch");
            st.rescan += 1;
            st.rescan
        };
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(RESCAN_MS));
            if me.st.lock().expect("watch").rescan == generation {
                me.scan();
            }
        });
    }

    /// cartelle dei file tracciati e di quelli nuovi non ignorati
    fn scan(&self) {
        if self.st.lock().expect("watch").closed {
            return;
        }
        let out = crate::git_exec(
            &self.repo,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--directory",
            ],
            true,
        )
        .map(|r| r.out)
        .unwrap_or_default();
        if self.st.lock().expect("watch").closed {
            return;
        }
        let mut dirs: Vec<String> = vec![String::new()];
        let mut add = |d: String| {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        };
        for f in out.split('\0').filter(|f| !f.is_empty()) {
            let parts: Vec<&str> = f.strip_suffix('/').unwrap_or(f).split('/').collect();
            for i in 1..parts.len() {
                add(parts[..i].join("/"));
            }
            if let Some(d) = f.strip_suffix('/') {
                add(d.to_string()); // cartella nuova
            }
        }
        for d in dirs {
            let abs = d
                .split('/')
                .filter(|p| !p.is_empty())
                .fold(self.repo.clone(), |a, p| a.join(p));
            self.watch_dir(abs, Kind::Repo);
        }
    }

    fn on_event(self: &Arc<Self>, ev: notify::Event) {
        // come fs.watch su Linux: "rename" per creazioni, cancellazioni e rinomine, "change" per
        // contenuto e attributi; gli accessi non contano
        let rename = match ev.kind {
            EventKind::Create(_) | EventKind::Remove(_) => true,
            EventKind::Modify(ModifyKind::Name(_)) => true,
            EventKind::Modify(_) | EventKind::Any | EventKind::Other => false,
            EventKind::Access(_) => return,
        };
        for p in &ev.paths {
            let (kind, name) = {
                let st = self.st.lock().expect("watch");
                match p.parent().and_then(|d| st.dirs.get(d)) {
                    Some(k) => (*k, p.file_name().map(|n| n.to_string_lossy().into_owned())),
                    None => match st.dirs.get(p.as_path()) {
                        Some(k) => (*k, None),
                        None => continue,
                    },
                }
            };
            match kind {
                Kind::Git => {
                    if name.as_deref().is_some_and(|n| n.ends_with(".lock")) {
                        continue;
                    }
                    self.later();
                }
                Kind::Repo => {
                    if name.as_deref() == Some(".git") {
                        continue;
                    }
                    if rename {
                        self.rescan_later(); // forse una cartella nuova
                    }
                    self.later();
                }
            }
        }
    }

    fn close(&self) {
        self.st.lock().expect("watch").closed = true;
        self.watcher.lock().expect("watch").take();
    }
}

/// Avvia la sorveglianza: "ready" { watching } quando le cartelle sono sotto controllo
pub fn start(repo: &Path, sse: Arc<dyn Sse>) {
    let repo = repo.to_path_buf();
    std::thread::spawn(move || {
        let (tx, rx) = channel();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                let _ = tx.send(ev);
            }
        })
        .ok();
        let shared = Arc::new(Shared {
            st: Mutex::new(State {
                dirs: HashMap::new(),
                watched: 0,
                timer: false,
                rescan: 0,
                closed: false,
            }),
            watcher: Mutex::new(watcher),
            repo: repo.clone(),
            sse: sse.clone(),
        });
        let git_dir = crate::git_exec(&repo, &["rev-parse", "--absolute-git-dir"], true)
            .ok()
            .map(|r| r.out.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join(".git"));
        for d in [git_dir.clone(), git_dir.join("refs").join("heads")] {
            shared.watch_dir(d, Kind::Git);
        }
        shared.scan();
        let n = shared.st.lock().expect("watch").watched;
        if !sse.closed() {
            sse.send("ready", json!({ "watching": n }));
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(ev) => shared.on_event(ev),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if sse.closed() {
                break;
            }
        }
        shared.close();
    });
}
