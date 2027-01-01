//! The local web UI: a std-only HTTP server bound to 127.0.0.1, serving a single-page app and
//! a small JSON API. Every mutation goes through the same `ops` functions the CLI uses, so the
//! UI can never produce a file SolidCraft Routing would refuse — and the checks run before every write.
//!
//! Binding to 127.0.0.1 keeps other machines out, but not other web pages in the user's own
//! browser. So every request must name this server in its `Host` (which defeats DNS
//! rebinding), a request with an `Origin` must come from this server's own page, and every
//! POST or PUT must say `Content-Type: application/json` (which a cross-site page can only send
//! after a CORS preflight, and this server answers none).
//!
//! The API:
//!   GET    /api/dbs                    list the databases in the folder
//!   POST   /api/new                    create one  {"name", "starter"}
//!   POST   /api/import                 open a picked file {"name", "content"} -> {"name", "imported"};
//!                                      a Vectric .vtdb comes as {"name", "vtdb": base64}, and the
//!                                      reply adds "tools" (how many) and "notes" (what was left out)
//!   DELETE /api/db/NAME                remove the file
//!   POST   /api/db/NAME/rename         {"name"}                     change the database's file name
//!   GET    /api/db/NAME                the whole library, as SolidCraft Routing writes it (ETag: its version)
//!   POST   /api/db/NAME/add            add a tool   (ToolSpec)      -> {"id"}
//!   PUT    /api/db/NAME/tool           edit a tool  {"id", spec}
//!   POST   /api/db/NAME/delete         {"id"}
//!   POST   /api/db/NAME/duplicate      {"id", "name"?, "group"?}    -> {"id"}
//!   POST   /api/db/NAME/group/add      {"name"}                     add an empty group
//!   POST   /api/db/NAME/group/delete   {"name"}                     remove a group (tools -> Ungrouped)
//!   POST   /api/db/NAME/material/add   {"name"}                     add a material
//!   POST   /api/db/NAME/material/delete {"name"}                    remove one, and its cutting data -> {"rows"}
//!
//! The folder's machine library (machines.json; it and materials.json are beside the tool
//! databases, or above them when the folder is SolidCraft's tool-libraries):
//!   GET    /api/machines               the whole library (ETag: its version); 404 when none
//!   POST   /api/machines/create        make it with the starter machines
//!   POST   /api/machines/add           add a machine (MachineSpec)   -> {"id"}
//!   PUT    /api/machines/machine       edit one {"id", spec}
//!   POST   /api/machines/copy          {"id", "name"?}               -> {"id"}
//!   POST   /api/machines/delete        {"id"}                        the tools keep their data for it
//!   POST   /api/machines/restore-starters  add the starters it lacks -> {"added", "skipped"}
//!   POST   /api/machines/import        {"content", "preview"?}       -> {"added", "updated", "skipped"}
//!   GET    /api/machines/uses          each machine's tools, and the names in the tool databases
//!                                      that find no machine -> {"machines", "unknown"}
//!   POST   /api/machines/link          {"name", "id"}                put such a name's rows and
//!                                      numbers on a machine -> {"entries", "dbs"}
//!
//! The folder's material database (materials.json):
//!   GET    /api/materials              the whole database (ETag: its version); 404 when the
//!                                      folder has none yet
//!   POST   /api/materials/create       make it with the starter set — never empty
//!   POST   /api/materials/add          add a material (MaterialSpec) -> {"id"}
//!   PUT    /api/materials/material     edit one {"id", spec}
//!   POST   /api/materials/copy         {"id", "name"?}               -> {"id"}
//!   POST   /api/materials/delete       {"id"}                        remove it, and its cutting
//!                                      rows and list entries in every tool database of the
//!                                      folder -> {"rows", "dbs", "unlinked"}
//!   POST   /api/materials/restore-starters  add the starters it lacks -> {"added", "skipped"}
//!   GET    /api/materials/uses/ID      its cutting data across the folder's tools -> {"rows"}
//!   GET    /api/coherence              how the folder's files say to each other: usage per
//!                                      material, orphan cutting rows, unused materials, and the
//!                                      name-list gaps (Coherence)
//!
//! The folder's Vectric tool databases (.vtdb), edited in place (`crate::vtdb`), on the page
//! at /vectric. Each database's version is `tag` in its replies; a change sends it as `If-Match`
//! and is refused with 409 when anything in the database changed since. Changes reply with the
//! new `tag`, and `backup` when the change made the day's backup.
//!   GET    /api/vtdb                   the .vtdb files -> {"files": [{"name", "ok", "tools"|"error"}]}
//!   GET    /api/vtdb/NAME              the tree, machines (names and every column), materials,
//!                                      how many cutting rows use each, and editable columns
//!   GET    /api/vtdb/NAME/tool/ID      one tool: geometry and cutting rows
//!   POST   /api/vtdb/NAME/set          {"table": geometry|cutting|entry|machine|material, "id",
//!                                       "changes": {COL: text}}
//!   POST   /api/vtdb/NAME/save         {"sets": [such changes]}: all in one transaction
//!   POST   /api/vtdb/NAME/add          {"folder": ID|null, "changes"}          -> {"id"}
//!   POST   /api/vtdb/NAME/copy         {"id", "folder"?: ID|null, "name"?}     -> {"id"}
//!   POST   /api/vtdb/NAME/remove       {"id"}
//!   POST   /api/vtdb/NAME/add-folder   {"parent": ID|null, "name"}            -> {"id"}
//!   POST   /api/vtdb/NAME/remove-folder {"id"}
//!   POST   /api/vtdb/NAME/move         {"kind": tool|folder, "id", and "parent": ID|null with
//!                                      "position"? (0 the first; else the end), or "before" /
//!                                      "after": ENTRY}
//!   POST   /api/vtdb/NAME/add-cutting  {"id", "machine", "material": ID|null, "from"?: ID|null,
//!                                      "from_row"?: ENTITY, "changes"?}  a copy of a material's row
//!                                      on that machine, or of any of the tool's rows
//!   POST   /api/vtdb/NAME/remove-cutting {"entity"}
//!   POST   /api/vtdb/NAME/add-material {"name"}                              -> {"id"}
//!   POST   /api/vtdb/NAME/remove-material {"id"}  (one no cutting row uses)
//!   POST   /api/vtdb/NAME/remove-machine  {"id"}  (one no cutting row uses)
//!   POST   /api/vtdb/NAME/copy-cutting {"from", "to": machine ids, "material"?: all|any|ID,
//!                                       "folder"?: ID, "replace"?, "dry_run"?}
//!                                      -> {"copied", "replaced", "skipped", "tools"}
//!
//! A request that changes a database may send `If-Match` with the ETag its page loaded; when
//! the file has changed since (another tab, the CLI, SolidCraft Routing), it is refused with 409 and
//! nothing is written.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::Deserialize;

use crate::coherence;
use crate::db::{Library, ToolKind};
use crate::machines::{Machines, MACHINES_FILE};
use crate::materials::{folded, Materials, MATERIALS_FILE};
use crate::ops::{self, ToolSpec};
use crate::store;

const INDEX_HTML: &str = include_str!("../ui/index.html");
const LOGO_SVG: &str = include_str!("../ui/logo.svg");
const VECTRIC_HTML: &str = include_str!("../ui/vectric.html");

