//! Database dei documenti (SQLite nella cartella dati dell'estensione, mai in config.json):
//! cartelle virtuali, collegamenti ai file, testo estratto con l'indice full-text (FTS5).
//! Il testo sta per contenuto (hash), così lo stesso file in più cartelle si indicizza una volta.
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < 1 {
        c.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS folders(
              id INTEGER PRIMARY KEY,
              space TEXT NOT NULL,
              parent INTEGER REFERENCES folders(id) ON DELETE CASCADE,
              name TEXT NOT NULL,
              created TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS folders_space ON folders(space);
            CREATE TABLE IF NOT EXISTS docs(
              id INTEGER PRIMARY KEY,
              space TEXT NOT NULL,
              folder INTEGER REFERENCES folders(id) ON DELETE CASCADE,
              base TEXT NOT NULL,          -- 'project' (path relativo al progetto) o 'abs'
              path TEXT NOT NULL,
              name TEXT NOT NULL,
              description TEXT NOT NULL DEFAULT '',  -- scritta a mano, cercata come il testo
              kind TEXT NOT NULL,
              size INTEGER,
              mtime INTEGER,
              hash TEXT,
              status TEXT NOT NULL,        -- pending, ok, missing, error
              error TEXT,
              added TEXT NOT NULL,
              indexed TEXT);
            CREATE INDEX IF NOT EXISTS docs_space ON docs(space);
            CREATE INDEX IF NOT EXISTS docs_hash ON docs(hash);
            CREATE TABLE IF NOT EXISTS contents(
              hash TEXT PRIMARY KEY,
              chars INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS parts(
              id INTEGER PRIMARY KEY,
              hash TEXT NOT NULL REFERENCES contents(hash) ON DELETE CASCADE,
              n INTEGER NOT NULL,
              label TEXT NOT NULL,
              text TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS parts_hash ON parts(hash);
            CREATE VIRTUAL TABLE IF NOT EXISTS parts_fts USING fts5(
              text, content='parts', content_rowid='id',
              tokenize='unicode61 remove_diacritics 2', prefix='2 3');
            CREATE TRIGGER IF NOT EXISTS parts_ai AFTER INSERT ON parts BEGIN
              INSERT INTO parts_fts(rowid, text) VALUES (new.id, new.text); END;
            CREATE TRIGGER IF NOT EXISTS parts_ad AFTER DELETE ON parts BEGIN
              INSERT INTO parts_fts(parts_fts, rowid, text) VALUES('delete', old.id, old.text); END;
            CREATE VIRTUAL TABLE IF NOT EXISTS docs_fts USING fts5(
              name, path, description, content='docs', content_rowid='id',
              tokenize='unicode61 remove_diacritics 2', prefix='2 3');
            CREATE TRIGGER IF NOT EXISTS docs_ai AFTER INSERT ON docs BEGIN
              INSERT INTO docs_fts(rowid, name, path, description) VALUES (new.id, new.name, new.path, new.description); END;
            CREATE TRIGGER IF NOT EXISTS docs_ad AFTER DELETE ON docs BEGIN
              INSERT INTO docs_fts(docs_fts, rowid, name, path, description) VALUES('delete', old.id, old.name, old.path, old.description); END;
            CREATE TRIGGER IF NOT EXISTS docs_au AFTER UPDATE OF name, path, description ON docs BEGIN
              INSERT INTO docs_fts(docs_fts, rowid, name, path, description) VALUES('delete', old.id, old.name, old.path, old.description);
              INSERT INTO docs_fts(rowid, name, path, description) VALUES (new.id, new.name, new.path, new.description); END;
            PRAGMA user_version = 1;
            "#,
        )?;
    }
    Ok(c)
}

/// Contenuti non più usati da nessun collegamento (con le loro parti e l'indice)
pub fn gc(c: &Connection) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM contents WHERE hash NOT IN (SELECT hash FROM docs WHERE hash IS NOT NULL)",
        [],
    )?;
    Ok(())
}

pub struct Doc {
    pub id: i64,
    pub space: String,
    pub folder: Option<i64>,
    pub base: String,
    pub path: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub hash: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub added: String,
    pub indexed: Option<String>,
}

const DOC_COLS: &str = "id, space, folder, base, path, name, description, kind, size, mtime, hash, status, error, added, indexed";

fn doc_row(r: &rusqlite::Row) -> rusqlite::Result<Doc> {
    Ok(Doc {
        id: r.get(0)?,
        space: r.get(1)?,
        folder: r.get(2)?,
        base: r.get(3)?,
        path: r.get(4)?,
        name: r.get(5)?,
        description: r.get(6)?,
        kind: r.get(7)?,
        size: r.get(8)?,
        mtime: r.get(9)?,
        hash: r.get(10)?,
        status: r.get(11)?,
        error: r.get(12)?,
        added: r.get(13)?,
        indexed: r.get(14)?,
    })
}

