//! Modello delle operazioni di schema: SQL generato, avvisi, nomi proposti, confronto
//! (da ddl-ops.test.js)
use kelbo_ext_db_client::schemadiff::SchemaDiff;
use kelbo_ext_db_mysql::introspect::enum_values;
use kelbo_ext_db_mysql::ops::{DIFF, statements};
use serde_json::{Value, json};

fn col(name: &str, extra: Value) -> Value {
    let mut c = json!({ "name": name, "type": "VARCHAR", "length": 50, "nullable": true, "default": { "kind": "none" } });
    for (k, v) in extra.as_object().unwrap() {
        if v.is_null() && k == "length" {
            c.as_object_mut().unwrap().shift_remove(k);
        } else {
            c[k] = v.clone();
        }
    }
    c
}

fn stmts(ops: Value) -> Result<Vec<String>, String> {
    statements(Some(&json!("app")), Some(&ops)).map_err(|e| e.key)
}

#[test]
fn alter_consecutivi_sulla_stessa_tabella_in_un_solo_alter() {
    let sql = stmts(json!([
        { "op": "add_column", "table": "ordini", "column": col("stato", json!({ "nullable": false, "default": { "kind": "value", "value": "nuovo" } })), "after": "id" },
        { "op": "modify_column", "table": "ordini", "name": "note", "column": col("note", json!({ "type": "TEXT", "length": null })) },
        { "op": "modify_column", "table": "ordini", "name": "cliente", "column": col("cliente_nome", json!({})) },
        { "op": "add_index", "table": "ordini", "index": { "name": "ix_stato", "columns": ["stato"] } },
        { "op": "rename_table", "table": "ordini", "to": "orders" },
        { "op": "drop_column", "table": "orders", "name": "vecchio" },
    ]))
    .unwrap();
    assert_eq!(sql.len(), 3);
    assert_eq!(
        sql[0],
        [
            "ALTER TABLE `app`.`ordini`",
            "  ADD COLUMN `stato` VARCHAR(50) NOT NULL DEFAULT 'nuovo' AFTER `id`,",
            "  MODIFY COLUMN `note` TEXT NULL,",
            "  CHANGE COLUMN `cliente` `cliente_nome` VARCHAR(50) NULL,",
            "  ADD KEY `ix_stato` (`stato`)",
        ]
        .join("\n")
    );
    assert_eq!(sql[1], "RENAME TABLE `app`.`ordini` TO `app`.`orders`");
    assert_eq!(
        sql[2],
        "ALTER TABLE `app`.`orders`\n  DROP COLUMN `vecchio`"
    );
}

#[test]
fn operazioni_non_valide_rifiutate() {
    assert!(stmts(json!([])).unwrap_err().contains("no_operations"));
    assert!(
        stmts(json!([{ "op": "truncate", "table": "t" }]))
            .unwrap_err()
            .contains("operation")
    );
    assert!(stmts(json!([{ "op": "add_column", "table": "t", "column": col("x", json!({ "type": "NOPE" })) }])).unwrap_err().contains("type"));
    assert!(
        stmts(json!([{ "op": "add_fk", "table": "t", "fk": { "columns": ["a"], "refTable": "u", "refColumns": ["id"], "onDelete": "EXPLODE" } }]))
            .unwrap_err()
            .contains("fk_action")
    );
    assert!(
        stmts(json!([{ "op": "raw", "sql": "  " }]))
            .unwrap_err()
            .contains("raw_sql")
    );
}

#[test]
fn avvisi_sulle_operazioni_che_possono_perdere_dati() {
    let before = json!({ "tables": { "t": { "columns": [col("a", json!({})), col("b", json!({ "length": 100 }))] } } });
    let w = DIFF.destructive(
        json!([
            { "op": "drop_column", "table": "t", "name": "a" },
            { "op": "modify_column", "table": "t", "name": "b", "column": col("b", json!({ "length": 20 })) },
            { "op": "modify_column", "table": "t", "name": "a", "column": col("a", json!({ "length": 80 })) },
            { "op": "add_column", "table": "t", "column": col("c", json!({})) },
            { "op": "drop_table", "table": "t" },
        ])
        .as_array()
        .unwrap(),
        Some(&before),
    );
    let got: Vec<Value> = w.iter().map(|x| json!([x["index"], x["key"]])).collect();
    assert_eq!(
        got,
        [
            json!([0, "drop_column"]),
            json!([1, "modify_column"]),
            json!([4, "drop_table"])
        ]
    );
}