/// The largest request body accepted. A picked database file is the biggest thing the UI sends;
/// a few hundred tools are well under 1 MiB.
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// The longest request or header line, and the most header lines.
const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 100;
/// A connection that sends nothing for this long is dropped.
const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// One write at a time: two requests changing the same file never interleave their
/// load-change-save, so neither loses the other's change.
static WRITE: Mutex<()> = Mutex::new(());

fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One Vectric database request at a time, reads too. The Vault opens a .vtdb with exclusive
/// locking (see `Vtdb::open`), so a second connection meanwhile would be refused at once, not
/// made to wait.
static VTDB: Mutex<()> = Mutex::new(());

/// Bind, announce, optionally open the browser, then serve until the process dies.
pub fn run(dir: PathBuf, port: u16, open_browser: bool) -> std::io::Result<()> {
    if !dir.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("no such folder: {}", dir.display())));
    }
    let dir = databases_folder(dir);
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    println!("CAMCarve Vault  ->  http://{addr}");
    println!("databases in  {}", dir.display());
    if open_browser {
        open_in_browser(&format!("http://{addr}"));
    }
    serve(listener, dir);
    Ok(())
}

fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).status();
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("cmd").args(["/C", "start", "", url]).status();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let r = std::process::Command::new("xdg-open").arg(url).status();
    if !matches!(r, Ok(s) if s.success()) {
        println!("open {url} in your browser");
    }
}

/// The accept loop, one thread per connection. Public so tests can bind port 0 and drive it.
pub fn serve(listener: TcpListener, dir: PathBuf) {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let dir = dir.clone();
        thread::spawn(move || handle(stream, &dir, port));
    }
}

// ------------------------------------------------------------------ http ----

