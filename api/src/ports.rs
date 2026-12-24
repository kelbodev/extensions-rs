//! Porte TCP in ascolto, come `lib/ports.js` di Kelbo 2: di alcuni processi (lsof su
//! macOS/Linux, ss su Linux) e di tutta la macchina (anche netstat su Windows)

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Esegue un comando senza shell (al massimo 5 s): stdout, anche se esce con codice ≠ 0
pub fn run_quiet(cmd: &str, args: &[&str]) -> String {
    let mut c = Command::new(cmd);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let Ok(mut child) = c.spawn() else {
        return String::new();
    };
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = std::io::Read::read_to_end(o, &mut s);
        }
        s
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned()
}

/// Un socket TCP in LISTEN
#[derive(Debug, Clone, PartialEq)]
pub struct Socket {
    pub port: u16,
    pub address: String,
    pub pid: Option<u32>,
    pub name: Option<String>,
}

/// "*:3000", "127.0.0.1:5432", "[::1]:5173" → (indirizzo, porta)
fn split_address(text: &str) -> Option<(String, u16)> {
    let (a, p) = text.rsplit_once(':')?;
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let a = a.strip_prefix('[').unwrap_or(a);
    let a = a.strip_suffix(']').unwrap_or(a);
    Some((a.to_string(), p.parse().ok()?))
}

/// Socket TCP in LISTEN della macchina, con il processo quando si sa
pub fn listening_sockets() -> Vec<Socket> {
    let mut out = vec![];
    if cfg!(windows) {
        let mut names = std::collections::HashMap::new();
        for line in run_quiet("tasklist", &["/FO", "CSV", "/NH"]).lines() {
            let cols: Vec<&str> = line.split("\",\"").collect();
            if cols.len() >= 2
                && let Some(name) = cols[0].strip_prefix('"')
                && let Ok(pid) = cols[1].trim_end_matches('"').parse::<u32>()
            {
                names.insert(pid, name.to_string());
            }
        }
        for line in run_quiet("netstat", &["-ano", "-p", "tcp"]).lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() == 5
                && cols[0].eq_ignore_ascii_case("TCP")
                && cols[3].eq_ignore_ascii_case("LISTENING")
                && let Ok(pid) = cols[4].parse::<u32>()
                && let Some((address, port)) = split_address(cols[1])
            {
                out.push(Socket {
                    port,
                    address,
                    pid: Some(pid),
                    name: names.get(&pid).cloned(),
                });
            }
        }
    } else if crate::has_command("lsof") {
        let (mut pid, mut name) = (None, None);
        for line in run_quiet("lsof", &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]).lines() {
            match line.as_bytes().first() {
                Some(b'p') => pid = line[1..].parse().ok(),
                Some(b'c') => name = Some(line[1..].to_string()),
                Some(b'n') => {
                    if let Some((address, port)) = split_address(&line[1..]) {
                        out.push(Socket {
                            port,
                            address,
                            pid,
                            name: name.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
    } else if crate::has_command("ss") {
        for line in run_quiet("ss", &["-tlnpH"]).lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let Some((address, port)) = cols.get(3).and_then(|c| split_address(c)) else {
                continue;
            };
            // users:(("node",pid=1234,fd=20))
            let owner = line.split_once("((\"").and_then(|(_, rest)| {
                let (name, rest) = rest.split_once('"')?;
                let pid = rest.strip_prefix(",pid=")?;
                let pid: String = pid.chars().take_while(char::is_ascii_digit).collect();
                Some((name.to_string(), pid.parse::<u32>().ok()?))
            });
            out.push(Socket {
                port,
                address,
                pid: owner.as_ref().map(|o| o.1),
                name: owner.map(|o| o.0),
            });
        }
    }
    out
}

/// Chi tiene una porta: `"<nome> (PID <pid>)"` come il messaggio di Kelbo 2, o None
pub fn owner(port: u16) -> Option<String> {
    let mut list: Vec<Socket> = listening_sockets()
        .into_iter()
        .filter(|s| s.port == port)
        .collect();
    list.sort_by_key(|s| s.pid.unwrap_or(0));
    let s = list.into_iter().next()?;
    let name = s
        .name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "?".into());
    Some(match s.pid.filter(|p| *p != 0) {
        Some(pid) => format!("{name} (PID {pid})"),
        None => name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indirizzi() {
        assert_eq!(split_address("*:3000"), Some(("*".into(), 3000)));
        assert_eq!(split_address("[::1]:5173"), Some(("::1".into(), 5173)));
        assert_eq!(split_address("127.0.0.1:x"), None);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        if cfg!(unix) && (crate::has_command("lsof") || crate::has_command("ss")) {
            assert!(
                owner(port).is_some_and(|o| o.contains(&format!("PID {}", std::process::id())))
            );
        }
    }
}
