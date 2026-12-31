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

/// What a write changes: one geometry row, or one cutting-data row.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Geometry(String),
    Cutting(String),
}

impl Target {
    fn table(&self) -> &'static str {
        match self {
            Target::Geometry(_) => "tool_geometry",
            Target::Cutting(_) => "tool_cutting_data",
        }
    }

    fn id(&self) -> &str {
        match self {
            Target::Geometry(id) | Target::Cutting(id) => id,
        }
    }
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
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(sql_err)?;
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

    /// Every tool, in tree order (depth first), then the geometries no entry points at.
    pub fn tools(&self) -> Result<Vec<ToolRef>, String> {
        let nodes = self.tree()?;
        let mut geometry: BTreeMap<String, (String, i64)> = BTreeMap::new();
        let mut st = self.conn.prepare("SELECT id, name_format, tool_type FROM tool_geometry ORDER BY rowid").map_err(sql_err)?;
        let mut order: Vec<String> = Vec::new();
        for r in st
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get::<_, Option<i64>>(2)?.unwrap_or(-1)))
            })
            .map_err(sql_err)?
        {
            let (id, name, kind) = r.map_err(sql_err)?;
            order.push(id.clone());
            geometry.insert(id, (name, kind));
        }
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
                out.push(ToolRef { geometry: g.clone(), entry: Some(n.id.clone()), path, name, tool_type: kind });
                continue;
            }
            let mut sub = path;
            if !n.name.trim().is_empty() {
                sub.push(n.name.trim().to_string());
            }
            if let Some(list) = children.get(&Some(n.id.as_str())) {
                stack.extend(list.iter().rev().map(|c| (*c, sub.clone())));
            }
        }
        for id in order {
            if !seen.contains(&id) {
                let (name, kind) = geometry[&id].clone();
                out.push(ToolRef { geometry: id, entry: None, path: Vec::new(), name, tool_type: kind });
            }
        }
        Ok(out)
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
            values.push((c.name.clone(), parse_value(c, text)?));
        }
        let before =
            self.rows_where(table, Some(("id", target.id())))?.into_iter().next().ok_or_else(|| format!("{table} has no row '{}'", target.id()))?;
        let backup = self.backup_once()?;

        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_err)?;
        let sets: Vec<String> = values.iter().enumerate().map(|(i, (n, _))| format!("{} = ?{}", ident(n), i + 1)).collect();
        let sql = format!("UPDATE {} SET {} WHERE id = ?{}", ident(table), sets.join(", "), values.len() + 1);
        let mut params: Vec<SqlValue> = values.iter().map(|(_, v)| v.clone()).collect();
        params.push(SqlValue::Text(target.id().to_string()));
        let n = tx.execute(&sql, params_from_iter(params)).map_err(sql_err)?;
        if n != 1 {
            return Err(format!("{table} has {n} rows with id '{}'; changed nothing", target.id()));
        }
        check(&tx)?;
        tx.commit().map_err(sql_err)?;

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

    /// The backup for today, when there is none yet: `NAME.vtdb.YYYY-MM-DD.bak` beside the file.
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
        Ok(Some(to))
    }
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
