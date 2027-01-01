//! Vectric tool databases (.vtdb, Aspire and VCarve 11 and 12) edited in place.
//!
//! Unlike the import in `crate::vectric`, nothing here converts the file into the Vault's own
//! format: the file is opened with SQLite and an edit changes only the columns it names, on the
//! one row it names. Every other row, column and table — drill banks, name formats, outlines,
//! columns a later Vectric adds — stays exactly as it was.
//!
//! Every write:
//! - first makes the day's backup beside the file (`NAME.vtdb.YYYY-MM-DD.bak`), when there is
//!   none yet: a full copy, made by SQLite, so it holds changes still in the WAL file too;
//! - runs in one transaction that is committed only if SQLite's `integrity_check` and
//!   `foreign_key_check` both pass, so a refused change leaves the file as it was.
//!
//! Vectric keeps its databases in WAL mode: changes go first to `NAME.vtdb-wal` beside the file.
//! SQLite handles that file; it only matters when copying a database by hand while Vectric has it
//! open. Don't edit a database while Aspire or VCarve has it open: they may write their own copy
//! back over the change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::ser::{Serialize, SerializeMap, Serializer};

/// The tables every Vectric tool database has, and which this module reads.
pub const REQUIRED_TABLES: [&str; 6] = ["tool_tree_entry", "tool_geometry", "tool_entity", "tool_cutting_data", "machine", "material"];

/// One column's value as stored. A blob (a form tool's outline) is never written here, so only
/// its size is kept.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(usize),
}

impl Cell {
    fn from_ref(v: ValueRef<'_>) -> Cell {
        match v {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(i) => Cell::Int(i),
            ValueRef::Real(r) => Cell::Real(r),
            ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => Cell::Blob(b.len()),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Cell::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Cell::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Cell::Int(i) => Some(*i as f64),
            Cell::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
}

impl std::fmt::Display for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Cell::Null => Ok(()),
            Cell::Int(i) => write!(f, "{i}"),
            Cell::Real(r) => write!(f, "{r}"),
            Cell::Text(t) => f.write_str(t),
            Cell::Blob(n) => write!(f, "<{n} bytes>"),
        }
    }
}

impl Serialize for Cell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Cell::Null => s.serialize_none(),
            Cell::Int(i) => s.serialize_i64(*i),
            Cell::Real(r) => s.serialize_f64(*r),
            Cell::Text(t) => s.serialize_str(t),
            Cell::Blob(n) => {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("blob_bytes", n)?;
                m.end()
            }
        }
    }
}

/// A row: its columns in the table's declared order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row(pub Vec<(String, Cell)>);

impl Row {
    /// A column's value; Null when the table has no such column.
    pub fn get(&self, column: &str) -> &Cell {
        const NULL: &Cell = &Cell::Null;
        self.0.iter().find(|(c, _)| c == column).map(|(_, v)| v).unwrap_or(NULL)
    }
}

impl Serialize for Row {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

/// One entry of the tool tree: a folder, or a tool (it points at a geometry).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    pub order: i64,
    /// The entry's own name: a folder's name, or a tool's name when it overrides the geometry's.
    pub name: String,
    pub notes: String,
    pub geometry: Option<String>,
}

/// A tool as listed: where it sits and what it is called.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ToolRef {
    pub geometry: String,
    /// The tree entry pointing at it; None for a geometry no entry uses.
    pub entry: Option<String>,
    /// Folder names from the top, empty for a tool at the top or outside the tree.
    pub path: Vec<String>,
    /// The entry's name if it has one, else the geometry's `name_format`.
    pub name: String,
    pub tool_type: i64,
}

/// Why `path` looks open in another program, if it does. Aspire and VCarve open their databases
/// in WAL mode, with the index shared through NAME.vtdb-shm for as long as they have it open; the
/// Vault's own connections (exclusive locking) never make one. File locks don't reach across a
/// Parallels shared folder, so this file is the only sign the Mac side has that Vectric on Windows
/// is using the database.
pub fn in_use(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let shm = path.with_file_name(format!("{name}-shm"));
    shm.exists().then(|| {
        format!(
            "{name} is open in another program (it has a {name}-shm file): close Aspire or VCarve, \
             then try again. If neither is running, the file was left by one that stopped without \
             closing the database, or by another program (the Mac's sqlite3 keeps it): open and close \
             the database in Aspire once, or delete {name}-shm"
        )
    })
}

/// One line of the tree: a folder (`path` is the folders above it) or a tool.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Line {
    Folder { id: String, name: String, path: Vec<String> },
    Tool(ToolRef),
}

/// A machine or a material, by id and name.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Named {
    pub id: String,
    pub name: String,
}

/// A tool's cutting data for one machine and one material (None: any material, the
/// machine-wide row Vectric keeps the tool number in).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CuttingRow {
    pub entity: String,
    pub machine: Option<Named>,
    pub material: Option<Named>,
    pub data: Row,
}

/// A tool in full: its geometry row and every cutting-data row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Tool {
    pub tool: ToolRef,
    pub geometry: Row,
    pub cutting: Vec<CuttingRow>,
}

impl Tool {
    /// The tool's cutting row for a material (a name or id; "any" for the machine-wide row) on
    /// a machine (a name or id; None: whichever, if only one has it).
    pub fn cutting_for(&self, material: Option<&str>, machine: Option<&str>) -> Result<&CuttingRow, String> {
        let any = material.is_none_or(|m| matches!(m.trim().to_ascii_lowercase().as_str(), "any" | "none" | ""));
        let is = |n: &Option<Named>, want: &str| n.as_ref().is_some_and(|n| n.id == want || n.name.eq_ignore_ascii_case(want.trim()));
        let rows: Vec<&CuttingRow> = self
            .cutting
            .iter()
            .filter(|c| if any { c.material.is_none() } else { is(&c.material, material.unwrap_or_default()) })
            .filter(|c| machine.is_none_or(|m| is(&c.machine, m)))
            .collect();
        let what =
            format!("{}{}", if any { "any material" } else { material.unwrap_or_default() }, machine.map(|m| format!(" on {m}")).unwrap_or_default());
        match rows.as_slice() {
            [c] => Ok(c),
            [] => Err(format!("'{}' has no cutting data for {what}", self.tool.name)),
            _ => Err(format!("'{}' has cutting data for {what} on several machines; pick one with --machine", self.tool.name)),
        }
    }
}

/// What an add or copy made.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub geometry: String,
    pub entry: Option<String>,
    pub backup: Option<PathBuf>,
}

/// Where a move puts an entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Dest {
    /// At the end of a folder (None: the top).
    End(Option<String>),
    /// At a place in a folder, 0 the first; past the end is the end.
    At(Option<String>, i64),
    /// Just before another entry, in its folder.
    Before(String),
    /// Just after another entry, in its folder.
    After(String),
}

/// What a write changes: one geometry row, or one cutting-data row.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Geometry(String),
    Cutting(String),
    /// A tree entry: a folder's name, or a tool entry's own name and notes.
    Entry(String),
    /// A machine's name and details (make, model, controller, size, ...).
    Machine(String),
    /// A material's name.
    Material(String),
}

impl Target {
    fn table(&self) -> &'static str {
        match self {
            Target::Geometry(_) => "tool_geometry",
            Target::Cutting(_) => "tool_cutting_data",
            Target::Entry(_) => "tool_tree_entry",
            Target::Machine(_) => "machine",
            Target::Material(_) => "material",
        }
    }

    fn id(&self) -> &str {
        match self {
            Target::Geometry(id) | Target::Cutting(id) | Target::Entry(id) | Target::Machine(id) | Target::Material(id) => id,
        }
    }
}

#[path = "vtdb_text.rs"]
mod text;
pub use text::{import, ExportReport, ImportReport};

/// Which materials' rows `copy_machine_cutting` copies.
#[derive(Debug, Clone, PartialEq)]
pub enum MaterialPick {
    All,
    /// The machine-wide rows (no material), which hold the tool numbers.
    Any,
    /// One material, by name or id.
    One(String),
}

/// What copying a machine's cutting data did, or (a dry run) would do.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct CopyReport {
    /// Rows made for the target machine.
    pub copied: usize,
    /// Rows the target had, overwritten (with replace).
    pub replaced: usize,
    /// Rows the target had, kept (without replace).
    pub skipped: usize,
    /// Tools that got a row copied or replaced.
    pub tools: usize,
    #[serde(skip)]
    pub backup: Option<PathBuf>,
}