struct Request {
    method: String,
    /// Path segments, percent-decoded, leading empty segment dropped.
    segments: Vec<String>,
    /// Header names in lower case.
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// Why a request couldn't be read: an HTTP status and a message.
struct Refusal(&'static str, String);

fn read_line_limited(reader: &mut impl BufRead, line: &mut String) -> Result<usize, Refusal> {
    let n = reader.take(MAX_LINE).read_line(line).map_err(|e| Refusal("400 Bad Request", format!("unreadable request: {e}")))?;
    if n as u64 >= MAX_LINE && !line.ends_with('\n') {
        return Err(Refusal("431 Request Header Fields Too Large", "a request line is too long".into()));
    }
    Ok(n)
}

fn read_request(stream: &TcpStream) -> Result<Request, Refusal> {
    let clone = stream.try_clone().map_err(|e| Refusal("500 Internal Server Error", e.to_string()))?;
    let mut reader = BufReader::new(clone);
    let mut line = String::new();
    read_line_limited(&mut reader, &mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, _) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if read_line_limited(&mut reader, &mut h)? == 0 {
            break;
        }
        let h = h.trim();
        if h.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(Refusal("431 Request Header Fields Too Large", "too many headers".into()));
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let length = match headers.iter().find(|(k, _)| k == "content-length") {
        None => 0,
        Some((_, v)) => v.parse::<usize>().map_err(|_| Refusal("400 Bad Request", "a bad Content-Length".into()))?,
    };
    if length > MAX_BODY {
        return Err(Refusal("413 Content Too Large", format!("the request is over {} MiB", MAX_BODY / (1024 * 1024))));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).map_err(|e| Refusal("400 Bad Request", format!("the body was cut short: {e}")))?;
    let segments: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(percent_decode).collect();
    let body = String::from_utf8(body).map_err(|_| Refusal("400 Bad Request", "the body isn't UTF-8".into()))?;
    Ok(Request { method, segments, headers, body })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
    while i < bytes.len() {
        match (bytes[i], hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a `Host` header or an origin's authority names this server: 127.0.0.1 or
/// localhost, on this port when it gives one.
fn is_this_server(authority: &str, port: u16) -> bool {
    let (host, p) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (authority, None),
    };
    let host_ok = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1";
    host_ok && p.is_none_or(|p| p.parse::<u16>().ok() == Some(port))
}

/// Refuse anything a web page other than this server's own could have sent.
fn check_origin(req: &Request, port: u16) -> Result<(), String> {
    match req.header("host") {
        Some(h) if is_this_server(h, port) => {}
        _ => return Err("this server only answers requests addressed to 127.0.0.1 or localhost".into()),
    }
    if let Some(origin) = req.header("origin") {
        let ours = origin.strip_prefix("http://").is_some_and(|a| is_this_server(a, port));
        if !ours {
            return Err(format!("requests from {origin} are not accepted"));
        }
    }
    if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT") {
        let ct = req.header("content-type").unwrap_or("");
        let mime = ct.split(';').next().unwrap_or("").trim();
        if !mime.eq_ignore_ascii_case("application/json") {
            return Err("requests with a body must be Content-Type: application/json".into());
        }
    }
    Ok(())
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, extra: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

fn json_response(stream: &mut TcpStream, status: &str, extra: &str, value: &serde_json::Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    respond(stream, status, "application/json", extra, &body);
}

/// An API error: an HTTP status and a message for the user.
struct ApiError(&'static str, String);

impl From<String> for ApiError {
    /// The ops' errors are all user errors — a bad field, a clash, a refused change.
    fn from(m: String) -> Self {
        ApiError("400 Bad Request", m)
    }
}

type ApiResult = Result<serde_json::Value, ApiError>;

fn handle(mut stream: TcpStream, dir: &Path, port: u16) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let req = match read_request(&stream) {
        Ok(r) => r,
        Err(Refusal(status, msg)) => {
            json_response(&mut stream, status, "", &serde_json::json!({ "error": msg }));
            return;
        }
    };
    if let Err(m) = check_origin(&req, port) {
        json_response(&mut stream, "403 Forbidden", "", &serde_json::json!({ "error": m }));
        return;
    }
    let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", []) => respond(&mut stream, "200 OK", "text/html; charset=utf-8", "", INDEX_HTML.as_bytes()),
        ("GET", ["logo.svg"]) => respond(&mut stream, "200 OK", "image/svg+xml", "", LOGO_SVG.as_bytes()),
        ("GET", ["vectric"]) => respond(&mut stream, "200 OK", "text/html; charset=utf-8", "", VECTRIC_HTML.as_bytes()),
        ("GET", ["api", "db", name]) => match get_db(dir, name) {
            Ok((lib, tag)) => json_response(&mut stream, "200 OK", &format!("ETag: \"{tag}\"\r\n"), &lib),
            Err(ApiError(status, m)) => json_response(&mut stream, status, "", &serde_json::json!({ "error": m })),
        },
        ("GET", ["api", "materials"]) => match get_materials(dir) {
            Ok((db, tag)) => json_response(&mut stream, "200 OK", &format!("ETag: \"{tag}\"\r\n"), &db),
            Err(ApiError(status, m)) => json_response(&mut stream, status, "", &serde_json::json!({ "error": m })),
        },
        ("GET", ["api", "machines"]) => match get_machines(dir) {
            Ok((db, tag)) => json_response(&mut stream, "200 OK", &format!("ETag: \"{tag}\"\r\n"), &db),
            Err(ApiError(status, m)) => json_response(&mut stream, status, "", &serde_json::json!({ "error": m })),
        },
        _ => {
            let (status, value) = match route(dir, &req, &segs) {
                Ok(v) => ("200 OK", v),
                Err(ApiError(status, m)) => (status, serde_json::json!({ "error": m })),
            };
            json_response(&mut stream, status, "", &value);
        }
    }
}

fn body<'a, T: Deserialize<'a>>(req: &'a Request) -> Result<T, ApiError> {
    serde_json::from_str(&req.body).map_err(|e| ApiError("400 Bad Request", format!("bad request: {e}")))
}

fn from_value<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("bad request: {e}"))
}

/// A laser's figures where the body left the field out: full power, one pass — the figures
/// SolidCraft Routing gives a new laser's, and the same reason the command line's `laser_figures` gives
/// them. A field the body gives as 0 stays 0 for the row's own check to refuse: the page always
/// sends numbers, so a 0 from it is the user's own, and an entered value is never changed
/// without approval. A laser's speed has no such figure: a row the body left without one is
/// refused here, for a router's default feed is no laser's speed. A cutter's rows are not
/// touched — `new_cutting` judges a cutter's passes by nothing, and the page keeps a laser's
/// fields when a laser becomes a cutter.
fn laser_defaults(spec: &mut serde_json::Value) -> Result<(), String> {
    let Some(rows) = spec.get_mut("cutting").and_then(|c| c.as_array_mut()) else { return Ok(()) };
    for row in rows {
        let Some(obj) = row.as_object_mut() else { continue };
        if !obj.contains_key("feed") {
            return Err("a laser's row needs its speed — a row left without one is refused, for a router's default feed is no laser's speed".into());
        }
        obj.entry("power_pct").or_insert(serde_json::json!(100.0));
        obj.entry("passes").or_insert(serde_json::json!(1));
    }
    Ok(())
}

fn route(dir: &Path, req: &Request, segs: &[&str]) -> ApiResult {
    let ok = || serde_json::json!({ "ok": true });
    let if_match = req.header("if-match").map(|v| v.trim().trim_matches('"').to_string());
    let if_match = if_match.as_deref();
    match (req.method.as_str(), segs) {
        ("GET", ["api", "dbs"]) => Ok(list_dbs(dir)?),
        ("POST", ["api", "new"]) => {
            let b: NewDb = body(req)?;
            Ok(serde_json::json!({ "name": create_db(dir, &b.name, b.starter)? }))
        }
        ("POST", ["api", "import"]) => {
            let b: ImportBody = body(req)?;
            match &b.vtdb {
                Some(data) => {
                    let bytes = base64(data)?;
                    let v = crate::vectric::read(&bytes)?;
                    let (notes, tools) = (v.notes(), v.library.tool_count());
                    let mut reply = import_db(dir, &b.name, v.library)?;
                    reply["notes"] = serde_json::json!(notes);
                    reply["tools"] = serde_json::json!(tools);
                    Ok(reply)
                }
                None => Ok(import_db(dir, &b.name, Library::parse(&b.content)?)?),
            }
        }
        ("PUT", ["api", "db", name, "tool"]) => {
            let mut b: EditBody = body(req)?;
            with_lib(dir, name, if_match, |lib| {
                // The kind after this edit: the spec's when it gives one, else the tool's.
                let kind = b
                    .spec
                    .get("kind")
                    .and_then(|k| serde_json::from_value::<ToolKind>(k.clone()).ok())
                    .or_else(|| lib.find(&b.id, "").map(|t| t.geometry.kind))
                    .unwrap_or(ToolKind::EndMill);
                if kind == ToolKind::Laser {
                    laser_defaults(&mut b.spec)?;
                }
                let spec: ToolSpec = from_value(std::mem::take(&mut b.spec))?;
                ops::edit(lib, &b.id, "", &spec).map(|_| ok())
            })
        }
        ("POST", ["api", "db", name, "add"]) => {
            let mut v: serde_json::Value = body(req)?;
            // A laser's fields the body left out take SolidCraft Routing's figures; an add with no kind
            // is a cutter's, as in ops::add.
            let kind = v.get("kind").and_then(|k| serde_json::from_value::<ToolKind>(k.clone()).ok()).unwrap_or(ToolKind::EndMill);
            if kind == ToolKind::Laser {
                laser_defaults(&mut v)?;
            }
            let spec: ToolSpec = from_value(v)?;
            with_lib(dir, name, if_match, |lib| ops::add(lib, &spec).map(|id| serde_json::json!({ "id": id })))
        }
        ("POST", ["api", "db", name, "delete"]) => {
            let b: IdBody = body(req)?;
            with_lib(dir, name, if_match, |lib| ops::delete(lib, &b.id, "").map(|_| ok()))
        }
        ("POST", ["api", "db", name, "duplicate"]) => {
            let b: DupBody = body(req)?;
            with_lib(dir, name, if_match, |lib| {
                ops::copy(lib, &b.id, "", b.name.as_deref(), b.group.as_deref()).map(|id| serde_json::json!({ "id": id }))
            })
        }
        ("POST", ["api", "db", name, "group", "add"]) => {
            let b: NameBody = body(req)?;
            with_lib(dir, name, if_match, |lib| ops::add_group(lib, &b.name).map(|_| ok()))
        }
        ("POST", ["api", "db", name, "group", "delete"]) => {
            let b: NameBody = body(req)?;
            with_lib(dir, name, if_match, |lib| ops::remove_group(lib, &b.name).map(|_| ok()))
        }
        ("POST", ["api", "db", name, "material", "add"]) => {
            let b: NameBody = body(req)?;
            with_lib(dir, name, if_match, |lib| ops::add_material(lib, &b.name).map(|_| ok()))
        }
        ("POST", ["api", "db", name, "material", "delete"]) => {
            let b: NameBody = body(req)?;
            with_lib(dir, name, if_match, |lib| ops::remove_material(lib, &b.name).map(|rows| serde_json::json!({ "ok": true, "rows": rows })))
        }
        ("POST", ["api", "materials", "create"]) => {
            let _guard = write_lock();
            let path = materials_path(dir);
            if path.exists() {
                return Err(format!("{} already exists — restore-starters adds the starters it lacks", path.display()).into());
            }
            let db = crate::materials::starter_materials();
            let n = db.materials.len();
            store::save_materials(&path, &db)?;
            Ok(serde_json::json!({ "ok": true, "materials": n }))
        }
        ("POST", ["api", "materials", "add"]) => {
            let b: AddMatBody = body(req)?;
            with_materials(dir, if_match, |db| ops::mat_add(db, &b.spec).map(|id| serde_json::json!({ "id": id })))
        }
        ("PUT", ["api", "materials", "material"]) => {
            let b: EditMatBody = body(req)?;
            with_materials(dir, if_match, |db| ops::mat_edit(db, &b.id, &b.spec).map(|_| ok()))
        }
        ("POST", ["api", "materials", "copy"]) => {
            let b: CopyMatBody = body(req)?;
            with_materials(dir, if_match, |db| ops::mat_copy(db, &b.id, b.name.as_deref()).map(|id| serde_json::json!({ "id": id })))
        }
        ("POST", ["api", "materials", "delete"]) => {
            let b: IdBody = body(req)?;
            delete_material(dir, &b.id, if_match)
        }
        ("POST", ["api", "materials", "restore-starters"]) => with_materials(dir, if_match, |db| {
            let (added, skipped) = ops::mat_restore(db);
            Ok(serde_json::json!({ "ok": true, "added": added, "skipped": skipped }))
        }),
        ("GET", ["api", "materials", "uses", id]) => material_uses(dir, id),
        ("POST", ["api", "machines", "create"]) => {
            let _guard = write_lock();
            let path = machines_path(dir);
            if path.exists() {
                return Err(ApiError("400 Bad Request", "this folder already has a machines.json".into()));
            }
            let db = crate::machines::starter_machines();
            store::save_machines(&path, &db)?;
            Ok(serde_json::json!({ "ok": true, "machines": db.machines.len() }))
        }
        ("POST", ["api", "machines", "add"]) => {
            let mut b: AddMachineBody = body(req)?;
            b.spec.library_id = library_id(dir, &b.spec);
            with_machines(dir, if_match, |db| ops::machine_add(db, &b.spec).map(|id| serde_json::json!({ "id": id })))
        }
        ("PUT", ["api", "machines", "machine"]) => {
            let mut b: EditMachineBody = body(req)?;
            b.spec.library_id = library_id(dir, &b.spec);
            with_machines(dir, if_match, |db| {
                let old = db.machines.iter().find(|m| m.id == b.id).cloned().ok_or("the machine is no longer in the library")?;
                ops::machine_edit(db, &b.id, &b.spec)?;
                // Tool data that goes by the old name alone gets the id before the name is gone.
                if db.find(&old.id).is_some_and(|m| folded(&m.name) != folded(&old.name)) {
                    let (libs, _) = coherence::scan_folder(dir, MATERIALS_FILE);
                    let mut plan = libs;
                    plan.retain_mut(|(_, lib)| crate::links::link_machine(lib, &old.id, &old.name) > 0);
                    write_libs(dir, &plan)?;
                }
                Ok(ok())
            })
        }
        ("POST", ["api", "machines", "copy"]) => {
            let b: CopyMatBody = body(req)?;
            with_machines(dir, if_match, |db| ops::machine_copy(db, &b.id, b.name.as_deref()).map(|id| serde_json::json!({ "id": id })))
        }
        ("POST", ["api", "machines", "delete"]) => {
            let b: IdBody = body(req)?;
            with_machines(dir, if_match, |db| ops::machine_delete(db, &b.id).map(|_| ok()))
        }
        ("POST", ["api", "machines", "restore-starters"]) => with_machines(dir, if_match, |db| {
            let (added, skipped) = db.restore_starters();
            Ok(serde_json::json!({ "ok": true, "added": added, "skipped": skipped }))
        }),
        ("POST", ["api", "machines", "import"]) => import_machines(dir, &body(req)?, if_match),
        ("GET", ["api", "machines", "uses"]) => machine_uses(dir),
        ("POST", ["api", "machines", "link"]) => link_machine_name(dir, &body(req)?),
        ("GET", ["api", "coherence"]) => {
            let path = materials_path(dir);
            if !path.exists() {
                return Err(ApiError("404 Not Found", "this folder has no materials.json yet".into()));
            }
            let (mats, _) = read_materials(&path)?;
            let (libs, notes) = coherence::scan_folder(dir, MATERIALS_FILE);
            let pairs: Vec<(&str, &Library)> = libs.iter().map(|(n, l)| (n.as_str(), l)).collect();
            let report = coherence::report(&pairs, &mats);
            let mut v = serde_json::to_value(&report).map_err(|e| format!("the report can't be sent: {e}"))?;
            v["warnings"] = serde_json::json!(report.warnings());
            v["notes"] = serde_json::json!(notes);
            Ok(v)
        }
        ("POST", ["api", "db", name, "rename"]) => {
            let b: NameBody = body(req)?;
            let _guard = write_lock();
            Ok(rename_db(&db_path(dir, name)?, &b.name)?)
        }
        ("DELETE", ["api", "db", name]) => {
            let path = db_path(dir, name)?;
            let _guard = write_lock();
            if let Some(tag) = if_match {
                if current_tag(&path)? != tag {
                    return Err(changed(&path));
                }
            }
            std::fs::remove_file(&path).map_err(|e| format!("{} can't be deleted: {e}", path.display()))?;
            Ok(ok())
        }
        (_, ["api", "vtdb", rest @ ..]) => vtdb_route(dir, req, rest, if_match),
        _ => Err(ApiError("404 Not Found", "no such endpoint".into())),
    }
}

// ------------------------------------------------------------------- db ----

#[derive(Deserialize)]
struct NewDb {
    name: String,
    #[serde(default)]
    starter: bool,
}

#[derive(Deserialize)]
struct ImportBody {
    name: String,
    /// A tool library's JSON text.
    #[serde(default)]
    content: String,
    /// Or a Vectric tool database (.vtdb), base64.
    #[serde(default)]
    vtdb: Option<String>,
}

#[derive(Deserialize)]
struct EditBody {
    id: String,
    /// The spec as its JSON arrived: the laser defaults are filled where a field is missing,
    /// which the deserialized `ToolSpec` can no longer tell from a field given as 0.
    spec: serde_json::Value,
}

#[derive(Deserialize)]
struct IdBody {
    id: String,
}

#[derive(Deserialize)]
struct DupBody {
    id: String,
    name: Option<String>,
    group: Option<String>,
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct AddMatBody {
    spec: ops::MaterialSpec,
}

#[derive(Deserialize)]
struct AddMachineBody {
    spec: ops::MachineSpec,
}

#[derive(Deserialize)]
struct EditMachineBody {
    id: String,
    spec: ops::MachineSpec,
}

#[derive(Deserialize)]
struct ImportMachinesBody {
    content: String,
    /// Say what the import would do, and write nothing.
    #[serde(default)]
    preview: bool,
}

#[derive(Deserialize)]
struct LinkMachineBody {
    /// The name the tool databases use, which finds no machine.
    name: String,
    /// The machine to put its rows and numbers on.
    id: String,
}

#[derive(Deserialize)]
struct EditMatBody {
    id: String,
    spec: ops::MaterialSpec,
}

#[derive(Deserialize)]
struct CopyMatBody {
    id: String,
    name: Option<String>,
}

/// Resolve a database name to a path inside `dir`, or refuse. Names are file names only: no
/// separators, no dot-dot, must end in .json (the extension is added when missing). The name
/// `materials.json` belongs to the folder's material database and `machines.json` to its machine
/// library, not to a tool database.
fn db_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") || name.starts_with('.') {
        return Err(format!("'{name}' is not a usable database name"));
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".json").unwrap_or(&lower);
    if stem == "materials" {
        return Err(format!("'{name}' is the folder's material database — the Materials section owns it, not a tool database"));
    }
    if stem == "machines" {
        return Err(format!("'{name}' is the folder's machine library, not a tool database"));
    }
    let name = if name.to_ascii_lowercase().ends_with(".json") { name.to_string() } else { format!("{name}.json") };
    Ok(dir.join(name))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("no such database: {}", path.display()),
        _ => format!("{} can't be read: {e}", path.display()),
    })
}

