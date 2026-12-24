//! Processi come `child_process.spawn` di Node: output a pezzi così come arriva, uscita dopo
//! che stdout e stderr sono chiusi (evento "close", codice o None se ucciso da un segnale),
//! arresto con SIGTERM o SIGKILL, anche di tutto il process group (`detached: true`)

use crate::{Value, json};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub struct Proc {
    pid: u32,
    exited: Arc<AtomicBool>,
}

/// Avvio non riuscito: il codice di Node (`ENOENT`) e il suo numero (-2), come in "close"
#[derive(Debug)]
pub struct SpawnError {
    pub code: &'static str,
    pub errno: i32,
}

impl Proc {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// `proc.kill(force ? 'SIGKILL' : 'SIGTERM')`; niente se è già uscito
    pub fn kill(&self, force: bool) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        #[cfg(unix)]
        unsafe {
            // SAFETY: kill(2) su un pid di un figlio non ancora raccolto (exited è falso)
            libc::kill(
                self.pid as libc::pid_t,
                if force { libc::SIGKILL } else { libc::SIGTERM },
            );
        }
        #[cfg(windows)]
        {
            let _ = force;
            self.taskkill();
        }
    }

    /// `process.kill(-pid, signal)`: tutto il process group (avviato con `group`), anche i
    /// figli che tengono una porta; se il gruppo non c'è più, il processo (`proc.kill`). Su
    /// Windows `taskkill /T /F`: tutto l'albero.
    pub fn kill_group(&self, force: bool) {
        #[cfg(unix)]
        {
            let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
            // SAFETY: kill(2) su un process group creato con setsid per questo figlio
            if unsafe { libc::kill(-(self.pid as libc::pid_t), sig) } != 0 {
                self.kill(force);
            }
        }
        #[cfg(windows)]
        {
            let _ = force;
            self.taskkill();
        }
    }

    #[cfg(windows)]
    fn taskkill(&self) {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &self.pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let _ = c.status();
    }
}

/// Come avviare il processo
#[derive(Default, Clone, Copy)]
pub struct Options<'a> {
    /// cartella di lavoro
    pub cwd: Option<&'a Path>,
    /// process group proprio (`detached: true` di Node fuori da Windows: setsid)
    pub group: bool,
    /// attraverso la shell (`shell: true`: cmd.exe su Windows, per gli shim .cmd)
    pub shell: bool,
    /// stderr ignorato (`stdio: [..., 'ignore']`): `output` riceve solo stdout
    pub no_stderr: bool,
    /// variabili d'ambiente in più (`env: { ...process.env, … }`)
    pub env: &'a [(&'a str, &'a str)],
}

/// Da dove arriva un pezzo di output
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stream {
    Stdout,
    Stderr,
}

fn spawn_error(e: &std::io::Error) -> SpawnError {
    match e.kind() {
        std::io::ErrorKind::NotFound => SpawnError {
            code: "ENOENT",
            errno: -2,
        },
        std::io::ErrorKind::PermissionDenied => SpawnError {
            code: "EACCES",
            errno: -13,
        },
        _ => SpawnError {
            code: "UNKNOWN",
            errno: -4094,
        },
    }
}

/// Avvia il comando; `output` riceve ogni pezzo di stdout e stderr, `exit` il codice d'uscita
pub fn spawn(
    cmd: &str,
    args: &[String],
    output: impl Fn(String) + Send + Sync + 'static,
    exit: impl FnOnce(Option<Value>) + Send + 'static,
) -> Result<Proc, SpawnError> {
    spawn_with(cmd, args, Options::default(), output, exit)
}

/// `spawn` con cartella, process group e shell
pub fn spawn_with(
    cmd: &str,
    args: &[String],
    opts: Options,
    output: impl Fn(String) + Send + Sync + 'static,
    exit: impl FnOnce(Option<Value>) + Send + 'static,
) -> Result<Proc, SpawnError> {
    spawn_streams(cmd, args, opts, move |_, t| output(t), exit)
}

