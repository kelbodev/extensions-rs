//! La sezione nativa di Kelbo 3 (ui.json) e il widget: le bacheche nella sidebar, liste e note
//! della bacheca scelta come schede (nell'ordine della tela: dall'alto, poi da sinistra), le
//! modifiche dai dialog. Le regole restano quelle delle rotte di sempre, chiamate da qui; con il
//! vault bloccato le viste dicono `locked` invece di rispondere 423.

use crate::{GENERAL, Notes};
use kelbo_ext::{Error, Extension, Map, Request, Result, Value, js, json};
use std::collections::HashMap;

const HEX: [(&str, &str); 6] = [
    ("yellow", "#e3b341"),
    ("green", "#3fb950"),
    ("blue", "#58a6ff"),
    ("pink", "#f778ba"),
    ("purple", "#bc8cff"),
    ("gray", "#8b949e"),
];
const WIDGET_NOTES: usize = 3;

fn request(params: &[(&str, &str)], body: Value) -> Request {
    Request {
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        query: HashMap::new(),
        body,
        headers: HashMap::new(),
    }
}

fn s(v: &Value, k: &str) -> String {
    js::string_or_empty(v.get(k))
}

fn int(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn when(iso: &str, lang: &str) -> String {
    kelbo_ext::ms_from_iso(iso)
        .map(|ms| kelbo_ext::time_text(ms, lang, true))
        .unwrap_or_default()
}

fn list_view(l: &Value, lang: &str) -> Value {
    let items = l["items"].as_array().cloned().unwrap_or_default();
    let (done, open): (Vec<&Value>, Vec<&Value>) = items.iter().partition(|i| i["done"] == true);
    let total = items.len();
    let n = open.len();
    let open: Vec<Value> = open
        .iter()
        .enumerate()
        .map(|(i, x)| json!({ "id": x["id"], "text": x["text"], "first": i == 0, "last": i + 1 == n }))
        .collect();
    let done: Vec<Value> = done
        .iter()
        .map(|x| json!({ "id": x["id"], "text": x["text"], "when": when(&s(x, "doneAt"), lang) }))
        .collect();
    json!({
        "id": l["id"], "title": l["title"], "total": total, "hasItems": total > 0,
        "doneCount": done.len(), "hasDone": !done.is_empty(), "allDone": total > 0 && n == 0,
        "pct": if total > 0 { done.len() as f64 / total as f64 } else { 0.0 },
        "open": open, "done": done,
    })
}

fn note_view(n: &Value, lang: &str) -> Value {
    let color = s(n, "color");
    let hex = HEX
        .iter()
        .find(|(c, _)| *c == color)
        .map(|(_, h)| *h)
        .unwrap_or(HEX[0].1);
    let title = s(n, "title");
    let text = s(n, "text");
    let shown = if !title.trim().is_empty() {
        title.clone()
    } else {
        text.lines().next().unwrap_or("").to_string()
    };
    json!({
        "id": n["id"], "title": title, "text": text, "shown": shown, "untitled": shown.trim().is_empty(),
        "color": color, "hex": hex, "updatedAt": n["updatedAt"], "when": when(&s(n, "updatedAt"), lang),
    })
}

/// Le schede nell'ordine della tela: dall'alto, poi da sinistra
fn by_place(mut cards: Vec<Value>) -> Vec<Value> {
    cards.sort_by_key(|c| (int(c, "y") / 100, int(c, "x")));
    cards
}

impl Notes {
    pub(crate) fn native_route(&self, handler: &str, req: &Request) -> Option<Result<Value>> {
        Some(match handler {
            "nativeBoards" => self.native_boards(),
            "nativeBoard" => self.native_board(req),
            "nativeWidget" => self.native_widget(req),
            "nativeOp" => self.native_op(req),
            _ => return None,
        })
    }

    fn unlocked(&self) -> Result<bool> {
        Ok(self.ctx.vault_state()? == "unlocked")
    }

    fn native_boards(&self) -> Result<Value> {
        if !self.unlocked()? {
            return Ok(json!({ "locked": true, "boards": [] }));
        }
        let saved = self.route("listBoards", &request(&[], json!({})))?;
        let counts: HashMap<String, Value> = saved["boards"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|b| (s(b, "board"), b["counts"].clone()))
            .collect();
        let open = |id: &str| counts.get(id).map(|c| int(c, "open")).unwrap_or(0);
        let projects = self.ctx.projects(&[]);
        let mut boards = vec![
            json!({ "id": GENERAL, "general": true, "label": "", "icon": "pin", "open": open(GENERAL) }),
        ];
        for p in &projects {
            let icon = if counts.contains_key(&p.id) {
                "notebook-pen"
            } else {
                "dot"
            };
            boards.push(json!({ "id": p.id, "general": false, "label": p.label, "icon": icon, "open": open(&p.id) }));
        }
        let mut orphans: Vec<&String> = counts
            .keys()
            .filter(|id| *id != GENERAL && !projects.iter().any(|p| &p.id == *id))
            .collect();
        orphans.sort();
        let orphans: Vec<Value> = orphans
            .into_iter()
            .map(|id| json!({ "id": id, "general": false, "label": id, "icon": "triangle-alert", "open": open(id) }))
            .collect();
        Ok(
            json!({ "locked": false, "boards": boards, "orphans": orphans, "hasOrphans": !orphans.is_empty() }),
        )
    }

    fn label_of(&self, board: &str) -> String {
        self.ctx
            .projects(&[])
            .into_iter()
            .find(|p| p.id == board)
            .map(|p| p.label)
            .unwrap_or_else(|| board.to_string())
    }

    fn native_board(&self, req: &Request) -> Result<Value> {
        if !self.unlocked()? {
            return Ok(json!({ "locked": true }));
        }
        let board = req.query("board").unwrap_or(GENERAL);
        let lang = req.query("lang").unwrap_or("it");
        let b = self.route("getBoard", &request(&[("board", board)], json!({})))?;
        let lists: Vec<Value> = by_place(b["lists"].as_array().cloned().unwrap_or_default())
            .iter()
            .map(|l| list_view(l, lang))
            .collect();
        let notes: Vec<Value> = by_place(b["notes"].as_array().cloned().unwrap_or_default())
            .iter()
            .map(|n| note_view(n, lang))
            .collect();
        let c = &b["counts"];
        Ok(json!({
            "locked": false, "board": board, "general": board == GENERAL, "label": self.label_of(board),
            "open": int(c, "open"), "items": int(c, "items"), "notesCount": int(c, "notes"),
            "hasItems": int(c, "items") > 0, "hasNotes": int(c, "notes") > 0,
            "empty": lists.is_empty() && notes.is_empty(), "lists": lists, "notes": notes,
        }))
    }

    /// Il widget del progetto: voci aperte delle liste e le ultime note modificate
    fn native_widget(&self, req: &Request) -> Result<Value> {
        if !self.unlocked()? {
            return Ok(json!({ "locked": true }));
        }
        let board = req.query("project").unwrap_or("");
        let lang = req.query("lang").unwrap_or("it");
        let b = self.route("getBoard", &request(&[("board", board)], json!({})))?;
        let lists: Vec<Value> = by_place(b["lists"].as_array().cloned().unwrap_or_default())
            .iter()
            .map(|l| list_view(l, lang))
            .collect();
        let mut notes: Vec<Value> = b["notes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|n| note_view(n, lang))
            .collect();
        notes.sort_by_key(|n| std::cmp::Reverse(s(n, "updatedAt")));
        notes.truncate(WIDGET_NOTES);
        let options: Vec<Value> = lists
            .iter()
            .map(|l| json!({ "value": l["id"], "label": l["title"] }))
            .collect();
        Ok(json!({
            "locked": false, "lists": lists, "hasLists": !options.is_empty(), "many": options.len() > 1,
            "first": options.first().map(|o| o["value"].clone()).unwrap_or(json!("")),
            "options": options, "notes": notes, "hasNotes": !notes.is_empty(),
        }))
    }

    fn native_op(&self, req: &Request) -> Result<Value> {
        let b = &req.body;
        let board = s(b, "board");
        let list = s(b, "list");
        let reload = json!(["boards", "board", "widget"]);
        let done = |toast: Option<&str>, extra: Value| -> Value {
            let mut ui = Map::new();
            if let Some(k) = toast {
                ui.insert(
                    "toast".into(),
                    json!({ "text": { "key": k }, "kind": "success" }),
                );
            }
            ui.insert("reload".into(), reload.clone());
            if let Value::Object(e) = extra {
                ui.extend(e);
            }
            json!({ "ok": true, "ui": ui })
        };
        let on = |handler: &str, params: &[(&str, &str)], body: Value| {
            let mut p = vec![("board", board.as_str())];
            p.extend_from_slice(params);
            self.route(handler, &request(&p, body))
        };
        match req.param("op") {
            "addList" => {
                on("addList", &[], json!({ "title": s(b, "title") }))?;
                Ok(done(None, json!({ "close": true })))
            }
            "renameList" => {
                on(
                    "updateList",
                    &[("list", &list)],
                    json!({ "title": s(b, "title") }),
                )?;
                Ok(done(None, json!({ "close": true })))
            }
            "deleteList" => {
                on("deleteList", &[("list", &list)], json!({}))?;
                Ok(done(None, json!({})))
            }
            // il dialog resta aperto per la voce dopo
            "addItem" => {
                // dal widget senza una lista scelta: la prima della bacheca
                let list = if list.is_empty() {
                    let cur = on("getBoard", &[], json!({}))?;
                    by_place(cur["lists"].as_array().cloned().unwrap_or_default())
                        .first()
                        .map(|l| s(l, "id"))
                        .unwrap_or_default()
                } else {
                    list.clone()
                };
                on(
                    "addItem",
                    &[("list", &list)],
                    json!({ "text": s(b, "text") }),
                )?;
                let key = if s(b, "clear") == "wText" {
                    "wText"
                } else {
                    "iText"
                };
                let mut set = Map::new();
                set.insert(key.into(), json!(""));
                Ok(done(None, json!({ "set": set })))
            }
            "toggleItem" => {
                let d = b["done"] == true;
                on(
                    "updateItem",
                    &[("list", &list), ("item", &s(b, "item"))],
                    json!({ "done": d }),
                )?;
                Ok(done(None, json!({})))
            }
            "editItem" => {
                on(
                    "updateItem",
                    &[("list", &list), ("item", &s(b, "item"))],
                    json!({ "text": s(b, "text") }),
                )?;
                Ok(done(None, json!({ "close": true })))
            }
            "deleteItem" => {
                on(
                    "deleteItem",
                    &[("list", &list), ("item", &s(b, "item"))],
                    json!({}),
                )?;
                Ok(done(None, json!({ "close": true })))
            }
            "clearDone" => {
                on("clearDone", &[("list", &list)], json!({}))?;
                Ok(done(None, json!({})))
            }
            // una voce aperta su o giù di un posto (le completate restano in fondo)
            "move" => {
                let cur = on("getBoard", &[], json!({}))?;
                let l = cur["lists"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|x| x["id"] == list.as_str())
                    .ok_or_else(|| Error::new(404, "list_not_found", json!({})))?;
                let items = l["items"].as_array().cloned().unwrap_or_default();
                let mut ids: Vec<Value> = items
                    .iter()
                    .filter(|i| i["done"] != true)
                    .map(|i| i["id"].clone())
                    .collect();
                let item = json!(s(b, "item"));
                if let Some(i) = ids.iter().position(|x| *x == item) {
                    let j = if b["up"] == true {
                        i.checked_sub(1)
                    } else {
                        Some(i + 1).filter(|j| *j < ids.len())
                    };
                    if let Some(j) = j {
                        ids.swap(i, j);
                    }
                }
                ids.extend(
                    items
                        .iter()
                        .filter(|i| i["done"] == true)
                        .map(|i| i["id"].clone()),
                );
                on("orderItems", &[("list", &list)], json!({ "ids": ids }))?;
                Ok(done(None, json!({})))
            }
            "addNote" => {
                let r = on("addNote", &[], json!({ "text": s(b, "text") }))?;
                let id = r["notes"]
                    .as_array()
                    .and_then(|n| n.last())
                    .map(|n| s(n, "id"))
                    .unwrap_or_default();
                let at = r["notes"]
                    .as_array()
                    .and_then(|n| n.last())
                    .map(|n| n["updatedAt"].clone())
                    .unwrap_or(json!(""));
                let mut body = json!({ "title": s(b, "title"), "color": s(b, "color") });
                if let Some(u) = at.as_str().filter(|u| !u.is_empty()) {
                    body["updatedAt"] = json!(u);
                }
                on("updateNote", &[("note", &id)], body)?;
                Ok(done(Some("notes.saved"), json!({ "close": true })))
            }
            "saveNote" => {
                let mut body =
                    json!({ "title": s(b, "title"), "text": s(b, "text"), "color": s(b, "color") });
                if !s(b, "updatedAt").is_empty() {
                    body["updatedAt"] = b["updatedAt"].clone();
                }
                on("updateNote", &[("note", &s(b, "note"))], body)?;
                Ok(done(Some("notes.saved"), json!({ "close": true })))
            }
            "deleteNote" => {
                on("deleteNote", &[("note", &s(b, "note"))], json!({}))?;
                Ok(done(None, json!({ "close": true })))
            }
            _ => Err(Error::new(404, "card_not_found", json!({}))),
        }
    }
}