/// A database's library and the fingerprint of the text it was read from.
fn read_db(path: &Path) -> Result<(Library, String), String> {
    let text = read_text(path)?;
    Ok((Library::parse(&text)?, store::fingerprint(&text)))
}

/// The fingerprint of a database file as it is now, readable or not.
fn current_tag(path: &Path) -> Result<String, String> {
    Ok(store::fingerprint(&read_text(path)?))
}

fn get_db(dir: &Path, name: &str) -> Result<(serde_json::Value, String), ApiError> {
    let (lib, tag) = read_db(&db_path(dir, name)?)?;
    let value = serde_json::to_value(&lib).map_err(|e| format!("the database can't be sent: {e}"))?;
    Ok((value, tag))
}

fn changed(path: &Path) -> ApiError {
    ApiError(
        "409 Conflict",
        format!("{} has changed since this page loaded it (another tab, the command line, or SolidCraft); nothing was saved", file_name(path)),
    )
}

/// Load, change through `f`, and only write when the change returned Ok — a refused change
/// never touches the file. With `if_match`, a file that changed since the page read it is
/// refused instead of overwritten.
fn with_lib<F>(dir: &Path, name: &str, if_match: Option<&str>, f: F) -> ApiResult
where
    F: FnOnce(&mut Library) -> Result<serde_json::Value, String>,
{
    let path = db_path(dir, name)?;
    let _guard = write_lock();
    let (mut lib, current) = read_db(&path)?;
    if if_match.is_some_and(|tag| tag != current) {
        return Err(changed(&path));
    }
    crate::links::link_numbers(&mut lib, &crate::links::Known::beside(&path));
    let out = f(&mut lib)?;
    store::save_edited(&path, &lib)?;
    Ok(out)
}

