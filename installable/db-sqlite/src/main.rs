//! db-sqlite (Kelbo 3): il motore SQLite della sezione Database (capacità `db-engine`, id
//! `sqlite`), servito da questo eseguibile attraverso il core a db-client. Riscrittura in Rust di
//! `server.js`, `engine.js`, `sql.js` e `ddl.js` (1.0.0): stesse risposte, stessi errori.

#![allow(clippy::result_large_err)]

mod ddl;
mod engine;
mod sql;

use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value};
use kelbo_ext_db_client::served::Served;
use std::sync::Arc;

struct DbSqlite {
    engine: Served,
}

impl Extension for DbSqlite {
    fn handlers(&self) -> &'static [&'static str] {
        &[]
    }
    fn route(&self, handler: &str, _req: &Request) -> Result<Value> {
        Err(Error::internal(format!("gestore sconosciuto: {handler}")))
    }
    fn serves_providers(&self) -> bool {
        true
    }
    fn served_invoke(&self, handler: &str, request: &Value) -> Result<Value> {
        if handler != "sqlite" {
            return Ok(serde_json::json!({ "missing": true }));
        }
        self.engine.invoke(request)
    }
    fn served_handle(&self, _handler: &str, op: &str, handle: u64) -> Result<Value> {
        self.engine.handle(op, handle)
    }
}

fn main() {
    kelbo_ext_process::run(|_ctx: Arc<dyn Ctx>| {
        Box::new(DbSqlite {
            engine: Served::new(Arc::new(engine::SqliteEngine)),
        })
    })
}
