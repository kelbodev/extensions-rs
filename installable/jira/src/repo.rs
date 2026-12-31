//! Git nel progetto: branch corrente, creazione del branch di una issue, branch uniti nel branch
//! principale o tolti dal remoto, indirizzo web del branch. Solo `git` con argomenti fissi o
//! validati, mai una shell.

use kelbo_ext::{Error, Result, json};
use regex::Regex;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

/// Chiave di una issue dentro il nome di un branch (`features/ABC-12-titolo`)
pub static KEY_IN_BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[/_-])([A-Z][A-Z0-9_]{0,49}-[1-9][0-9]{0,9})(?:$|[/_-])").unwrap()
});

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    c.args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let out = c
        .output()
        .map_err(|_| Error::new(500, "git_missing", json!({})))?;
    if !out.status.success() {
        let msg: String = String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(500)
            .collect();
        return Err(Error::new(400, "git_failed", json!({ "message": msg })));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn is_repo(dir: &Path) -> bool {
    git(dir, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|s| s == "true")
}

/// Il branch corrente (None: HEAD staccato o non è un repository)
pub fn current(dir: &Path) -> Option<String> {
    let b = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    (!b.is_empty()).then_some(b)
}

/// Un nome di branch valido per git (e che non sembri un'opzione)
pub fn valid_branch(dir: &Path, name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
        && git(dir, &["check-ref-format", "--branch", name]).is_ok()
}

pub fn key_of(branch: &str) -> Option<String> {
    KEY_IN_BRANCH.captures(branch).map(|c| c[1].to_string())
}

/// Il titolo come parte di un nome di branch: minuscole senza accenti, parole con "-", 40 caratteri
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        let c = match ch {
            'à' | 'á' | 'â' | 'ä' | 'À' | 'Á' => 'a',
            'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c.to_ascii_lowercase(),
        };
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Il nome del branch dal modello (`{key}` e `{title}`)
pub fn branch_name(pattern: &str, key: &str, title: &str) -> String {
    let s = slug(title);
    let name = pattern.replace("{key}", key).replace("{title}", &s);
    // titolo vuoto: niente "-" in fondo
    name.trim_end_matches(['-', '_', '/']).to_string()
}

/// Passa al branch (creandolo dal punto attuale se non c'è): le modifiche non salvate restano
pub fn switch(dir: &Path, name: &str) -> Result<bool> {
    let exists = git(
        dir,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ],
    )
    .is_ok();
    if exists {
        git(dir, &["switch", name])?;
    } else {
        git(dir, &["switch", "-c", name])?;
    }
    Ok(!exists)
}

/// Branch locali con una chiave che sono uniti nel principale, o il cui remoto non c'è più
/// (dopo un fetch con prune): `(branch, chiave, "merged" | "gone")`
pub fn finished(dir: &Path, main: &str) -> Result<Vec<(String, String, &'static str)>> {
    let list = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname:short)%00%(upstream:track)",
            "refs/heads",
        ],
    )?;
    let merged: Vec<String> = git(
        dir,
        &["branch", "--format=%(refname:short)", "--merged", main],
    )
    .map(|s| s.lines().map(str::to_string).collect())
    .unwrap_or_default();
    let mut out = vec![];
    for line in list.lines() {
        let (name, track) = line.split_once('\0').unwrap_or((line, ""));
        if name == main {
            continue;
        }
        let Some(key) = key_of(name) else { continue };
        let why = if merged.iter().any(|m| m == name) {
            "merged"
        } else if track == "[gone]" {
            "gone"
        } else {
            continue;
        };
        out.push((name.to_string(), key, why));
    }
    Ok(out)
}

/// La pagina web del branch e quella per aprire una pull request, dal remoto `origin`
/// (GitHub, GitLab, Bitbucket; altri: nessuna)
pub fn web_links(dir: &Path, branch: &str) -> Option<(String, String)> {
    let remote = git(dir, &["remote", "get-url", "origin"]).ok()?;
    let re = Regex::new(r"^(?:https://(?:[^@/]+@)?|ssh://git@|git@)(github\.com|gitlab\.com|bitbucket\.org)[:/]([A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+?)(?:\.git)?/?$").unwrap();
    let c = re.captures(remote.trim())?;
    let (host, path) = (&c[1], c[2].strip_suffix(".git").unwrap_or(&c[2]));
    let b: String = branch
        .split('/')
        .map(|p| {
            p.bytes()
                .map(|x| {
                    if x.is_ascii_alphanumeric() || b"-_.".contains(&x) {
                        (x as char).to_string()
                    } else {
                        format!("%{x:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    let base = format!("https://{host}/{path}");
    Some(match host {
        "github.com" => (
            format!("{base}/tree/{b}"),
            format!("{base}/compare/{b}?expand=1"),
        ),
        "gitlab.com" => (
            format!("{base}/-/tree/{b}"),
            format!("{base}/-/merge_requests/new?merge_request%5Bsource_branch%5D={b}"),
        ),
        _ => (
            format!("{base}/src/{b}"),
            format!("{base}/pull-requests/new?source={b}"),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomi() {
        assert_eq!(
            branch_name(
                "features/{key}-{title}",
                "ABC-12",
                "Aggiungere l'export CSV (è urgente!)"
            ),
            "features/ABC-12-aggiungere-l-export-csv-e-urgente"
        );
        assert_eq!(
            branch_name("features/{key}-{title}", "ABC-12", "!!!"),
            "features/ABC-12"
        );
        assert_eq!(key_of("features/ABC-12-x").as_deref(), Some("ABC-12"));
        assert_eq!(key_of("ABC-12").as_deref(), Some("ABC-12"));
        assert_eq!(key_of("bugfix/PRJ_2-7"), Some("PRJ_2-7".into()));
        assert_eq!(key_of("features/abc-12"), None);
        assert_eq!(key_of("main"), None);
        assert!(slug(&"x".repeat(100)).len() <= 40);
        // indirizzi web dal remoto, senza ".git"
        let dir = std::env::temp_dir().join(format!("kelbo-jira-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        for (remote, tree) in [
            (
                "git@github.com:acme/shop.git",
                "https://github.com/acme/shop/tree/f/A-1",
            ),
            (
                "https://github.com/acme/shop",
                "https://github.com/acme/shop/tree/f/A-1",
            ),
            (
                "https://tok@gitlab.com/g/sub/shop.git",
                "https://gitlab.com/g/sub/shop/-/tree/f/A-1",
            ),
        ] {
            let _ = git(&dir, &["remote", "remove", "origin"]);
            git(&dir, &["remote", "add", "origin", remote]).unwrap();
            assert_eq!(web_links(&dir, "f/A-1").unwrap().0, tree, "{remote}");
        }
        git(
            &dir,
            &["remote", "set-url", "origin", "git@example.invalid:x/y.git"],
        )
        .unwrap();
        assert!(web_links(&dir, "f/A-1").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
