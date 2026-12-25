//! Numerazione, nomi, cartelle e scrittura delle migration (dai test unitari di db-migrations.test.js)
use kelbo_ext_db_client::migrations::*;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "kelbo-mig-{name}-{}-{}",
        std::process::id(),
        kelbo_ext::now_ms()
    ));
    fs::create_dir_all(&d).unwrap();
    d
}

fn names(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| s.to_string()).collect()
}

#[test]
fn numerazione_numero_attuale_larghezza_fuori_formato_duplicati() {
    assert_eq!(
        scan(&[]),
        json!({ "files": [], "ignored": [], "current": 0, "width": 3, "duplicates": [] })
    );
    let s = scan(&names(&[
        "001_users_create.sql",
        "002_users_add_email.sql",
        "010_orders_create.sql",
        "note.md",
        "schema.sql",
        "7_x.sql",
        "010_orders_drop.sql",
    ]));
    assert_eq!(s["current"], 10);
    assert_eq!(s["width"], 3);
    assert_eq!(s["ignored"], json!(["schema.sql"]));
    assert_eq!(s["duplicates"], json!([10]));
    assert_eq!(s["files"][0]["name"], "001_users_create.sql");
    let seven = s["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "7_x.sql")
        .unwrap();
    assert_eq!(seven["number"], 7);
    assert_eq!(scan(&names(&["0999_a_b.sql", "1000_a_b.sql"]))["width"], 4);
    assert_eq!(pad(1.0, 3), "001");
    assert_eq!(pad(1000.0, 3), "1000");
}

#[test]
fn nome_del_file_slug_di_tabella_e_operazione() {
    assert_eq!(
        file_name(12.0, 3, Some(&json!("Ordini")), Some(&json!("add status"))).unwrap(),
        "012_ordini_add_status.sql"
    );
    assert_eq!(
        file_name(1.0, 4, Some(&json!("user-roles")), Some(&json!("create"))).unwrap(),
        "0001_user_roles_create.sql"
    );
    assert!(file_name(1.0, 3, Some(&json!("!!!")), Some(&json!("create"))).is_err());
    assert!(file_name(1.0, 3, Some(&json!("users")), Some(&json!(""))).is_err());
}

#[cfg(unix)]
#[test]
fn cartelle_solo_dentro_il_repository() {
    let root = tmp("root");
    let outside = tmp("fuori");
    fs::create_dir_all(root.join("db/migrations")).unwrap();
    fs::create_dir(root.join("node_modules")).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("fuori")).unwrap();
    for bad in ["..", "../x", "/etc", "db/../..", ".git", "db//x", "a\\b"] {
        assert!(!is_valid_dir(bad), "{bad}");
    }
    assert!(
        resolve_inside(&root, "fuori").is_none(),
        "link che esce dal repository"
    );
    assert_eq!(list_folders(&root, "").unwrap()["folders"], json!(["db"]));
    assert_eq!(
        list_folders(&root, "db").unwrap()["folders"],
        json!(["migrations"])
    );
    assert_eq!(
        create_folder(&root, "db", Some(&json!("seeds"))).unwrap(),
        "db/seeds"
    );
    assert_eq!(
        create_folder(&root, "db", Some(&json!("seeds")))
            .unwrap_err()
            .key,
        "folder_exists"
    );
    assert_eq!(
        create_folder(&root, "db", Some(&json!("..")))
            .unwrap_err()
            .key,
        "folder_name_invalid"
    );
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&outside).ok();
}

#[test]
fn scrittura_mai_sovrascrivere_contenuto_con_intestazione() {
    let dir = tmp("write");
    write_exclusive(&dir, "001_a_create.sql", "uno")
        .ok()
        .unwrap();
    match write_exclusive(&dir, "001_a_create.sql", "due") {
        Err(WriteError::Migration(e)) => assert_eq!(e.key, "file_exists"),
        _ => panic!("sovrascritto"),
    }
    assert_eq!(
        fs::read_to_string(dir.join("001_a_create.sql")).unwrap(),
        "uno"
    );
    let left: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["001_a_create.sql"], "nessun file temporaneo rimasto");
    fs::remove_dir_all(&dir).ok();
    let content = migration_content(
        "002_a_alter.sql",
        "Locale",
        Some("`app`"),
        "2026-01-02T03:04:05.000Z",
        &names(&[
            "ALTER TABLE `app`.`a` ADD b INT",
            "CREATE INDEX i ON `app`.`a` (b)",
        ]),
    );
    assert_eq!(
        content,
        "-- 002_a_alter.sql\n-- Kelbo · Locale · 2026-01-02T03:04:05.000Z\n\nALTER TABLE `a` ADD b INT;\n\nCREATE INDEX i ON `a` (b);\n"
    );
    assert_eq!(
        unqualify(
            "ALTER TABLE `app`.`o` ADD CONSTRAINT f FOREIGN KEY (c) REFERENCES `app`.`c` (id), COMMENT = 'da `app`.`o` a ''x'''",
            Some("`app`")
        ),
        "ALTER TABLE `o` ADD CONSTRAINT f FOREIGN KEY (c) REFERENCES `c` (id), COMMENT = 'da `app`.`o` a ''x'''"
    );
    assert_eq!(
        unqualify("RENAME TABLE `app`.`a` TO `app`.`b`", Some("`app`")),
        "RENAME TABLE `a` TO `b`"
    );
    assert_eq!(
        unqualify(
            "ALTER TABLE \"public\".\"t\" ADD \"x\" int",
            Some("\"public\"")
        ),
        "ALTER TABLE \"t\" ADD \"x\" int"
    );
    assert_eq!(
        unqualify("ALTER TABLE [dbo].[t] ADD [x] int", Some("[dbo]")),
        "ALTER TABLE [t] ADD [x] int"
    );
    assert_eq!(
        unqualify("ALTER TABLE `apps`.`t`", Some("`app`")),
        "ALTER TABLE `apps`.`t`",
        "solo il nome esatto"
    );
}