// ---------------------------------------------------------- materials ----

/// Where the file `name`, which the folder's tool databases share, is or would be made: in the
/// folder, or above SolidCraft's `tool-libraries` folder, where SolidCraft keeps its own.
fn shared_path(dir: &Path, name: &str) -> PathBuf {
    if let Some(found) = crate::links::data_file(&dir.join(name), name) {
        return found;
    }
    match std::fs::canonicalize(dir) {
        Ok(full) if full.file_name().is_some_and(|f| f == crate::links::LIBRARY_FOLDER) => full.parent().unwrap_or(&full).join(name),
        _ => dir.join(name),
    }
}

/// The folder of tool databases to serve for the folder asked for: SolidCraft's data folder keeps
/// them one level down.
fn databases_folder(dir: PathBuf) -> PathBuf {
    let below = dir.join(crate::links::LIBRARY_FOLDER);
    let is_data_folder = below.is_dir() && [MATERIALS_FILE, MACHINES_FILE].iter().any(|f| dir.join(f).is_file());
    if is_data_folder {
        below
    } else {
        dir
    }
}

fn materials_path(dir: &Path) -> PathBuf {
    shared_path(dir, MATERIALS_FILE)
}

fn machines_path(dir: &Path) -> PathBuf {
    shared_path(dir, MACHINES_FILE)
}

/// The machine library and the fingerprint of the text it was read from.
fn read_machines(path: &Path) -> Result<(Machines, String), String> {
    let text = read_text(path)?;
    Ok((Machines::parse(&text)?, store::fingerprint(&text)))
}

fn get_machines(dir: &Path) -> Result<(serde_json::Value, String), ApiError> {
    let path = machines_path(dir);
    if !path.exists() {
        return Err(ApiError("404 Not Found", "this folder has no machines.json yet — create one with the starter machines".into()));
    }
    let (db, tag) = read_machines(&path)?;
    let value = serde_json::to_value(&db).map_err(|e| format!("the machine library can't be sent: {e}"))?;
    Ok((value, tag))
}

/// As [`with_materials`], for the machine library.
fn with_machines<F>(dir: &Path, if_match: Option<&str>, f: F) -> ApiResult
where
    F: FnOnce(&mut Machines) -> Result<serde_json::Value, String>,
{
    let path = machines_path(dir);
    let _guard = write_lock();
    let (mut db, current) = read_machines(&path)?;
    if if_match.is_some_and(|tag| tag != current) {
        return Err(changed(&path));
    }
    let out = f(&mut db)?;
    store::save_machines(&path, &db)?;
    Ok(out)
}

/// The hidden id of the tool database a spec names, when the folder has it and it has one.
fn library_id(dir: &Path, spec: &ops::MachineSpec) -> Option<String> {
    let name = spec.library.as_ref()?.as_deref()?;
    let (lib, _) = read_db(&db_path(dir, name).ok()?).ok()?;
    lib.hidden_id().map(str::to_string)
}

/// Write changed tool databases, each checked before the first is written. A write that fails
/// names its file and the ones already changed.
fn write_libs(dir: &Path, plan: &[(String, Library)]) -> Result<(), String> {
    for (name, lib) in plan {
        lib.check().map_err(|e| format!("{name}: {e}"))?;
    }
    for (i, (name, lib)) in plan.iter().enumerate() {
        store::save(&dir.join(name), lib).map_err(|e| {
            let done: Vec<&str> = plan[..i].iter().map(|(n, _)| n.as_str()).collect();
            if done.is_empty() {
                e
            } else {
                format!("{e} — already changed: {}", done.join(", "))
            }
        })?;
    }
    Ok(())
}

