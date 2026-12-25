//! Il contratto `db-engine` in Rust (`engine.md`): ciò che dipende dal database lo fa il motore.
//! [`Engine`] è senza stato (descrizione, testo SQL, DML e DDL generati); [`Pool`] sono le
//! connessioni di una connessione e un database; [`Session`] una connessione presa per più
//! istruzioni di fila. Un motore in Rust offre il suo oggetto come `Arc<dyn Engine>` dentro il
//! provider (`provider_object`); per quelli in JavaScript c'è [`crate::jsengine`].

use crate::jsval::js_stringify;
use kelbo_ext::Error;
use serde_json::{Map, Value};
use std::sync::Arc;

/// Errore di un motore: del database (`{ message, code }`, risposta `db-client.database`), di
/// definizione (`DdlError`, risposta `ddl_<key>`) o già con il suo codice
#[derive(Debug, Clone)]
pub enum EngineError {
    Db {
        message: String,
        code: Option<String>,
    },
    Ddl {
        key: String,
        params: Value,
    },
    /// Errore con chiave senza stato HTTP (`e.key && !e.status`: errori del vault)
    Keyed {
        key: String,
        params: Value,
    },
    Api(Error),
}

impl From<Error> for EngineError {
    fn from(e: Error) -> Self {
        EngineError::Api(e)
    }
}

pub type EResult<T> = std::result::Result<T, EngineError>;

/// Valore grezzo di una cella come lo dà il driver: un valore JSON (testo, numero, null, oggetti
/// e array delle colonne JSON) o dei byte (binari)
#[derive(Debug, Clone, PartialEq)]
pub enum Raw {
    Value(Value),
    Bytes(Vec<u8>),
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Raw {
    /// Valore pronto per il JSON (`cell` di server.js): binari in esadecimale troncato a 64
    /// byte, oggetti e array come testo JSON
    pub fn cell(&self) -> Value {
        match self {
            Raw::Bytes(b) if b.len() <= 64 => Value::String(format!("0x{}", hex(b))),
            Raw::Bytes(b) => Value::String(format!("0x{}… ({} byte)", hex(&b[..64]), b.len())),
            Raw::Value(v @ (Value::Object(_) | Value::Array(_))) => Value::String(js_stringify(v)),
            Raw::Value(v) => v.clone(),
        }
    }

    /// Valore nei file di export (`exportValue`): binari in esadecimale interi
    pub fn export(&self) -> Value {
        match self {
            Raw::Bytes(b) => Value::String(format!("0x{}", hex(b))),
            other => other.cell(),
        }
    }
}

/// Risultato di una lettura con parametri: nomi delle colonne e righe come array
#[derive(Debug, Clone, Default)]
pub struct Rows {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<Raw>>,
}

impl Rows {
    /// Le righe come oggetti (le colonne con lo stesso nome: vale l'ultima, al posto della prima)
    pub fn objects(&self) -> Vec<Map<String, Value>> {
        self.rows
            .iter()
            .map(|r| {
                let mut m = Map::new();
                for (f, v) in self.fields.iter().zip(r) {
                    m.insert(
                        f.clone(),
                        match v {
                            Raw::Value(v) => v.clone(),
                            b => b.cell(),
                        },
                    );
                }
                m
            })
            .collect()
    }
}

/// Un elemento dello stream dell'export
#[derive(Debug, Clone)]
pub enum StreamItem {
    Fields(Vec<String>),
    Row(Vec<Raw>),
}

/// Le connessioni di una connessione salvata e un database (`createPool`)
pub trait Pool: Send + Sync {
    fn close(&self);
    /// Una connessione per più istruzioni di fila (rilasciata quando la sessione si chiude)
    fn acquire(&self) -> EResult<Box<dyn Session>>;
    /// Lettura con segnaposto `?`
    fn query(&self, sql: &str, params: &[Value]) -> EResult<Rows>;
    /// Un'istruzione dell'utente, righe fino a `limit` (`{ kind: 'rows' | 'result', … }`);
    /// `read_only`: in una transazione di sola lettura annullata alla fine
    fn execute(&self, sql: &str, limit: usize, read_only: bool) -> EResult<Value>;
    /// Tutte o nessuna: righe toccate in totale
    fn transaction(&self, statements: &[String]) -> EResult<f64>;
    /// Righe per l'export: prima le colonne, poi una riga alla volta; `sink` false = basta
    fn stream(
        &self,
        sql: &str,
        params: &[Value],
        sink: &mut dyn FnMut(StreamItem) -> bool,
    ) -> EResult<()>;
    fn list_databases(&self, read_only: bool) -> EResult<Vec<Value>>;
    fn list_tables(&self, db: &str) -> EResult<Vec<Value>>;
    fn columns(&self, db: &str, table: &str) -> EResult<Vec<Value>>;
    /// `{ columns, indexes, foreignKeys }` o null se la tabella non c'è
    fn table_info(&self, db: &str, table: &str) -> EResult<Value>;
    fn create_table_text(&self, db: &str, table: &str) -> EResult<String>;
    /// Il modello del designer: `{ tables: { <nome>: … } }`
    fn introspect(&self, db: &str, tables: Option<&[String]>) -> EResult<Value>;
}

/// Una connessione presa dal pool (`acquire`): la si rilascia lasciandola andare
pub trait Session: Send {
    fn execute(&mut self, sql: &str, limit: usize) -> EResult<Value>;
}

/// Un motore (`instance.providers[handler]` con la capacità `db-engine`)
pub trait Engine: Send + Sync {
    /// `{ name, version }` del driver, o null
    fn driver(&self) -> Value;
    /// `{ fields, defaultPort, tunnel, options? }`
    fn connection(&self) -> Value;
    /// `{ quote, keywords, schemas, ddl, snippets }`
    fn dialect(&self) -> Value;
    /// Motori con schemi: lo schema aperto per primo
    fn default_schema(&self, _conn: &Value) -> EResult<Option<String>> {
        Ok(None)
    }
    fn create_pool(&self, options: &Value, read_only: bool) -> EResult<Arc<dyn Pool>>;
    /// `{ version, user, db }`
    fn test(&self, options: &Value) -> EResult<Value>;

