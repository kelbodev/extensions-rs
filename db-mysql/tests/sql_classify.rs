//! Classificazione delle istruzioni, istruzioni di schema, parametri, conteggio e più istruzioni
//! (da sql-classify.test.js)
use kelbo_ext_db_client::engine::Engine;
use kelbo_ext_db_mysql::engine::MysqlEngine;
use kelbo_ext_db_mysql::sql::{classify, schema_change};
use serde_json::{Map, Value, json};

fn kind(sql: &str) -> String {
    classify(Some(&json!(sql)))["kind"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn letture_eseguibili_senza_conferma() {
    for sql in [
        "SELECT * FROM clienti",
        "select id, nome from clienti where nome = 'DELETE FROM x' -- update y",
        "SELECT REPLACE(nome, \"a\", \"b\"), INSERT(nome, 1, 2, \"x\") FROM t",
        "SHOW TABLES",
        "SHOW CREATE TABLE clienti",
        "DESCRIBE clienti",
        "DESC clienti",
        "EXPLAIN SELECT 1",
        "EXPLAIN DELETE FROM clienti",
        "EXPLAIN ANALYZE SELECT * FROM t",
        "WITH x AS (SELECT 1) SELECT * FROM x",
        "TABLE clienti",
        "VALUES ROW(1, 2)",
        "  /* commento */ SELECT 1 ;  ",
        "SELECT `update`, `delete` FROM `insert`",
    ] {
        assert_eq!(kind(sql), "read", "{sql}");
    }
}

#[test]
fn scritture_e_istruzioni_sconosciute_richiedono_conferma() {
    for sql in [
        "INSERT INTO clienti (nome) VALUES (\"x\")",
        "UPDATE clienti SET nome = \"x\"",
        "DELETE FROM clienti",
        "REPLACE INTO t VALUES (1)",
        "CREATE TABLE t (id INT)",
        "ALTER TABLE t ADD c INT",
        "DROP TABLE t",
        "TRUNCATE t",
        "RENAME TABLE a TO b",
        "GRANT ALL ON *.* TO x",
        "CALL proc()",
        "SET @a = 1",
        "LOCK TABLES t WRITE",
        "BEGIN",
        "COMMIT",
        "START TRANSACTION",
        "OPTIMIZE TABLE t",
        "qualcosa di strano",
        "WITH x AS (SELECT 1) DELETE FROM t",
        "SELECT * INTO OUTFILE \"/tmp/x\" FROM t",
        "SELECT 1 INTO @v",
        "SELECT * FROM t FOR UPDATE",
        "SELECT * FROM t LOCK IN SHARE MODE",
        "EXPLAIN ANALYZE DELETE FROM t",
        "/*!40101 DELETE FROM t */",
        "SELECT 1 /*! , (DELETE FROM t) */",
        "-- commento\nDELETE FROM t",
    ] {
        assert_eq!(kind(sql), "write", "{sql}");
    }
}

#[test]
fn piu_istruzioni_use_e_testo_vuoto_rifiutati() {
    assert_eq!(kind("SELECT 1; DELETE FROM t"), "invalid");
    assert_eq!(kind("SELECT 1;"), "read");
    assert_eq!(kind("SELECT \";\""), "read");
    assert_eq!(kind("USE altro_db"), "invalid");
    assert_eq!(kind("   -- solo commento"), "empty");
    assert_eq!(classify(Some(&Value::Null))["kind"], "invalid");
}

#[test]
fn istruzioni_di_schema_tabella_e_operazione() {
    let cases = [
        (
            "CREATE TABLE IF NOT EXISTS `app`.`ordini` (id INT, x DECIMAL(10,2))",
            "ordini",
            "create",
        ),
        (
            "ALTER TABLE ordini ADD COLUMN stato VARCHAR(20) NOT NULL DEFAULT 'a,b'",
            "ordini",
            "add_stato",
        ),
        (
            "ALTER TABLE ordini ADD stato INT, DROP note",
            "ordini",
            "alter",
        ),
        (
            "alter table app.ordini drop column `note`;",
            "ordini",
            "drop_note",
        ),
        (
            "ALTER TABLE t ADD UNIQUE INDEX ux_mail (mail)",
            "t",
            "add_index_ux_mail",
        ),
        ("ALTER TABLE t CHANGE a b INT", "t", "rename_a"),
        ("ALTER TABLE t MODIFY a BIGINT", "t", "modify_a"),
        ("CREATE INDEX ix_a ON t (a)", "t", "add_index_ix_a"),
        ("DROP INDEX ix_a ON db.t", "t", "drop_index_ix_a"),
        ("RENAME TABLE a TO b", "a", "rename"),
        ("DROP TABLE IF EXISTS vecchia", "vecchia", "drop"),
        ("-- commento\nALTER TABLE t RENAME TO t2", "t", "rename"),
    ];
    for (sql, table, operation) in cases {
        assert_eq!(
            schema_change(Some(&json!(sql))),
            json!({ "table": table, "operation": operation }),
            "{sql}"
        );
    }
    assert_eq!(schema_change(Some(&json!("SELECT 1"))), Value::Null);
}

#[test]
fn parametri_nomi_ricavati_dalla_query() {
    let e = MysqlEngine;
    let names = |sql: &str| -> Vec<String> {
        e.describe_params(sql)
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(
            "SELECT * FROM clienti c WHERE c.nome = ? AND note LIKE ? AND id IN (?, ?) AND creato BETWEEN ? AND ? LIMIT ?, ?"
        ),
        [
            "nome",
            "note",
            "id",
            "id_2",
            "creato_min",
            "creato_max",
            "offset",
            "limit"
        ]
    );
    assert_eq!(
        names("INSERT INTO clienti (nome, `note`) VALUES (?, ?)"),
        ["nome", "note"]
    );
    assert_eq!(
        names("UPDATE t SET `stato` = ? WHERE ? = id LIMIT ?"),
        ["stato", "id", "limit"]
    );
    assert_eq!(names("SELECT COALESCE(?, 1)"), ["param_1"]);
    let p = e
        .describe_params("SELECT * FROM t WHERE a = :nome OR b = :nome AND x = '? :no' -- ? :no\n AND `c?` = ? AND @v := 2 AND y = 'a'::text")
        .unwrap();
    let got: Vec<Value> = p
        .iter()
        .map(|x| json!([x["key"], x["name"], x["kind"]]))
        .collect();
    assert_eq!(
        got,
        vec![
            json!(["nome", "nome", "named"]),
            json!(["#1", "c_", "positional"])
        ]
    );
    assert!(e.describe_params("SELECT 1").unwrap().is_empty());
    assert!(e.describe_params("lbl: BEGIN END").unwrap().is_empty());
}

#[test]
fn parametri_valori_escapati() {
    let e = MysqlEngine;
    let sql = "SELECT * FROM t WHERE a = :nome AND b = ? AND c = :nome AND d = '?'";
    let vals = |v: Value| -> Map<String, Value> { v.as_object().unwrap().clone() };
    assert_eq!(
        e.bind_params(sql, &vals(json!({ "nome": "o'k" }))).unwrap(),
        json!({ "missing": ["#1"] })
    );
    assert_eq!(
        e.bind_params(sql, &vals(json!({ "nome": "o'k", "#1": null })))
            .unwrap()["sql"],
        "SELECT * FROM t WHERE a = 'o\\'k' AND b = NULL AND c = 'o\\'k' AND d = '?'"
    );
    assert_eq!(
        e.bind_params("SELECT * FROM t LIMIT ?", &vals(json!({ "#1": 10 })))
            .unwrap()["sql"],
        "SELECT * FROM t LIMIT 10"
    );
}

#[test]
fn conteggio_delle_righe_totali() {
    let e = MysqlEngine;
    let wrap = |body: &str| format!("SELECT COUNT(*) FROM (\n{body}\n) AS kelbo_count");
    let q = |s: &str| e.count_query(s).unwrap();
    assert_eq!(
        q("SELECT * FROM t LIMIT 100;"),
        json!({ "sql": wrap("SELECT * FROM t"), "limit": { "count": 100, "offset": 0 } })
    );
    assert_eq!(
        q("select a from t where x = 'LIMIT 5' limit 10, 20"),
        json!({ "sql": wrap("select a from t where x = 'LIMIT 5'"), "limit": { "count": 20, "offset": 10 } })
    );
    assert_eq!(
        q("SELECT * FROM t LIMIT 5 OFFSET 10 -- fine"),
        json!({ "sql": wrap("SELECT * FROM t"), "limit": { "count": 5, "offset": 10 } })
    );
    assert_eq!(
        q("SELECT * FROM (SELECT * FROM t LIMIT 3) x"),
        json!({ "sql": wrap("SELECT * FROM (SELECT * FROM t LIMIT 3) x"), "limit": null })
    );
    assert_eq!(
        q("WITH c AS (SELECT 1) SELECT * FROM c")["limit"],
        Value::Null
    );
    for s in ["SHOW TABLES", "DESCRIBE t", "EXPLAIN SELECT 1", ""] {
        assert_eq!(q(s), Value::Null, "{s}");
    }
}

#[test]
fn piu_istruzioni_separate_da_punto_e_virgola() {
    let e = MysqlEngine;
    let parts = |s: &str| -> Vec<String> {
        e.split_statements(s)
            .unwrap()
            .iter()
            .map(|x| x["sql"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(parts("SELECT 1"), ["SELECT 1"]);
    assert_eq!(parts("SELECT 1;"), ["SELECT 1"]);
    assert_eq!(
        parts("SELECT 'a;b'; SELECT \"c;d\"; SELECT `e;f` FROM t"),
        ["SELECT 'a;b'", "SELECT \"c;d\"", "SELECT `e;f` FROM t"]
    );
    assert_eq!(
        parts("SELECT 'it''s; ok'; SELECT 'x\\';y'"),
        ["SELECT 'it''s; ok'", "SELECT 'x\\';y'"]
    );
    assert_eq!(
        parts("SELECT 1 -- a; b\n; /* c; d */ SELECT 2 # e; f\n"),
        ["SELECT 1 -- a; b", "/* c; d */ SELECT 2 # e; f"]
    );
    assert!(parts(" ;; -- solo commenti;\n /* x */ ;").is_empty());
    let starts: Vec<Value> = e
        .split_statements("SELECT 1;\n  SELECT 2")
        .unwrap()
        .iter()
        .map(|x| x["start"].clone())
        .collect();
    assert_eq!(starts, [json!(0), json!(12)]);
}
