//! Coltellino: JWT, JSON, confronto, codifiche, hash e generatori calcolati qui (`native.rs`)
//! per l'interfaccia nativa, e l'accesso ai token in memoria delle utenze dell'HTTP client (servizi `tokens` e `token` di http-client, dipendenza
//! facoltativa). L'elenco non contiene i valori; un valore si legge solo con il vault sbloccato
//! (423 altrimenti, dall'HTTP client).
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, json};
use std::sync::Arc;

mod codec;
mod diff;
mod jwt;
mod native;

struct Toolbox {
    ctx: Arc<dyn Ctx>,
}

impl Toolbox {
    fn http(&self) -> bool {
        self.ctx.require("http-client")
    }
}

impl Toolbox {
    /// I token in memoria dell'HTTP client come voci della scelta (senza i valori)
    fn native_tokens(&self) -> Value {
        let algs: Vec<Value> = native::SIGN_ALGS
            .iter()
            .map(|a| json!({ "value": a, "label": a }))
            .collect();
        if !self.http() {
            return json!({ "available": false, "options": [], "algs": algs });
        }
        let list = self
            .ctx
            .service_call("http-client", "tokens", &[])
            .unwrap_or(Value::Null);
        let options: Vec<Value> = list
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|t| t["hasToken"].as_bool().unwrap_or(false))
            .map(|t| {
                let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
                let expired = if t["expired"].as_bool().unwrap_or(false) {
                    " ⌛"
                } else {
                    ""
                };
                json!({ "value": format!("{}/{}", s("section"), s("user")),
                    "label": format!("{} · {}{expired}", s("sectionLabel"), s("userLabel")) })
            })
            .collect();
        json!({ "available": true, "has": !options.is_empty(), "options": options, "algs": algs })
    }

    /// Il token di un'utenza nel campo JWT (vault bloccato: 423 dall'HTTP client)
    fn native_http_token(&self, req: &Request) -> Result<Value> {
        let value = kelbo_ext::js::string_or_empty(req.body.get("value"));
        let (section, user) = value.split_once('/').unwrap_or(("", ""));
        let mut r = req.clone();
        r.params.insert("section".into(), section.into());
        r.params.insert("user".into(), user.into());
        let t = self.route("httpToken", &r)?;
        Ok(json!({ "ok": true, "ui": { "set": {
            "jwt": t["token"], "httpPick": "", "jwtVerify": Value::Null,
            "jwtSource": format!("{} · {}", t["sectionLabel"].as_str().or(t["section"].as_str()).unwrap_or(section),
                t["userLabel"].as_str().or(t["user"].as_str()).unwrap_or(user)) } } }))
    }
}

impl Extension for Toolbox {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "httpTokens",
            "httpToken",
            "nativeJwt",
            "nativeJson",
            "nativeDiff",
            "nativeCodec",
            "nativeHash",
            "nativeTime",
            "nativeTokens",
            "nativeOp",
        ]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            "nativeJwt" => Ok(native::jwt_view(req)),
            "nativeJson" => Ok(native::json_view(req)),
            "nativeDiff" => Ok(native::diff_view(req)),
            "nativeCodec" => Ok(native::codec_view(req)),
            "nativeHash" => Ok(native::hash_view(req)),
            "nativeTime" => Ok(native::time_view(req)),
            "nativeTokens" => Ok(self.native_tokens()),
            "nativeOp" if req.param("op") == "httpToken" => self.native_http_token(req),
            "nativeOp" => native::op(req),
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
