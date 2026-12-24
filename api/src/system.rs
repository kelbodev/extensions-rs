//! `ctx.lib.system.commandLine` di Kelbo 2: come avviare un comando su ogni sistema. Fuori da
//! Windows invariato; su Windows uno shim `.cmd` di npm (npm.cmd, pm2.cmd…) diventa
//! `node <script>`, senza shell (le .cmd non partono senza shell, e con la shell gli argomenti
//! passerebbero da cmd.exe). Uno shim non riconosciuto passa dalla shell solo con argomenti senza
//! caratteri speciali.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// `{ command, args, shell }` da passare a `process::spawn_with`
#[derive(Debug, Clone, PartialEq)]
pub struct CommandLine {
    pub command: String,
    pub args: Vec<String>,
    pub shell: bool,
}

/// Argomento con caratteri che cmd.exe interpreterebbe (`EUNSAFEARG` di Kelbo 2)
#[derive(Debug)]
pub struct UnsafeArg(pub String);

impl std::fmt::Display for UnsafeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone)]
struct Resolved {
    file: String,
    target: Option<PathBuf>,
}

static RESOLVED: LazyLock<Mutex<std::collections::HashMap<String, Resolved>>> =
    LazyLock::new(Default::default);

/// Script JavaScript lanciato da uno shim .cmd (cmd-shim di npm o npm.cmd di Node)
pub fn shim_target(file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    let dir = file.parent()?;
    let mut found = vec![];
    // %~dp0\<percorso> o %dp0%\<percorso>
    for marker in ["%~dp0", "%dp0%"] {
        for (i, _) in text.match_indices(marker) {
            let rest = &text[i + marker.len()..];
            let rest = rest.strip_prefix('\\').unwrap_or(rest);
            let p: String = rest
                .chars()
                .take_while(|c| !matches!(c, '"' | '%' | '\r' | '\n'))
                .collect();
            if p.is_empty() {
                continue;
            }
            let lower = p.to_ascii_lowercase();
            if lower == "node.exe"
                || lower.ends_with("\\node.exe")
                || lower.ends_with("npm-prefix.js")
            {
                continue;
            }
            let full = p
                .split('\\')
                .fold(dir.to_path_buf(), |d, part| d.join(part));
            if full.exists() {
                found.push((i, full));
            }
        }
    }
    found.sort_by_key(|(i, _)| *i);
    let is_cli = |p: &PathBuf| {
        p.to_string_lossy()
            .to_ascii_lowercase()
            .ends_with("npm-cli.js")
    };
    let cli = found
        .iter()
        .find(|(_, p)| is_cli(p))
        .map(|(_, p)| p.clone());
    cli.or_else(|| found.into_iter().next().map(|(_, p)| p))
}

/// Primo eseguibile trovato da `where` (.exe/.cmd/.bat/.com)
fn where_first(cmd: &str) -> Option<String> {
    let mut c = std::process::Command::new("where");
    c.arg(cmd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let out = c.output().ok().filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|l| {
            let l = l.to_ascii_lowercase();
            [".exe", ".cmd", ".bat", ".com"]
                .iter()
                .any(|e| l.ends_with(e))
        })
        .map(str::to_string)
}

fn safe_arg(a: &str) -> bool {
    !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@./:=+,-".contains(c))
}

/// Il comando e gli argomenti da usare per lanciare `cmd` con `args`
pub fn command_line(cmd: &str, args: &[String]) -> Result<CommandLine, UnsafeArg> {
    if !cfg!(windows) {
        return Ok(CommandLine {
            command: cmd.into(),
            args: args.to_vec(),
            shell: false,
        });
    }
    let r = {
        let mut map = RESOLVED.lock().expect("commandLine");
        map.entry(cmd.to_string())
            .or_insert_with(|| {
                let file = where_first(cmd);
                let is_shim = file.as_deref().is_some_and(|f| {
                    let f = f.to_ascii_lowercase();
                    f.ends_with(".cmd") || f.ends_with(".bat")
                });
                Resolved {
                    target: file
                        .as_deref()
                        .filter(|_| is_shim)
                        .and_then(|f| shim_target(Path::new(f))),
                    file: file.unwrap_or_else(|| cmd.to_string()),
                }
            })
            .clone()
    };
    if let Some(t) = r.target {
        // node dal PATH: Kelbo 3 non è Node
        let node = where_first("node").unwrap_or_else(|| "node".into());
        let mut a = vec![t.to_string_lossy().into_owned()];
        a.extend(args.iter().cloned());
        return Ok(CommandLine {
            command: node,
            args: a,
            shell: false,
        });
    }
    let lower = r.file.to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        if let Some(bad) = args.iter().find(|a| !safe_arg(a)) {
            return Err(UnsafeArg(format!(
                "{cmd}: unsafe argument for cmd.exe: {bad}"
            )));
        }
        return Ok(CommandLine {
            command: r.file,
            args: args.to_vec(),
            shell: true,
        });
    }
    Ok(CommandLine {
        command: r.file,
        args: args.to_vec(),
        shell: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_di_npm() {
        let dir = std::env::temp_dir().join(format!("kelbo-shim-{}", std::process::id()));
        let cli = dir.join("node_modules").join("npm").join("bin");
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::write(cli.join("npm-cli.js"), "").unwrap();
        std::fs::write(dir.join("node.exe"), "").unwrap();
        let shim = dir.join("npm.cmd");
        std::fs::write(
            &shim,
            "@ECHO off\r\nSET \"NODE_EXE=%~dp0\\node.exe\"\r\nSET \"NPM_PREFIX_JS=%~dp0\\node_modules\\npm\\bin\\npm-prefix.js\"\r\nSET \"NPM_CLI_JS=%~dp0\\node_modules\\npm\\bin\\npm-cli.js\"\r\n",
        )
        .unwrap();
        assert_eq!(shim_target(&shim), Some(cli.join("npm-cli.js")));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(safe_arg("@scope/pkg") && !safe_arg("a b") && !safe_arg("a&b"));
        if !cfg!(windows) {
            let c = command_line("npm", &["run".into(), "x y".into()]).unwrap();
            assert_eq!(
                (c.command.as_str(), c.args.len(), c.shell),
                ("npm", 2, false)
            );
        }
    }
}
