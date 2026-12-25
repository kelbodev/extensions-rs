// Esecuzione delle istruzioni lette da mongosh.rs (runner.js). I comandi mandati al server sono
// quelli che costruisce il driver di Node (find, aggregate, insert, update, findAndModify…), così
// letture, conteggi, risultati e messaggi d'errore del server restano gli stessi.
use crate::ejson::{self, doc_json, to_json, truthy};
use crate::mongosh::{Kind, ShellError, Statement, err, is_number, jsnum, to_number};
use kelbo_ext::{js, now_ms};
use mongodb::bson::{Bson, Document, doc, oid::ObjectId};
use mongodb::options::{ReadPreference, SelectionCriteria};
use mongodb::sync::{Client, Cursor};
use serde_json::{Map, Value, json};

pub const QUERY_TIMEOUT_MS: f64 = 30000.0;

/// Errore di un'operazione: della sintassi (400), del driver o del server (502), dell'API
#[derive(Debug)]
pub enum Fail {
    Shell(ShellError),
    Driver(String),
    Api(Box<kelbo_ext::Error>),
}

impl From<ShellError> for Fail {
    fn from(e: ShellError) -> Self {
        Fail::Shell(e)
    }
}

impl From<mongodb::error::Error> for Fail {
    fn from(e: mongodb::error::Error) -> Self {
        Fail::Driver(message(&e))
    }
}

impl From<kelbo_ext::Error> for Fail {
    fn from(e: kelbo_ext::Error) -> Self {
        Fail::Api(Box::new(e))
    }
}

pub type R<T> = Result<T, Fail>;

/// Il messaggio di un errore del driver: quello del server quando c'è
pub fn message(e: &mongodb::error::Error) -> String {
    use mongodb::error::{ErrorKind, WriteFailure};
    match &*e.kind {
        ErrorKind::Command(c) => c.message.clone(),
        ErrorKind::Write(WriteFailure::WriteError(w)) => w.message.clone(),
        ErrorKind::Write(WriteFailure::WriteConcernError(w)) => w.message.clone(),
        ErrorKind::Authentication { message, .. }
        | ErrorKind::InvalidArgument { message, .. }
        | ErrorKind::DnsResolve { message, .. }
        | ErrorKind::InvalidTlsConfig { message, .. } => message.clone(),
        ErrorKind::ServerSelection { message, .. } => {
            // "… Servers: [ { Address: h:p, Type: Unknown, Error: Kind: I/O error: …, labels: {} } ] }"
            match message.split_once("Error: Kind: ") {
                Some((_, rest)) => rest.split(", labels:").next().unwrap_or(rest).to_string(),
                None => message.clone(),
            }
        }
        ErrorKind::Io(io) => io.to_string(),
        other => other.to_string(),
    }
}

/// Una connessione aperta: il client del driver, la sola lettura e il database predefinito
#[derive(Clone)]
pub struct Conn {
    pub client: Client,
    pub read_only: bool,
    pub default_db: String,
}

/// Toglie `undefined` dai documenti (ignoreUndefined del driver di Node; negli array è null)
pub fn wire(v: Bson) -> Bson {
    match v {
        Bson::Document(d) => Bson::Document(wire_doc(d)),
        Bson::Array(a) => Bson::Array(
            a.into_iter()
                .map(|x| match x {
                    Bson::Undefined => Bson::Null,
                    other => wire(other),
                })
                .collect(),
        ),
        Bson::DateTime(d) if d.timestamp_millis() == crate::ejson::INVALID_DATE => {
            Bson::DateTime(mongodb::bson::DateTime::from_millis(0))
        }
        other => other,
    }
}

/// Risultato di `db.command()` del driver di Node: senza le opzioni BSON del client
/// (promoteLongs: true), i Long entro ±2^53 diventano numeri
pub fn promote_longs(d: Document) -> Document {
    fn value(v: Bson) -> Bson {
        match v {
            Bson::Int64(n) if (n as i128).abs() <= 1 << 53 => Bson::Double(n as f64),
            Bson::Document(d) => Bson::Document(promote_longs(d)),
            Bson::Array(a) => Bson::Array(a.into_iter().map(value).collect()),
            other => other,
        }
    }
    d.into_iter().map(|(k, v)| (k, value(v))).collect()
}

pub fn wire_doc(d: Document) -> Document {
    d.into_iter()
        .filter(|(_, v)| !matches!(v, Bson::Undefined))
        .map(|(k, v)| (k, wire(v)))
        .collect()
}

impl Conn {
    fn criteria(&self, read: bool) -> Option<SelectionCriteria> {
        (read && self.read_only)
            .then(|| SelectionCriteria::ReadPreference(ReadPreference::secondary_preferred(None)))
    }

    /// Un comando sul database; read: una lettura (secondaryPreferred per le connessioni in sola
    /// lettura)
    pub fn command(&self, db: &str, cmd: Document, read: bool) -> R<Document> {
        let database = self.client.database(db);
        let action = database.run_command(wire_doc(cmd));
        Ok(match self.criteria(read) {
            Some(c) => action.selection_criteria(c).run()?,
            None => action.run()?,
        })
    }

    /// Un comando che restituisce un cursore (find, aggregate, listCollections…)
    pub fn cursor(&self, db: &str, cmd: Document, read: bool) -> R<Cursor<Document>> {
        let database = self.client.database(db);
        let action = database.run_cursor_command(wire_doc(cmd));
        Ok(match self.criteria(read) {
            Some(c) => action.selection_criteria(c).run()?,
            None => action.run()?,
        })
    }

    /// Tutti i documenti di un cursore
    pub fn all(&self, db: &str, cmd: Document, read: bool) -> R<Vec<Document>> {
        let mut out = vec![];
        for d in self.cursor(db, cmd, read)? {
            out.push(d?);
        }
        Ok(out)
    }

    /// Un comando di scrittura: gli errori di scrittura diventano errori (come il driver di Node)
    pub fn write(&self, db: &str, cmd: Document) -> R<Document> {
        let r = self.command(db, cmd, false)?;
        if let Ok(list) = r.get_array("writeErrors")
            && let Some(Bson::Document(first)) = list.first()
        {
            return Err(Fail::Driver(
                first.get_str("errmsg").unwrap_or("").to_string(),
            ));
        }
        if let Ok(w) = r.get_document("writeConcernError") {
            return Err(Fail::Driver(w.get_str("errmsg").unwrap_or("").to_string()));
        }
        Ok(r)
    }
}

// ---- argomenti ----

/// Oggetto semplice di JavaScript (non un array, non un tipo BSON)
pub fn is_obj(v: Option<&Bson>) -> bool {
    matches!(v, Some(Bson::Document(d)) if !ejson::is_dbref(d))
}

