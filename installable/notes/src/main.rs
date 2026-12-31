//! Note e to-do: per ogni progetto (più lo spazio "Generale") liste di frasi da spuntare e note
//! tipo post-it. Il contenuto di ogni bacheca è cifrato con la master password (vault del core)
//! e salvato come un'unica scatola in `notesBoards`: senza vault sbloccato non si legge né si
//! scrive. Stesse risposte della versione JavaScript (1.7.1), chiavi JSON nello stesso ordine.
#![allow(clippy::result_large_err)]
use kelbo_ext::validate::KEY_RE;
use kelbo_ext::{Ctx, Error, Extension, Map, Request, Result, Section, Value, js, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

mod images;

/// bacheca non legata a un progetto
const GENERAL: &str = "@general";
const COLORS: [&str; 6] = ["yellow", "green", "blue", "pink", "purple", "gray"];
const MAX_LISTS: usize = 50;
const MAX_ITEMS: usize = 500;
const MAX_NOTES: usize = 200;
const MAX_TITLE: usize = 200;
const MAX_ITEM: usize = 1000;
const MAX_NOTE: usize = 10000;
// Posizione libera sulla bacheca (px): x, y, larghezza w, altezza h (solo note; le liste crescono
// con le voci) e z, l'ordine di sovrapposizione (l'ultima spostata sta sopra)
const MAX_XY: i64 = 20000;
const MIN_W: i64 = 180;
const MAX_W: i64 = 1600;
const MIN_H: i64 = 80;
const MAX_H: i64 = 1600;
const LIST_W: i64 = 280;
const NOTE_W: i64 = 240;
const NOTE_H: i64 = 180;
const MAX_IMAGES: usize = 20;

fn err(status: u16, name: &str) -> Error {
    Error::new(status, name, json!({}))
}

fn is_board_id(id: &str) -> bool {
    id == GENERAL || KEY_RE.is_match(id)
}

/// `Number.isInteger(v)`: il valore come intero
fn int(v: Option<&Value>) -> Option<i64> {
    let f = v?.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15).then_some(f as i64)
}
fn xy(v: Option<&Value>) -> Option<i64> {
    int(v).filter(|n| (0..=MAX_XY).contains(n))
}
fn wid(v: Option<&Value>) -> Option<i64> {
    int(v).filter(|n| (MIN_W..=MAX_W).contains(n))
}
fn hei(v: Option<&Value>) -> Option<i64> {
    int(v).filter(|n| (MIN_H..=MAX_H).contains(n))
}

/// `vault.isBox(v)`: `{ iv, tag, data }` in base64
fn is_box(v: Option<&Value>) -> bool {
    let b64 = |s: &str| {
        let body = s.trim_end_matches('=');
        !body.is_empty()
            && s.len() - body.len() <= 2
            && body
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
    };
    matches!(v, Some(Value::Object(o)) if ["iv", "tag", "data"]
        .iter()
        .all(|k| o.get(*k).and_then(Value::as_str).is_some_and(b64)))
}

/// `String(v || '')`
fn str_or_empty(v: Option<&Value>) -> String {
    if js::truthy(v) {
        js::string(v)
    } else {
        String::new()
    }
}

/// Un elemento salvato: `null` in JavaScript farebbe fallire la lettura
fn obj(v: &Value) -> Result<Map<String, Value>> {
    match v {
        Value::Null => Err(Error::internal("Cannot read properties of null")),
        Value::Object(o) => Ok(o.clone()),
        _ => Ok(Map::new()),
    }
}

/// Posizione salvata, se valida; le note della 1.1 avevano w in colonne (1–3) e h del solo testo
fn place(c: &Map<String, Value>, note: bool) -> Map<String, Value> {
    let mut out = Map::new();
    if let (Some(x), Some(y)) = (xy(c.get("x")), xy(c.get("y"))) {
        out.insert("x".into(), json!(x));
        out.insert("y".into(), json!(y));
    }
    if let Some(z) = int(c.get("z")).filter(|z| *z >= 0) {
        out.insert("z".into(), json!(z));
    }
    let legacy = !out.contains_key("x");
    let w = match (wid(c.get("w")), int(c.get("w"))) {
        (Some(w), _) => w,
        (None, Some(n)) if legacy && (1..=3).contains(&n) => n * 250,
        _ if note => NOTE_W,
        _ => LIST_W,
    };
    out.insert("w".into(), json!(w));
    if note {
        let h = match hei(c.get("h")) {
            None => NOTE_H,
            Some(h) if legacy => (h + 50).min(MAX_H),
            Some(h) => h,
        };
        out.insert("h".into(), json!(h));
    }
    out
}