/// One column's change, before and after.
#[derive(Debug, Clone, PartialEq)]
pub struct Changed {
    pub column: String,
    pub before: Cell,
    pub after: Cell,
}

/// What a write did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WriteReport {
    pub changed: Vec<Changed>,
    /// The backup made before this write, when it made one.
    pub backup: Option<PathBuf>,
}

/// A column as the page needs it: what it holds, and whether an edit may change it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ColumnMeta {
    pub name: String,
    /// int, real, text or blob, from the declared type.
    pub kind: &'static str,
    pub not_null: bool,
    pub editable: bool,
}

#[derive(Debug, Clone)]
struct ColumnInfo {
    name: String,
    decl: String,
    not_null: bool,
    pk: bool,
}

/// An open Vectric tool database.
pub struct Vtdb {
    conn: Connection,
    path: PathBuf,
}

impl Drop for Vtdb {
    /// On a drive without Mac file attributes (a Parallels shared Windows folder), macOS keeps
    /// the attributes it gives a file the Vault opened in a "._NAME" file beside it. Aspire's
    /// folder needn't collect them.
    fn drop(&mut self) {
        // Close the file first: closing writes the log into it, which would make the file again.
        if let Ok(empty) = Connection::open_in_memory() {
            drop(std::mem::replace(&mut self.conn, empty));
        }
        remove_apple_double(&self.path);
    }
}

fn remove_apple_double(path: &Path) {
    if let Some(name) = path.file_name() {
        let _ = std::fs::remove_file(path.with_file_name(format!("._{}", name.to_string_lossy())));
    }
}

fn sql_err(e: rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(f, msg) if f.code == rusqlite::ErrorCode::DatabaseBusy || f.code == rusqlite::ErrorCode::DatabaseLocked => {
            format!(
                "the database is in use by another program (close Aspire or VCarve and try again){}",
                msg.map(|m| format!(": {m}")).unwrap_or_default()
            )
        }
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::NotADatabase => "this file isn't an SQLite database".to_string(),
        other => other.to_string(),
    }
}