/// Add the machines of a file's text, by SolidCraft's own rule: one the library has by id is
/// brought up to the file's, and one whose name another machine has is left out.
fn import_machines(dir: &Path, b: &ImportMachinesBody, if_match: Option<&str>) -> ApiResult {
    let from = Machines::parse(&b.content)?;
    if from.machines.is_empty() {
        return Err(ApiError("400 Bad Request", "the file holds no machines".into()));
    }
    let path = machines_path(dir);
    let _guard = write_lock();
    let mut db = if path.exists() {
        let (db, current) = read_machines(&path)?;
        if if_match.is_some_and(|tag| tag != current) {
            return Err(changed(&path));
        }
        db
    } else {
        Machines::default()
    };
    let (mut added, mut updated, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    for m in from.machines {
        if let Some(held) = db.machines.iter_mut().find(|h| h.id == m.id) {
            if *held != m {
                updated.push(held.name.clone());
                *held = m;
            }
        } else if let Some(held) = db.machines.iter().find(|h| folded(&h.name) == folded(&m.name)) {
            skipped.push((m.name, held.name.clone()));
        } else {
            added.push(m.name.clone());
            db.machines.push(m);
        }
    }
    db.check()?;
    if !b.preview && !(added.is_empty() && updated.is_empty()) {
        store::save_machines(&path, &db)?;
    }
    Ok(serde_json::json!({ "added": added, "updated": updated, "skipped": skipped }))
}

/// Which tools each machine has, and the machine names in the tool databases that find none.
fn machine_uses(dir: &Path) -> ApiResult {
    let (db, _) = read_machines(&machines_path(dir))?;
    let (libs, notes) = coherence::scan_folder(dir, MATERIALS_FILE);
    let mut on: std::collections::BTreeMap<&str, Vec<serde_json::Value>> = Default::default();
    // By folded name: the name as first met, its entries, and its tools.
    let mut unknown: std::collections::BTreeMap<String, (String, usize, Vec<serde_json::Value>)> = Default::default();
    for (file, lib) in &libs {
        for (_, t) in lib.tools() {
            for m in &db.machines {
                let is = |name: &str, id: &Option<String>| crate::links::is_machine(name, id.as_deref(), &m.id, &m.name);
                let materials: std::collections::BTreeSet<String> =
                    t.cutting.iter().filter(|c| is(&c.machine, &c.machine_id)).map(|c| folded(&c.material)).collect();
                let number = t.numbers.iter().find(|n| is(&n.machine, &n.machine_id)).map(|n| n.number);
                if !materials.is_empty() || number.is_some() {
                    on.entry(m.id.as_str()).or_default().push(serde_json::json!({
                        "db": file, "tool_id": t.id, "tool": t.name, "kind": t.geometry.kind, "number": number, "materials": materials.len()
                    }));
                }
            }
            let mut here: Vec<String> = Vec::new();
            let names = t.cutting.iter().map(|c| (&c.machine, &c.machine_id)).chain(t.numbers.iter().map(|n| (&n.machine, &n.machine_id)));
            for (name, _) in names.filter(|(name, id)| crate::links::finds_no_machine(name, id.as_deref(), &db)) {
                let entry = unknown.entry(folded(name)).or_insert_with(|| (name.trim().to_string(), 0, Vec::new()));
                entry.1 += 1;
                if !here.contains(&folded(name)) {
                    here.push(folded(name));
                    entry.2.push(serde_json::json!({ "db": file, "tool_id": t.id, "tool": t.name }));
                }
            }
        }
    }
    let unknown: Vec<_> =
        unknown.into_values().map(|(name, entries, tools)| serde_json::json!({ "name": name, "entries": entries, "tools": tools })).collect();
    Ok(serde_json::json!({ "machines": on, "unknown": unknown, "notes": notes }))
}

/// Put the rows and numbers of a machine name that finds no machine on the machine `id`, in every
/// tool database of the folder: they get its id and its name.
fn link_machine_name(dir: &Path, b: &LinkMachineBody) -> ApiResult {
    let _guard = write_lock();
    let (db, _) = read_machines(&machines_path(dir))?;
    let m = db.machines.iter().find(|m| m.id == b.id).ok_or("the machine is no longer in the library".to_string())?;
    let (libs, _) = coherence::scan_folder(dir, MATERIALS_FILE);
    let (mut entries, mut plan) = (0, Vec::new());
    for (file, mut lib) in libs {
        let n = crate::links::adopt_name(&mut lib, &b.name, m, &db).map_err(|e| format!("{file}: {e}"))?;
        if n > 0 {
            entries += n;
            plan.push((file, lib));
        }
    }
    write_libs(dir, &plan)?;
    let dbs: Vec<&str> = plan.iter().map(|(n, _)| n.as_str()).collect();
    Ok(serde_json::json!({ "ok": true, "entries": entries, "dbs": dbs }))
}

/// The cutting data for one material across the folder's tools: where each row is, whose it is,
/// and the row itself.
fn material_uses(dir: &Path, id: &str) -> ApiResult {
    let (db, _) = read_materials(&materials_path(dir))?;
    let m = db.materials.iter().find(|m| m.id == id).ok_or_else(|| ApiError("404 Not Found", format!("no material with the id '{id}'")))?;
    let names: Vec<String> = m.names().map(str::to_string).collect();
    let mut rows = Vec::new();
    let (libs, notes) = coherence::scan_folder(dir, MATERIALS_FILE);
    for (file, lib) in &libs {
        for (_, t) in lib.tools() {
            for c in t.cutting.iter().filter(|c| crate::links::row_is(c, id, &names)) {
                rows.push(serde_json::json!({ "db": file, "tool_id": t.id, "tool": t.name, "kind": t.geometry.kind, "cutting": c }));
            }
        }
    }
    Ok(serde_json::json!({ "rows": rows, "notes": notes }))
}

/// The material database and the fingerprint of the text it was read from.
fn read_materials(path: &Path) -> Result<(Materials, String), String> {
    let text = read_text(path)?;
    Ok((Materials::parse(&text)?, store::fingerprint(&text)))
}

fn get_materials(dir: &Path) -> Result<(serde_json::Value, String), ApiError> {
    let path = materials_path(dir);
    if !path.exists() {
        return Err(ApiError("404 Not Found", "this folder has no materials.json yet — create one with the starter set".into()));
    }
    let (db, tag) = read_materials(&path)?;
    let value = serde_json::to_value(&db).map_err(|e| format!("the database can't be sent: {e}"))?;
    Ok((value, tag))
}

/// The material database's `with_lib`: load, change through `f`, write only when the change
/// returned Ok — and refuse a page whose version has moved on, rather than overwrite it.
fn with_materials<F>(dir: &Path, if_match: Option<&str>, f: F) -> ApiResult
where
    F: FnOnce(&mut Materials) -> Result<serde_json::Value, String>,
{
    let path = materials_path(dir);
    let _guard = write_lock();
    let (mut db, current) = read_materials(&path)?;
    if if_match.is_some_and(|tag| tag != current) {
        return Err(changed(&path));
    }
    let out = f(&mut db)?;
    store::save_materials(&path, &db)?;
    Ok(out)
}

/// Remove a material from the database, and — the cascade — its cutting rows and name-list
/// entries from every tool database of the folder, which is what makes the removal a removal
/// rather than a rename: the reply says what went where. Every file is prepared and checked
/// before the first one is written, so a database that cannot hold the removal names itself and
/// nothing has been touched; the tool databases are then saved first and materials.json last,
/// and a write that fails names the file and the ones already changed.
fn delete_material(dir: &Path, id: &str, if_match: Option<&str>) -> ApiResult {
    let mat_path = materials_path(dir);
    let _guard = write_lock();
    let (mut db, current) = read_materials(&mat_path)?;
    if if_match.is_some_and(|tag| tag != current) {
        return Err(changed(&mat_path));
    }
    let id = id.trim();
    let (mat_id, names): (String, Vec<String>) =
        db.find(id).map(|m| (m.id.clone(), m.names().map(str::to_string).collect())).ok_or_else(|| format!("no material matching '{id}'"))?;
    let unlinked = ops::mat_delete(&mut db, id)?;
    // Prepare: drop the material from every tool database of the folder that holds it, and check
    // the result before anything is written — a database that cannot hold the removal (a row of
    // its own that check refuses) names itself, and the folder is untouched.
    let (libs, notes) = coherence::scan_folder(dir, MATERIALS_FILE);
    let mut plan: Vec<(String, Library, usize, Vec<String>)> = Vec::new();
    for (name, mut lib) in libs {
        let (gone, listed) = ops::drop_material(&mut lib, &mat_id, &names);
        if gone == 0 && listed.is_empty() {
            continue;
        }
        lib.check().map_err(|e| format!("{name}: {e}"))?;
        plan.push((name, lib, gone, listed));
    }
    // Write: tool databases first, materials.json last, so a failure part-way leaves the folder
    // where check can still see the whole picture. A write that fails says which files were
    // already changed.
    let mut touched: Vec<String> = Vec::new();
    let mut rows = 0usize;
    let mut dbs = Vec::new();
    for (name, lib, gone, listed) in &plan {
        if let Err(e) = store::save_edited(&dir.join(name), lib) {
            let n = touched.len();
            let before = if n == 0 {
                String::new()
            } else {
                format!(" — and {n} {} already changed: {}", if n == 1 { "file was" } else { "files were" }, touched.join(", "))
            };
            return Err(ApiError("400 Bad Request", format!("{name} can't be written{before}: {e}")));
        }
        touched.push(name.clone());
        rows += gone;
        dbs.push(serde_json::json!({ "name": name, "rows": gone, "listed": listed }));
    }
    store::save_materials(&mat_path, &db)?;
    Ok(serde_json::json!({ "ok": true, "rows": rows, "dbs": dbs, "unlinked": unlinked, "notes": notes }))
}

fn list_dbs(dir: &Path) -> Result<serde_json::Value, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{} can't be read: {e}", dir.display()))?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // The material database and the machine library are not tool databases.
        .filter(|n| {
            !n.starts_with('.')
                && n.to_ascii_lowercase().ends_with(".json")
                && !n.eq_ignore_ascii_case(MATERIALS_FILE)
                && !n.eq_ignore_ascii_case(MACHINES_FILE)
        })
        .collect();
    names.sort();
    let dbs: Vec<serde_json::Value> = names
        .into_iter()
        .map(|name| match read_db(&dir.join(&name)) {
            Ok((lib, _)) => serde_json::json!({ "name": name, "ok": true, "tools": lib.tool_count(), "groups": lib.groups.len() }),
            Err(e) => serde_json::json!({ "name": name, "ok": false, "error": e }),
        })
        .collect();
    Ok(serde_json::json!({ "dbs": dbs }))
}