pub fn doc(c: &Connection, id: i64) -> rusqlite::Result<Option<Doc>> {
    c.query_row(
        &format!("SELECT {DOC_COLS} FROM docs WHERE id = ?1"),
        [id],
        doc_row,
    )
    .optional()
}

pub fn docs_where(
    c: &Connection,
    cond: &str,
    p: &[&dyn rusqlite::ToSql],
) -> rusqlite::Result<Vec<Doc>> {
    let mut st = c.prepare(&format!(
        "SELECT {DOC_COLS} FROM docs WHERE {cond} ORDER BY id"
    ))?;
    let rows = st.query_map(p, doc_row)?;
    rows.collect()
}

/// Caratteri di testo e parti (etichette) del contenuto, se indicizzato
pub fn content_info(c: &Connection, hash: &str) -> rusqlite::Result<Option<(i64, Vec<String>)>> {
    let Some(chars) = c
        .query_row("SELECT chars FROM contents WHERE hash = ?1", [hash], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
    else {
        return Ok(None);
    };
    let mut st = c.prepare("SELECT label FROM parts WHERE hash = ?1 ORDER BY n")?;
    let labels = st
        .query_map([hash], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some((chars, labels)))
}

pub fn parts(c: &Connection, hash: &str) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare("SELECT label, text FROM parts WHERE hash = ?1 ORDER BY n")?;
    let rows = st.query_map([hash], |r| {
        Ok(json!({ "label": r.get::<_, String>(0)?, "text": r.get::<_, String>(1)? }))
    })?;
    rows.collect()
}

pub fn has_content(c: &Connection, hash: &str) -> rusqlite::Result<bool> {
    Ok(
        c.query_row("SELECT 1 FROM contents WHERE hash = ?1", [hash], |_| Ok(()))
            .optional()?
            .is_some(),
    )
}

pub fn store_content(
    c: &mut Connection,
    hash: &str,
    parts: &[crate::extract::Part],
) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    tx.execute("DELETE FROM contents WHERE hash = ?1", [hash])?;
    let chars: usize = parts.iter().map(|p| p.text.chars().count()).sum();
    tx.execute(
        "INSERT INTO contents(hash, chars) VALUES (?1, ?2)",
        params![hash, chars as i64],
    )?;
    for (n, p) in parts.iter().enumerate() {
        tx.execute(
            "INSERT INTO parts(hash, n, label, text) VALUES (?1, ?2, ?3, ?4)",
            params![hash, n as i64, p.label, p.text],
        )?;
    }
    tx.commit()
}

/// Query FTS5 dal testo digitato: ogni parola fra virgolette (niente sintassi di FTS5 da
/// fuori), l'ultima anche come prefisso; tutte richieste
pub fn fts_query(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(20)
        .map(|w| w.to_string())
        .collect();
    if words.is_empty() {
        return None;
    }
    let n = words.len();
    Some(
        words
            .iter()
            .enumerate()
            .map(|(i, w)| {
                if i + 1 == n {
                    format!("\"{w}\"*")
                } else {
                    format!("\"{w}\"")
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indice_full_text() {
        let mut c = open(Path::new(":memory:")).unwrap();
        c.execute(
            "INSERT INTO docs(space, base, path, name, kind, status, added, hash) VALUES ('@general','abs','/x/Specifiche.md','Specifiche.md','md','ok','t','h1')",
            [],
        )
        .unwrap();
        store_content(
            &mut c,
            "h1",
            &[crate::extract::Part {
                label: "page:1".into(),
                text: "Il perché della fattura elettronica".into(),
            }],
        )
        .unwrap();
        let q = fts_query("perche fattur").unwrap();
        assert_eq!(q, "\"perche\" \"fattur\"*");
        let hit: String = c
            .query_row(
                "SELECT snippet(parts_fts, 0, '[', ']', '…', 8) FROM parts_fts WHERE parts_fts MATCH ?1",
                [q],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, "Il [perché] della [fattura] elettronica");
        // la sintassi di FTS5 scritta dall'utente non passa
        assert_eq!(
            fts_query("a OR b NEAR(\"x\")").unwrap(),
            "\"a\" \"OR\" \"b\" \"NEAR\" \"x\"*"
        );
        assert!(fts_query(" -- ").is_none());
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM docs_fts WHERE docs_fts MATCH '\"specif\"*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        c.execute(
            "UPDATE docs SET description = 'Schema della rete in ufficio'",
            [],
        )
        .unwrap();
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM docs_fts WHERE docs_fts MATCH '\"ufficio\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        c.execute("DELETE FROM docs", []).unwrap();
        gc(&c).unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM parts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
