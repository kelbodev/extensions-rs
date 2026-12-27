//! Coltellino: tutto il lavoro è nel browser; il backend dà solo l'accesso ai token in memoria
//! delle utenze dell'HTTP client (servizi `tokens` e `token` di http-client, dipendenza
//! facoltativa). L'elenco non contiene i valori; un valore si legge solo con il vault sbloccato
//! (423 altrimenti, dall'HTTP client).
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use std::sync::Arc;

struct Toolbox {
    ctx: Arc<dyn Ctx>,
}

impl Toolbox {
    fn http(&self) -> bool {
        self.ctx.require("http-client")
    }
}

impl Extension for Toolbox {
    fn handlers(&self) -> &'static [&'static str] {
        &["httpTokens", "httpToken"]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            "httpTokens" => {
                if !self.http() {
                    return Ok(json!({ "available": false, "tokens": [] }));
                }
                let tokens = self.ctx.service_call("http-client", "tokens", &[])?;
                Ok(json!({ "available": true, "tokens": tokens }))
            }
            "httpToken" => {
                if !self.http() {
                    return Err(Error::new(404, "http_missing", json!({})));
                }
                let param = |k: &str| req.params.get(k).cloned().unwrap_or_default();
                let (section, user) = (param("section"), param("user"));
                if !KEY_RE.is_match(&section) || !KEY_RE.is_match(&user) {
                    return Err(Error::new(400, "token_not_found", json!({})));
                }
                let t = self.ctx.service_call(
                    "http-client",
                    "token",
                    &[json!(section), json!(user)],
                )?;
                if t.is_null() {
                    return Err(Error::new(404, "token_not_found", json!({})));
                }
                Ok(t)
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Toolbox { ctx }))
}