/// `spawn_with` con stdout e stderr distinti (`proc.stdout.on('data')`, `proc.stderr.on('data')`)
pub fn spawn_streams(
    cmd: &str,
    args: &[String],
    opts: Options,
    output: impl Fn(Stream, String) + Send + Sync + 'static,
    exit: impl FnOnce(Option<Value>) + Send + 'static,
) -> Result<Proc, SpawnError> {
    let mut c = if opts.shell && cfg!(windows) {
        // come Node con shell: true: cmd.exe /d /s /c "comando argomenti"
        let mut c = Command::new(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
        let line = std::iter::once(cmd.to_string())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        c.args(["/d", "/s", "/c", &format!("\"{line}\"")]);
        c
    } else {
        let mut c = Command::new(cmd);
        c.args(args);
        c
    };
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if opts.no_stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        });
    if let Some(d) = opts.cwd {
        c.current_dir(d);
    }
    for (k, v) in opts.env {
        c.env(k, v);
    }
    #[cfg(unix)]
    if opts.group {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid(2) è async-signal-safe, chiamato nel figlio prima di exec
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let mut child = c.spawn().map_err(|e| spawn_error(&e))?;
    let proc = Proc {
        pid: child.id(),
        exited: Arc::new(AtomicBool::new(false)),
    };
    let output = Arc::new(output);
    let mut readers = vec![];
    let streams: Vec<(Stream, Box<dyn Read + Send>)> = [
        child
            .stdout
            .take()
            .map(|s| (Stream::Stdout, Box::new(s) as Box<dyn Read + Send>)),
        child
            .stderr
            .take()
            .map(|s| (Stream::Stderr, Box::new(s) as Box<dyn Read + Send>)),
    ]
    .into_iter()
    .flatten()
    .collect();
    for (kind, mut s) in streams {
        let out = output.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out(kind, String::from_utf8_lossy(&buf[..n]).into_owned()),
                }
            }
        }));
    }
    let exited = proc.exited.clone();
    std::thread::spawn(move || {
        let status = child.wait();
        exited.store(true, Ordering::SeqCst);
        for r in readers {
            let _ = r.join();
        }
        exit(status.ok().and_then(|s| s.code()).map(|c| json!(c)));
    });
    Ok(proc)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn output_uscita_e_arresto() {
        let (tx, rx) = std::sync::mpsc::channel();
        let seen = Arc::new(Mutex::new(String::new()));
        let s = seen.clone();
        let p = spawn(
            "sh",
            &["-c".into(), "echo ciao; echo err >&2; exit 3".into()],
            move |t| s.lock().unwrap().push_str(&t),
            move |c| tx.send(c).unwrap(),
        )
        .unwrap();
        assert!(p.pid() > 0);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Some(json!(3))
        );
        let out = seen.lock().unwrap().clone();
        assert!(out.contains("ciao") && out.contains("err"));

        let (tx, rx) = std::sync::mpsc::channel();
        let p = spawn("sleep", &["5".into()], |_| {}, move |c| tx.send(c).unwrap()).unwrap();
        p.kill(false);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), None);
        let e = spawn("nonesiste-xyz", &[], |_| {}, |_| {}).err().unwrap();
        assert_eq!((e.code, e.errno), ("ENOENT", -2));
    }

    #[test]
    fn gruppo_e_cartella() {
        let dir = std::env::temp_dir();
        let (tx, rx) = std::sync::mpsc::channel();
        let seen = Arc::new(Mutex::new(String::new()));
        let s = seen.clone();
        // un figlio che resta nel gruppo: kill_group ferma anche lui
        let p = spawn_with(
            "sh",
            &["-c".into(), "pwd; sleep 30 & wait".into()],
            Options {
                cwd: Some(&dir),
                group: true,
                ..Default::default()
            },
            move |t| s.lock().unwrap().push_str(&t),
            move |c| tx.send(c).unwrap(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        p.kill_group(false);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), None);
        let want = dir.canonicalize().unwrap();
        let got = std::path::PathBuf::from(seen.lock().unwrap().trim());
        assert_eq!(got.canonicalize().unwrap(), want);
    }
}
