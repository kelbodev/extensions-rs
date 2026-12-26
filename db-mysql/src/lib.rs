#![allow(clippy::result_large_err)]
pub mod ddl;
pub mod engine;
pub mod escape;
pub mod introspect;
pub mod ops;
pub mod proto;
pub mod sql;

use kelbo_ext::{Ctx, Extension};
use kelbo_ext_db_client::engine::Engine;
use std::sync::Arc;

/// db-mysql: nessuna rotta, solo il motore `mysql` della capacità `db-engine`
/// Il motore resta lo stesso oggetto finché l'estensione è caricata: db-client riconosce
/// i propri pool da qui (un oggetto nuovo a ogni richiesta chiudeva i pool di quelle parallele)
struct DbMysql {
    engine: Arc<dyn std::any::Any + Send + Sync>,
}

/// `module.exports = function createDbMysql(ctx)`
pub fn create(_ctx: Arc<dyn Ctx>) -> Box<dyn Extension> {
    let engine: Arc<dyn Engine> = Arc::new(engine::MysqlEngine);
    Box::new(DbMysql {
        engine: Arc::new(engine),
    })
}

impl Extension for DbMysql {
    fn handlers(&self) -> &'static [&'static str] {
        &[]
    }

    fn route(
        &self,
        handler: &str,
        _req: &kelbo_ext::Request,
    ) -> kelbo_ext::Result<serde_json::Value> {
        Err(kelbo_ext::Error::internal(format!(
            "gestore sconosciuto: {handler}"
        )))
    }

    // per db-client: `downcast_ref::<Arc<dyn Engine>>()`
    fn provider_object(&self, handler: &str) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        (handler == "mysql").then(|| self.engine.clone())
    }
}
