//! db-mssql (Kelbo 3): il motore Microsoft SQL Server della sezione Database (capacità
//! `db-engine`, id `mssql`), servito da questo eseguibile attraverso il core a db-client.
//! Riscrittura in Rust di `server.js`, `engine.js`, `sql.js`, `ddl.js` e `introspect.js`
//! (1.0.0), con un client del protocollo TDS al posto di `mssql` e tedious: stesse risposte,
//! stessi errori.

#![allow(clippy::result_large_err)]

mod codepages;
mod ddl;
mod engine;
mod introspect;
mod sql;
mod tds;
mod types;

use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value};
use kelbo_ext_db_client::served::Served;
use std::sync::Arc;

struct DbMssql {
    engine: Served,
}

impl Extension for DbMssql {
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
        if handler != "mssql" {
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
        Box::new(DbMssql {
            engine: Served::new(Arc::new(engine::MssqlEngine)),
        })
    })
}
