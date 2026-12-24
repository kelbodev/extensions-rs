//! Processi di ssh/autossh come `child_process.spawn` di Node: output a pezzi così come arriva,
//! uscita dopo che stdout e stderr sono chiusi (evento "close", codice o None se ucciso da un
//! segnale), arresto con SIGTERM o SIGKILL

use kelbo_ext::{Value, json};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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
            let mut c = Command::new("taskkill");
            c.args(["/PID", &self.pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
            let _ = c.status();
        }
    }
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
    let mut c = Command::new(cmd);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let mut child = c.spawn().map_err(|e| spawn_error(&e))?;
    let proc = Proc {
        pid: child.id(),
        exited: Arc::new(AtomicBool::new(false)),
    };
    let output = Arc::new(output);
    let mut readers = vec![];
    let streams: Vec<Box<dyn Read + Send>> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .collect();
    for mut s in streams {
        let out = output.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out(String::from_utf8_lossy(&buf[..n]).into_owned()),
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

/// La porta locale accetta connessioni? (tunnel pronto)
pub fn port_open(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Mutex;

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
}