/// Il contenuto di una bacheca: liste e note, come oggetti JSON nell'ordine della versione JavaScript
struct Data {
    lists: Vec<Map<String, Value>>,
    notes: Vec<Map<String, Value>>,
}

impl Data {
    fn empty() -> Data {
        Data {
            lists: vec![],
            notes: vec![],
        }
    }
    fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.notes.is_empty()
    }
    fn cards(&self) -> impl Iterator<Item = &Map<String, Value>> {
        self.lists.iter().chain(self.notes.iter())
    }
    fn to_json(&self) -> Value {
        json!({ "lists": self.lists, "notes": self.notes })
    }
    fn counts(&self) -> Value {
        let items: Vec<&Value> = self
            .lists
            .iter()
            .filter_map(|l| l.get("items").and_then(Value::as_array))
            .flatten()
            .collect();
        let open = items.iter().filter(|i| i["done"] != json!(true)).count();
        json!({ "open": open, "items": items.len(), "lists": self.lists.len(), "notes": self.notes.len() })
    }
    fn top_z(&self) -> i64 {
        self.cards()
            .map(|c| int(c.get("z")).unwrap_or(0))
            .max()
            .unwrap_or(0)
            .max(0)
            + 1
    }
    /// Schede senza posizione (bacheche della 1.x): in righe da quattro, prima le liste poi le note
    fn layout(mut self) -> Data {
        let mut i = 0;
        for c in self.lists.iter_mut().chain(self.notes.iter_mut()) {
            if !c.contains_key("x") {
                c.insert("x".into(), json!(20 + (i % 4) * 300));
                c.insert("y".into(), json!(20 + (i / 4) * 320));
                i += 1;
            }
            if !c.contains_key("z") {
                c.insert("z".into(), json!(0));
            }
        }
        self
    }
    /// Posizione di una scheda nuova: quella chiesta (la parte visibile della bacheca) o sotto le altre
    fn new_place(&self, body: &Value) -> Result<[(&'static str, i64); 3]> {
        if body.get("x").is_some() || body.get("y").is_some() {
            let (Some(x), Some(y)) = (xy(body.get("x")), xy(body.get("y"))) else {
                return Err(err(400, "size_invalid"));
            };
            return Ok([("x", x), ("y", y), ("z", self.top_z())]);
        }
        let bottom = self
            .cards()
            .map(|c| {
                let y = int(c.get("y")).unwrap_or(0);
                let h = int(c.get("h")).filter(|h| *h != 0).unwrap_or(300);
                y + h
            })
            .max()
            .unwrap_or(0)
            .max(0);
        Ok([
            ("x", 20),
            ("y", (bottom + 20).min(MAX_XY)),
            ("z", self.top_z()),
        ])
    }
}

