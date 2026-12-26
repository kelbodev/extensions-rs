//! Calcolatrice (Kelbo 3): espressioni con parentesi, potenze, funzioni, esadecimale e binario,
//! cronologia nella cartella dati dell'estensione. Il calcolo è quello della 1.1.0 (view.js),
//! con le stesse regole e gli stessi errori; la sezione nativa (ui.json) chiama queste rotte.
#![allow(clippy::result_large_err)]
use kelbo_ext::{Ctx, Error, Extension, Request, Result, Value, js, json};
use std::sync::{Arc, Mutex};

const HISTORY_MAX: usize = 50;
const MAX_EXPR: usize = 2000;

/// Un errore del calcolo: il nome nel catalogo (`errors.<nome>`) e i suoi parametri
#[derive(Debug, PartialEq)]
struct CalcError(&'static str, Value);

fn fail<T>(name: &'static str) -> std::result::Result<T, CalcError> {
    Err(CalcError(name, json!({})))
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Op(char),
}

fn tokenize(text: &str) -> std::result::Result<Vec<Tok>, CalcError> {
    let c: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
            continue;
        }
        let ch = c[i];
        let lower = |j: usize| c.get(j).map(|x| x.to_ascii_lowercase());
        if ch == '0'
            && lower(i + 1) == Some('x')
            && c.get(i + 2).is_some_and(|x| x.is_ascii_hexdigit())
        {
            let mut j = i + 2;
            while c.get(j).is_some_and(|x| x.is_ascii_hexdigit()) {
                j += 1;
            }
            let s: String = c[i + 2..j].iter().collect();
            out.push(Tok::Num(
                u128::from_str_radix(&s, 16)
                    .map(|n| n as f64)
                    .unwrap_or(f64::INFINITY),
            ));
            i = j;
        } else if ch == '0'
            && lower(i + 1) == Some('b')
            && c.get(i + 2).is_some_and(|x| *x == '0' || *x == '1')
        {
            let mut j = i + 2;
            while c.get(j).is_some_and(|x| *x == '0' || *x == '1') {
                j += 1;
            }
            let s: String = c[i + 2..j].iter().collect();
            out.push(Tok::Num(
                u128::from_str_radix(&s, 2)
                    .map(|n| n as f64)
                    .unwrap_or(f64::INFINITY),
            ));
            i = j;
        } else if ch.is_ascii_digit()
            || (ch == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let mut j = i;
            while c.get(j).is_some_and(char::is_ascii_digit) {
                j += 1;
            }
            if c.get(j) == Some(&'.') {
                j += 1;
                while c.get(j).is_some_and(char::is_ascii_digit) {
                    j += 1;
                }
            }
            // esponente: e[+-]?cifre
            if lower(j) == Some('e') {
                let mut k = j + 1;
                if matches!(c.get(k), Some('+') | Some('-')) {
                    k += 1;
                }
                if c.get(k).is_some_and(char::is_ascii_digit) {
                    while c.get(k).is_some_and(char::is_ascii_digit) {
                        k += 1;
                    }
                    j = k;
                }
            }
            let s: String = c[i..j].iter().collect();
            out.push(Tok::Num(s.parse().unwrap_or(f64::NAN)));
            i = j;
        } else if ch.is_ascii_alphabetic() {
            let mut j = i;
            while c.get(j).is_some_and(char::is_ascii_alphabetic) {
                j += 1;
            }
            out.push(Tok::Name(
                c[i..j].iter().collect::<String>().to_ascii_lowercase(),
            ));
            i = j;
        } else {
            let op = match ch {
                '×' => '*',
                '÷' => '/',
                '−' | '–' => '-',
                '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')' => ch,
                _ => return fail("syntax"),
            };
            out.push(Tok::Op(op));
            i += 1;
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn is_op(&self, o: char) -> bool {
        self.t.get(self.pos) == Some(&Tok::Op(o))
    }
    fn expect(&mut self, o: char) -> std::result::Result<(), CalcError> {
        if !self.is_op(o) {
            return fail(if o == ')' { "paren" } else { "syntax" });
        }
        self.pos += 1;
        Ok(())
    }
    fn expr(&mut self) -> std::result::Result<f64, CalcError> {
        let mut v = self.term()?;
        while self.is_op('+') || self.is_op('-') {
            let plus = self.is_op('+');
            self.pos += 1;
            let r = self.term()?;
            v = if plus { v + r } else { v - r };
        }
        Ok(v)
    }
    fn term(&mut self) -> std::result::Result<f64, CalcError> {
        let mut v = self.unary()?;
        while self.is_op('*') || self.is_op('/') || self.is_op('%') {
            let Tok::Op(op) = self.t[self.pos] else {
                unreachable!()
            };
            self.pos += 1;
            let r = self.unary()?;
            if op != '*' && r == 0.0 {
                return fail("divZero");
            }
            v = match op {
                '*' => v * r,
                '/' => v / r,
                _ => v % r,
            };
        }
        Ok(v)
    }
    fn unary(&mut self) -> std::result::Result<f64, CalcError> {
        if self.is_op('-') {
            self.pos += 1;
            return Ok(-self.unary()?);
        }
        if self.is_op('+') {
            self.pos += 1;
            return self.unary();
        }
        self.power()
    }
    fn power(&mut self) -> std::result::Result<f64, CalcError> {
        let base = self.primary()?;
        if self.is_op('^') {
            self.pos += 1;
            return Ok(base.powf(self.unary()?));
        }
        Ok(base)
    }
    fn primary(&mut self) -> std::result::Result<f64, CalcError> {
        match self.t.get(self.pos).cloned() {
            None => fail("syntax"),
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(n)
            }
            Some(Tok::Name(name)) => {
                self.pos += 1;
                let f: Option<fn(f64) -> f64> = match name.as_str() {
                    "sqrt" => Some(f64::sqrt),
                    "abs" => Some(f64::abs),
                    // Math.round: la metà va verso +∞
                    "round" => Some(|x: f64| (x + 0.5).floor()),
                    "floor" => Some(f64::floor),
                    "ceil" => Some(f64::ceil),
                    "ln" => Some(f64::ln),
                    "log" => Some(f64::log10),
                    "sin" => Some(f64::sin),
                    "cos" => Some(f64::cos),
                    "tan" => Some(f64::tan),
                    _ => None,
                };
                if let Some(f) = f {
                    self.expect('(')?;
                    let v = self.expr()?;
                    self.expect(')')?;
                    return Ok(f(v));
                }
                match name.as_str() {
                    "pi" => Ok(std::f64::consts::PI),
                    "e" => Ok(std::f64::consts::E),
                    _ => Err(CalcError("unknown", json!({ "name": name }))),
                }
            }
            Some(Tok::Op('(')) => {
                self.pos += 1;
                let v = self.expr()?;
                self.expect(')')?;
                Ok(v)
            }
            Some(Tok::Op(')')) => fail("paren"),
            Some(_) => fail("syntax"),
        }
    }
}