fn create_db(dir: &Path, name: &str, starter: bool) -> Result<String, String> {
    let path = db_path(dir, name)?;
    let _guard = write_lock();
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    let lib = if starter { crate::starter::starter() } else { Library::default() };
    store::save_new(&path, lib)?;
    Ok(file_name(&path))
}

/// Change a database's file name — which is how the UI shows it and the API addresses it. The
/// new name goes through the same checks as any other; a clash with a different database is
/// refused, and renaming onto itself is a harmless no-op.
fn rename_db(from: &Path, new: &str) -> Result<serde_json::Value, String> {
    let dir = from.parent().ok_or("can't work out the database folder")?;
    let to = db_path(dir, new)?;
    if !from.exists() {
        return Err(format!("no such database: {}", from.display()));
    }
    if to == from {
        return Ok(serde_json::json!({ "name": file_name(from) }));
    }
    // A taken name is a clash — unless it is the same file under a different spelling (a
    // case-only rename on a case-insensitive filesystem), which is allowed through.
    if to.exists() && std::fs::canonicalize(&to).ok().as_deref() != std::fs::canonicalize(from).ok().as_deref() {
        return Err(format!("{} already exists", to.display()));
    }
    std::fs::rename(from, &to).map_err(|e| format!("{} can't be renamed: {e}", from.display()))?;
    Ok(serde_json::json!({ "name": file_name(&to) }))
}

/// Open a database file picked from anywhere on disk. The picker hands over a file name and its
/// content; the library folder decides the rest. A file that matches one already in the folder —
/// the same library, however it was written — simply opens that one, so re-picking a library
/// never spawns a copy. Anything else joins the folder under a fresh name: an import never
/// overwrites a database. A joining file keeps its hidden id unless another database of the
/// folder already has it: two files with one id would be one database to SolidCraft. Then, or when
/// it has none, it gets a new one.
fn import_db(dir: &Path, name: &str, lib: Library) -> Result<serde_json::Value, String> {
    lib.check()?;
    let path = db_path(dir, name)?;
    let _guard = write_lock();
    let lib = match lib.hidden_id() {
        Some(id) if coherence::scan_folder(dir, MATERIALS_FILE).0.iter().any(|(_, other)| other.hidden_id() == Some(id)) => lib.without_hidden_id(),
        _ => lib,
    };
    let wanted = lib.clone().with_hidden_id()?.to_text()?;
    if path.exists() {
        // The same library is already in the folder, perhaps written differently, and whatever
        // hidden ids the two carry: open it.
        if let Ok((existing, _)) = read_db(&path) {
            if existing.without_hidden_id().to_text()? == lib.without_hidden_id().to_text()? {
                return Ok(serde_json::json!({ "name": file_name(&path), "imported": false }));
            }
        }
        // A different library under a taken name: join the folder under the next free number.
        let fresh = unique_path(dir, name)?;
        store::write_text(&fresh, &wanted)?;
        return Ok(serde_json::json!({ "name": file_name(&fresh), "imported": true }));
    }
    store::write_text(&path, &wanted)?;
    Ok(serde_json::json!({ "name": file_name(&path), "imported": true }))
}

/// The next free "stem-2.json", "stem-3.json", … A picked name that already carries such a
/// suffix ("shop-2") gets a fresh number instead of growing another one ("shop-2-2").
fn unique_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    let base = if name.to_ascii_lowercase().ends_with(".json") { &name[..name.len() - 5] } else { name };
    let stem = match base.rsplit_once('-') {
        Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => head,
        _ => base,
    };
    for i in 2..=999 {
        let candidate = db_path(dir, &format!("{stem}-{i}"))?;
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!("can't find a free name for '{name}'"))
}

/// Standard base64 (padding optional, whitespace ignored), as the page's `btoa` writes it.
fn base64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err("the file didn't arrive intact (bad base64)".into()),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

// ------------------------------------------------------------- vectric ----

/// A .vtdb in the folder, by file name: no paths, and `.vtdb` added when left off.
fn vtdb_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") || name.starts_with('.') {
        return Err(format!("'{name}' is not a usable file name"));
    }
    let name = if name.to_ascii_lowercase().ends_with(".vtdb") { name.to_string() } else { format!("{name}.vtdb") };
    Ok(dir.join(name))
}

fn list_vtdbs(dir: &Path) -> ApiResult {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{} can't be read: {e}", dir.display()))?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && n.to_ascii_lowercase().ends_with(".vtdb"))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    let files: Vec<serde_json::Value> = names
        .into_iter()
        .map(|name| match crate::vtdb::Vtdb::open(&dir.join(&name)).and_then(|db| db.tools()) {
            Ok(tools) => serde_json::json!({ "name": name, "ok": true, "tools": tools.len() }),
            Err(e) => serde_json::json!({ "name": name, "ok": false, "error": e }),
        })
        .collect();
    Ok(serde_json::json!({ "files": files }))
}

fn vtdb_whole(db: &crate::vtdb::Vtdb, name: &str) -> ApiResult {
    use crate::vtdb::Target;
    let t = |target| db.column_meta(&target);
    Ok(serde_json::json!({
        "name": name,
        "tag": db.fingerprint()?,
        "schema_version": db.schema_version()?,
        "outline": db.outline()?,
        "machines": db.machines()?,
        "materials": db.materials()?,
        // Every column of each machine, and how many cutting rows each machine and material has.
        "machine_rows": db.machines()?.iter().map(|m| db.machine(&m.id)).collect::<Result<Vec<_>, _>>()?,
        "uses": { "machine": db.uses("machine")?, "material": db.uses("material")? },
        "columns": {
            "geometry": t(Target::Geometry(String::new()))?,
            "cutting": t(Target::Cutting(String::new()))?,
            "entry": t(Target::Entry(String::new()))?,
            "machine": t(Target::Machine(String::new()))?,
        },
    }))
}