fn with_place(mut m: Map<String, Value>, p: [(&'static str, i64); 3]) -> Map<String, Value> {
    for (k, v) in p {
        m.insert(k.into(), json!(v));
    }
    m
}

/// `s.trim()` e controlli: obbligatoria e non oltre `max` (unità UTF-16)
fn text(value: Option<&Value>, max: usize, name: &str) -> Result<String> {
    let v = match value {
        Some(Value::String(s)) => js::trim(s).to_string(),
        _ => String::new(),
    };
    if v.is_empty() {
        return Err(err(400, &format!("{name}_required")));
    }
    if js::length(&v) > max {
        return Err(Error::new(
            400,
            &format!("{name}_too_long"),
            json!({ "max": max }),
        ));
    }
    Ok(v)
}
/// titolo della nota: facoltativo (vuoto = nessun titolo)
fn note_title(value: &Value) -> Result<String> {
    let Value::String(s) = value else {
        return Err(err(400, "title_invalid"));
    };
    let t = js::trim(s);
    if js::length(t) > MAX_TITLE {
        return Err(Error::new(
            400,
            "title_too_long",
            json!({ "max": MAX_TITLE }),
        ));
    }
    Ok(t.to_string())
}
fn note_text(value: &Value) -> Result<String> {
    let Value::String(s) = value else {
        return Err(err(400, "note_required"));
    };
    if js::length(s) > MAX_NOTE {
        return Err(Error::new(400, "note_too_long", json!({ "max": MAX_NOTE })));
    }
    Ok(s.clone())
}
/// `body.k ?? ''`
fn or_empty(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => json!(""),
        Some(x) => x.clone(),
    }
}

fn find(cards: &[Map<String, Value>], id: &str) -> Option<usize> {
    cards
        .iter()
        .position(|c| c.get("id").and_then(Value::as_str) == Some(id))
}
fn list_or_404(data: &Data, id: &str) -> Result<usize> {
    find(&data.lists, id).ok_or_else(|| err(404, "list_not_found"))
}
fn note_or_404(data: &Data, id: &str) -> Result<usize> {
    find(&data.notes, id).ok_or_else(|| err(404, "note_not_found"))
}
fn items_of(list: &mut Map<String, Value>) -> &mut Vec<Value> {
    if !list.get("items").is_some_and(Value::is_array) {
        list.insert("items".into(), json!([]));
    }
    list.get_mut("items")
        .and_then(Value::as_array_mut)
        .expect("items")
}
fn item_or_404(items: &[Value], id: &str) -> Result<usize> {
    items
        .iter()
        .position(|i| i.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| err(404, "item_not_found"))
}
/// Nuovo ordine: gli stessi id, permutati
fn reorder<T: Clone>(
    arr: &[T],
    id_of: impl Fn(&T) -> Option<&str>,
    ids: Option<&Value>,
) -> Result<Vec<T>> {
    let bad = || err(400, "order_invalid");
    let Some(Value::Array(ids)) = ids else {
        return Err(bad());
    };
    let mut seen = HashSet::new();
    if ids.len() != arr.len() || !ids.iter().all(|i| seen.insert(i.to_string())) {
        return Err(bad());
    }
    ids.iter()
        .map(|id| {
            let id = id.as_str().ok_or_else(bad)?;
            arr.iter()
                .find(|x| id_of(x) == Some(id))
                .cloned()
                .ok_or_else(bad)
        })
        .collect()
}

fn new_id() -> String {
    // 6 byte casuali in esadecimale, come crypto.randomBytes(6): le prime 12 cifre di un UUID v4
    kelbo_ext::random_uuid().replace('-', "")[..12].to_string()
}

/// Il contenuto decifrato di una bacheca, ripulito da campi sconosciuti, con le posizioni
fn parse(data: &Value) -> Result<Data> {
    let arr = |k: &str| match data.get(k) {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    };
    let mut lists = vec![];
    for l in arr("lists") {
        let l = obj(&l)?;
        let mut items = vec![];
        if let Some(Value::Array(a)) = l.get("items") {
            for i in a {
                let i = obj(i)?;
                let mut m = Map::new();
                m.insert("id".into(), json!(js::string_or_undefined(i.get("id"))));
                m.insert("text".into(), json!(str_or_empty(i.get("text"))));
                m.insert("done".into(), json!(js::truthy(i.get("done"))));
                if js::truthy(i.get("doneAt")) {
                    m.insert("doneAt".into(), json!(js::string(i.get("doneAt"))));
                }
                items.push(Value::Object(m));
            }
        }
        let mut m = Map::new();
        m.insert("id".into(), json!(js::string_or_undefined(l.get("id"))));
        m.insert("title".into(), json!(str_or_empty(l.get("title"))));
        m.insert("items".into(), Value::Array(items));
        m.extend(place(&l, false));
        lists.push(m);
    }
    let mut notes = vec![];
    for n in arr("notes") {
        let n = obj(&n)?;
        let color = n
            .get("color")
            .and_then(Value::as_str)
            .filter(|c| COLORS.contains(c))
            .unwrap_or(COLORS[0]);
        let mut m = Map::new();
        m.insert("id".into(), json!(js::string_or_undefined(n.get("id"))));
        m.insert("title".into(), json!(str_or_empty(n.get("title"))));
        m.insert("text".into(), json!(str_or_empty(n.get("text"))));
        m.insert("color".into(), json!(color));
        m.insert("updatedAt".into(), json!(str_or_empty(n.get("updatedAt"))));
        let imgs = images::parse_list(n.get("images"));
        if !imgs.is_empty() {
            m.insert("images".into(), Value::Array(imgs));
        }
        m.extend(place(&n, true));
        notes.push(m);
    }
    Ok(Data { lists, notes }.layout())
}

struct Notes {
    ctx: Arc<dyn Ctx>,
}

impl Notes {
    fn boards(&self) -> Vec<Value> {
        match self.ctx.config_get("notesBoards") {
            Value::Array(a) => a,
            _ => vec![],
        }
    }

    /// Contenuto letto dalla scatola, ripulito da campi sconosciuti
    fn read(&self, board: &str) -> Result<Data> {
        let Some(stored) = self
            .boards()
            .into_iter()
            .find(|b| b.get("board").and_then(Value::as_str) == Some(board))
        else {
            return Ok(Data::empty());
        };
        let plain = self
            .ctx
            .vault_decrypt(stored.get("box").unwrap_or(&Value::Null))?;
        let data: Value = serde_json::from_str(&plain).map_err(|_| err(500, "board_unreadable"))?;
        parse(&data)
    }

    /// Bacheca vuota → tolta dalla configurazione
    fn write(&self, board: &str, data: &Data) -> Result<()> {
        let mut list: Vec<Value> = self
            .boards()
            .into_iter()
            .filter(|b| b.get("board").and_then(Value::as_str) != Some(board))
            .collect();
        if !data.is_empty() {
            let plain = serde_json::to_string(&data.to_json()).expect("json");
            let bx = self.ctx.vault_encrypt(&plain)?;
            list.push(json!({ "board": board, "box": bx }));
        }
        let mut m = Map::new();
        m.insert("notesBoards".into(), Value::Array(list));
        self.ctx.config_update(m)
    }

    fn images_dir(&self) -> PathBuf {
        self.ctx.data_dir().join("images")
    }

    fn board_param(&self, req: &Request) -> Result<String> {
        let id = req.params.get("board").cloned().unwrap_or_default();
        if !is_board_id(&id) {
            return Err(Error::new(400, "board_id", json!({ "id": id })));
        }
        if id != GENERAL
            && !self
                .boards()
                .iter()
                .any(|b| b.get("board").and_then(Value::as_str) == Some(&id))
            && self.ctx.project(&id).is_none()
        {
            return Err(Error::new(404, "project_not_found", json!({ "id": id })));
        }
        Ok(id)
    }

    fn answer(id: &str, data: &Data) -> Value {
        let mut out = Map::new();
        out.insert("board".into(), json!(id));
        out.insert("lists".into(), json!(data.lists));
        out.insert("notes".into(), json!(images::public_notes(&data.notes)));
        out.insert("counts".into(), data.counts());
        Value::Object(out)
    }

    /// Legge, applica la modifica, salva e risponde con la bacheca
    fn change(
        &self,
        req: &Request,
        f: impl FnOnce(&mut Data, &Value, &Request) -> Result<()>,
    ) -> Result<Value> {
        let id = self.board_param(req)?;
        let mut data = self.read(&id)?;
        f(&mut data, &req.body, req)?;
        self.write(&id, &data)?;
        Ok(Self::answer(&id, &data))
    }
}

fn param<'a>(req: &'a Request, k: &str) -> &'a str {
    req.params.get(k).map(String::as_str).unwrap_or("")
}