/// Il valore di un'espressione (`None` se è vuota)
fn evaluate(text: &str) -> std::result::Result<Option<f64>, CalcError> {
    let t = tokenize(text)?;
    if t.is_empty() {
        return Ok(None);
    }
    let mut p = Parser { t, pos: 0 };
    let v = p.expr()?;
    if p.pos < p.t.len() {
        return fail(if p.is_op(')') { "paren" } else { "syntax" });
    }
    if !v.is_finite() {
        return fail("range");
    }
    Ok(Some(v))
}

/// `String(n)` di JavaScript
fn js_number(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-6..1e21).contains(&a) {
        let s = format!("{v:e}");
        match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        }
    } else {
        format!("{v}")
    }
}

/// Il risultato come testo riusabile, senza i residui della virgola mobile (0.1 + 0.2 → 0.3)
fn format_result(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let p: f64 = format!("{v:.14e}").parse().unwrap_or(v);
    js_number(if p == 0.0 { 0.0 } else { p })
}

/// Esadecimale e binario di un intero (col segno davanti), il binario a gruppi di 4 cifre
fn radixes(v: f64) -> Option<(String, String)> {
    if v.fract() != 0.0 || v.abs() > 9_007_199_254_740_991.0 {
        return None;
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let n = v.abs() as u64;
    let bin = format!("{n:b}");
    let grouped: String = bin
        .chars()
        .rev()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .rev()
        .collect();
    Some((format!("{sign}0x{n:X}"), format!("{sign}0b{grouped}")))
}

/// Un tasto premuto sull'espressione: cifre e operatori in fondo, `back` toglie l'ultimo
/// carattere, `clear` svuota, `ans` aggiunge l'ultimo risultato
fn press(expr: &str, key: &str, last: &str) -> String {
    match key {
        "clear" => String::new(),
        "back" => {
            let mut s = expr.trim_end().to_string();
            s.pop();
            s.trim_end().to_string()
        }
        "ans" if last.is_empty() => expr.to_string(),
        "ans" => append_value(expr, last),
        k if ["+", "−", "×", "÷", "%", "^"].contains(&k) => {
            format!("{} {k} ", expr.trim_end()).trim_start().to_string()
        }
        k => format!("{expr}{k}"),
    }
}

/// Un numero in fondo all'espressione: dopo un operatore così com'è, dopo un numero con un `+`
fn append_value(expr: &str, v: &str) -> String {
    let text = expr.trim_end();
    if text.is_empty() {
        return v.trim().to_string();
    }
    if text.ends_with(['-', '+', '*', '/', '%', '^', '(', '×', '÷', '−', '–']) {
        format!("{text} {}", v.trim())
    } else {
        format!("{text} + {}", v.trim())
    }
}

const KEYS: [&str; 23] = [
    "clear", "back", "(", ")", "7", "8", "9", "÷", "4", "5", "6", "×", "1", "2", "3", "−", "0",
    ".", "^", "+", "%", "ans", "equals",
];

struct Calculator {
    ctx: Arc<dyn Ctx>,
    last: Mutex<String>,
}

impl Calculator {
    fn file(&self) -> std::path::PathBuf {
        self.ctx.data_dir().join("history.json")
    }
    fn history(&self) -> Vec<Value> {
        std::fs::read_to_string(self.file())
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|h| h["expr"].is_string() && h["result"].is_string())
            .take(HISTORY_MAX)
            .collect()
    }
    fn save_history(&self, list: &[Value]) -> Result<()> {
        let _ = std::fs::create_dir_all(self.ctx.data_dir());
        std::fs::write(self.file(), Value::Array(list.to_vec()).to_string())
            .map_err(|e| Error::internal(e.to_string()))
    }
    fn expr_of(req: &Request) -> Result<String> {
        let e = js::string_or_empty(req.body.get("expr"));
        if js::length(&e) > MAX_EXPR {
            return Err(Error::new(400, "syntax", json!({})));
        }
        Ok(e)
    }
    /// = : il risultato in cronologia e al posto dell'espressione
    fn equals(&self, expr: &str) -> Result<Value> {
        let v = evaluate(expr).map_err(|CalcError(n, p)| Error::new(400, n, p))?;
        let Some(v) = v else {
            return Ok(json!({ "ok": true, "ui": { "set": { "expr": "" } } }));
        };
        let result = format_result(v);
        let mut h = self.history();
        h.insert(0, json!({ "expr": expr.trim(), "result": result }));
        h.truncate(HISTORY_MAX);
        self.save_history(&h)?;
        *self.last.lock().expect("last") = result.clone();
        Ok(
            json!({ "ok": true, "result": result, "ui": { "set": { "expr": result }, "reload": ["history"] } }),
        )
    }
}