#[test]
fn nome_proposto_tabella_e_operazione() {
    let name = |l: Value| DIFF.propose_name(l.as_array().unwrap());
    assert_eq!(
        name(json!([{ "op": "create_table", "table": "Ordini", "definition": {} }])),
        json!({ "table": "ordini", "operation": "create" })
    );
    assert_eq!(
        name(
            json!([{ "op": "add_column", "table": "orders", "column": col("Status", json!({})) }])
        ),
        json!({ "table": "orders", "operation": "add_status" })
    );
    assert_eq!(
        name(json!([{ "op": "drop_index", "table": "orders", "name": "ix_a" }])),
        json!({ "table": "orders", "operation": "drop_index_ix_a" })
    );
    assert_eq!(
        name(
            json!([{ "op": "add_column", "table": "orders", "column": col("a", json!({})) }, { "op": "drop_column", "table": "orders", "name": "b" }])
        ),
        json!({ "table": "orders", "operation": "alter" })
    );
    assert_eq!(
        name(json!([{ "op": "raw", "table": "orders", "sql": "x", "operation": "add_status" }])),
        json!({ "table": "orders", "operation": "add_status" })
    );
}

#[test]
fn confronto_tra_schemi_ordine_e_rinomine_ambigue() {
    let int = |n: &str| {
        col(
            n,
            json!({ "type": "INT", "length": null, "nullable": false }),
        )
    };
    let clienti =
        json!({ "columns": [int("id")], "primaryKey": ["id"], "indexes": [], "foreignKeys": [] });
    let from = json!({ "tables": {
        "clienti": clienti,
        "ordini": {
            "columns": [int("id"), col("vecchio", json!({})), col("note", json!({}))],
            "primaryKey": ["id"], "indexes": [{ "name": "ix_note", "columns": ["note"], "unique": false }],
            "foreignKeys": [{ "name": "fk_c", "columns": ["note"], "refTable": "clienti", "refColumns": ["id"] }],
        },
        "obsoleta": { "columns": [col("x", json!({}))], "primaryKey": [], "indexes": [], "foreignKeys": [] },
    } });
    let to = json!({ "tables": {
        "clienti": clienti,
        "ordini": { "columns": [int("id"), col("nuovo", json!({})), col("note", json!({ "length": 200 }))], "primaryKey": ["id"], "indexes": [], "foreignKeys": [] },
        "righe": {
            "columns": [int("id"), col("ordine_id", json!({ "type": "INT", "length": null }))], "primaryKey": ["id"], "indexes": [],
            "foreignKeys": [{ "name": "fk_o", "columns": ["ordine_id"], "refTable": "ordini", "refColumns": ["id"] }],
        },
    } });
    let d = DIFF.diff(Some(&from), Some(&to), None);
    assert_eq!(
        d["ambiguous"],
        json!([{ "table": "ordini", "column": "nuovo", "candidates": ["vecchio"] }])
    );
    let list: Vec<String> = d["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            format!(
                "{}:{}",
                o["op"].as_str().unwrap(),
                o["table"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        list,
        [
            "drop_fk:ordini",
            "drop_index:ordini",
            "drop_column:ordini",
            "add_column:ordini",
            "modify_column:ordini",
            "drop_table:obsoleta",
            "create_table:righe",
            "add_fk:righe",
        ]
    );
    let renamed = DIFF.diff(
        Some(&from),
        Some(&to),
        Some(&json!({ "ordini.nuovo": "vecchio" })),
    );
    assert_eq!(renamed["ambiguous"], json!([]));
    let ops = renamed["ops"].as_array().unwrap();
    assert!(ops.iter().any(|o| o["op"] == "modify_column"
        && o["name"] == "vecchio"
        && o["column"]["name"] == "nuovo"));
    assert!(!ops.iter().any(|o| o["op"] == "drop_column"));
    let abc = |l: [&str; 3]| json!({ "tables": { "t": { "columns": l.iter().map(|n| col(n, json!({}))).collect::<Vec<_>>() } } });
    let moved = DIFF.diff(
        Some(&abc(["a", "b", "c"])),
        Some(&abc(["a", "c", "b"])),
        None,
    );
    let got: Vec<Value> = moved["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| json!([o["op"], o["name"], o["after"]]))
        .collect();
    assert_eq!(got, [json!(["modify_column", "b", "c"])]);
    let d2 = DIFF.diff(
        Some(&json!({ "tables": { "t": { "columns": [col("a", json!({})), col("b", json!({}))] } } })),
        Some(&json!({ "tables": { "t": { "columns": [col("z", json!({})), col("a", json!({})), col("nuova", json!({}))] } } })),
        Some(&json!({ "t.z": "b" })),
    );
    let sql = stmts(d2["ops"].clone()).unwrap();
    assert_eq!(sql.len(), 3, "{}", sql.join("\n"));
    assert!(sql[0].contains("CHANGE COLUMN `b` `z`"));
    assert_eq!(DIFF.diff(Some(&to), Some(&to), None)["ops"], json!([]));
    let tables = json!({ "a": { "foreignKeys": [{ "refTable": "b" }] }, "b": {} });
    assert_eq!(
        SchemaDiff::order_by_foreign_keys(
            vec!["b".into(), "a".into()],
            tables.as_object().unwrap()
        ),
        ["b", "a"]
    );
}

#[test]
fn valori_di_enum_dal_tipo_della_colonna() {
    assert_eq!(enum_values("enum('a','b''c','d,e')"), ["a", "b'c", "d,e"]);
}