impl Extension for Notes {
    fn handlers(&self) -> &'static [&'static str] {
        &[
            "listBoards",
            "getBoard",
            "moveCard",
            "addList",
            "updateList",
            "deleteList",
            "addItem",
            "orderItems",
            "clearDone",
            "updateItem",
            "deleteItem",
            "addNote",
            "updateNote",
            "deleteNote",
            "addImage",
            "getImage",
            "deleteImage",
        ]
    }

    fn sections(&self) -> Vec<Section> {
        vec![Section {
            key: "notesBoards".into(),
            empty: Some(json!([])),
            id_field: Some("board".into()),
            normalize: Some(Arc::new(|v| match v {
                Value::Array(a) => Value::Array(
                    a.into_iter()
                        .map(|b| {
                            let mut m = Map::new();
                            for k in ["board", "box"] {
                                if let Some(x) = b.get(k) {
                                    m.insert(k.into(), x.clone());
                                }
                            }
                            Value::Object(m)
                        })
                        .collect(),
                ),
                o => o,
            })),
            validate: Some(Arc::new(|list, cfg| {
                let Value::Array(list) = list else {
                    return Err(err(400, "not_a_list"));
                };
                let mut seen = HashSet::new();
                for b in list {
                    let board = b.get("board").and_then(Value::as_str);
                    let Some(board) = board.filter(|id| b.is_object() && is_board_id(id)) else {
                        let id = match b.get("board") {
                            None | Some(Value::Null) => String::new(),
                            v => js::string(v),
                        };
                        return Err(Error::new(400, "board_id", json!({ "id": id })));
                    };
                    if !is_box(b.get("box")) {
                        return Err(Error::new(400, "board_box", json!({ "id": board })));
                    }
                    if !seen.insert(board.to_string()) {
                        return Err(Error::new(400, "duplicate_board", json!({ "id": board })));
                    }
                }
                if !list.is_empty() && !js::truthy(cfg.get("vault")) {
                    return Err(err(400, "boards_without_vault"));
                }
                Ok(())
            })),
            ..Default::default()
        }]
    }

    // Dati collegati a un progetto (pannello Progetti, prima di rimuoverlo): la bacheca è
    // cifrata, se ne segnala solo la presenza
    fn has_project_links(&self) -> bool {
        true
    }
    fn project_links(&self, project: &Value) -> Vec<Value> {
        let id = js::string(project.get("id"));
        if self
            .boards()
            .iter()
            .any(|b| b.get("board").and_then(Value::as_str) == Some(id.as_str()))
        {
            vec![json!({ "key": "links.board" })]
        } else {
            vec![]
        }
    }

    // Contenuto perso con il reset (non c'è altro modo di leggerlo); al cambio della master
    // password il core ri-cifra le scatole da sé
    fn vault_reset(&self, _cfg: &Map<String, Value>) -> Result<Map<String, Value>> {
        // anche le immagini: le loro chiavi erano nelle bacheche
        let _ = std::fs::remove_dir_all(self.images_dir());
        let mut m = Map::new();
        m.insert("notesBoards".into(), json!([]));
        Ok(m)
    }

    fn route(&self, handler: &str, req: &Request) -> Result<Value> {
        // Tutta la sezione richiede il vault sbloccato (423 del core: da sbloccare o da creare)
        if self.ctx.vault_state()? != "unlocked" {
            self.ctx.vault_encrypt("")?;
        }
        match handler {
            // Contatori di ogni bacheca salvata (anche di progetti tolti da Kelbo)
            "listBoards" => {
                let mut out = vec![];
                for b in self.boards() {
                    let id = js::string_or_undefined(b.get("board"));
                    let counts = self.read(&id)?.counts();
                    out.push(json!({ "board": b.get("board"), "counts": counts }));
                }
                Ok(json!({ "boards": out }))
            }
            "getBoard" => {
                let id = self.board_param(req)?;
                let data = self.read(&id)?;
                Ok(Self::answer(&id, &data))
            }
            "addList" => self.change(req, |data, body, _| {
                if data.lists.len() >= MAX_LISTS {
                    return Err(Error::new(
                        400,
                        "too_many_lists",
                        json!({ "max": MAX_LISTS }),
                    ));
                }
                let title = text(body.get("title"), MAX_TITLE, "title")?;
                let p = data.new_place(body)?;
                let mut m = Map::new();
                m.insert("id".into(), json!(new_id()));
                m.insert("title".into(), json!(title));
                m.insert("items".into(), json!([]));
                m.insert("w".into(), json!(LIST_W));
                data.lists.push(with_place(m, p));
                Ok(())
            }),
            "updateList" => self.change(req, |data, body, req| {
                let i = list_or_404(data, param(req, "list"))?;
                let title = text(body.get("title"), MAX_TITLE, "title")?;
                data.lists[i].insert("title".into(), json!(title));
                Ok(())
            }),
            "deleteList" => self.change(req, |data, _, req| {
                let i = list_or_404(data, param(req, "list"))?;
                data.lists.remove(i);
                Ok(())
            }),
            "addItem" => self.change(req, |data, body, req| {
                let i = list_or_404(data, param(req, "list"))?;
                let items = items_of(&mut data.lists[i]);
                if items.len() >= MAX_ITEMS {
                    return Err(Error::new(
                        400,
                        "too_many_items",
                        json!({ "max": MAX_ITEMS }),
                    ));
                }
                let t = text(body.get("text"), MAX_ITEM, "item")?;
                items.push(json!({ "id": new_id(), "text": t, "done": false }));
                Ok(())
            }),
            "updateItem" => self.change(req, |data, body, req| {
                let l = list_or_404(data, param(req, "list"))?;
                let items = items_of(&mut data.lists[l]);
                let i = item_or_404(items, param(req, "item"))?;
                let item = items[i].as_object_mut().expect("voce");
                if body.get("text").is_some() {
                    let t = text(body.get("text"), MAX_ITEM, "item")?;
                    item.insert("text".into(), json!(t));
                }
                if let Some(done) = body.get("done") {
                    let Value::Bool(done) = *done else {
                        return Err(err(400, "done_invalid"));
                    };
                    if done && item.get("done") != Some(&json!(true)) {
                        item.insert("doneAt".into(), json!(kelbo_ext::iso_now()));
                    }
                    if !done {
                        item.shift_remove("doneAt");
                    }
                    item.insert("done".into(), json!(done));
                }
                Ok(())
            }),
            "deleteItem" => self.change(req, |data, _, req| {
                let l = list_or_404(data, param(req, "list"))?;
                let items = items_of(&mut data.lists[l]);
                let i = item_or_404(items, param(req, "item"))?;
                items.remove(i);
                Ok(())
            }),
            "orderItems" => self.change(req, |data, body, req| {
                let l = list_or_404(data, param(req, "list"))?;
                let items = items_of(&mut data.lists[l]);
                let next = reorder(
                    items,
                    |i| i.get("id").and_then(Value::as_str),
                    body.get("ids"),
                )?;
                *items = next;
                Ok(())
            }),
            "clearDone" => self.change(req, |data, _, req| {
                let l = list_or_404(data, param(req, "list"))?;
                items_of(&mut data.lists[l]).retain(|i| i.get("done") != Some(&json!(true)));
                Ok(())
            }),
            "addNote" => self.change(req, |data, body, _| {
                if data.notes.len() >= MAX_NOTES {
                    return Err(Error::new(
                        400,
                        "too_many_notes",
                        json!({ "max": MAX_NOTES }),
                    ));
                }
                let color = match body.get("color") {
                    None => COLORS[0].to_string(),
                    Some(Value::String(c)) if COLORS.contains(&c.as_str()) => c.clone(),
                    Some(_) => return Err(err(400, "color_invalid")),
                };
                let title = note_title(&or_empty(body.get("title")))?;
                let t = note_text(&or_empty(body.get("text")))?;
                let p = data.new_place(body)?;
                let mut m = Map::new();
                m.insert("id".into(), json!(new_id()));
                m.insert("title".into(), json!(title));
                m.insert("text".into(), json!(t));
                m.insert("color".into(), json!(color));
                m.insert("updatedAt".into(), json!(kelbo_ext::iso_now()));
                m.insert("w".into(), json!(NOTE_W));
                m.insert("h".into(), json!(NOTE_H));
                data.notes.push(with_place(m, p));
                Ok(())
            }),
            "updateNote" => self.change(req, |data, body, req| {
                let i = note_or_404(data, param(req, "note"))?;
                let note = &mut data.notes[i];
                // modificata altrove nel frattempo: non si sovrascrive
                if let Some(u) = body.get("updatedAt")
                    && Some(u) != note.get("updatedAt")
                {
                    return Err(err(409, "note_changed"));
                }
                if let Some(t) = body.get("title") {
                    let t = note_title(t)?;
                    note.insert("title".into(), json!(t));
                }
                if let Some(t) = body.get("text") {
                    let t = note_text(t)?;
                    note.insert("text".into(), json!(t));
                }
                if let Some(c) = body.get("color") {
                    match c.as_str().filter(|c| COLORS.contains(c)) {
                        Some(c) => {
                            note.insert("color".into(), json!(c));
                        }
                        None => return Err(err(400, "color_invalid")),
                    }
                }
                note.insert("updatedAt".into(), json!(kelbo_ext::iso_now()));
                Ok(())
            }),
            "deleteNote" => {
                let mut gone = vec![];
                let out = self.change(req, |data, _, req| {
                    let i = note_or_404(data, param(req, "note"))?;
                    gone = images::ids(&data.notes[i]);
                    data.notes.remove(i);
                    Ok(())
                })?;
                for id in gone {
                    images::remove(&self.images_dir(), &id);
                }
                Ok(out)
            }
            // Immagine incollata o scelta: { data: base64 } (PNG, JPEG, GIF o WebP, riconosciuta dai
            // primi byte), cifrata in un file della cartella dati con una chiave sua, che sta nella
            // nota (quindi cifrata con la master password insieme alla bacheca)
            "addImage" => {
                let bytes = images::decode(&req.body)?;
                let kind = images::sniff(&bytes).ok_or_else(|| err(400, "image_type"))?;
                let dir = self.images_dir();
                let mut written = None;
                let out = self.change(req, |data, _, req| {
                    let i = note_or_404(data, param(req, "note"))?;
                    if images::ids(&data.notes[i]).len() >= MAX_IMAGES {
                        return Err(Error::new(
                            400,
                            "too_many_images",
                            json!({ "max": MAX_IMAGES }),
                        ));
                    }
                    let entry = images::store(&dir, kind, &bytes)?;
                    written = entry.get("id").and_then(Value::as_str).map(String::from);
                    let note = &mut data.notes[i];
                    let mut list = match note.remove("images") {
                        Some(Value::Array(a)) => a,
                        _ => vec![],
                    };
                    list.push(Value::Object(entry));
                    note.insert("images".into(), Value::Array(list));
                    note.insert("updatedAt".into(), json!(kelbo_ext::iso_now()));
                    Ok(())
                });
                // nota non salvata: il file scritto non serve più
                if out.is_err()
                    && let Some(id) = &written
                {
                    images::remove(&dir, id);
                }
                out
            }
            "getImage" => {
                let id = self.board_param(req)?;
                let data = self.read(&id)?;
                let i = note_or_404(&data, param(req, "note"))?;
                let entry = images::find(&data.notes[i], param(req, "image"))
                    .ok_or_else(|| err(404, "image_not_found"))?;
                images::load(&self.images_dir(), entry)
            }
            "deleteImage" => {
                let mut gone = None;
                let out = self.change(req, |data, _, req| {
                    let i = note_or_404(data, param(req, "note"))?;
                    let image = param(req, "image");
                    let note = &mut data.notes[i];
                    let Some(Value::Array(list)) = note.get_mut("images") else {
                        return Err(err(404, "image_not_found"));
                    };
                    let at = list
                        .iter()
                        .position(|x| x.get("id").and_then(Value::as_str) == Some(image))
                        .ok_or_else(|| err(404, "image_not_found"))?;
                    list.remove(at);
                    if list.is_empty() {
                        note.remove("images");
                    }
                    note.insert("updatedAt".into(), json!(kelbo_ext::iso_now()));
                    gone = Some(image.to_string());
                    Ok(())
                })?;
                if let Some(id) = gone {
                    images::remove(&self.images_dir(), &id);
                }
                Ok(out)
            }
            // Scheda spostata o ridimensionata: { x, y, w, h (solo note) }, tutti facoltativi;
            // va sopra le altre
            "moveCard" => self.change(req, |data, body, req| {
                let kind = param(req, "kind");
                let id = param(req, "id");
                let (is_note, index) = match kind {
                    "list" => (false, list_or_404(data, id)?),
                    "note" => (true, note_or_404(data, id)?),
                    _ => return Err(err(404, "card_not_found")),
                };
                let check = |k: &str, ok: fn(Option<&Value>) -> Option<i64>| -> Result<()> {
                    match body.get(k) {
                        Some(v) if ok(Some(v)).is_none() => Err(err(400, "size_invalid")),
                        _ => Ok(()),
                    }
                };
                check("x", xy)?;
                check("y", xy)?;
                check("w", wid)?;
                if is_note {
                    check("h", hei)?;
                } else if body.get("h").is_some() {
                    return Err(err(400, "size_invalid"));
                }
                let card = if is_note {
                    &mut data.notes[index]
                } else {
                    &mut data.lists[index]
                };
                for k in ["x", "y", "w", "h"] {
                    if let Some(v) = int(body.get(k)) {
                        card.insert(k.into(), json!(v));
                    }
                }
                // ordine di sovrapposizione rinumerato 0…n-1, la scheda spostata in cima
                let n_lists = data.lists.len();
                let moved = if is_note { n_lists + index } else { index };
                let mut others: Vec<(usize, i64)> = data
                    .cards()
                    .enumerate()
                    .filter(|(i, _)| *i != moved)
                    .map(|(i, c)| (i, int(c.get("z")).unwrap_or(0)))
                    .collect();
                others.sort_by_key(|(_, z)| *z);
                let total = others.len();
                for (z, (i, _)) in others.into_iter().enumerate() {
                    let c = if i < n_lists {
                        &mut data.lists[i]
                    } else {
                        &mut data.notes[i - n_lists]
                    };
                    c.insert("z".into(), json!(z));
                }
                let card = if is_note {
                    &mut data.notes[index]
                } else {
                    &mut data.lists[index]
                };
                card.insert("z".into(), json!(total));
                Ok(())
            }),
            _ => Err(Error::internal(format!("gestore sconosciuto: {handler}"))),
        }
    }
}