impl Extension for Calculator {
    fn handlers(&self) -> &'static [&'static str] {
        &["eval", "key", "history", "clearHistory"]
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        match handler {
            // il risultato mentre si scrive: decimale, esadecimale, binario o l'errore
            "eval" => {
                let expr = req.query("expr").unwrap_or("");
                if js::length(expr) > MAX_EXPR {
                    return Ok(
                        json!({ "empty": false, "error": { "code": "calculator.syntax", "params": {} } }),
                    );
                }
                Ok(match evaluate(expr) {
                    Ok(None) => json!({ "empty": true, "keys": KEYS }),
                    Ok(Some(v)) => {
                        let dec = format_result(v);
                        let (hex, bin) = radixes(v).unwrap_or_default();
                        json!({ "empty": false, "dec": dec, "hex": hex, "bin": bin, "int": !hex.is_empty() })
                    }
                    Err(CalcError(n, p)) => json!({
                        "empty": false, "error": { "code": format!("calculator.{n}"), "params": p },
                    }),
                })
            }
            "key" => {
                let expr = Self::expr_of(req)?;
                let key = js::string_or_empty(req.body.get("key"));
                if !KEYS.contains(&key.as_str()) {
                    return Err(Error::new(400, "syntax", json!({})));
                }
                if key == "equals" {
                    return self.equals(&expr);
                }
                let last = self.last.lock().expect("last").clone();
                Ok(json!({ "ok": true, "ui": { "set": { "expr": press(&expr, &key, &last) } } }))
            }
            "history" => Ok(json!({ "items": self.history() })),
            "clearHistory" => {
                self.save_history(&[])?;
                Ok(json!({ "ok": true, "ui": { "reload": ["history"] } }))
            }
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| {
        Box::new(Calculator {
            ctx,
            last: Mutex::new(String::new()),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str) -> f64 {
        evaluate(s).unwrap().unwrap()
    }
    fn err(s: &str) -> (&'static str, Value) {
        let CalcError(n, p) = evaluate(s).unwrap_err();
        (n, p)
    }

    #[test]
    fn espressioni() {
        assert_eq!(ev("1 + 2 * 3"), 7.0);
        assert_eq!(ev("(1 + 2) * 3"), 9.0);
        assert_eq!(ev("10 / 4"), 2.5);
        assert_eq!(ev("10 % 4"), 2.0);
        assert_eq!(ev("2 ^ 3 ^ 2"), 512.0);
        assert_eq!(ev("-2 ^ 2"), -4.0);
        assert_eq!(ev("2 ^ -1"), 0.5);
        assert_eq!(ev("5 - -3"), 8.0);
        assert_eq!(ev("12 × 3 ÷ 4 − 1"), 8.0);
        assert_eq!(ev("sqrt(16) + abs(-2)"), 6.0);
        assert_eq!(ev("round(2.5) + floor(1.9) + ceil(1.1)"), 6.0);
        assert_eq!(ev("round(-2.5)"), -2.0);
        assert_eq!(ev("log(1000)"), 3.0);
        assert_eq!(ev("2 * PI"), 2.0 * std::f64::consts::PI);
        assert_eq!(ev("0xff + 0b101"), 260.0);
        assert_eq!(ev("1.5e3 + .5"), 1500.5);
        assert_eq!(evaluate(""), Ok(None));
        assert_eq!(evaluate("   "), Ok(None));
    }

    #[test]
    fn errori() {
        assert_eq!(err("1 +").0, "syntax");
        assert_eq!(err("(1 + 2").0, "paren");
        assert_eq!(err("1 + 2)").0, "paren");
        assert_eq!(err("1 / 0").0, "divZero");
        assert_eq!(err("5 % 0").0, "divZero");
        assert_eq!(err("foo(2)"), ("unknown", json!({ "name": "foo" })));
        assert_eq!(err("10 ^ 400").0, "range");
        assert_eq!(err("1 $ 2").0, "syntax");
        assert_eq!(
            err("constructor"),
            ("unknown", json!({ "name": "constructor" }))
        );
    }

    #[test]
    fn risultati_e_basi() {
        assert_eq!(format_result(ev("0.1 + 0.2")), "0.3");
        assert_eq!(format_result(ev("1 / 3")), "0.333333333333333");
        assert_eq!(format_result(-0.0), "0");
        assert_eq!(format_result(1e21), "1e+21");
        assert_eq!(format_result(1.5e-7), "1.5e-7");
        assert_eq!(format_result(123456789.0), "123456789");
        assert_eq!(radixes(255.0), Some(("0xFF".into(), "0b1111 1111".into())));
        assert_eq!(radixes(-10.0), Some(("-0xA".into(), "-0b1010".into())));
        assert_eq!(radixes(5064.0).unwrap().1, "0b1 0011 1100 1000");
        assert_eq!(radixes(1.5), None);
    }

    #[test]
    fn tasti_e_numeri_aggiunti() {
        assert_eq!(append_value("", "12"), "12");
        assert_eq!(append_value("12", "30"), "12 + 30");
        assert_eq!(append_value("12 * ", "3"), "12 * 3");
        assert_eq!(append_value("(", "-4"), "( -4");
        assert_eq!(press("12", "+", ""), "12 + ");
        assert_eq!(press("12 + ", "3", ""), "12 + 3");
        assert_eq!(press("12 + 3", "back", ""), "12 +");
        assert_eq!(press("12", "clear", ""), "");
        assert_eq!(press("2 ×", "ans", "5"), "2 × 5");
    }
}