    fn classify(&self, sql: Option<&Value>) -> EResult<Value>;
    /// `[{ sql, start }]`
    fn split_statements(&self, sql: &str) -> EResult<Vec<Value>>;
    /// `{ table, operation }` o null
    fn schema_change(&self, sql: &str) -> EResult<Value>;
    fn describe_params(&self, sql: &str) -> EResult<Vec<Value>>;
    /// `{ sql }` o `{ missing }`
    fn bind_params(&self, sql: &str, values: &Map<String, Value>) -> EResult<Value>;
    /// `{ sql, limit }` o null
    fn count_query(&self, sql: &str) -> EResult<Value>;
    fn quote_id(&self, name: &str) -> EResult<String>;
    fn qualify(&self, db: &str, table: &str) -> EResult<String>;
    fn escape(&self, v: &Value) -> EResult<String>;
    /// Valore di una cella in un file SQL
    fn literal(&self, v: &Raw) -> EResult<String>;
    fn format(&self, template: &str, params: &[Value]) -> EResult<String>;
    fn as_text(&self, column: &str) -> EResult<String>;
    /// L'intera espressione di ricerca di una colonna con un `?` (Oracle), se il motore la dà
    fn search(&self, _column: &str) -> EResult<Option<String>> {
        Ok(None)
    }
    /// Operatore della ricerca quando LIKE distingue le maiuscole (`ILIKE`)
    fn like_operator(&self) -> EResult<Option<String>> {
        Ok(None)
    }
    /// `{ sql, params }` di una pagina di una SELECT
    fn page(
        &self,
        sql: &str,
        params: &[Value],
        limit: usize,
        offset: usize,
    ) -> EResult<(String, Vec<Value>)>;

    fn dml_insert(&self, from: &str, values: &Map<String, Value>) -> EResult<String>;
    fn dml_update(
        &self,
        from: &str,
        values: &Map<String, Value>,
        key: &Map<String, Value>,
    ) -> EResult<String>;
    fn dml_delete(&self, from: &str, key: &Map<String, Value>) -> EResult<String>;
    fn dml_delete_many(&self, from: &str, pk: &[String], keys: &[Value]) -> EResult<String>;

    fn create_table_sql(&self, db: &str, definition: Option<&Value>) -> EResult<String>;
    fn schema_statements(&self, db: &str, operations: Option<&Value>) -> EResult<Vec<String>>;
    /// `{ ops, ambiguous }`
    fn schema_diff(&self, from: &Value, to: &Value, renames: &Value) -> EResult<Value>;
    fn schema_destructive(&self, operations: &Value, before: &Value) -> EResult<Value>;
    /// `{ table, operation }`
    fn schema_propose_name(&self, operations: &Value) -> EResult<Value>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn celle_come_server_js() {
        assert_eq!(Raw::Bytes(vec![0, 255]).cell(), json!("0x00ff"));
        let long = Raw::Bytes(vec![1; 70]);
        assert_eq!(
            long.cell().as_str().unwrap().len(),
            2 + 128 + " (70 byte)".len() + "…".len()
        );
        assert_eq!(long.export().as_str().unwrap().len(), 2 + 140);
        assert_eq!(
            Raw::Value(json!({"b": 1.5, "a": [1]})).cell(),
            json!(r#"{"b":1.5,"a":[1]}"#)
        );
        assert_eq!(Raw::Value(json!(3)).cell(), json!(3));
    }
}