#[derive(Deserialize)]
struct VtdbSet {
    table: String,
    id: String,
    changes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct VtdbSave {
    sets: Vec<VtdbSet>,
}

fn vtdb_target(table: &str, id: String) -> Result<crate::vtdb::Target, String> {
    use crate::vtdb::Target;
    match table {
        "geometry" => Ok(Target::Geometry(id)),
        "cutting" => Ok(Target::Cutting(id)),
        "entry" => Ok(Target::Entry(id)),
        "machine" => Ok(Target::Machine(id)),
        "material" => Ok(Target::Material(id)),
        other => Err(format!("bad request: no table '{other}'")),
    }
}

#[derive(Deserialize)]
struct VtdbCopyCutting {
    from: String,
    to: String,
    /// "all" (or none), "any" (the machine-wide rows), or a material's id.
    material: Option<String>,
    /// A folder's id: only the tools in it, at any depth.
    folder: Option<String>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
struct VtdbName {
    name: String,
}

#[derive(Deserialize)]
struct VtdbAdd {
    folder: Option<String>,
    changes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct VtdbCopy {
    id: String,
    /// Left out: just after the original; null: the top; an id: that folder.
    #[serde(default)]
    folder: Option<serde_json::Value>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct VtdbId {
    id: String,
}

#[derive(Deserialize)]
struct VtdbMove {
    /// tool (id: its geometry id) or folder (id: its entry id).
    kind: String,
    id: String,
    /// A folder's id, or null for the top; with `position` (0 the first), else at its end.
    #[serde(default)]
    parent: Option<serde_json::Value>,
    position: Option<i64>,
    /// Or next to another tree entry, by its id.
    before: Option<String>,
    after: Option<String>,
}

#[derive(Deserialize)]
struct VtdbFolder {
    parent: Option<String>,
    name: String,
}

#[derive(Deserialize)]
struct VtdbCutting {
    id: String,
    machine: String,
    material: Option<String>,
    /// Left out: an empty row; null: a copy of the machine-wide row; an id: of that material's.
    #[serde(default)]
    from: Option<serde_json::Value>,
    /// A copy of this row of the tool's (an entity id), on whichever machine.
    from_row: Option<String>,
    #[serde(default)]
    changes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct VtdbEntity {
    entity: String,
}

/// null or a string, from a field that may also be left out.
fn null_or_id(v: &serde_json::Value, what: &str) -> Result<Option<String>, String> {
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) => Ok(Some(s.clone())),
        _ => Err(format!("bad request: {what} is an id or null")),
    }
}

fn vtdb_route(dir: &Path, req: &Request, segs: &[&str], if_match: Option<&str>) -> ApiResult {
    use crate::vtdb::Vtdb;
    let _one_at_a_time = VTDB.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let pairs = |m: &BTreeMap<String, String>| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
    match (req.method.as_str(), segs) {
        ("GET", []) => list_vtdbs(dir),
        ("GET", [name]) => {
            let db = Vtdb::open(&vtdb_path(dir, name)?).map_err(not_found)?;
            vtdb_whole(&db, name)
        }
        ("GET", [name, "tool", id]) => {
            let db = Vtdb::open(&vtdb_path(dir, name)?).map_err(not_found)?;
            let mut v = serde_json::to_value(db.tool(id)?).map_err(|e| e.to_string())?;
            v["tag"] = serde_json::json!(db.fingerprint()?);
            Ok(v)
        }
        ("POST", [name, action]) => {
            let path = vtdb_path(dir, name)?;
            let _guard = write_lock();
            let mut db = Vtdb::open(&path).map_err(not_found)?;
            if if_match.is_some_and(|tag| db.fingerprint().ok().as_deref() != Some(tag)) {
                return Err(ApiError(
                    "409 Conflict",
                    format!(
                        "{} has changed since this page loaded it (another tab, the command line, or Vectric); nothing was saved",
                        file_name(&path)
                    ),
                ));
            }
            let (mut reply, backup) = match *action {
                "set" => {
                    let b: VtdbSet = body(req)?;
                    let r = db.set(&vtdb_target(&b.table, b.id)?, &pairs(&b.changes))?;
                    (serde_json::json!({ "changed": r.changed.len() }), r.backup)
                }
                "save" => {
                    let b: VtdbSave = body(req)?;
                    let mut sets = Vec::new();
                    for s in b.sets {
                        sets.push((vtdb_target(&s.table, s.id)?, pairs(&s.changes)));
                    }
                    let (changed, backup) = db.set_many(&sets)?;
                    (serde_json::json!({ "changed": changed }), backup)
                }
                "add" => {
                    let b: VtdbAdd = body(req)?;
                    let a = db.add_tool(b.folder, &pairs(&b.changes))?;
                    (serde_json::json!({ "id": a.geometry }), a.backup)
                }
                "copy" => {
                    let b: VtdbCopy = body(req)?;
                    let folder = b.folder.as_ref().map(|v| null_or_id(v, "folder")).transpose()?;
                    let name = b.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
                    let a = db.copy_tool(&b.id, folder, name)?;
                    (serde_json::json!({ "id": a.geometry }), a.backup)
                }
                "remove" => {
                    let b: VtdbId = body(req)?;
                    (serde_json::json!({}), db.remove_tool(&b.id)?)
                }
                "add-folder" => {
                    let b: VtdbFolder = body(req)?;
                    let (id, backup) = db.add_folder_in(b.parent.as_deref(), &b.name)?;
                    (serde_json::json!({ "id": id }), backup)
                }
                "move" => {
                    use crate::vtdb::Dest;
                    let b: VtdbMove = body(req)?;
                    let dest = match (&b.before, &b.after) {
                        (Some(e), None) => Dest::Before(e.clone()),
                        (None, Some(e)) => Dest::After(e.clone()),
                        (None, None) => {
                            let parent = b.parent.as_ref().map(|v| null_or_id(v, "parent")).transpose()?.flatten();
                            match b.position {
                                Some(i) => Dest::At(parent, i),
                                None => Dest::End(parent),
                            }
                        }
                        _ => return Err("bad request: give before or after, not both".to_string().into()),
                    };
                    let backup = match b.kind.as_str() {
                        "tool" => db.move_tool(&b.id, &dest)?,
                        "folder" => db.move_folder(&b.id, &dest)?,
                        other => return Err(format!("bad request: nothing of kind '{other}' moves").into()),
                    };
                    (serde_json::json!({}), backup)
                }
                "remove-folder" => {
                    let b: VtdbId = body(req)?;
                    (serde_json::json!({}), db.remove_folder(&b.id)?)
                }
                "add-cutting" => {
                    let b: VtdbCutting = body(req)?;
                    let from = b.from.as_ref().map(|v| null_or_id(v, "from")).transpose()?;
                    let from = match &b.from_row {
                        Some(row) => Some(Some(row.as_str())),
                        None => from.as_ref().map(|m| m.as_deref().or(Some("any"))),
                    };
                    let a = db.add_cutting(&b.id, Some(&b.machine), b.material.as_deref(), from, &pairs(&b.changes))?;
                    (serde_json::json!({}), a.backup)
                }
                "remove-cutting" => {
                    let b: VtdbEntity = body(req)?;
                    (serde_json::json!({}), db.remove_cutting(&b.entity)?)
                }
                "add-material" => {
                    let b: VtdbName = body(req)?;
                    let (id, backup) = db.add_material(&b.name)?;
                    (serde_json::json!({ "id": id }), backup)
                }
                "remove-material" => {
                    let b: VtdbId = body(req)?;
                    (serde_json::json!({}), db.remove_material(&b.id)?.1)
                }
                "remove-machine" => {
                    let b: VtdbId = body(req)?;
                    (serde_json::json!({}), db.remove_machine(&b.id)?.1)
                }
                "copy-cutting" => {
                    use crate::vtdb::MaterialPick;
                    let b: VtdbCopyCutting = body(req)?;
                    let material = match b.material.as_deref() {
                        None | Some("all") => MaterialPick::All,
                        Some("any") => MaterialPick::Any,
                        Some(id) => MaterialPick::One(id.to_string()),
                    };
                    let r = db.copy_machine_cutting(&b.from, &b.to, &material, b.folder.as_deref(), b.replace, b.dry_run)?;
                    let backup = r.backup.clone();
                    (serde_json::to_value(&r).map_err(|e| e.to_string())?, backup)
                }
                _ => return Err(ApiError("404 Not Found", "no such endpoint".into())),
            };
            reply["ok"] = serde_json::json!(true);
            reply["tag"] = serde_json::json!(db.fingerprint()?);
            reply["backup"] = serde_json::json!(backup.map(|b| file_name(&b)));
            Ok(reply)
        }
        _ => Err(ApiError("404 Not Found", "no such endpoint".into())),
    }
}

fn not_found(e: String) -> ApiError {
    if e.ends_with("doesn't exist") {
        ApiError("404 Not Found", e)
    } else if e.contains("is open in another program") {
        ApiError("423 Locked", e)
    } else {
        ApiError("400 Bad Request", e)
    }
}
