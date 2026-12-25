//! Escape dei valori come `sqlstring` (usato da mysql2: `escape`, `escapeId`, `format`)

use kelbo_ext::js;
use serde_json::Value;

/// `SqlString.escapeString`: tra apici, con \0 \b \t \n \r \x1a " ' \ escapati
pub fn escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// `SqlString.escapeId(val)`: tra backtick, con i punti che separano le parti
pub fn escape_id(v: Option<&Value>) -> String {
    match v {
        Some(Value::Array(list)) => list
            .iter()
            .map(|x| escape_id(Some(x)))
            .collect::<Vec<_>>()
            .join(", "),
        other => {
            let s = js::string_or_undefined(other);
            format!("`{}`", s.replace('`', "``").replace('.', "`.`"))
        }
    }
}

/// `SqlString.escape(val)` per valori JSON (niente Date né Buffer)
pub fn escape(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "NULL".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(_)) => js::string(v),
        Some(Value::String(s)) => escape_string(s),
        // arrayToList: gli array annidati diventano (…)
        Some(Value::Array(list)) => list
            .iter()
            .map(|x| match x {
                Value::Array(_) => format!("({})", escape(Some(x))),
                _ => escape(Some(x)),
            })
            .collect::<Vec<_>>()
            .join(", "),
        // objectToValues: `chiave` = valore (le funzioni non arrivano dal JSON)
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, x)| {
                format!(
                    "{} = {}",
                    escape_id(Some(&Value::String(k.clone()))),
                    escape(Some(x))
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// `format(sql, values)` di mysql2 (sql-escaper): `?` → valore, `??` → identificatore, in ordine;
/// i `?` in stringhe, identificatori e commenti restano testo; oggetti → `'[object Object]'`
pub fn format(sql: &str, values: &[Value]) -> String {
    if values.is_empty() {
        return sql.to_string();
    }
    let s: Vec<char> = sql.chars().collect();
    let code: Vec<char> = crate::sql::TEXT.blank(sql).chars().collect();
    let (mut out, mut chunk, mut vi, mut i) = (String::new(), 0usize, 0usize, 0usize);
    while vi < values.len() && i < s.len() {
        if code.get(i) != Some(&'?') {
            i += 1;
            continue;
        }
        let start = i;
        while i < s.len() && s[i] == '?' {
            i += 1;
        }
        let len = i - start;
        if len > 2 {
            continue;
        }
        let v = &values[vi];
        let v = if len == 2 {
            escape_id(Some(v))
        } else if v.is_object() {
            escape_string("[object Object]")
        } else {
            escape(Some(v))
        };
        out.extend(&s[chunk..start]);
        out.push_str(&v);
        chunk = i;
        vi += 1;
    }
    if chunk == 0 {
        return sql.to_string();
    }
    out.extend(&s[chunk..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn come_sqlstring() {
        assert_eq!(
            escape(Some(&json!("a'b\"c\\\n\u{1a}"))),
            r#"'a\'b\"c\\\n\Z'"#
        );
        assert_eq!(
            escape(Some(&json!([1, [2, "x"], null]))),
            "1, (2, 'x'), NULL"
        );
        assert_eq!(
            escape(Some(&json!({"a": 1, "b.c": true}))),
            "`a` = 1, `b`.`c` = true"
        );
        assert_eq!(
            format(
                "SELECT ?? FROM t WHERE a = ? AND b = ??? AND c = ?",
                &[json!("x.y"), json!(1), json!("z")]
            ),
            "SELECT `x`.`y` FROM t WHERE a = 1 AND b = ??? AND c = 'z'"
        );
        assert_eq!(format("a = ?", &[]), "a = ?");
        assert_eq!(format("a", &[json!(1)]), "a");
        assert_eq!(
            format("SELECT '?', `?`, ? -- ?\n", &[json!(1)]),
            "SELECT '?', `?`, 1 -- ?\n"
        );
    }
}