pub fn obj(v: Option<&Bson>, what: &str, optional: bool) -> R<Document> {
    match v {
        None | Some(Bson::Undefined) if optional => Ok(Document::new()),
        Some(Bson::Document(d)) if is_obj(v) => Ok(d.clone()),
        _ => Err(err("shell_argument", json!({ "what": what })).into()),
    }
}

fn arr(v: Option<&Bson>, what: &str) -> R<Vec<Bson>> {
    match v {
        Some(Bson::Array(a)) => Ok(a.clone()),
        _ => Err(err("shell_argument", json!({ "what": what })).into()),
    }
}

/// `args[i] ?? []`
fn arr_or_empty(v: Option<&Bson>, what: &str) -> R<Vec<Bson>> {
    match v {
        None | Some(Bson::Null) | Some(Bson::Undefined) => Ok(vec![]),
        v => arr(v, what),
    }
}

fn str_arg(v: Option<&Bson>, what: &str) -> R<String> {
    match v {
        Some(Bson::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(err("shell_argument", json!({ "what": what })).into()),
    }
}

fn invalid(msg: &str) -> Fail {
    Fail::Driver(msg.to_string())
}

/// Verità di JavaScript di un valore della shell (i numeri sono quelli di JavaScript)
pub fn js_truthy(v: Option<&Bson>) -> bool {
    match v {
        Some(Bson::Int32(n)) => *n != 0,
        Some(Bson::Double(d)) => *d != 0.0 && !d.is_nan(),
        v => truthy(v),
    }
}

// ---- opzioni come le traduce il driver di Node ----

/// `formatSort`: direzioni 1/-1 ("asc", "desc"…) o { $meta }, None se vuoto
pub fn format_sort(sort: &Document) -> R<Option<Document>> {
    if sort.is_empty() {
        return Ok(None);
    }
    let mut out = Document::new();
    for (k, v) in sort {
        if let Bson::Document(m) = v
            && m.contains_key("$meta")
        {
            out.insert(k, v.clone());
            continue;
        }
        let text = ejson::bson_string(v).to_lowercase();
        let dir = match text.as_str() {
            "ascending" | "asc" | "1" => 1,
            "descending" | "desc" | "-1" => -1,
            _ => {
                return Err(Fail::Driver(format!(
                    "Invalid sort direction: {}",
                    serde_json::to_string(&to_json(v)).unwrap_or_default()
                )));
            }
        };
        out.insert(k, dir);
    }
    Ok(Some(out))
}

/// Opzioni di find (quelle che il driver di Node mette nel comando)
#[derive(Default, Clone)]
pub struct FindOpts {
    pub sort: Option<Document>,
    pub projection: Option<Document>,
    pub hint: Option<Bson>,
    pub skip: Option<f64>,
    pub limit: Option<f64>,
    pub comment: Option<Bson>,
    pub max_time: Option<f64>,
    pub collation: Option<Document>,
    pub allow_disk_use: Option<bool>,
}

pub fn find_cmd(coll: &str, filter: Document, o: &FindOpts) -> R<Document> {
    let mut c = doc! { "find": coll, "filter": filter };
    if let Some(s) = &o.sort
        && let Some(s) = format_sort(s)?
    {
        c.insert("sort", s);
    }
    if let Some(p) = &o.projection {
        c.insert("projection", p.clone());
    }
    if let Some(h) = o.hint.as_ref().filter(|h| js_truthy(Some(h))) {
        c.insert("hint", h.clone());
    }
    if let Some(s) = o.skip {
        c.insert("skip", jsnum(s));
    }
    if let Some(l) = o.limit {
        if l < 0.0 {
            c.insert("limit", jsnum(-l));
            c.insert("singleBatch", true);
        } else {
            c.insert("limit", jsnum(l));
        }
    }
    if let Some(cm) = &o.comment {
        c.insert("comment", cm.clone());
    }
    if let Some(m) = o.max_time {
        c.insert("maxTimeMS", jsnum(m));
    }
    if let Some(col) = &o.collation {
        c.insert("collation", col.clone());
    }
    if let Some(a) = o.allow_disk_use {
        c.insert("allowDiskUse", a);
    }
    Ok(c)
}

/// Comando aggregate con le opzioni dell'utente (come AggregateOperation di Node)
pub fn aggregate_cmd(coll: &str, pipeline: Vec<Bson>, o: &Document) -> Document {
    let mut c = doc! { "aggregate": coll, "pipeline": pipeline };
    if o.get_bool("bypassDocumentValidation") == Ok(true) {
        c.insert("bypassDocumentValidation", true);
    }
    if let Ok(a) = o.get_bool("allowDiskUse") {
        c.insert("allowDiskUse", a);
    }
    if js_truthy(o.get("hint")) {
        c.insert("hint", o.get("hint").cloned().unwrap_or(Bson::Null));
    }
    if js_truthy(o.get("let")) {
        c.insert("let", o.get("let").cloned().unwrap_or(Bson::Null));
    }
    if let Some(cm) = o.get("comment").filter(|v| !matches!(v, Bson::Undefined)) {
        c.insert("comment", cm.clone());
    }
    let mut cursor = match o.get("cursor") {
        Some(Bson::Document(d)) => d.clone(),
        _ => Document::new(),
    };
    if js_truthy(o.get("batchSize")) && !crate::mongosh::writes_pipeline(c.get("pipeline")) {
        cursor.insert(
            "batchSize",
            o.get("batchSize").cloned().unwrap_or(Bson::Null),
        );
    }
    c.insert("cursor", cursor);
    if is_number(o.get("maxTimeMS")) {
        c.insert(
            "maxTimeMS",
            o.get("maxTimeMS").cloned().unwrap_or(Bson::Null),
        );
    }
    if js_truthy(o.get("collation")) {
        c.insert(
            "collation",
            o.get("collation").cloned().unwrap_or(Bson::Null),
        );
    }
    c
}

/// `countDocuments(filter, options)`: aggregate con $match, $skip, $limit e $group
pub fn count_documents(
    conn: &Conn,
    db: &str,
    coll: &str,
    filter: Document,
    o: &Document,
) -> R<Bson> {
    let mut p = vec![Bson::Document(doc! { "$match": filter })];
    if is_number(o.get("skip")) {
        p.push(Bson::Document(
            doc! { "$skip": o.get("skip").cloned().unwrap_or(Bson::Null) },
        ));
    }
    if is_number(o.get("limit")) {
        p.push(Bson::Document(
            doc! { "$limit": o.get("limit").cloned().unwrap_or(Bson::Null) },
        ));
    }
    p.push(Bson::Document(
        doc! { "$group": { "_id": 1, "n": { "$sum": 1 } } },
    ));
    let mut cursor = conn.cursor(db, aggregate_cmd(coll, p, o), true)?;
    Ok(match cursor.next() {
        Some(d) => d?.get("n").cloned().unwrap_or(Bson::Int32(0)),
        None => Bson::Int32(0),
    })
}

/// `estimatedDocumentCount`: il comando count
pub fn estimated_count(conn: &Conn, db: &str, coll: &str, max_time: f64) -> R<Bson> {
    let r = conn.command(
        db,
        doc! { "count": coll, "maxTimeMS": jsnum(max_time) },
        true,
    )?;
    Ok(r.get("n").cloned().unwrap_or(Bson::Int32(0)))
}

pub fn list_indexes(conn: &Conn, db: &str, coll: &str) -> R<Vec<Document>> {
    conn.all(db, doc! { "listIndexes": coll, "cursor": {} }, true)
}

/// listCollections come il driver di Node (`nameOnly`, filtro)
pub fn list_collections(
    conn: &Conn,
    db: &str,
    filter: Document,
    name_only: bool,
) -> R<Vec<Document>> {
    conn.all(
        db,
        doc! { "listCollections": 1, "filter": filter, "nameOnly": name_only, "authorizedCollections": false, "cursor": {} },
        true,
    )
}

// ---- scritture ----

/// `hasAtomicOperators`: il primo campo comincia con "$" (in una pipeline, uno degli stadi)
fn has_atomic(v: &Bson) -> bool {
    match v {
        Bson::Array(a) => a.iter().any(has_atomic),
        Bson::Document(d) => d.keys().next().is_some_and(|k| k.starts_with('$')),
        _ => false,
    }
}

/// Valore numerico di un risultato del server
fn count_of(d: &Document, key: &str) -> i64 {
    match d.get(key) {
        Some(Bson::Int32(n)) => i64::from(*n),
        Some(Bson::Int64(n)) => *n,
        Some(Bson::Double(f)) => *f as i64,
        _ => 0,
    }
}

const MAX_BATCH_OPS: usize = 100_000;
const MAX_BATCH_BYTES: usize = 16 * 1024 * 1024 - 64 * 1024;

/// Lotti come quelli del driver (per numero e dimensione)
fn batches(items: Vec<Bson>) -> Vec<Vec<Bson>> {
    let mut out: Vec<Vec<Bson>> = vec![];
    let (mut cur, mut size) = (vec![], 0usize);
    for d in items {
        let n = mongodb::bson::to_vec(&doc! { "0": &d }).map_or(0, |b| b.len());
        if !cur.is_empty() && (cur.len() >= MAX_BATCH_OPS || size + n > MAX_BATCH_BYTES) {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(d);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `_id` dei documenti senza (`_id == null`): un ObjectId come fa il driver
fn with_id(d: Bson) -> (Bson, Bson) {
    // valori che non sono documenti: al server così come sono (li rifiuta lui)
    let Bson::Document(mut d) = d else {
        return (d, Bson::Null);
    };
    match d.get("_id") {
        Some(id) if !matches!(id, Bson::Null | Bson::Undefined) => {
            let id = id.clone();
            (Bson::Document(d), id)
        }
        _ => {
            let id = Bson::ObjectId(ObjectId::new());
            d.insert("_id", id.clone());
            (Bson::Document(d), id)
        }
    }
}

#[derive(Default)]
pub struct BulkResult {
    pub inserted: i64,
    pub matched: i64,
    pub modified: i64,
    pub deleted: i64,
    pub upserted: i64,
    pub upserted_ids: Vec<(usize, Bson)>,
    pub inserted_ids: Vec<(usize, Bson)>,
}

/// Operazioni di un bulkWrite già tradotte: inserimento, aggiornamento o cancellazione
pub enum Op {
    Insert(Bson),
    Update(Document),
    Delete(Document),
}

impl Op {
    fn kind(&self) -> u8 {
        match self {
            Op::Insert(_) => 0,
            Op::Update(_) => 1,
            Op::Delete(_) => 2,
        }
    }
}

/// Esegue le operazioni a gruppi dello stesso tipo, nell'ordine (ordered) o raggruppate per tipo
pub fn bulk(
    conn: &Conn,
    db: &str,
    coll: &str,
    ops: Vec<Op>,
    ordered: bool,
    extra: &Document,
) -> R<BulkResult> {
    let mut groups: Vec<(u8, Vec<(usize, Bson)>)> = vec![];
    let mut indexed: Vec<(usize, Op)> = ops.into_iter().enumerate().collect();
    if !ordered {
        indexed.sort_by_key(|(_, op)| op.kind());
    }
    for (i, op) in indexed {
        let k = op.kind();
        let d = match op {
            Op::Insert(d) => d,
            Op::Update(d) | Op::Delete(d) => Bson::Document(d),
        };
        match groups.last_mut() {
            Some((gk, list)) if *gk == k => list.push((i, d)),
            _ => groups.push((k, vec![(i, d)])),
        }
    }
    let mut r = BulkResult::default();
    let mut first_error: Option<String> = None;
    for (k, list) in groups {
        let indexes: Vec<usize> = list.iter().map(|(i, _)| *i).collect();
        let docs: Vec<Bson> = list.into_iter().map(|(_, d)| d).collect();
        let mut offset = 0;
        for batch in batches(docs) {
            let n = batch.len();
            let (name, field) = match k {
                0 => ("insert", "documents"),
                1 => ("update", "updates"),
                _ => ("delete", "deletes"),
            };
            if k == 0 {
                for (j, d) in batch.iter().enumerate() {
                    r.inserted_ids.push((
                        indexes[offset + j],
                        d.as_document()
                            .and_then(|d| d.get("_id"))
                            .cloned()
                            .unwrap_or(Bson::Null),
                    ));
                }
            }
            let mut cmd = doc! { name: coll, field: batch, "ordered": ordered };
            for (ek, ev) in extra {
                cmd.insert(ek, ev.clone());
            }
            let res = conn.command(db, cmd, false)?;
            let errors = res.get_array("writeErrors").ok().filter(|l| !l.is_empty());
            match k {
                0 => r.inserted += count_of(&res, "n"),
                1 => {
                    let ups: Vec<&Document> = res
                        .get_array("upserted")
                        .map(|l| l.iter().filter_map(Bson::as_document).collect())
                        .unwrap_or_default();
                    r.matched += count_of(&res, "n") - ups.len() as i64;
                    r.modified += count_of(&res, "nModified");
                    r.upserted += ups.len() as i64;
                    for u in ups {
                        let i = count_of(u, "index") as usize;
                        r.upserted_ids.push((
                            indexes[offset + i],
                            u.get("_id").cloned().unwrap_or(Bson::Null),
                        ));
                    }
                }
                _ => r.deleted += count_of(&res, "n"),
            }
            if let Some(list) = errors {
                let msg = list
                    .first()
                    .and_then(Bson::as_document)
                    .and_then(|d| d.get_str("errmsg").ok())
                    .unwrap_or("")
                    .to_string();
                if ordered {
                    return Err(Fail::Driver(msg));
                }
                first_error.get_or_insert(msg);
            }
            if let Ok(w) = res.get_document("writeConcernError") {
                first_error.get_or_insert(w.get_str("errmsg").unwrap_or("").to_string());
            }
            offset += n;
        }
    }
    if let Some(e) = first_error {
        return Err(Fail::Driver(e));
    }
    r.inserted_ids.sort_by_key(|(i, _)| *i);
    r.upserted_ids.sort_by_key(|(i, _)| *i);
    Ok(r)
}

/// `{ q, u, upsert?, multi?, hint?, arrayFilters?, collation? }` (makeUpdateStatement)
pub fn update_statement(
    filter: impl Into<Bson>,
    update: Bson,
    o: &Document,
    multi: bool,
) -> Document {
    let mut op = doc! { "q": filter.into(), "u": update };
    if let Ok(u) = o.get_bool("upsert") {
        op.insert("upsert", u);
    }
    if multi {
        op.insert("multi", true);
    }
    for k in ["hint", "arrayFilters", "collation"] {
        if js_truthy(o.get(k)) {
            op.insert(k, o.get(k).cloned().unwrap_or(Bson::Null));
        }
    }
    op
}

pub fn delete_statement(filter: impl Into<Bson>, o: &Document, many: bool) -> Document {
    let mut op = doc! { "q": filter.into(), "limit": if many { 0 } else { 1 } };
    for k in ["hint", "collation"] {
        if js_truthy(o.get(k)) {
            op.insert(k, o.get(k).cloned().unwrap_or(Bson::Null));
        }
    }
    op
}

/// Opzioni del comando di scrittura (comment, let, bypassDocumentValidation)
fn write_extra(o: &Document) -> Document {
    let mut e = Document::new();
    if o.get_bool("bypassDocumentValidation") == Ok(true) {
        e.insert("bypassDocumentValidation", true);
    }
    if js_truthy(o.get("let")) {
        e.insert("let", o.get("let").cloned().unwrap_or(Bson::Null));
    }
    if let Some(c) = o.get("comment").filter(|v| !matches!(v, Bson::Undefined)) {
        e.insert("comment", c.clone());
    }
    e
}

fn ordered(o: &Document) -> bool {
    o.get_bool("ordered").unwrap_or(true)
}

/// insertOne / insertMany: gli id inseriti
pub fn insert(
    conn: &Conn,
    db: &str,
    coll: &str,
    docs: Vec<Bson>,
    o: &Document,
) -> R<(i64, Vec<Bson>)> {
    if docs.is_empty() {
        return Err(invalid("Invalid BulkOperation, Batch cannot be empty"));
    }
    let ops: Vec<Op> = docs.into_iter().map(|d| Op::Insert(with_id(d).0)).collect();
    let r = bulk(conn, db, coll, ops, ordered(o), &write_extra(o))?;
    Ok((
        r.inserted,
        r.inserted_ids.into_iter().map(|(_, id)| id).collect(),
    ))
}

/// Risultato di updateOne/updateMany/replaceOne del driver di Node (UpdateResult)
fn update_result(
    conn: &Conn,
    db: &str,
    coll: &str,
    stmt: Document,
    o: &Document,
) -> R<Map<String, Value>> {
    let cmd = {
        let mut c = doc! { "update": coll, "updates": [stmt], "ordered": true };
        for (k, v) in write_extra(o) {
            c.insert(k, v);
        }
        c
    };
    let r = conn.write(db, cmd)?;
    let ups: Vec<&Document> = r
        .get_array("upserted")
        .map(|l| l.iter().filter_map(Bson::as_document).collect())
        .unwrap_or_default();
    let mut out = Map::new();
    out.insert("acknowledged".into(), json!(true));
    out.insert(
        "matchedCount".into(),
        json!(count_of(&r, "n") - ups.len() as i64),
    );
    out.insert("modifiedCount".into(), json!(count_of(&r, "nModified")));
    out.insert("upsertedCount".into(), json!(ups.len()));
    if let Some(id) = ups.first().and_then(|u| u.get("_id")) {
        out.insert("upsertedId".into(), to_json(id));
    }
    Ok(out)
}

pub fn update(
    conn: &Conn,
    db: &str,
    coll: &str,
    filter: Document,
    update: Bson,
    o: &Document,
    multi: bool,
) -> R<Map<String, Value>> {
    if !has_atomic(&update) {
        return Err(invalid("Update document requires atomic operators"));
    }
    update_result(
        conn,
        db,
        coll,
        update_statement(filter, update, o, multi),
        o,
    )
}

pub fn replace(
    conn: &Conn,
    db: &str,
    coll: &str,
    filter: Document,
    doc: Document,
    o: &Document,
) -> R<Map<String, Value>> {
    let doc = Bson::Document(doc);
    if has_atomic(&doc) {
        return Err(invalid(
            "Replacement document must not contain atomic operators",
        ));
    }
    update_result(conn, db, coll, update_statement(filter, doc, o, false), o)
}

pub fn delete(
    conn: &Conn,
    db: &str,
    coll: &str,
    filter: Document,
    o: &Document,
    many: bool,
) -> R<i64> {
    let mut c =
        doc! { "delete": coll, "deletes": [delete_statement(filter, o, many)], "ordered": true };
    for (k, v) in write_extra(o) {
        c.insert(k, v);
    }
    Ok(count_of(&conn.write(db, c)?, "n"))
}

/// Il driver di Node: `Array.from(key).flat().join('_')`
fn name_part(v: &Bson) -> String {
    match v {
        Bson::Null | Bson::Undefined => String::new(),
        Bson::Array(a) => a.iter().map(name_part).collect::<Vec<_>>().join(","),
        Bson::Document(_) => "[object Object]".into(),
        other => ejson::bson_string(other),
    }
}

const VALID_INDEX_OPTIONS: &[&str] = &[
    "background",
    "unique",
    "name",
    "partialFilterExpression",
    "sparse",
    "hidden",
    "expireAfterSeconds",
    "storageEngine",
    "collation",
    "version",
    "weights",
    "default_language",
    "language_override",
    "textIndexVersion",
    "2dsphereIndexVersion",
    "bits",
    "min",
    "max",
    "bucketSize",
    "wildcardProjection",
];

/// createIndexes con le descrizioni come le prepara il driver: { ...opzioni valide, name, key }
pub fn create_indexes(
    conn: &Conn,
    db: &str,
    coll: &str,
    specs: Vec<Document>,
    o: &Document,
) -> R<Vec<String>> {
    let mut indexes = vec![];
    let mut names = vec![];
    for s in specs {
        let key = match s.get("key") {
            Some(Bson::Document(k)) => k.clone(),
            _ => Document::new(),
        };
        let name = match s
            .get("name")
            .filter(|n| !matches!(n, Bson::Null | Bson::Undefined))
        {
            Some(n) => n.clone(),
            None => Bson::String(
                key.iter()
                    .flat_map(|(k, v)| [k.clone(), name_part(v)])
                    .collect::<Vec<_>>()
                    .join("_"),
            ),
        };
        let mut d = Document::new();
        for (k, v) in &s {
            if VALID_INDEX_OPTIONS.contains(&k.as_str()) {
                d.insert(if k == "version" { "v" } else { k.as_str() }, v.clone());
            }
        }
        names.push(ejson::bson_string(&name));
        d.insert("name", name);
        d.insert("key", key);
        indexes.push(Bson::Document(d));
    }
    let mut c = doc! { "createIndexes": coll, "indexes": indexes };
    if let Some(q) = o
        .get("commitQuorum")
        .filter(|v| !matches!(v, Bson::Null | Bson::Undefined))
    {
        c.insert("commitQuorum", q.clone());
    }
    conn.write(db, c)?;
    Ok(names)
}

pub fn create_index(conn: &Conn, db: &str, coll: &str, keys: Document, o: &Document) -> R<String> {
    let mut spec = o.clone();
    spec.insert("key", keys);
    Ok(create_indexes(conn, db, coll, vec![spec], o)?.remove(0))
}

/// drop: una collezione che non c'è non è un errore (driver di Node)
pub fn drop(conn: &Conn, db: &str, coll: &str) -> R<()> {
    match conn.command(db, doc! { "drop": coll }, false) {
        Err(Fail::Driver(m)) if m.contains("ns not found") => Ok(()),
        other => other.map(|_| ()),
    }
}

pub fn rename(conn: &Conn, db: &str, from: &str, to: &str, drop_target: bool) -> R<()> {
    conn.command(
        "admin",
        doc! { "renameCollection": format!("{db}.{from}"), "to": format!("{db}.{to}"), "dropTarget": drop_target },
        false,
    )?;
    Ok(())
}

const ILLEGAL_COMMAND_FIELDS: &[&str] = &[
    "w",
    "wtimeout",
    "timeoutMS",
    "j",
    "fsync",
    "pkFactory",
    "raw",
    "readPreference",
    "session",
    "readConcern",
    "writeConcern",
    "fieldsAsRaw",
    "useBigInt64",
    "promoteLongs",
    "promoteValues",
    "promoteBuffers",
    "bsonRegExp",
    "serializeFunctions",
    "ignoreUndefined",
    "enableUtf8Validation",
];

pub fn create_collection(conn: &Conn, db: &str, name: &str, o: &Document) -> R<()> {
    let mut c = doc! { "create": name };
    for (k, v) in o {
        if !matches!(v, Bson::Null | Bson::Undefined)
            && !ILLEGAL_COMMAND_FIELDS.contains(&k.as_str())
        {
            c.insert(k, v.clone());
        }
    }
    conn.command(db, c, false)?;
    Ok(())
}

// ---- istruzioni dell'editor ----

struct CursorOptions {
    find: FindOpts,
    terminal: Option<&'static str>,
}

/// Opzioni di un cursore di find dai modificatori in catena
fn cursor_options(stmt: &Statement) -> R<CursorOptions> {
    let mut o = FindOpts::default();
    let mut terminal = None;
    let int = |v: Option<&Bson>| {
        let n = to_number(v);
        let n = if n.is_nan() || n == 0.0 {
            0.0
        } else {
            n.trunc()
        };
        n.max(0.0)
    };
    for (name, args) in &stmt.chain {
        let a0 = args.first().filter(|v| !matches!(v, Bson::Undefined));
        match name.as_str() {
            "sort" => o.sort = Some(obj(a0, "sort", false)?),
            "limit" => o.limit = Some(int(a0)),
            "skip" => o.skip = Some(int(a0)),
            "projection" | "project" => o.projection = Some(obj(a0, name, false)?),
            "hint" => o.hint = a0.cloned(),
            "collation" => o.collation = Some(obj(a0, "collation", false)?),
            "maxTimeMS" => o.max_time = Some(to_number(a0)),
            "comment" => o.comment = a0.cloned(),
            "allowDiskUse" => o.allow_disk_use = Some(a0 != Some(&Bson::Boolean(false))),
            "count" => terminal = Some("count"),
            "itcount" => terminal = Some("itcount"),
            "size" => terminal = Some("size"),
            "explain" => terminal = Some("explain"),
            _ => {}
        }
    }
    Ok(CursorOptions { find: o, terminal })
}

/// Primi `limit` documenti di un cursore e se ce n'erano altri
fn take(cursor: Cursor<Document>, limit: usize) -> R<(Vec<Value>, bool)> {
    let mut out = vec![];
    for d in cursor {
        out.push(d?);
        if out.len() > limit {
            break;
        }
    }
    let truncated = out.len() > limit;
    out.truncate(limit);
    Ok((out.iter().map(doc_json).collect(), truncated))
}

/// Il riassunto di una scrittura (writeSummary): solo i campi che ci sono
fn bulk_summary(r: &BulkResult) -> Value {
    let ids = |l: &[(usize, Bson)]| {
        Value::Object(
            l.iter()
                .map(|(i, id)| (i.to_string(), to_json(id)))
                .collect(),
        )
    };
    json!({
        "insertedCount": r.inserted,
        "insertedIds": ids(&r.inserted_ids),
        "matchedCount": r.matched,
        "modifiedCount": r.modified,
        "deletedCount": r.deleted,
        "upsertedCount": r.upserted,
        "upsertedIds": ids(&r.upserted_ids),
    })
}

/// Un'operazione di bulkWrite di mongosh → istruzione del comando (BulkOperation.raw di Node)
fn bulk_op(v: &Bson) -> R<Op> {
    let Bson::Document(d) = v else {
        return Err(invalid("Operation must be an object with an operation key"));
    };
    let body = |k: &str| match d.get(k) {
        Some(Bson::Document(b)) => b.clone(),
        _ => Document::new(),
    };
    let raw = |b: &Document| {
        if b.contains_key("q") {
            Err(invalid("Raw operations are not allowed"))
        } else {
            Ok(())
        }
    };
    let get = |b: &Document, k: &str| b.get(k).cloned().unwrap_or(Bson::Undefined);
    if d.contains_key("insertOne") {
        let b = body("insertOne");
        let doc = match b.get("document") {
            Some(Bson::Document(doc)) => doc.clone(),
            _ => b,
        };
        return Ok(Op::Insert(with_id(Bson::Document(doc)).0));
    }
    for (name, multi) in [
        ("replaceOne", false),
        ("updateOne", false),
        ("updateMany", true),
    ] {
        if !d.contains_key(name) {
            continue;
        }
        let b = body(name);
        raw(&b)?;
        let u = get(
            &b,
            if name == "replaceOne" {
                "replacement"
            } else {
                "update"
            },
        );
        if name == "replaceOne" && has_atomic(&u) {
            return Err(invalid(
                "Replacement document must not use atomic operators",
            ));
        }
        if name != "replaceOne" && !has_atomic(&u) {
            return Err(invalid("Update document requires atomic operators"));
        }
        return Ok(Op::Update(update_statement(
            get(&b, "filter"),
            u,
            &b,
            multi,
        )));
    }
    for (name, many) in [("deleteOne", false), ("deleteMany", true)] {
        if d.contains_key(name) {
            let b = body(name);
            raw(&b)?;
            return Ok(Op::Delete(delete_statement(get(&b, "filter"), &b, many)));
        }
    }
    Err(invalid(
        "bulkWrite only supports insertOne, updateOne, updateMany, deleteOne, deleteMany",
    ))
}

/// findOneAndUpdate/Replace/Delete con il comando findAndModify
fn find_and_modify(conn: &Conn, stmt: &Statement, db: &str, coll: &str) -> R<Option<Document>> {
    let remove = stmt.method == "findOneAndDelete";
    let filter = obj(stmt.arg(0), "filter", false)?;
    let (update, o) = if remove {
        (None, obj(stmt.arg(1), "options", true)?)
    } else {
        let u = if stmt.method == "findOneAndReplace" {
            Bson::Document(obj(stmt.arg(1), "document", false)?)
        } else {
            match stmt.arg(1) {
                Some(v @ (Bson::Document(_) | Bson::Array(_))) => v.clone(),
                _ => return Err(invalid("Argument \"update\" must be an object")),
            }
        };
        if stmt.method == "findOneAndUpdate" && !has_atomic(&u) {
            return Err(invalid("Update document requires atomic operators"));
        }
        if stmt.method == "findOneAndReplace" && has_atomic(&u) {
            return Err(invalid(
                "Replacement document must not contain atomic operators",
            ));
        }
        (Some(u), obj(stmt.arg(2), "options", true)?)
    };
    let mut c = doc! { "findAndModify": coll, "query": filter, "remove": remove, "new": false, "upsert": false };
    if let Some(Bson::Document(s)) = o.get("sort")
        && let Some(s) = format_sort(s)?
    {
        c.insert("sort", s);
    }
    if js_truthy(o.get("projection")) {
        c.insert("fields", o.get("projection").cloned().unwrap_or(Bson::Null));
    }
    if js_truthy(o.get("maxTimeMS")) {
        c.insert(
            "maxTimeMS",
            o.get("maxTimeMS").cloned().unwrap_or(Bson::Null),
        );
    }
    if js_truthy(o.get("let")) {
        c.insert("let", o.get("let").cloned().unwrap_or(Bson::Null));
    }
    if let Some(cm) = o.get("comment").filter(|v| !matches!(v, Bson::Undefined)) {
        c.insert("comment", cm.clone());
    }
    if let Some(u) = update {
        c.insert("update", u);
        c.insert("new", o.get_str("returnDocument") == Ok("after"));
        c.insert("upsert", o.get_bool("upsert") == Ok(true));
        if o.get_bool("bypassDocumentValidation") == Ok(true) {
            c.insert("bypassDocumentValidation", true);
        }
        if js_truthy(o.get("arrayFilters")) {
            c.insert(
                "arrayFilters",
                o.get("arrayFilters").cloned().unwrap_or(Bson::Null),
            );
        }
    }
    for k in ["collation", "hint"] {
        if js_truthy(o.get(k)) {
            c.insert(k, o.get(k).cloned().unwrap_or(Bson::Null));
        }
    }
    let r = conn.command(db, c, false)?;
    Ok(match r.get("value") {
        Some(Bson::Document(d)) => Some(d.clone()),
        _ => None,
    })
}

/// Cursore di lettura per l'export (find o aggregate senza $out/$merge)
pub fn export_cursor(conn: &Conn, stmt: &Statement) -> R<Cursor<Document>> {
    let db = stmt.database.clone().unwrap_or_default();
    let coll = stmt.collection.clone().unwrap_or_default();
    if stmt.method == "aggregate" {
        let pipeline = arr_or_empty(stmt.arg(0), "pipeline")?;
        let mut o = obj(stmt.arg(1), "options", true)?;
        o.insert("maxTimeMS", 300_000);
        return conn.cursor(&db, aggregate_cmd(&coll, pipeline, &o), true);
    }
    let CursorOptions { find: mut o, .. } = cursor_options(stmt)?;
    let filter = obj(stmt.arg(0), "filter", true)?;
    if js_truthy(stmt.arg(1)) {
        o.projection = Some(obj(stmt.arg(1), "projection", true)?);
    }
    o.max_time = Some(300_000.0);
    conn.cursor(&db, find_cmd(&coll, filter, &o)?, true)
}

/// Documenti toccati da una modifica, per la conferma (None se non si può sapere in fretta)
pub fn matches(conn: &Conn, stmt: &Statement) -> Option<Bson> {
    if stmt.kind != Kind::Collection {
        return None;
    }
    let db = stmt.database.as_deref()?;
    let coll = stmt.collection.as_deref()?;
    const FILTER: &[&str] = &[
        "updateOne",
        "updateMany",
        "deleteOne",
        "deleteMany",
        "replaceOne",
        "findOneAndUpdate",
        "findOneAndReplace",
        "findOneAndDelete",
    ];
    if FILTER.contains(&stmt.method.as_str()) {
        let filter = obj(stmt.arg(0), "filter", true).ok()?;
        let mut o = doc! { "maxTimeMS": 5000 };
        if stmt.method.contains("One") {
            o.insert("limit", 1);
        }
        return count_documents(conn, db, coll, filter, &o).ok();
    }
    if stmt.method == "drop" {
        return estimated_count(conn, db, coll, 5000.0).ok();
    }
    None
}

fn value(kind: &str, v: Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("kind".into(), json!(kind));
    m.insert(if kind == "write" { "result" } else { "value" }.into(), v);
    m
}

fn names_sorted(list: Vec<Document>) -> Value {
    let mut names: Vec<String> = list
        .iter()
        .filter_map(|c| c.get_str("name").ok().map(str::to_string))
        .collect();
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    json!(names)
}

/// Esegue l'istruzione: `{ kind: 'documents' | 'value' | 'write' | 'use', …, ms }`
pub fn run(conn: &Conn, stmt: &Statement, limit: usize) -> R<Map<String, Value>> {
    let started = now_ms();
    let mut r = run_inner(conn, stmt, limit)?;
    r.insert("ms".into(), json!(now_ms() - started));
    Ok(r)
}

fn run_inner(conn: &Conn, stmt: &Statement, limit: usize) -> R<Map<String, Value>> {
    let db = stmt
        .database
        .clone()
        .unwrap_or_else(|| conn.default_db.clone());
    match stmt.kind {
        Kind::Show if stmt.what == "databases" => {
            let r = conn.command(
                "admin",
                doc! { "listDatabases": 1, "nameOnly": false },
                true,
            )?;
            let list: Vec<Value> = r
                .get_array("databases")
                .map(|l| l.iter().filter_map(Bson::as_document).collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|d| {
                    json!({ "name": d.get_str("name").unwrap_or(""), "sizeOnDisk": js::num(to_number(d.get("sizeOnDisk").filter(|v| !matches!(v, Bson::Null)).or(Some(&Bson::Int32(0))))) })
                })
                .collect();
            return Ok(value("value", json!(list)));
        }
        Kind::Show => {
            let list = list_collections(conn, &db, Document::new(), true)?;
            return Ok(value("value", names_sorted(list)));
        }
        Kind::Use => {
            let mut m = Map::new();
            m.insert("kind".into(), json!("use"));
            m.insert("database".into(), json!(db));
            return Ok(m);
        }
        Kind::Db => return run_db(conn, stmt, &db),
        Kind::Collection => {}
    }

    let coll = stmt.collection.clone().unwrap_or_default();
    let a = |i: usize| stmt.arg(i);
    let max_time = || jsnum(QUERY_TIMEOUT_MS);
    let write = |v: Value| Ok(value("write", v));
    let documents = |docs: Vec<Value>, truncated: bool| {
        let mut m = Map::new();
        m.insert("kind".into(), json!("documents"));
        m.insert("documents".into(), json!(docs));
        m.insert("truncated".into(), json!(truncated));
        m
    };
    match stmt.method.as_str() {
        "find" => {
            let filter = obj(a(0), "filter", true)?;
            let CursorOptions {
                find: mut o,
                terminal,
            } = cursor_options(stmt)?;
            if a(1).is_some() && o.projection.is_none() {
                o.projection = Some(obj(a(1), "projection", true)?);
            }
            if matches!(terminal, Some("count" | "itcount" | "size")) {
                let mut co = doc! { "maxTimeMS": max_time() };
                if let Some(s) = o.skip.filter(|s| *s != 0.0) {
                    co.insert("skip", jsnum(s));
                }
                if let Some(l) = o.limit.filter(|l| *l != 0.0) {
                    co.insert("limit", jsnum(l));
                }
                return Ok(value(
                    "value",
                    to_json(&count_documents(conn, &db, &coll, filter, &co)?),
                ));
            }
            if terminal == Some("explain") {
                let cmd = doc! { "explain": find_cmd(&coll, filter, &o)?, "verbosity": "allPlansExecution" };
                return Ok(value("value", doc_json(&conn.command(&db, cmd, true)?)));
            }
            let max = match o.limit.filter(|l| *l != 0.0) {
                Some(l) => l.min(limit as f64),
                None => limit as f64,
            };
            if o.max_time.is_none() {
                o.max_time = Some(QUERY_TIMEOUT_MS);
            }
            o.limit = Some(max + 1.0);
            let source_filter = doc_json(&filter);
            let (docs, truncated) = take(
                conn.cursor(&db, find_cmd(&coll, filter, &o)?, true)?,
                max as usize,
            )?;
            let mut m = documents(docs, truncated);
            m.insert(
                "source".into(),
                json!({ "database": db, "collection": coll, "filter": source_filter }),
            );
            Ok(m)
        }
        "findOne" => {
            let filter = obj(a(0), "filter", true)?;
            let mut o = FindOpts {
                limit: Some(-1.0),
                max_time: Some(QUERY_TIMEOUT_MS),
                ..Default::default()
            };
            if a(1).is_some() {
                o.projection = Some(obj(a(1), "projection", true)?);
            }
            let (docs, _) = take(conn.cursor(&db, find_cmd(&coll, filter, &o)?, true)?, 1)?;
            let mut m = documents(docs, false);
            m.insert(
                "source".into(),
                json!({ "database": db, "collection": coll }),
            );
            Ok(m)
        }
        "aggregate" => {
            let pipeline = arr_or_empty(a(0), "pipeline")?;
            if !stmt.read {
                let o = obj(a(1), "options", true)?;
                conn.all(&db, aggregate_cmd(&coll, pipeline, &o), false)?;
                return write(json!({ "ok": 1 }));
            }
            let CursorOptions { find: co, terminal } = cursor_options(stmt)?;
            if terminal == Some("explain") {
                let o = obj(a(1), "options", true)?;
                let cmd = doc! { "explain": aggregate_cmd(&coll, pipeline, &o), "verbosity": "allPlansExecution" };
                return Ok(value("value", doc_json(&conn.command(&db, cmd, true)?)));
            }
            let mut o = doc! { "maxTimeMS": max_time() };
            for (k, v) in obj(a(1), "options", true)? {
                o.insert(k, v);
            }
            if co.allow_disk_use == Some(true) {
                o.insert("allowDiskUse", true);
            }
            let (docs, truncated) = take(
                conn.cursor(&db, aggregate_cmd(&coll, pipeline, &o), true)?,
                limit,
            )?;
            Ok(documents(docs, truncated))
        }
        "countDocuments" => {
            let mut o = doc! { "maxTimeMS": max_time() };
            for (k, v) in obj(a(1), "options", true)? {
                o.insert(k, v);
            }
            let n = count_documents(conn, &db, &coll, obj(a(0), "filter", true)?, &o)?;
            Ok(value("value", to_json(&n)))
        }
        "count" => {
            let n = count_documents(
                conn,
                &db,
                &coll,
                obj(a(0), "filter", true)?,
                &doc! { "maxTimeMS": max_time() },
            )?;
            Ok(value("value", to_json(&n)))
        }
        "estimatedDocumentCount" => Ok(value(
            "value",
            to_json(&estimated_count(conn, &db, &coll, QUERY_TIMEOUT_MS)?),
        )),
        "distinct" => {
            let key = str_arg(a(0), "distinct")?;
            let filter = obj(a(1), "filter", true)?;
            let r = conn.command(
                &db,
                doc! { "distinct": &coll, "key": key, "query": filter, "maxTimeMS": max_time() },
                true,
            )?;
            let values = r.get_array("values").cloned().unwrap_or_default();
            let mut m = value(
                "value",
                to_json(&Bson::Array(values.iter().take(limit).cloned().collect())),
            );
            m.insert("truncated".into(), json!(values.len() > limit));
            Ok(m)
        }
        "getIndexes" | "indexes" => Ok(value(
            "value",
            json!(
                list_indexes(conn, &db, &coll)?
                    .iter()
                    .map(doc_json)
                    .collect::<Vec<_>>()
            ),
        )),
        "stats" => {
            let p = vec![Bson::Document(
                doc! { "$collStats": { "storageStats": {} } },
            )];
            let list = conn.all(&db, aggregate_cmd(&coll, p, &Document::new()), true)?;
            let s = list
                .first()
                .and_then(|d| d.get_document("storageStats").ok())
                .cloned()
                .unwrap_or_default();
            Ok(value("value", doc_json(&s)))
        }
        // ---- modifiche (già confermate) ----
        "insertOne" => {
            let (doc, o) = (obj(a(0), "document", false)?, obj(a(1), "options", true)?);
            let (_, ids) = insert(conn, &db, &coll, vec![Bson::Document(doc)], &o)?;
            write(json!({ "acknowledged": true, "insertedId": to_json(&ids[0]) }))
        }
        "insertMany" => {
            let docs = arr(a(0), "documents")?;
            let o = obj(a(1), "options", true)?;
            let docs = docs
                .into_iter()
                .map(|d| match d {
                    Bson::Document(d) => Ok(d),
                    _ => Err(invalid("Document must be an object")),
                })
                .collect::<R<Vec<_>>>()?;
            let docs = docs.into_iter().map(Bson::Document).collect();
            let (n, ids) = insert(conn, &db, &coll, docs, &o)?;
            let ids: Map<String, Value> = ids
                .iter()
                .enumerate()
                .map(|(i, id)| (i.to_string(), to_json(id)))
                .collect();
            write(json!({ "acknowledged": true, "insertedCount": n, "insertedIds": ids }))
        }
        "updateOne" | "updateMany" => {
            let update = match a(1) {
                Some(u) if is_obj(Some(u)) || matches!(u, Bson::Array(_)) => u.clone(),
                _ => return Err(err("shell_argument", json!({ "what": stmt.method })).into()),
            };
            let (filter, o) = (obj(a(0), "filter", false)?, obj(a(2), "options", true)?);
            let r = self::update(
                conn,
                &db,
                &coll,
                filter,
                update,
                &o,
                stmt.method == "updateMany",
            )?;
            write(Value::Object(r))
        }
        "replaceOne" => {
            let (filter, doc, o) = (
                obj(a(0), "filter", false)?,
                obj(a(1), "document", false)?,
                obj(a(2), "options", true)?,
            );
            write(Value::Object(replace(conn, &db, &coll, filter, doc, &o)?))
        }
        "deleteOne" | "deleteMany" => {
            let (filter, o) = (obj(a(0), "filter", false)?, obj(a(1), "options", true)?);
            let n = delete(conn, &db, &coll, filter, &o, stmt.method == "deleteMany")?;
            write(json!({ "acknowledged": true, "deletedCount": n }))
        }
        "findOneAndUpdate" | "findOneAndReplace" | "findOneAndDelete" => {
            let d = find_and_modify(conn, stmt, &db, &coll)?;
            let mut m = documents(d.iter().map(doc_json).collect(), false);
            m.insert("wrote".into(), json!(true));
            Ok(m)
        }
        "bulkWrite" => {
            let ops = arr(a(0), "operations")?;
            let o = obj(a(1), "options", true)?;
            if ops.is_empty() {
                return Err(invalid("Invalid BulkOperation, Batch cannot be empty"));
            }
            let ops = ops.iter().map(bulk_op).collect::<R<Vec<_>>>()?;
            let r = bulk(conn, &db, &coll, ops, ordered(&o), &write_extra(&o))?;
            write(bulk_summary(&r))
        }
        "createIndex" => {
            let (keys, o) = (obj(a(0), "keys", false)?, obj(a(1), "options", true)?);
            write(json!({ "name": create_index(conn, &db, &coll, keys, &o)? }))
        }
        "createIndexes" => {
            let specs = arr(a(0), "indexes")?
                .into_iter()
                .map(|k| doc! { "key": k })
                .collect();
            let o = obj(a(1), "options", true)?;
            write(json!({ "names": create_indexes(conn, &db, &coll, specs, &o)? }))
        }
        "dropIndex" => {
            let ix = match a(0) {
                Some(Bson::String(s)) => Bson::String(s.clone()),
                Some(v) if is_obj(Some(v)) => v.clone(),
                _ => return Err(err("shell_argument", json!({ "what": "dropIndex" })).into()),
            };
            conn.command(&db, doc! { "dropIndexes": &coll, "index": ix }, false)?;
            write(json!({ "ok": 1 }))
        }
        "dropIndexes" => {
            conn.command(&db, doc! { "dropIndexes": &coll, "index": "*" }, false)?;
            write(json!({ "ok": 1 }))
        }
        "drop" => {
            drop(conn, &db, &coll)?;
            write(json!({ "dropped": coll }))
        }
        "renameCollection" => {
            let to = str_arg(a(0), "renameCollection")?;
            rename(conn, &db, &coll, &to, a(1) == Some(&Bson::Boolean(true)))?;
            write(json!({ "renamed": to }))
        }
        other => Err(err(
            "shell_unsupported",
            json!({ "method": format!(".{other}()") }),
        )
        .into()),
    }
}

fn run_db(conn: &Conn, stmt: &Statement, db: &str) -> R<Map<String, Value>> {
    let a = |i: usize| stmt.arg(i);
    let v: Value = match stmt.method.as_str() {
        "getCollectionNames" => names_sorted(list_collections(conn, db, Document::new(), true)?),
        "getCollectionInfos" => {
            let list = list_collections(conn, db, obj(a(0), "filter", true)?, false)?;
            json!(list.iter().map(doc_json).collect::<Vec<_>>())
        }
        "stats" => {
            let mut c = doc! { "dbStats": 1 };
            if a(0).is_some() {
                c.insert("scale", jsnum(to_number(a(0))));
            }
            doc_json(&promote_longs(conn.command(db, c, true)?))
        }
        "version" => {
            let r = conn.command("admin", doc! { "buildInfo": 1 }, true)?;
            to_json(r.get("version").unwrap_or(&Bson::Undefined))
        }
        "getName" => json!(db),
        "runCommand" | "adminCommand" => {
            let cmd = obj(a(0), &stmt.method, false)?;
            doc_json(&promote_longs(conn.command(db, cmd, false)?))
        }
        "createCollection" => {
            create_collection(
                conn,
                db,
                &str_arg(a(0), "createCollection")?,
                &obj(a(1), "options", true)?,
            )?;
            return Ok(value("write", json!({ "ok": 1 })));
        }
        "createView" => {
            let name = str_arg(a(0), "createView")?;
            let mut o = doc! { "viewOn": str_arg(a(1), "createView")?, "pipeline": arr_or_empty(a(2), "pipeline")? };
            for (k, v) in obj(a(3), "options", true)? {
                o.insert(k, v);
            }
            create_collection(conn, db, &name, &o)?;
            return Ok(value("write", json!({ "ok": 1 })));
        }
        "dropDatabase" => {
            conn.command(db, doc! { "dropDatabase": 1 }, false)?;
            return Ok(value("write", json!({ "dropped": db })));
        }
        other => {
            return Err(err(
                "shell_unsupported",
                json!({ "method": format!("db.{other}()") }),
            )
            .into());
        }
    };
    Ok(value(if stmt.read { "value" } else { "write" }, v))
}