fn main() {
    kelbo_ext_process::run(|ctx| Box::new(Notes { ctx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bacheche_della_1x_ricevono_una_posizione() {
        // bacheca salvata dalla 1.1 (senza posizioni): righe da quattro, note larghe in colonne → px
        let legacy = json!({ "lists": [{ "id": "l1", "title": "A", "items": [] }],
            "notes": [{ "id": "n1", "text": "x", "color": "blue", "w": 2, "h": 200 }, { "id": "n2", "text": "y" }] });
        let d = parse(&legacy).unwrap();
        let (l1, n1, n2) = (&d.lists[0], &d.notes[0], &d.notes[1]);
        assert_eq!(
            [&l1["x"], &l1["y"], &l1["w"]],
            [&json!(20), &json!(20), &json!(280)]
        );
        // 2 colonne → 500 px, testo 200 + barra e piede
        assert_eq!(
            [&n1["x"], &n1["y"], &n1["w"], &n1["h"]],
            [&json!(320), &json!(20), &json!(500), &json!(250)]
        );
        assert_eq!(
            [&n2["x"], &n2["w"], &n2["h"]],
            [&json!(620), &json!(240), &json!(180)]
        );
        // stesso ordine delle chiavi della versione JavaScript
        let keys: Vec<&str> = n1.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "id",
                "title",
                "text",
                "color",
                "updatedAt",
                "w",
                "h",
                "x",
                "y",
                "z"
            ]
        );
        let keys: Vec<&str> = l1.keys().map(String::as_str).collect();
        assert_eq!(keys, ["id", "title", "items", "w", "x", "y", "z"]);
    }

    #[test]
    fn posizioni_valide_tenute_e_scatole() {
        let d = parse(&json!({ "lists": [{ "id": 1, "title": "", "items": [{ "id": "i", "text": "t", "done": 1, "doneAt": "ieri" }], "x": 10, "y": 30.0, "z": 4, "w": 300 }] })).unwrap();
        assert_eq!(
            serde_json::to_string(&d.lists[0]).unwrap(),
            r#"{"id":"1","title":"","items":[{"id":"i","text":"t","done":true,"doneAt":"ieri"}],"x":10,"y":30,"z":4,"w":300}"#
        );
        assert!(is_box(Some(
            &json!({ "iv": "YWJj", "tag": "YQ==", "data": "a+/b" })
        )));
        assert!(!is_box(Some(
            &json!({ "iv": "YWJj", "tag": "YQ===", "data": "x" })
        )));
        assert!(!is_box(Some(&json!({ "iv": "", "tag": "a", "data": "x" }))));
        assert!(parse(&json!({ "lists": [null] })).is_err());
    }
}