/// Quote an identifier for SQL. Every identifier used comes from the file's own schema.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Vtdb {
    /// Open an existing database for reading and editing. Never creates a file.
    pub fn open(path: &Path) -> Result<Vtdb, String> {
        if !path.is_file() {
            return Err(format!("{} doesn't exist", path.display()));
        }
        if let Some(busy) = in_use(path) {
            return Err(busy);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(sql_err)?;
        // Exclusive locking: SQLite keeps a WAL file's index in this process's memory rather than
        // in a shared NAME-shm file. A shared index can't work between the Mac and Windows over a
        // Parallels shared folder (the file won't even open), and the Vault is meant to be the only
        // program using the file while it works: it holds the file from the first read to close.
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE").map_err(sql_err)?;
        conn.busy_timeout(Duration::from_secs(2)).map_err(sql_err)?;
        // Checked on this connection's writes only; the file keeps no such setting.
        conn.pragma_update(None, "foreign_keys", true).map_err(sql_err)?;
        let db = Vtdb { conn, path: path.to_path_buf() };
        let tables = db.tables()?;
        for t in REQUIRED_TABLES {
            if !tables.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                return Err(format!("{} isn't a Vectric tool database (it has no {t} table)", path.display()));
            }
        }
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn tables(&self) -> Result<Vec<String>, String> {
        let mut st = self.conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").map_err(sql_err)?;
        let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>, String> {
        let mut st = self.conn.prepare(&format!("PRAGMA table_info({})", ident(table))).map_err(sql_err)?;
        let rows = st
            .query_map([], |r| {
                Ok(ColumnInfo {
                    name: r.get(1)?,
                    decl: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    not_null: r.get::<_, i64>(3)? != 0,
                    pk: r.get::<_, i64>(5)? != 0,
                })
            })
            .map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    /// A fingerprint of every row of every table: it changes whenever anything in the database
    /// does, whoever changed it. (The file's size and date don't say: in WAL mode a change may
    /// sit in the -wal file.)
    pub fn fingerprint(&self) -> Result<String, String> {
        let mut text = String::new();
        let mut tables = self.tables()?;
        tables.sort();
        for t in tables {
            let mut st = self.conn.prepare(&format!("SELECT * FROM {} ORDER BY rowid", ident(&t))).map_err(sql_err)?;
            let n = st.column_count();
            let mut rows = st.query([]).map_err(sql_err)?;
            text.push_str(&t);
            text.push('\n');
            while let Some(r) = rows.next().map_err(sql_err)? {
                for i in 0..n {
                    use std::fmt::Write;
                    let _ = write!(text, "{:?}\u{1f}", r.get_ref(i).map_err(sql_err)?);
                }
                text.push('\n');
            }
        }
        Ok(crate::store::fingerprint(&text))
    }

    /// A table's columns, for a page that edits them: `tool_geometry`, `tool_cutting_data` or
    /// `tool_tree_entry`.
    pub fn column_meta(&self, target: &Target) -> Result<Vec<ColumnMeta>, String> {
        Ok(self
            .columns(target.table())?
            .into_iter()
            .map(|c| {
                let d = c.decl.to_ascii_uppercase();
                let kind = if d.contains("INT") {
                    "int"
                } else if d.contains("REAL") || d.contains("FLOA") || d.contains("DOUB") {
                    "real"
                } else if d.contains("BLOB") {
                    "blob"
                } else {
                    "text"
                };
                ColumnMeta { editable: editable(&c), name: c.name, kind, not_null: c.not_null }
            })
            .collect())
    }

    /// Make a folder named `name` in the folder `parent` (None: the top), at its end. Its id.
    pub fn add_folder_in(&mut self, parent: Option<&str>, name: &str) -> Result<(String, Option<PathBuf>), String> {
        let name = name.trim();
        if name.is_empty() || name.contains('/') {
            return Err("a folder needs a name, without \"/\"".into());
        }
        if let Some(p) = parent {
            if !self.tree()?.iter().any(|n| n.id == p && n.geometry.is_none()) {
                return Err(format!("no folder with id '{p}'"));
            }
        }
        if self.tree()?.iter().any(|n| n.geometry.is_none() && n.parent.as_deref() == parent && n.name.trim().eq_ignore_ascii_case(name)) {
            return Err(format!("there is already a folder '{name}' there"));
        }
        let id = new_uuid()?;
        let parent = parent.map(str::to_string);
        let name = name.to_string();
        let new = id.clone();
        let ((), backup) = self.write(|tx| insert_folder(tx, &new, parent.as_deref(), &name))?;
        Ok((id, backup))
    }

    /// The highest Vectric schema version the file has been migrated to, when it says.
    pub fn schema_version(&self) -> Result<Option<i64>, String> {
        if !self.tables()?.iter().any(|t| t == "migration") {
            return Ok(None);
        }
        self.conn.query_row("SELECT MAX(version) FROM migration", [], |r| r.get(0)).map_err(sql_err)
    }

    /// Every row of a table whose `key` column equals `value`, all columns, declared order.
    fn rows_where(&self, table: &str, key: Option<(&str, &str)>) -> Result<Vec<Row>, String> {
        let cols = self.columns(table)?;
        let list = cols.iter().map(|c| ident(&c.name)).collect::<Vec<_>>().join(", ");
        let sql = match key {
            Some((k, _)) => format!("SELECT {list} FROM {} WHERE {} = ?1 ORDER BY rowid", ident(table), ident(k)),
            None => format!("SELECT {list} FROM {} ORDER BY rowid", ident(table)),
        };
        let mut st = self.conn.prepare(&sql).map_err(sql_err)?;
        let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Row> {
            let mut out = Vec::with_capacity(cols.len());
            for (i, c) in cols.iter().enumerate() {
                out.push((c.name.clone(), Cell::from_ref(r.get_ref(i)?)));
            }
            Ok(Row(out))
        };
        let rows = match key {
            Some((_, v)) => st.query_map([v], map),
            None => st.query_map([], map),
        }
        .map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    /// The tree entries, each parent's children in sibling order.
    pub fn tree(&self) -> Result<Vec<Node>, String> {
        let mut st = self
            .conn
            .prepare("SELECT id, parent_group_id, sibling_order, name, notes, tool_geometry_id FROM tool_tree_entry ORDER BY parent_group_id, sibling_order, rowid")
            .map_err(sql_err)?;
        let rows = st
            .query_map([], |r| {
                Ok(Node {
                    id: r.get(0)?,
                    parent: r.get::<_, Option<String>>(1)?.filter(|p| !p.is_empty()),
                    order: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    name: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    notes: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    geometry: r.get::<_, Option<String>>(5)?.filter(|g| !g.is_empty()),
                })
            })
            .map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    /// The whole tree, depth first: each folder, then what is in it, in sibling order; then the
    /// geometries no entry points at, at depth 0.
    pub fn outline(&self) -> Result<Vec<Line>, String> {
        let nodes = self.tree()?;
        let mut geometry: BTreeMap<String, (String, i64)> = BTreeMap::new();
        let mut st = self.conn.prepare("SELECT * FROM tool_geometry ORDER BY rowid").map_err(sql_err)?;
        let cols: Vec<String> = st.column_names().map(|c| c.to_ascii_lowercase()).collect();
        let at = |c: &str| cols.iter().position(|x| x == c);
        let (i_id, i_name, i_type, i_units) = (at("id"), at("name_format"), at("tool_type"), at("units"));
        let mut order: Vec<String> = Vec::new();
        let mut rows = st.query([]).map_err(sql_err)?;
        while let Some(r) = rows.next().map_err(sql_err)? {
            let get_i = |i: Option<usize>| i.and_then(|i| r.get::<_, Option<i64>>(i).ok().flatten());
            let id = i_id.and_then(|i| r.get::<_, String>(i).ok()).unwrap_or_default();
            let format = i_name.and_then(|i| r.get::<_, Option<String>>(i).ok().flatten()).unwrap_or_default();
            let kind = get_i(i_type).unwrap_or(-1);
            // A name template (`{Tool Type} ({Diameter|F}{Units Short})`) is shown filled in, as
            // Vectric shows it; the stored name_format is untouched.
            let name = if format.contains('{') {
                let n = |c: &str| at(c).and_then(|i| r.get::<_, Option<f64>>(i).ok().flatten()).unwrap_or(0.0);
                crate::vectric::expand(&format, kind, get_i(i_units).unwrap_or(0), &n)
            } else {
                format
            };
            order.push(id.clone());
            geometry.insert(id, (name, kind));
        }
        drop(rows);
        let mut children: BTreeMap<Option<&str>, Vec<&Node>> = BTreeMap::new();
        let ids: std::collections::HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        for n in &nodes {
            // An entry whose parent is missing is shown at the top rather than lost.
            let parent = n.parent.as_deref().filter(|p| ids.contains(p));
            children.entry(parent).or_default().push(n);
        }
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack: Vec<(&Node, Vec<String>)> =
            children.get(&None).map(|l| l.iter().rev().map(|n| (*n, Vec::new())).collect()).unwrap_or_default();
        let mut visits = 0usize;
        while let Some((n, path)) = stack.pop() {
            visits += 1;
            if visits > nodes.len() {
                return Err("the tool tree loops".into());
            }
            if let Some(g) = &n.geometry {
                let (gname, kind) = geometry.get(g).cloned().unwrap_or_default();
                let name = if n.name.trim().is_empty() { gname } else { n.name.trim().to_string() };
                seen.insert(g.clone());
                out.push(Line::Tool(ToolRef { geometry: g.clone(), entry: Some(n.id.clone()), path, name, tool_type: kind }));
                continue;
            }
            let mut sub = path.clone();
            sub.push(n.name.trim().to_string());
            out.push(Line::Folder { id: n.id.clone(), name: n.name.trim().to_string(), path });
            if let Some(list) = children.get(&Some(n.id.as_str())) {
                stack.extend(list.iter().rev().map(|c| (*c, sub.clone())));
            }
        }
        for id in order {
            if !seen.contains(&id) {
                let (name, kind) = geometry[&id].clone();
                out.push(Line::Tool(ToolRef { geometry: id, entry: None, path: Vec::new(), name, tool_type: kind }));
            }
        }
        Ok(out)
    }

    /// Every tool, in tree order, then the geometries no entry points at.
    pub fn tools(&self) -> Result<Vec<ToolRef>, String> {
        Ok(self
            .outline()?
            .into_iter()
            .filter_map(|l| match l {
                Line::Tool(t) => Some(t),
                Line::Folder { .. } => None,
            })
            .collect())
    }

    /// Find a folder by its entry id or its path of names from the top, "/" between them (any
    /// case). Empty or "/" is the top of the tree, None.
    pub fn find_folder(&self, spec: &str) -> Result<Option<String>, String> {
        let spec = spec.trim().trim_matches('/');
        if spec.is_empty() {
            return Ok(None);
        }
        let want: Vec<String> = spec.split('/').map(|s| s.trim().to_lowercase()).collect();
        let mut found = Vec::new();
        for l in self.outline()? {
            if let Line::Folder { id, name, path } = l {
                let full: Vec<String> = path.iter().chain([&name]).map(|p| p.to_lowercase()).collect();
                if id == spec || full == want {
                    found.push(id);
                }
            }
        }
        match found.as_slice() {
            [id] => Ok(Some(id.clone())),
            [] => Err(format!("no folder '{spec}'; give its path from the top, such as \"MyTools/End Mills\"")),
            _ => Err(format!("several folders are called '{spec}'; give one's id: {}", found.join(", "))),
        }
    }

    /// Find a tool by its geometry id, its tree entry id, a unique start of either (at least 4
    /// characters), or its name (any case).
    pub fn find(&self, key: &str) -> Result<ToolRef, String> {
        let key = key.trim();
        if key.is_empty() {
            return Err("which tool? give its id or name".into());
        }
        let tools = self.tools()?;
        let exact: Vec<&ToolRef> = tools.iter().filter(|t| t.geometry == key || t.entry.as_deref() == Some(key)).collect();
        if let [t] = exact.as_slice() {
            return Ok((*t).clone());
        }
        let named: Vec<&ToolRef> = tools.iter().filter(|t| t.name.eq_ignore_ascii_case(key)).collect();
        let prefixed: Vec<&ToolRef> = if key.len() >= 4 {
            tools.iter().filter(|t| t.geometry.starts_with(key) || t.entry.as_deref().is_some_and(|e| e.starts_with(key))).collect()
        } else {
            Vec::new()
        };
        for list in [named, prefixed] {
            match list.as_slice() {
                [] => continue,
                [t] => return Ok((*t).clone()),
                many => {
                    let ids: Vec<&str> = many.iter().map(|t| t.geometry.as_str()).collect();
                    return Err(format!("'{key}' could be any of {} tools; give an id: {}", many.len(), ids.join(", ")));
                }
            }
        }
        Err(format!("no tool '{key}' in {}", self.path.display()))
    }

    fn named(&self, table: &str, id: Option<&str>) -> Result<Option<Named>, String> {
        let Some(id) = id.filter(|i| !i.is_empty()) else { return Ok(None) };
        let name: Option<Option<String>> =
            self.conn.query_row(&format!("SELECT name FROM {} WHERE id = ?1", ident(table)), [id], |r| r.get(0)).optional().map_err(sql_err)?;
        Ok(Some(Named { id: id.to_string(), name: name.flatten().unwrap_or_else(|| format!("(missing {table} {id})")) }))
    }

    /// A tool in full.
    pub fn tool(&self, key: &str) -> Result<Tool, String> {
        let tool = self.find(key)?;
        let geometry = self
            .rows_where("tool_geometry", Some(("id", &tool.geometry)))?
            .into_iter()
            .next()
            .ok_or_else(|| format!("the geometry of '{}' is missing", tool.name))?;
        let mut cutting = Vec::new();
        for e in self.rows_where("tool_entity", Some(("tool_geometry_id", &tool.geometry)))? {
            let cut_id = e.get("tool_cutting_data_id").as_str().unwrap_or_default().to_string();
            let data = self.rows_where("tool_cutting_data", Some(("id", &cut_id)))?.into_iter().next().unwrap_or_default();
            cutting.push(CuttingRow {
                entity: e.get("id").as_str().unwrap_or_default().to_string(),
                machine: self.named("machine", e.get("machine_id").as_str())?,
                material: self.named("material", e.get("material_id").as_str())?,
                data,
            });
        }
        Ok(Tool { tool, geometry, cutting })
    }

    pub fn machines(&self) -> Result<Vec<Named>, String> {
        self.names("machine")
    }

    pub fn materials(&self) -> Result<Vec<Named>, String> {
        self.names("material")
    }

    fn names(&self, table: &str) -> Result<Vec<Named>, String> {
        let mut st = self.conn.prepare(&format!("SELECT id, name FROM {} ORDER BY name", ident(table))).map_err(sql_err)?;
        let rows = st.query_map([], |r| Ok(Named { id: r.get(0)?, name: r.get::<_, Option<String>>(1)?.unwrap_or_default() })).map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    /// The columns an edit may change in a target's table: not the row's id or a link to another
    /// row (those would re-wire the database), and not a blob.
    pub fn editable_columns(&self, target: &Target) -> Result<Vec<String>, String> {
        Ok(self.columns(target.table())?.into_iter().filter(editable).map(|c| c.name).collect())
    }

    /// Change columns of one row, all or nothing. Each value is text as typed: a number for a
    /// REAL or INTEGER column, anything for TEXT, and empty for no value (refused for a column
    /// that must have one).
    pub fn set(&mut self, target: &Target, changes: &[(String, String)]) -> Result<WriteReport, String> {
        if changes.is_empty() {
            return Err("nothing to change".into());
        }
        let table = target.table();
        let values = self.parse_changes(table, changes)?;
        self.check_name(target, &values)?;
        let before =
            self.rows_where(table, Some(("id", target.id())))?.into_iter().next().ok_or_else(|| format!("{table} has no row '{}'", target.id()))?;
        let id = target.id().to_string();
        let ((), backup) = self.write(|tx| update_row(tx, table, &id, &values))?;
        let after = self.rows_where(table, Some(("id", target.id())))?.into_iter().next().unwrap_or_default();
        let changed = values
            .iter()
            .filter_map(|(n, _)| {
                let (b, a) = (before.get(n).clone(), after.get(n).clone());
                (b != a).then(|| Changed { column: n.clone(), before: b, after: a })
            })
            .collect();
        Ok(WriteReport { changed, backup })
    }

    /// Several `set`s in one transaction: all of them, or none. How many columns changed, and
    /// the backup when one was made.
    pub fn set_many(&mut self, sets: &[(Target, Vec<(String, String)>)]) -> Result<(usize, Option<PathBuf>), String> {
        let mut planned = Vec::new();
        for (target, changes) in sets.iter().filter(|(_, c)| !c.is_empty()) {
            let values = self.parse_changes(target.table(), changes)?;
            self.check_name(target, &values)?;
            let before = self
                .rows_where(target.table(), Some(("id", target.id())))?
                .into_iter()
                .next()
                .ok_or_else(|| format!("{} has no row '{}'", target.table(), target.id()))?;
            let differ = values.iter().filter(|(n, v)| Cell::from_ref(ValueRef::from(v)) != *before.get(n)).count();
            planned.push((target.clone(), values, differ));
        }
        if planned.is_empty() {
            return Err("nothing to change".into());
        }
        let ((), backup) = self.write(|tx| {
            for (target, values, _) in &planned {
                update_row(tx, target.table(), target.id(), values)?;
            }
            Ok(())
        })?;
        Ok((planned.iter().map(|(_, _, d)| d).sum(), backup))
    }

    /// Typed values for `changes` to a table's editable columns, or why not.
    fn parse_changes(&self, table: &str, changes: &[(String, String)]) -> Result<Vec<(String, SqlValue)>, String> {
        let cols = self.columns(table)?;
        let mut values: Vec<(String, SqlValue)> = Vec::new();
        for (name, text) in changes {
            let Some(c) = cols.iter().find(|c| c.name.eq_ignore_ascii_case(name.trim())) else {
                let ok: Vec<String> = cols.iter().filter(|c| editable(c)).map(|c| c.name.clone()).collect();
                return Err(format!("{table} has no column '{name}'; it has: {}", ok.join(", ")));
            };
            if !editable(c) {
                return Err(format!("'{}' can't be edited here: it is {}", c.name, why_not(c)));
            }
            if values.iter().any(|(n, _)| n == &c.name) {
                return Err(format!("'{}' is given twice", c.name));
            }
            values.push((c.name.clone(), parse_value(c, &alias(&c.name, text))?));
        }
        Ok(values)
    }

    /// A machine's or material's new name: not blank, and no other's, ignoring case (Vectric's
    /// column is UNIQUE, and the Vault finds them by name ignoring case).
    fn check_name(&self, target: &Target, values: &[(String, SqlValue)]) -> Result<(), String> {
        let (Target::Machine(id) | Target::Material(id)) = target else { return Ok(()) };
        let Some((_, v)) = values.iter().find(|(n, _)| n == "name") else { return Ok(()) };
        let SqlValue::Text(name) = v else { return Err("a name can't be empty".into()) };
        self.name_is_free(target.table(), name, Some(id))
    }

    fn name_is_free(&self, table: &str, name: &str, except: Option<&str>) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err(format!("a {table}'s name can't be blank"));
        }
        if name.trim() != name {
            return Err(format!("'{name}' starts or ends with a space; give the name without it"));
        }
        match self.names(table)?.into_iter().find(|n| n.name.eq_ignore_ascii_case(name) && Some(n.id.as_str()) != except) {
            Some(other) => Err(format!("there is already a {table} called '{}'", other.name)),
            None => Ok(()),
        }
    }

    /// A machine by id or name, with every column.
    pub fn machine(&self, key: &str) -> Result<Row, String> {
        let m = self.find_named("machine", key)?;
        self.rows_where("machine", Some(("id", &m.id)))?.into_iter().next().ok_or_else(|| format!("no machine '{key}'"))
    }

    pub fn find_machine(&self, key: &str) -> Result<Named, String> {
        self.find_named("machine", key)
    }

    pub fn find_material(&self, key: &str) -> Result<Named, String> {
        self.find_named("material", key)
    }

    /// How many cutting rows each machine or material has, by id (`table` "machine" or "material").
    pub fn uses(&self, table: &str) -> Result<BTreeMap<String, i64>, String> {
        let col = match table {
            "machine" => "machine_id",
            "material" => "material_id",
            _ => return Err(format!("no uses for {table}")),
        };
        let sql = format!("SELECT {col}, COUNT(*) FROM tool_entity WHERE {col} IS NOT NULL GROUP BY {col}");
        let mut st = self.conn.prepare(&sql).map_err(sql_err)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    }

    /// A new material, for cutting rows to use. Its id, and the backup when one was made.
    pub fn add_material(&mut self, name: &str) -> Result<(String, Option<PathBuf>), String> {
        self.name_is_free("material", name, None)?;
        let id = new_uuid()?;
        let row = [("id", SqlValue::Text(id.clone())), ("name", SqlValue::Text(name.to_string()))];
        let ((), backup) = self.write(|tx| insert_row(tx, "material", &row))?;
        Ok((id, backup))
    }

    /// Remove a material no cutting row uses. Its name, and the backup when one was made.
    pub fn remove_material(&mut self, key: &str) -> Result<(String, Option<PathBuf>), String> {
        self.remove_unused("material", key)
    }

    /// Remove a machine no cutting row uses. Its name, and the backup when one was made. (Aspire
    /// keeps its machine setup outside the tool database; this removes only the tool database's
    /// row.)
    pub fn remove_machine(&mut self, key: &str) -> Result<(String, Option<PathBuf>), String> {
        self.remove_unused("machine", key)
    }

    fn remove_unused(&mut self, table: &str, key: &str) -> Result<(String, Option<PathBuf>), String> {
        let n = self.find_named(table, key)?;
        let used = self.uses(table)?.get(&n.id).copied().unwrap_or(0);
        if used > 0 {
            let s = if used == 1 { "" } else { "s" };
            return Err(format!("'{}' has {used} cutting row{s}: remove them first (remove-cutting), or keep the {table}", n.name));
        }
        let id = n.id.clone();
        let ((), backup) = self.write(|tx| {
            exec(tx, &format!("DELETE FROM {} WHERE id = ?1", ident(table)), &[SqlValue::Text(id)])?;
            Ok(())
        })?;
        Ok((n.name, backup))
    }

    /// Run one change: the day's backup first, then `f` in a transaction committed only if
    /// SQLite's checks pass afterwards. An error from `f` or the checks rolls everything back.
    fn write<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<(T, Option<PathBuf>), String> {
        let backup = self.backup_once()?;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_err)?;
        let out = f(&tx)?;
        check(&tx)?;
        tx.commit().map_err(sql_err)?;
        Ok((out, backup))
    }

    /// Make a folder named by its path from the top, with every folder on the way that is
    /// missing. Its id, and the backup when one was made; None when it was already there.
    pub fn add_folder(&mut self, path: &str) -> Result<(Option<String>, Option<PathBuf>), String> {
        let parts: Vec<String> = path.trim().trim_matches('/').split('/').map(|s| s.trim().to_string()).collect();
        if parts.iter().any(String::is_empty) {
            return Err(format!("'{path}' isn't a folder path; give names with \"/\" between them, such as \"MyTools/Spirals\""));
        }
        let mut parent: Option<String> = None;
        let mut i = 0;
        while i < parts.len() {
            match self.find_folder(&parts[..=i].join("/")) {
                Ok(id) => parent = id,
                Err(e) if e.starts_with("no folder") => break,
                Err(e) => return Err(e),
            }
            i += 1;
        }
        if i == parts.len() {
            return Ok((None, None));
        }
        let rest = parts[i..].to_vec();
        let (id, backup) = self.write(|tx| {
            let mut parent = parent;
            for name in &rest {
                let id = new_uuid()?;
                insert_folder(tx, &id, parent.as_deref(), name)?;
                parent = Some(id);
            }
            Ok(parent)
        })?;
        Ok((id, backup))
    }

    /// Remove an empty folder.
    pub fn remove_folder(&mut self, spec: &str) -> Result<Option<PathBuf>, String> {
        let id = self.find_folder(spec)?.ok_or("the top of the tree isn't a folder that can be removed")?;
        let name = self.tree()?.into_iter().find(|n| n.id == id).map(|n| n.name).unwrap_or_default();
        let inside: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM tool_tree_entry WHERE parent_group_id = ?1", [&id], |r| r.get(0)).map_err(sql_err)?;
        if inside > 0 {
            return Err(format!(
                "the folder '{name}' isn't empty ({inside} {} in it); move or remove them first",
                if inside == 1 { "entry" } else { "entries" }
            ));
        }
        let ((), backup) = self.write(|tx| remove_entry(tx, &id))?;
        Ok(backup)
    }

    /// Add a tool: a geometry row with the given columns, in a folder (None: the top). The
    /// columns must include `name_format`, `tool_type` and `units`; it starts with no cutting
    /// data, as a new tool in Vectric does until it is given some.
    pub fn add_tool(&mut self, folder: Option<String>, changes: &[(String, String)]) -> Result<Added, String> {
        let values = self.parse_changes("tool_geometry", changes)?;
        for need in ["name_format", "tool_type", "units"] {
            if !values.iter().any(|(n, v)| n == need && *v != SqlValue::Null) {
                return Err(format!("a new tool needs {need}=…"));
            }
        }
        let geometry = new_uuid()?;
        let entry = new_uuid()?;
        let ((), backup) = self.write(|tx| {
            let mut row: Vec<(&str, SqlValue)> = vec![("id", SqlValue::Text(geometry.clone()))];
            row.extend(values.iter().map(|(n, v)| (n.as_str(), v.clone())));
            insert_row(tx, "tool_geometry", &row)?;
            let order = next_order(tx, folder.as_deref())?;
            insert_entry(tx, &entry, folder.as_deref(), order, &geometry)
        })?;
        Ok(Added { geometry, entry: Some(entry), backup })
    }

    /// Copy a tool with all its cutting data: into `folder` (None: just after the original), and
    /// named `name` (None: the original's name).
    pub fn copy_tool(&mut self, key: &str, folder: Option<Option<String>>, name: Option<&str>) -> Result<Added, String> {
        let tool = self.tool(key)?;
        let old_entry = tool.tool.entry.clone();
        let entry_node = match &old_entry {
            Some(e) => self.tree()?.into_iter().find(|n| &n.id == e),
            None => None,
        };
        let geometry = new_uuid()?;
        let entry = new_uuid()?;
        let has_banks = self.tables()?.iter().any(|t| t == "drill_bank_data") && self.tables()?.iter().any(|t| t == "drill_bank_drill");
        let ((), backup) = self.write(|tx| {
            let mut over: Vec<(&str, SqlValue)> = Vec::new();
            if let Some(n) = name {
                over.push(("name_format", SqlValue::Text(n.to_string())));
            }
            // A drill bank is copied too, so the two tools never share one.
            if let (true, Some(bank)) = (has_banks, tool.geometry.get("drill_bank_data_id").as_str()) {
                let new_bank = copy_row(tx, "drill_bank_data", bank, &[])?;
                let drills: Vec<String> = ids_where(tx, "drill_bank_drill", "drill_bank_data_id", bank)?;
                for d in drills {
                    copy_row(tx, "drill_bank_drill", &d, &[("drill_bank_data_id", SqlValue::Text(new_bank.clone()))])?;
                }
                over.push(("drill_bank_data_id", SqlValue::Text(new_bank)));
            }
            copy_row_as(tx, "tool_geometry", &tool.tool.geometry, &geometry, &over)?;
            for c in &tool.cutting {
                let cut = copy_row(tx, "tool_cutting_data", c.data.get("id").as_str().unwrap_or_default(), &[])?;
                copy_row(
                    tx,
                    "tool_entity",
                    &c.entity,
                    &[("tool_geometry_id", SqlValue::Text(geometry.clone())), ("tool_cutting_data_id", SqlValue::Text(cut))],
                )?;
            }
            let (parent, order) = match (&folder, &entry_node) {
                (Some(f), _) => (f.clone(), next_order(tx, f.as_deref())?),
                (None, Some(n)) => {
                    make_room(tx, n.parent.as_deref(), n.order + 1)?;
                    (n.parent.clone(), n.order + 1)
                }
                (None, None) => (None, next_order(tx, None)?),
            };
            match &entry_node {
                Some(n) => {
                    let mut over = vec![
                        ("parent_group_id", parent.map_or(SqlValue::Null, SqlValue::Text)),
                        ("sibling_order", SqlValue::Integer(order)),
                        ("tool_geometry_id", SqlValue::Text(geometry.clone())),
                    ];
                    if name.is_some() {
                        // The new name is the geometry's; an entry name would hide it.
                        over.push(("name", SqlValue::Null));
                    }
                    copy_row_as(tx, "tool_tree_entry", &n.id, &entry, &over).map(|_| ())
                }
                None => insert_entry(tx, &entry, parent.as_deref(), order, &geometry),
            }
        })?;
        Ok(Added { geometry, entry: Some(entry), backup })
    }

    /// Move a tool to `dest`. A tool in no folder is given a tree entry there.
    pub fn move_tool(&mut self, key: &str, dest: &Dest) -> Result<Option<PathBuf>, String> {
        let tool = self.find(key)?;
        match tool.entry {
            Some(e) => self.move_entry(&e, dest),
            None => {
                let entry = new_uuid()?;
                let geometry = tool.geometry.clone();
                let dest = dest.clone();
                let ((), backup) = self.write(|tx| {
                    // Placed at the end of the top first, then moved like any other entry.
                    let order = next_order(tx, None)?;
                    insert_entry(tx, &entry, None, order, &geometry)?;
                    move_entry_tx(tx, &entry, &dest)
                })?;
                Ok(backup)
            }
        }
    }

    /// Move a folder (by id or path) to `dest`, with everything in it.
    pub fn move_folder(&mut self, spec: &str, dest: &Dest) -> Result<Option<PathBuf>, String> {
        let id = self.find_folder(spec)?.ok_or("the top of the tree can't be moved")?;
        self.move_entry(&id, dest)
    }

    fn move_entry(&mut self, entry: &str, dest: &Dest) -> Result<Option<PathBuf>, String> {
        let entry = entry.to_string();
        let dest = dest.clone();
        let ((), backup) = self.write(|tx| move_entry_tx(tx, &entry, &dest))?;
        Ok(backup)
    }

    /// Remove a tool: its tree entry, geometry, cutting data and drill bank.
    pub fn remove_tool(&mut self, key: &str) -> Result<Option<PathBuf>, String> {
        let tool = self.tool(key)?;
        let has_banks = self.tables()?.iter().any(|t| t == "drill_bank_data") && self.tables()?.iter().any(|t| t == "drill_bank_drill");
        let ((), backup) = self.write(|tx| {
            for e in ids_where(tx, "tool_tree_entry", "tool_geometry_id", &tool.tool.geometry)? {
                remove_entry(tx, &e)?;
            }
            for c in &tool.cutting {
                remove_cutting_row(tx, &c.entity)?;
            }
            exec(tx, "DELETE FROM tool_geometry WHERE id = ?1", &[SqlValue::Text(tool.tool.geometry.clone())])?;
            if let (true, Some(bank)) = (has_banks, tool.geometry.get("drill_bank_data_id").as_str()) {
                let still: Vec<String> = ids_where(tx, "tool_geometry", "drill_bank_data_id", bank)?;
                if still.is_empty() {
                    exec(tx, "DELETE FROM drill_bank_drill WHERE drill_bank_data_id = ?1", &[SqlValue::Text(bank.to_string())])?;
                    exec(tx, "DELETE FROM drill_bank_data WHERE id = ?1", &[SqlValue::Text(bank.to_string())])?;
                }
            }
            Ok(())
        })?;
        Ok(backup)
    }

    /// Find a machine or material by id or name (any case).
    fn find_named(&self, table: &str, key: &str) -> Result<Named, String> {
        let all = self.names(table)?;
        let found: Vec<&Named> = all.iter().filter(|n| n.id == key.trim() || n.name.eq_ignore_ascii_case(key.trim())).collect();
        match found.as_slice() {
            [n] => Ok((*n).clone()),
            [] => Err(format!(
                "no {table} '{key}' in this database; it has: {}",
                if all.is_empty() { "none".to_string() } else { all.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", ") }
            )),
            _ => Err(format!("several {table}s are called '{key}'; give one's id")),
        }
    }

    /// The machine a cutting row is for: the named one, or the database's only machine.
    pub fn pick_machine(&self, key: Option<&str>) -> Result<Named, String> {
        match key {
            Some(k) => self.find_named("machine", k),
            None => {
                let all = self.machines()?;
                match all.as_slice() {
                    [m] => Ok(m.clone()),
                    [] => Err("this database has no machines; add one in Vectric first".into()),
                    _ => Err(format!(
                        "this database has several machines; pick one with --machine: {}",
                        all.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ")
                    )),
                }
            }
        }
    }

    /// Give a tool cutting data for a machine and a material (None: any material, the
    /// machine-wide row). It starts as a copy of `from` when given (one of the tool's rows by its
    /// entity id, or its row for that material, or None for any, on this machine), else empty in
    /// the tool's own units, then takes `changes`.
    pub fn add_cutting(
        &mut self,
        key: &str,
        machine: Option<&str>,
        material: Option<&str>,
        from: Option<Option<&str>>,
        changes: &[(String, String)],
    ) -> Result<Added, String> {
        let tool = self.tool(key)?;
        let machine = self.pick_machine(machine)?;
        let material = material.map(|m| self.find_named("material", m)).transpose()?;
        let what = format!("{} on {}", material.as_ref().map_or("any material", |m| m.name.as_str()), machine.name);
        if tool
            .cutting
            .iter()
            .any(|c| c.machine.as_ref().map(|m| &m.id) == Some(&machine.id) && c.material.as_ref().map(|m| &m.id) == material.as_ref().map(|m| &m.id))
        {
            return Err(format!("'{}' already has cutting data for {what}; change it with set", tool.tool.name));
        }
        // The row to copy: one of the tool's rows by its entity id (any machine's), or by its
        // material on this machine.
        let source = match from {
            None => None,
            Some(m) => {
                let row = match m.and_then(|id| tool.cutting.iter().find(|c| c.entity == id)) {
                    Some(r) => r,
                    None => tool.cutting_for(m, Some(&machine.id))?,
                };
                Some(row.data.get("id").as_str().unwrap_or_default().to_string())
            }
        };
        let values = self.parse_changes("tool_cutting_data", changes)?;
        // Vectric's own units codes: inches and in/min for an inch tool, mm and mm/min for a mm one.
        let inch = tool.geometry.get("units").as_i64() == Some(1);
        let entity = new_uuid()?;
        let cut = new_uuid()?;
        let geometry = tool.tool.geometry.clone();
        let ((), backup) = self.write(|tx| {
            match &source {
                Some(s) => {
                    copy_row_as(tx, "tool_cutting_data", s, &cut, &[])?;
                }
                None => insert_row(
                    tx,
                    "tool_cutting_data",
                    &[
                        ("id", SqlValue::Text(cut.clone())),
                        ("rate_units", SqlValue::Integer(if inch { 4 } else { 1 })),
                        ("length_units", SqlValue::Integer(if inch { 1 } else { 0 })),
                    ],
                )?,
            }
            if !values.is_empty() {
                update_row(tx, "tool_cutting_data", &cut, &values)?;
            }
            insert_row(
                tx,
                "tool_entity",
                &[
                    ("id", SqlValue::Text(entity.clone())),
                    ("material_id", material.as_ref().map_or(SqlValue::Null, |m| SqlValue::Text(m.id.clone()))),
                    ("machine_id", SqlValue::Text(machine.id.clone())),
                    ("tool_geometry_id", SqlValue::Text(geometry.clone())),
                    ("tool_cutting_data_id", SqlValue::Text(cut.clone())),
                ],
            )
        })?;
        Ok(Added { geometry, entry: None, backup })
    }

    /// Copy one machine's cutting rows to another: each tool's row for a material (or for any
    /// material) that the target lacks is made as a copy, under new ids; one the target has is
    /// kept, or overwritten with `replace`. `folder` limits it to the tools in a folder, at any
    /// depth. A dry run counts without writing.
    pub fn copy_machine_cutting(
        &mut self,
        from: &str,
        to: &str,
        material: &MaterialPick,
        folder: Option<&str>,
        replace: bool,
        dry_run: bool,
    ) -> Result<CopyReport, String> {
        let from = self.find_named("machine", from)?;
        let to = self.find_named("machine", to)?;
        if from.id == to.id {
            return Err(format!("'{}' is both the machine to copy from and the one to copy to", from.name));
        }
        let material_id: Option<Option<String>> = match material {
            MaterialPick::All => None,
            MaterialPick::Any => Some(None),
            MaterialPick::One(m) => Some(Some(self.find_named("material", m)?.id)),
        };
        let within = match folder {
            None => None,
            Some(f) => Some(self.geometries_under(self.find_folder(f)?)?),
        };
        // (geometry, material) -> cutting row id, for each machine.
        let rows_of = |machine: &str| -> Result<Vec<(String, Option<String>, String)>, String> {
            let mut st = self
                .conn
                .prepare("SELECT tool_geometry_id, material_id, tool_cutting_data_id FROM tool_entity WHERE machine_id = ?1 ORDER BY rowid")
                .map_err(sql_err)?;
            let rows = st.query_map([machine], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(sql_err)?;
            rows.collect::<Result<_, _>>().map_err(sql_err)
        };
        let target: BTreeMap<(String, Option<String>), String> = rows_of(&to.id)?.into_iter().map(|(g, m, c)| ((g, m), c)).collect();
        let mut plan: Vec<(String, Option<String>, String, Option<String>)> = Vec::new(); // geometry, material, source row, target row
        for (g, m, c) in rows_of(&from.id)? {
            if material_id.as_ref().is_some_and(|want| *want != m) || within.as_ref().is_some_and(|w| !w.contains(&g)) {
                continue;
            }
            let there = target.get(&(g.clone(), m.clone())).cloned();
            plan.push((g, m, c, there));
        }
        let mut report = CopyReport::default();
        let mut tools = std::collections::HashSet::new();
        for (g, _, _, there) in &plan {
            match there {
                None => report.copied += 1,
                Some(_) if replace => report.replaced += 1,
                Some(_) => {
                    report.skipped += 1;
                    continue;
                }
            }
            tools.insert(g.clone());
        }
        report.tools = tools.len();
        if dry_run || report.copied + report.replaced == 0 {
            return Ok(report);
        }
        let to_id = to.id.clone();
        let ((), backup) = self.write(|tx| {
            let cols: Vec<String> = table_columns(tx, "tool_cutting_data")?.into_iter().filter(|c| c != "id").collect();
            for (g, m, source, there) in &plan {
                match there {
                    None => {
                        let cut = new_uuid()?;
                        copy_row_as(tx, "tool_cutting_data", source, &cut, &[])?;
                        insert_row(
                            tx,
                            "tool_entity",
                            &[
                                ("id", SqlValue::Text(new_uuid()?)),
                                ("material_id", m.clone().map_or(SqlValue::Null, SqlValue::Text)),
                                ("machine_id", SqlValue::Text(to_id.clone())),
                                ("tool_geometry_id", SqlValue::Text(g.clone())),
                                ("tool_cutting_data_id", SqlValue::Text(cut)),
                            ],
                        )?;
                    }
                    Some(row) if replace => {
                        let sets: Vec<String> =
                            cols.iter().map(|c| format!("{0} = (SELECT {0} FROM tool_cutting_data WHERE id = ?1)", ident(c))).collect();
                        let sql = format!("UPDATE tool_cutting_data SET {} WHERE id = ?2", sets.join(", "));
                        exec(tx, &sql, &[SqlValue::Text(source.clone()), SqlValue::Text(row.clone())])?;
                    }
                    Some(_) => {}
                }
            }
            Ok(())
        })?;
        report.backup = backup;
        Ok(report)
    }

    /// The geometries of the tools in a folder (None: the whole tree), at any depth.
    fn geometries_under(&self, folder: Option<String>) -> Result<std::collections::HashSet<String>, String> {
        let nodes = self.tree()?;
        let Some(top) = folder else {
            return Ok(nodes.iter().filter_map(|n| n.geometry.clone()).collect());
        };
        let mut inside: std::collections::HashSet<String> = [top].into();
        // Parents come before children in no particular order: repeat until nothing is added.
        loop {
            let before = inside.len();
            for n in &nodes {
                if n.parent.as_ref().is_some_and(|p| inside.contains(p)) {
                    inside.insert(n.id.clone());
                }
            }
            if inside.len() == before {
                break;
            }
        }
        Ok(nodes.iter().filter(|n| inside.contains(&n.id)).filter_map(|n| n.geometry.clone()).collect())
    }

    /// Remove one cutting-data row of a tool, by its entity id.
    pub fn remove_cutting(&mut self, entity: &str) -> Result<Option<PathBuf>, String> {
        let entity = entity.to_string();
        let ((), backup) = self.write(|tx| remove_cutting_row(tx, &entity))?;
        Ok(backup)
    }

    /// The backup for today (UTC), when there is none yet: `NAME.vtdb.YYYY-MM-DD.bak` beside the file.
    pub fn backup_path(&self) -> PathBuf {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "tools.vtdb".into());
        self.path.with_file_name(format!("{name}.{}.bak", today()))
    }

    fn backup_once(&self) -> Result<Option<PathBuf>, String> {
        let to = self.backup_path();
        if to.exists() {
            return Ok(None);
        }
        let Some(s) = to.to_str() else {
            return Err(format!("can't name a backup for {}", self.path.display()));
        };
        self.conn.execute("VACUUM INTO ?1", [s]).map_err(|e| format!("couldn't make the backup {}: {}", to.display(), sql_err(e)))?;
        // VACUUM INTO writes a rollback-journal database; Vectric keeps its tool database in WAL
        // mode. Match it, so that restoring is renaming the backup. Exclusive locking, as for the
        // database itself: no -shm, which a Parallels shared folder can't hold.
        let wal = || -> rusqlite::Result<()> {
            let b = Connection::open_with_flags(&to, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
            b.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
            b.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
            b.close().map_err(|(_, e)| e)
        };
        wal().map_err(|e| format!("made the backup {}, but couldn't put it in WAL mode: {}", to.display(), sql_err(e)))?;
        remove_apple_double(&to);
        let _ = std::fs::remove_file(to.with_file_name(format!("._{}-wal", to.file_name().unwrap_or_default().to_string_lossy())));
        Ok(Some(to))
    }
}

/// A new id in Vectric's spelling: a version 4 UUID, lower case, with hyphens.
pub fn new_uuid() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| format!("no random source for a new id: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

/// Words for Vectric's codes, so `tool_type=end mill` or `units=in` can be typed.
fn alias(column: &str, text: &str) -> String {
    let t = text.trim().to_ascii_lowercase().replace(['_', '-'], " ");
    let code = match column {
        "tool_type" => match t.as_str() {
            "ball nose" | "ballnose" => Some(0),
            "end mill" | "endmill" => Some(1),
            "radiused end mill" | "bull nose" | "bullnose" => Some(2),
            "v bit" | "vbit" => Some(3),
            "engraving" => Some(4),
            "tapered ball nose" => Some(5),
            "drill" => Some(6),
            "form tool" | "form" => Some(8),
            "diamond drag" => Some(9),
            _ => None,
        },
        "units" | "length_units" | "dimensions_units" => match t.as_str() {
            "mm" | "millimetres" | "millimeters" => Some(0),
            "in" | "inch" | "inches" => Some(1),
            _ => None,
        },
        "rate_units" => match t.as_str() {
            "mm/s" | "mm/sec" => Some(0),
            "mm/min" => Some(1),
            "m/min" => Some(2),
            "in/s" | "in/sec" => Some(3),
            "in/min" | "ipm" => Some(4),
            "ft/min" => Some(5),
            _ => None,
        },
        _ => None,
    };
    code.map_or_else(|| text.to_string(), |c: i64| c.to_string())
}

fn exec(conn: &Connection, sql: &str, params: &[SqlValue]) -> Result<usize, String> {
    conn.execute(sql, params_from_iter(params.iter())).map_err(sql_err)
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({})", ident(table))).map_err(sql_err)?;
    let rows = st.query_map([], |r| r.get::<_, String>(1)).map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

fn update_row(conn: &Connection, table: &str, id: &str, values: &[(String, SqlValue)]) -> Result<(), String> {
    let sets: Vec<String> = values.iter().enumerate().map(|(i, (n, _))| format!("{} = ?{}", ident(n), i + 1)).collect();
    let sql = format!("UPDATE {} SET {} WHERE id = ?{}", ident(table), sets.join(", "), values.len() + 1);
    let mut params: Vec<SqlValue> = values.iter().map(|(_, v)| v.clone()).collect();
    params.push(SqlValue::Text(id.to_string()));
    match exec(conn, &sql, &params)? {
        1 => Ok(()),
        n => Err(format!("{table} has {n} rows with id '{id}'; changed nothing")),
    }
}

fn insert_row(conn: &Connection, table: &str, values: &[(&str, SqlValue)]) -> Result<(), String> {
    let cols: Vec<String> = values.iter().map(|(n, _)| ident(n)).collect();
    let marks: Vec<String> = (1..=values.len()).map(|i| format!("?{i}")).collect();
    let sql = format!("INSERT INTO {} ({}) VALUES ({})", ident(table), cols.join(", "), marks.join(", "));
    let params: Vec<SqlValue> = values.iter().map(|(_, v)| v.clone()).collect();
    exec(conn, &sql, &params).map(|_| ())
}

/// Copy a row under a new id, every column as it is but those in `over`. The new id.
fn copy_row(conn: &Connection, table: &str, id: &str, over: &[(&str, SqlValue)]) -> Result<String, String> {
    let new = new_uuid()?;
    copy_row_as(conn, table, id, &new, over)?;
    Ok(new)
}

/// Copy a row under the id `new`: columns a later Vectric adds are copied too.
fn copy_row_as(conn: &Connection, table: &str, id: &str, new: &str, over: &[(&str, SqlValue)]) -> Result<(), String> {
    let cols = table_columns(conn, table)?;
    let mut params: Vec<SqlValue> = vec![SqlValue::Text(new.to_string())];
    let picks: Vec<String> = cols
        .iter()
        .map(|c| {
            if c == "id" {
                "?1".to_string()
            } else if let Some((_, v)) = over.iter().find(|(n, _)| n == c) {
                params.push(v.clone());
                format!("?{}", params.len())
            } else {
                ident(c)
            }
        })
        .collect();
    params.push(SqlValue::Text(id.to_string()));
    let list: Vec<String> = cols.iter().map(|c| ident(c)).collect();
    let sql = format!("INSERT INTO {t} ({}) SELECT {} FROM {t} WHERE id = ?{}", list.join(", "), picks.join(", "), params.len(), t = ident(table));
    match exec(conn, &sql, &params)? {
        1 => Ok(()),
        n => Err(format!("{table} has {n} rows with id '{id}'; copied nothing")),
    }
}

fn ids_where(conn: &Connection, table: &str, column: &str, value: &str) -> Result<Vec<String>, String> {
    let mut st = conn.prepare(&format!("SELECT id FROM {} WHERE {} = ?1", ident(table), ident(column))).map_err(sql_err)?;
    let rows = st.query_map([value], |r| r.get::<_, String>(0)).map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

fn parent_value(parent: Option<&str>) -> SqlValue {
    parent.map_or(SqlValue::Null, |p| SqlValue::Text(p.to_string()))
}

/// The sibling order after the last entry in a folder (None: the top).
fn next_order(conn: &Connection, parent: Option<&str>) -> Result<i64, String> {
    conn.query_row("SELECT COALESCE(MAX(sibling_order) + 1, 0) FROM tool_tree_entry WHERE parent_group_id IS ?1", [parent_value(parent)], |r| {
        r.get(0)
    })
    .map_err(sql_err)
}

/// Move a folder's entries from `order` on by `delta` places (+1 to open a place, -1 to close
/// one), all but `except`. Done in two steps, through negative numbers, so no two entries ever
/// share a place on the way.
fn shift(conn: &Connection, parent: Option<&str>, from: i64, delta: i64, except: Option<&str>) -> Result<(), String> {
    let p = parent_value(parent);
    let except = except.map_or(SqlValue::Null, |e| SqlValue::Text(e.to_string()));
    exec(
        conn,
        "UPDATE tool_tree_entry SET sibling_order = -(sibling_order + ?3) WHERE parent_group_id IS ?1 AND sibling_order >= ?2 AND id IS NOT ?4",
        &[p.clone(), SqlValue::Integer(from), SqlValue::Integer(delta), except],
    )?;
    exec(conn, "UPDATE tool_tree_entry SET sibling_order = -sibling_order WHERE parent_group_id IS ?1 AND sibling_order < 0", &[p])?;
    Ok(())
}

/// Free the place `order` in a folder.
fn make_room(conn: &Connection, parent: Option<&str>, order: i64) -> Result<(), String> {
    shift(conn, parent, order, 1, None)
}

/// An entry's folder and place.
fn place_of(conn: &Connection, id: &str) -> Result<(Option<String>, i64, bool), String> {
    conn.query_row("SELECT parent_group_id, sibling_order, tool_geometry_id IS NULL FROM tool_tree_entry WHERE id = ?1", [id], |r| {
        Ok((r.get::<_, Option<String>>(0)?.filter(|p| !p.is_empty()), r.get(1)?, r.get(2)?))
    })
    .optional()
    .map_err(sql_err)?
    .ok_or_else(|| format!("no tree entry '{id}' in this database"))
}

/// Move an entry: out of its folder (closing the gap) and into its new place (opening one).
fn move_entry_tx(conn: &Connection, id: &str, dest: &Dest) -> Result<(), String> {
    let (old_parent, old_order, _) = place_of(conn, id)?;
    // The new folder, and the place there counted without the entry being moved.
    let without = |parent: &Option<String>, order: i64| if *parent == old_parent && old_order < order { order - 1 } else { order };
    let (parent, index) = match dest {
        Dest::End(p) | Dest::At(p, _) => {
            if let Some(p) = p {
                let (_, _, is_folder) = place_of(conn, p)?;
                if !is_folder {
                    return Err("a tool can't hold other entries; move it into a folder".into());
                }
            }
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM tool_tree_entry WHERE parent_group_id IS ?1 AND id IS NOT ?2", rusqlite::params![p, id], |r| {
                    r.get(0)
                })
                .map_err(sql_err)?;
            let at = match dest {
                Dest::At(_, i) => (*i).clamp(0, count),
                _ => count,
            };
            (p.clone(), at)
        }
        Dest::Before(other) | Dest::After(other) => {
            if other == id {
                return Err("an entry can't be moved next to itself".into());
            }
            let (p, o, _) = place_of(conn, other)?;
            let o = without(&p, o);
            (p, if matches!(dest, Dest::After(_)) { o + 1 } else { o })
        }
    };
    // A folder can't go into itself or anything inside it.
    let mut up = parent.clone();
    let mut steps = 0;
    while let Some(p) = up {
        if p == id {
            return Err("a folder can't be moved into itself or a folder inside it".into());
        }
        steps += 1;
        if steps > 10_000 {
            return Err("the tool tree loops".into());
        }
        up = place_of(conn, &p)?.0;
    }
    shift(conn, old_parent.as_deref(), old_order + 1, -1, Some(id))?;
    shift(conn, parent.as_deref(), index, 1, Some(id))?;
    exec(
        conn,
        "UPDATE tool_tree_entry SET parent_group_id = ?1, sibling_order = ?2 WHERE id = ?3",
        &[parent_value(parent.as_deref()), SqlValue::Integer(index), SqlValue::Text(id.to_string())],
    )?;
    Ok(())
}

fn insert_entry(conn: &Connection, id: &str, parent: Option<&str>, order: i64, geometry: &str) -> Result<(), String> {
    insert_row(
        conn,
        "tool_tree_entry",
        &[
            ("id", SqlValue::Text(id.to_string())),
            ("parent_group_id", parent_value(parent)),
            ("sibling_order", SqlValue::Integer(order)),
            ("tool_geometry_id", SqlValue::Text(geometry.to_string())),
        ],
    )
}

/// A folder entry at the end of `parent`.
fn insert_folder(conn: &Connection, id: &str, parent: Option<&str>, name: &str) -> Result<(), String> {
    let order = next_order(conn, parent)?;
    insert_row(
        conn,
        "tool_tree_entry",
        &[
            ("id", SqlValue::Text(id.to_string())),
            ("parent_group_id", parent_value(parent)),
            ("sibling_order", SqlValue::Integer(order)),
            ("name", SqlValue::Text(name.to_string())),
            ("expanded", SqlValue::Integer(1)),
        ],
    )
}

/// Remove a tree entry and close the gap it leaves among its siblings.
fn remove_entry(conn: &Connection, id: &str) -> Result<(), String> {
    let (parent, order): (Option<String>, i64) = conn
        .query_row("SELECT parent_group_id, sibling_order FROM tool_tree_entry WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql_err)?;
    exec(conn, "DELETE FROM tool_tree_entry WHERE id = ?1", &[SqlValue::Text(id.to_string())])?;
    shift(conn, parent.as_deref(), order + 1, -1, None)
}

/// Remove an entity and its cutting data, unless another entity shares that cutting data.
fn remove_cutting_row(conn: &Connection, entity: &str) -> Result<(), String> {
    let cut: String = conn
        .query_row("SELECT tool_cutting_data_id FROM tool_entity WHERE id = ?1", [entity], |r| r.get(0))
        .optional()
        .map_err(sql_err)?
        .ok_or_else(|| format!("no cutting data '{entity}' in this database"))?;
    exec(conn, "DELETE FROM tool_entity WHERE id = ?1", &[SqlValue::Text(entity.to_string())])?;
    if ids_where(conn, "tool_entity", "tool_cutting_data_id", &cut)?.is_empty() {
        exec(conn, "DELETE FROM tool_cutting_data WHERE id = ?1", &[SqlValue::Text(cut)])?;
    }
    Ok(())
}

fn editable(c: &ColumnInfo) -> bool {
    !c.pk && !c.name.eq_ignore_ascii_case("id") && !c.name.to_ascii_lowercase().ends_with("_id") && !c.decl.to_ascii_uppercase().contains("BLOB")
}

fn why_not(c: &ColumnInfo) -> &'static str {
    if c.decl.to_ascii_uppercase().contains("BLOB") {
        "binary data"
    } else if c.name.to_ascii_lowercase().ends_with("_id") {
        "a link to another row"
    } else {
        "the row's id"
    }
}

fn parse_value(c: &ColumnInfo, text: &str) -> Result<SqlValue, String> {
    let t = text.trim();
    if t.is_empty() {
        if c.not_null {
            return Err(format!("'{}' must have a value", c.name));
        }
        return Ok(SqlValue::Null);
    }
    let decl = c.decl.to_ascii_uppercase();
    if decl.contains("INT") {
        t.parse::<i64>().map(SqlValue::Integer).map_err(|_| format!("'{}' takes a whole number, not '{t}'", c.name))
    } else if decl.contains("REAL") || decl.contains("FLOA") || decl.contains("DOUB") {
        match t.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(SqlValue::Real(v)),
            _ => Err(format!("'{}' takes a number, not '{t}'", c.name)),
        }
    } else {
        // TEXT keeps what was typed, spaces included.
        Ok(SqlValue::Text(text.to_string()))
    }
}

/// SQLite's own checks, inside the write's transaction: a failure rolls the write back.
fn check(conn: &Connection) -> Result<(), String> {
    let mut st = conn.prepare("PRAGMA integrity_check").map_err(sql_err)?;
    let problems: Vec<String> = st.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
    if problems != ["ok"] {
        return Err(format!("SQLite's integrity check failed, so nothing was changed: {}", problems.join("; ")));
    }
    let mut st = conn.prepare("PRAGMA foreign_key_check").map_err(sql_err)?;
    let mut rows = st.query([]).map_err(sql_err)?;
    if let Some(r) = rows.next().map_err(sql_err)? {
        let table: String = r.get(0).map_err(sql_err)?;
        return Err(format!("the change would leave a broken link in {table}, so nothing was changed"));
    }
    Ok(())
}

/// Today's date (UTC) as YYYY-MM-DD.
fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::civil_from_days;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_818), (2026, 12, 31));
    }
}
