//! A Vectric tool database as text, for keeping in git: `database.toml` (the schema, machines,
//! materials, folders and every other table) and one file per tool under `tools/`, in folders
//! named like the tool tree. Nothing is lost: every row and column, ids included, comes back
//! with `import`; a key that is missing is NULL. Written in a fixed order, so exporting a
//! database that hasn't changed writes the same bytes, and a change shows as the lines it made.

use super::{ident, sql_err, Line, Vtdb};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const FORMAT: i64 = 1;
const MARK: &str = "# A Vectric tool database, exported by camcarve-vault.";
const DATABASE: &str = "database.toml";
const TOOLS: &str = "tools";
const LOOSE: &str = "(not in the tree)";
/// The tables a tool's file holds its rows of; every other table is in database.toml.
const TOOL_TABLES: [&str; 6] = ["tool_geometry", "tool_tree_entry", "tool_entity", "tool_cutting_data", "drill_bank_data", "drill_bank_drill"];
/// Keys of database.toml that aren't tables.
const RESERVED: [&str; 6] = ["format", "user_version", "application_id", "schema", "folder", "unattached"];

type Rec = Vec<(String, Value)>;

fn get<'a>(r: &'a Rec, col: &str) -> &'a Value {
    const NULL: &Value = &Value::Null;
    r.iter().find(|(c, _)| c == col).map(|(_, v)| v).unwrap_or(NULL)
}

fn text(r: &Rec, col: &str) -> Option<String> {
    match get(r, col) {
        Value::Text(s) => Some(s.clone()),
        Value::Integer(i) => Some(i.to_string()),
        _ => None,
    }
}

fn all_rows(conn: &Connection, table: &str) -> Result<Vec<Rec>, String> {
    let mut st = match conn.prepare(&format!("SELECT * FROM {} ORDER BY rowid", ident(table))) {
        Ok(st) => st,
        Err(_) => conn.prepare(&format!("SELECT * FROM {}", ident(table))).map_err(sql_err)?,
    };
    let cols: Vec<String> = st.column_names().map(str::to_string).collect();
    let rows = st
        .query_map([], |r| (0..cols.len()).map(|i| Ok((cols[i].clone(), r.get::<_, Value>(i)?))).collect::<rusqlite::Result<Rec>>())
        .map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

// ------------------------------------------------------------------- writing TOML ----

fn key(k: &str) -> String {
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        k.to_string()
    } else {
        string(k)
    }
}

fn escape(s: &str, keep_newlines: bool) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' if keep_newlines => out.push('\n'),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn string(s: &str) -> String {
    format!("\"{}\"", escape(s, false))
}

fn float(f: f64) -> String {
    if f.is_nan() {
        "nan".into()
    } else if f.is_infinite() {
        (if f > 0.0 { "inf" } else { "-inf" }).into()
    } else {
        // Rust's shortest form that reads back as the same number, with a decimal point or an
        // exponent, as TOML's floats have.
        format!("{f:?}")
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A value as TOML, or None for NULL (left out). Text with line breaks is a multi-line string
/// where `multiline` allows it (not inside an inline table).
fn value(v: &Value, multiline: bool) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Integer(i) => Some(i.to_string()),
        Value::Real(f) => Some(float(*f)),
        Value::Text(s) if multiline && s.contains('\n') => Some(format!("\"\"\"\n{}\"\"\"", escape(s, true))),
        Value::Text(s) => Some(string(s)),
        Value::Blob(b) => Some(format!("{{ hex = \"{}\" }}", hex(b))),
    }
}

/// A word for a code, as a comment after it.
fn note(table: &str, col: &str, v: &Value) -> Option<String> {
    let Value::Integer(i) = v else { return None };
    let units = |i: i64| match i {
        0 => Some("mm".to_string()),
        1 => Some("inches".to_string()),
        _ => None,
    };
    match (table, col) {
        ("tool_geometry", "tool_type") => Some(crate::vectric::type_label(*i).to_lowercase()),
        ("tool_geometry", "units") | ("tool_cutting_data", "length_units") | ("machine", "dimensions_units") => units(*i),
        ("tool_cutting_data", "rate_units") => match i {
            0 => Some("mm/s"),
            1 => Some("mm/min"),
            2 => Some("m/min"),
            3 => Some("in/s"),
            4 => Some("in/min"),
            5 => Some("ft/min"),
            _ => None,
        }
        .map(str::to_string),
        _ => None,
    }
}

fn is_id(c: &str) -> bool {
    c == "id" || c.ends_with("_id")
}

/// A row's columns as `key = value` lines, leaving out NULLs and those in `skip`: the values
/// first, in the table's order, then the ids and links. A section's header then sits just above
/// the values, where a diff's few lines of context show it.
fn fields(out: &mut String, table: &str, r: &Rec, skip: &[&str]) {
    let ordered = r.iter().filter(|(c, _)| !is_id(c)).chain(r.iter().filter(|(c, _)| is_id(c)));
    for (c, v) in ordered {
        if skip.contains(&c.as_str()) {
            continue;
        }
        if let Some(s) = value(v, true) {
            match note(table, c, v) {
                Some(n) => {
                    let _ = writeln!(out, "{} = {s}  # {n}", key(c));
                }
                None => {
                    let _ = writeln!(out, "{} = {s}", key(c));
                }
            }
        }
    }
}

fn inline(r: &Rec, skip: &[&str]) -> String {
    let parts: Vec<String> =
        r.iter().filter(|(c, _)| !skip.contains(&c.as_str())).filter_map(|(c, v)| value(v, false).map(|s| format!("{} = {s}", key(c)))).collect();
    format!("{{ {} }}", parts.join(", "))
}

/// A name as a file or folder name on macOS, Windows and Linux.
fn file_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            '"' => '\u{2033}', // ″, the double prime: 1/4" reads 1-4″
            ':' | '*' | '?' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s.trim().trim_end_matches('.').trim().to_string();
    if s.is_empty() {
        "unnamed".into()
    } else {
        s
    }
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExportReport {
    pub tools: usize,
    pub folders: usize,
    /// Files that are new or whose text changed.
    pub changed: usize,
    /// Tool files from an earlier export that no tool has now.
    pub removed: usize,
}

/// What an import made.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportReport {
    pub tools: usize,
    pub rows: usize,
    /// Rows whose links point at nothing, as they did in the exported database.
    pub foreign_key_problems: usize,
}

impl Vtdb {
    /// Write the database as text into `dir` (made if missing): database.toml and tools/.
    /// Other files in `dir` (a README, .git) are left alone; tool files no tool has any more
    /// are removed. A folder with files but no database.toml is refused.
    pub fn export(&self, dir: &Path) -> Result<ExportReport, String> {
        let db_file = dir.join(DATABASE);
        if dir.exists() {
            if db_file.exists() {
                let head = std::fs::read_to_string(&db_file).map_err(|e| format!("can't read {}: {e}", db_file.display()))?;
                if !head.starts_with(MARK) {
                    return Err(format!("{} isn't one the Vault exported; give an empty folder or an earlier export", db_file.display()));
                }
            } else if std::fs::read_dir(dir).map_err(|e| format!("can't read {}: {e}", dir.display()))?.next().is_some() {
                return Err(format!("{} has files but no {DATABASE}: give an empty folder, a new one, or an earlier export", dir.display()));
            }
        }
        let conn = &self.conn;
        let tables: Vec<String> = {
            let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY rowid").map_err(sql_err)?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)?;
            rows.collect::<Result<_, _>>().map_err(sql_err)?
        };
        for t in &tables {
            if RESERVED.contains(&t.as_str()) {
                return Err(format!("the database has a table called '{t}', a name the export uses for itself"));
            }
        }
        let has = |t: &str| tables.iter().any(|x| x == t);
        let rows = |t: &str| if has(t) { all_rows(conn, t) } else { Ok(Vec::new()) };
        let geoms = rows("tool_geometry")?;
        let entries = rows("tool_tree_entry")?;
        let entities = rows("tool_entity")?;
        let cutting: Vec<Rec> = rows("tool_cutting_data")?;
        let banks: Vec<Rec> = rows("drill_bank_data")?;
        let drills: Vec<Rec> = rows("drill_bank_drill")?;
        let machines = rows("machine")?;
        let materials = rows("material")?;
        let name_of = |list: &[Rec], id: &str| list.iter().find(|r| text(r, "id").as_deref() == Some(id)).and_then(|r| text(r, "name"));

        let mut claimed: HashMap<&str, HashSet<String>> = HashMap::new();
        let mut claim = |t: &'static str, id: Option<String>| {
            if let Some(id) = id {
                claimed.entry(t).or_default().insert(id);
            }
        };
        let mut files: BTreeMap<PathBuf, String> = BTreeMap::new();
        let outline = self.outline()?;
        let mut used: HashMap<String, usize> = HashMap::new(); // a file name's lower case -> count
        let planned: Vec<(PathBuf, &super::ToolRef)> = {
            let mut first = Vec::new();
            for l in &outline {
                if let Line::Tool(t) = l {
                    let mut p = PathBuf::from(TOOLS);
                    if t.entry.is_none() {
                        p.push(LOOSE);
                    }
                    for f in &t.path {
                        p.push(file_name(f));
                    }
                    p.push(file_name(&t.name));
                    *used.entry(p.to_string_lossy().to_lowercase()).or_default() += 1;
                    first.push((p, t));
                }
            }
            // Two tools that would share a file both get their id's start added.
            first
                .into_iter()
                .map(|(p, t)| {
                    let clash = used[&p.to_string_lossy().to_lowercase()] > 1;
                    let base = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let name = if clash { format!("{base} [{}].toml", &t.geometry[..t.geometry.len().min(8)]) } else { format!("{base}.toml") };
                    (p.with_file_name(name), t)
                })
                .collect()
        };
        let mut n_tools = 0;
        for (path, t) in &planned {
            let Some(g) = geoms.iter().find(|r| text(r, "id").as_deref() == Some(t.geometry.as_str())) else { continue };
            n_tools += 1;
            let mut out = String::new();
            let place = if t.entry.is_some() {
                t.path.iter().chain([&t.name]).cloned().collect::<Vec<_>>().join(" / ")
            } else {
                format!("{} (not in the tree)", t.name)
            };
            let _ = writeln!(out, "# {place}");
            let _ = writeln!(out, "# One tool of a Vectric tool database exported by camcarve-vault; `vtdb import` rebuilds it.");
            if let Some(eid) = &t.entry {
                if let Some(e) = entries.iter().find(|r| text(r, "id").as_deref() == Some(eid.as_str())) {
                    let _ = writeln!(out, "\n[entry]");
                    fields(&mut out, "tool_tree_entry", e, &["tool_geometry_id"]);
                    claim("tool_tree_entry", Some(eid.clone()));
                }
            }
            let _ = writeln!(out, "\n[geometry]");
            fields(&mut out, "tool_geometry", g, &[]);
            claim("tool_geometry", Some(t.geometry.clone()));
            // Cutting rows, by machine and material name.
            let mut sections: Vec<(String, String, String, &Rec)> = entities
                .iter()
                .filter(|e| text(e, "tool_geometry_id").as_deref() == Some(t.geometry.as_str()))
                .map(|e| {
                    let mach =
                        text(e, "machine_id").map(|id| name_of(&machines, &id).unwrap_or(format!("machine {id}"))).unwrap_or("no machine".into());
                    let mat = text(e, "material_id")
                        .map(|id| name_of(&materials, &id).unwrap_or(format!("material {id}")))
                        .unwrap_or("any material".into());
                    (mach, mat, text(e, "id").unwrap_or_default(), e)
                })
                .collect();
            sections.sort_by(|a, b| {
                (a.0.to_lowercase(), a.1 != "any material", a.1.to_lowercase(), &a.2).cmp(&(
                    b.0.to_lowercase(),
                    b.1 != "any material",
                    b.1.to_lowercase(),
                    &b.2,
                ))
            });
            let mut labels = HashSet::new();
            for (mach, mat, eid, e) in sections {
                let mut label = (mach, mat);
                if !labels.insert(label.clone()) {
                    label.1 = format!("{} ({eid})", label.1);
                    labels.insert(label.clone());
                }
                let data_id = text(e, "tool_cutting_data_id");
                let data = data_id.as_ref().and_then(|id| cutting.iter().find(|c| text(c, "id").as_deref() == Some(id.as_str())));
                let _ = writeln!(out, "\n[cutting.{}.{}]", key(&label.0), key(&label.1));
                let mut skip = vec!["tool_geometry_id"];
                if data.is_some() {
                    skip.push("tool_cutting_data_id");
                }
                if let Some(d) = data {
                    fields(&mut out, "tool_cutting_data", d, &[]);
                }
                let _ = writeln!(out, "entity = {}", inline(e, &skip));
                claim("tool_entity", Some(eid));
                claim("tool_cutting_data", data.and(data_id));
            }
            if let Some(bank_id) = text(g, "drill_bank_data_id") {
                if let Some(b) = banks.iter().find(|r| text(r, "id").as_deref() == Some(bank_id.as_str())) {
                    let _ = writeln!(out, "\n[drill_bank]");
                    fields(&mut out, "drill_bank_data", b, &[]);
                    claim("drill_bank_data", Some(bank_id.clone()));
                    let mut mine: Vec<&Rec> = drills.iter().filter(|d| text(d, "drill_bank_data_id").as_deref() == Some(bank_id.as_str())).collect();
                    mine.sort_by_key(|d| {
                        (
                            match get(d, "global_index") {
                                Value::Integer(i) => *i,
                                _ => i64::MAX,
                            },
                            text(d, "id"),
                        )
                    });
                    for d in mine {
                        let _ = writeln!(out, "\n[[drill]]");
                        fields(&mut out, "drill_bank_drill", d, &["drill_bank_data_id"]);
                        claim("drill_bank_drill", text(d, "id"));
                    }
                }
            }
            files.insert(path.clone(), out);
        }

        // database.toml
        let mut out = String::new();
        let _ = writeln!(out, "{MARK}");
        let _ = writeln!(out, "# Rebuild it with: camcarve-vault vtdb import THIS-FOLDER NEW.vtdb");
        let _ = writeln!(out, "# Each tool is a file under {TOOLS}/; this file has everything else. A missing key is NULL.");
        let _ = writeln!(out, "\nformat = {FORMAT}");
        let pragma = |p: &str| conn.query_row(&format!("PRAGMA {p}"), [], |r| r.get::<_, i64>(0)).map_err(sql_err);
        let _ = writeln!(out, "user_version = {}", pragma("user_version")?);
        let _ = writeln!(out, "application_id = {}", pragma("application_id")?);
        let schema: Vec<String> = {
            let mut st = conn
                .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY rowid")
                .map_err(sql_err)?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)?;
            rows.collect::<Result<_, _>>().map_err(sql_err)?
        };
        let _ = writeln!(out, "\n# The tables, indexes and triggers, as SQLite keeps them.\nschema = [");
        for s in &schema {
            let _ = writeln!(out, "  {},", value(&Value::Text(s.clone()), true).unwrap_or_default());
        }
        let _ = writeln!(out, "]");
        let by_name = |list: &[Rec]| {
            let mut v: Vec<Rec> = list.to_vec();
            v.sort_by_key(|r| (text(r, "name").unwrap_or_default().to_lowercase(), text(r, "id")));
            v
        };
        for (t, list) in [("machine", by_name(&machines)), ("material", by_name(&materials))] {
            for r in &list {
                let _ = writeln!(out, "\n[[{t}]]");
                fields(&mut out, t, r, &[]);
            }
        }
        let mut n_folders = 0;
        for l in &outline {
            if let Line::Folder { id, name, path } = l {
                if let Some(e) = entries.iter().find(|r| text(r, "id").as_deref() == Some(id.as_str())) {
                    n_folders += 1;
                    let _ = writeln!(out, "\n# {}\n[[folder]]", path.iter().chain([name]).cloned().collect::<Vec<_>>().join(" / "));
                    fields(&mut out, "tool_tree_entry", e, &[]);
                    claim("tool_tree_entry", Some(id.clone()));
                }
            }
        }
        // SQLite's own tables come back by themselves, but for sqlite_sequence's counters.
        let other = |t: &&String| {
            !TOOL_TABLES.contains(&t.as_str()) && *t != "machine" && *t != "material" && (!t.starts_with("sqlite_") || *t == "sqlite_sequence")
        };
        for t in tables.iter().filter(other) {
            for r in all_rows(conn, t)? {
                let _ = writeln!(out, "\n[[{}]]", key(t));
                fields(&mut out, t, &r, &[]);
            }
        }
        // Rows of the tool tables that belong to no tool: kept, so that nothing is lost.
        for (t, list) in [
            ("tool_tree_entry", &entries),
            ("tool_geometry", &geoms),
            ("tool_entity", &entities),
            ("tool_cutting_data", &cutting),
            ("drill_bank_data", &banks),
            ("drill_bank_drill", &drills),
        ] {
            for r in list.iter() {
                let id = text(r, "id").unwrap_or_default();
                if !claimed.get(t).is_some_and(|s| s.contains(&id)) {
                    let _ = writeln!(out, "\n[[unattached.{t}]]");
                    fields(&mut out, t, r, &[]);
                }
            }
        }
        files.insert(PathBuf::from(DATABASE), out);

        // Write what changed; remove tool files no tool has now.
        let mut report = ExportReport { tools: n_tools, folders: n_folders, ..Default::default() };
        std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
        let mut old = Vec::new();
        collect_toml(&dir.join(TOOLS), &mut old)?;
        for f in old {
            let rel = f.strip_prefix(dir).unwrap_or(&f).to_path_buf();
            if !files.contains_key(&rel) {
                std::fs::remove_file(&f).map_err(|e| format!("can't remove {}: {e}", f.display()))?;
                report.removed += 1;
            }
        }
        remove_empty_dirs(&dir.join(TOOLS));
        for (rel, textv) in &files {
            let p = dir.join(rel);
            if std::fs::read_to_string(&p).ok().as_deref() == Some(textv.as_str()) {
                continue;
            }
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("can't make {}: {e}", parent.display()))?;
            }
            std::fs::write(&p, textv).map_err(|e| format!("can't write {}: {e}", p.display()))?;
            report.changed += 1;
        }
        Ok(report)
    }
}

fn collect_toml(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Ok(()) };
    for e in rd {
        let p = e.map_err(|e| e.to_string())?.path();
        if p.is_dir() {
            collect_toml(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "toml") {
            out.push(p);
        }
    }
    Ok(())
}

fn remove_empty_dirs(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if e.path().is_dir() {
            remove_empty_dirs(&e.path());
        }
    }
    let _ = std::fs::remove_dir(dir); // only succeeds when empty
}

// ---------------------------------------------------------------------- importing ----

fn parse(path: &Path) -> Result<toml::Table, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    toml::from_str::<toml::Table>(&s).map_err(|e| format!("{}: {e}", path.display()))
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn sql_value(v: &toml::Value, at: &str) -> Result<Value, String> {
    Ok(match v {
        toml::Value::Integer(i) => Value::Integer(*i),
        toml::Value::Float(f) => Value::Real(*f),
        toml::Value::String(s) => Value::Text(s.clone()),
        toml::Value::Boolean(b) => Value::Integer(i64::from(*b)),
        toml::Value::Table(t) if t.len() == 1 && t.get("hex").and_then(|h| h.as_str()).is_some() => {
            Value::Blob(unhex(t["hex"].as_str().unwrap_or_default()).ok_or_else(|| format!("{at}: bad hex"))?)
        }
        other => return Err(format!("{at}: can't store {} in a column", other.type_str())),
    })
}

struct Loader<'a> {
    conn: &'a Connection,
    columns: HashMap<String, Vec<String>>,
    seen: HashMap<(String, String), Vec<Value>>,
    rows: usize,
}

impl Loader<'_> {
    fn columns(&mut self, table: &str) -> Result<Vec<String>, String> {
        if let Some(c) = self.columns.get(table) {
            return Ok(c.clone());
        }
        let mut st = self.conn.prepare(&format!("PRAGMA table_info({})", ident(table))).map_err(sql_err)?;
        let cols: Vec<String> = st.query_map([], |r| r.get::<_, String>(1)).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
        if cols.is_empty() {
            return Err(format!("the schema has no table '{table}'"));
        }
        self.columns.insert(table.to_string(), cols.clone());
        Ok(cols)
    }

    /// Insert one row: every column of the table, NULL where the map has none. A row whose id
    /// was inserted already is skipped when it is the same, refused when it differs.
    fn insert(&mut self, table: &str, map: &toml::Table, extra: &[(&str, Value)], at: &str) -> Result<(), String> {
        let cols = self.columns(table)?;
        for k in map.keys() {
            if !cols.iter().any(|c| c == k) && !extra.iter().any(|(e, _)| e == k) {
                return Err(format!("{at}: the table {table} has no column '{k}'"));
            }
        }
        let mut vals = Vec::with_capacity(cols.len());
        for c in &cols {
            let v = match extra.iter().find(|(e, _)| e == c) {
                Some((_, v)) => v.clone(),
                None => match map.get(c) {
                    Some(v) => sql_value(v, &format!("{at}, {c}"))?,
                    None => Value::Null,
                },
            };
            vals.push(v);
        }
        if let Some(i) = cols.iter().position(|c| c == "id") {
            if let Value::Text(id) = &vals[i] {
                let k = (table.to_string(), id.clone());
                if let Some(before) = self.seen.get(&k) {
                    return if *before == vals { Ok(()) } else { Err(format!("{at}: {table} row '{id}' is given twice, differently")) };
                }
                self.seen.insert(k, vals.clone());
            }
        }
        let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
        let sql =
            format!("INSERT INTO {} ({}) VALUES ({})", ident(table), cols.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", "), marks.join(", "));
        self.conn.execute(&sql, rusqlite::params_from_iter(vals.iter())).map_err(|e| format!("{at}: {}", sql_err(e)))?;
        self.rows += 1;
        Ok(())
    }
}

fn tables_of<'a>(v: &'a toml::Value, at: &str) -> Result<Vec<&'a toml::Table>, String> {
    match v {
        toml::Value::Array(a) => a.iter().map(|x| x.as_table().ok_or_else(|| format!("{at}: expected tables"))).collect(),
        toml::Value::Table(t) => Ok(vec![t]),
        _ => Err(format!("{at}: expected a table")),
    }
}

/// Rebuild a Vectric tool database from an export, as a new file (never over one).
pub fn import(dir: &Path, file: &Path) -> Result<ImportReport, String> {
    if file.exists() {
        return Err(format!("{} exists; import to a new file, then put it in place with the Tool Database window closed", file.display()));
    }
    let db = parse(&dir.join(DATABASE)).map_err(|e| format!("{e} (is {} an export?)", dir.display()))?;
    match db.get("format").and_then(|v| v.as_integer()) {
        Some(FORMAT) => {}
        Some(n) => return Err(format!("{} is format {n}; this Vault reads format {FORMAT}", dir.join(DATABASE).display())),
        None => return Err(format!("{} has no format line; it isn't an export", dir.join(DATABASE).display())),
    }
    let mut tool_files = Vec::new();
    collect_toml(&dir.join(TOOLS), &mut tool_files)?;
    tool_files.sort();
    let result = (|| -> Result<ImportReport, String> {
        let conn =
            Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .map_err(sql_err)?;
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE").map_err(sql_err)?;
        // Rows go in file by file, so a link can point ahead for a moment; the whole database is
        // checked once it is in.
        conn.pragma_update(None, "foreign_keys", false).map_err(sql_err)?;
        let schema: Vec<String> = db
            .get("schema")
            .and_then(|v| v.as_array())
            .ok_or("database.toml has no schema")?
            .iter()
            .map(|s| s.as_str().map(str::to_string).ok_or("a schema entry isn't text"))
            .collect::<Result<_, _>>()?;
        let is = |s: &str, kind: &str| s.trim_start().to_ascii_uppercase().starts_with(kind);
        conn.execute_batch("BEGIN").map_err(sql_err)?;
        // Tables and indexes first, the rows, then triggers and views (a trigger would fire on
        // the rows going in).
        for s in schema.iter().filter(|s| !is(s, "CREATE TRIGGER") && !is(s, "CREATE VIEW")) {
            conn.execute_batch(s).map_err(|e| format!("schema: {}", sql_err(e)))?;
        }
        for p in ["user_version", "application_id"] {
            if let Some(n) = db.get(p).and_then(|v| v.as_integer()) {
                conn.execute_batch(&format!("PRAGMA {p} = {n}")).map_err(sql_err)?;
            }
        }
        let mut l = Loader { conn: &conn, columns: HashMap::new(), seen: HashMap::new(), rows: 0 };
        for (k, v) in &db {
            match k.as_str() {
                "format" | "user_version" | "application_id" | "schema" => {}
                "folder" => {
                    for t in tables_of(v, "folder")? {
                        l.insert("tool_tree_entry", t, &[], "database.toml, a folder")?;
                    }
                }
                "unattached" => {
                    let u = v.as_table().ok_or("database.toml: unattached isn't a table")?;
                    for (table, rows) in u {
                        for t in tables_of(rows, table)? {
                            l.insert(table, t, &[], &format!("database.toml, unattached {table}"))?;
                        }
                    }
                }
                table => {
                    for t in tables_of(v, table)? {
                        l.insert(table, t, &[], &format!("database.toml, {table}"))?;
                    }
                }
            }
        }
        let mut tools = 0;
        for f in &tool_files {
            let t = parse(f)?;
            let at = f.strip_prefix(dir).unwrap_or(f).display().to_string();
            let g = t.get("geometry").and_then(|v| v.as_table()).ok_or_else(|| format!("{at}: no [geometry]"))?;
            let gid = g.get("id").and_then(|v| v.as_str()).ok_or_else(|| format!("{at}: the geometry has no id"))?.to_string();
            l.insert("tool_geometry", g, &[], &at)?;
            tools += 1;
            if let Some(e) = t.get("entry").and_then(|v| v.as_table()) {
                l.insert("tool_tree_entry", e, &[("tool_geometry_id", Value::Text(gid.clone()))], &at)?;
            }
            if let Some(c) = t.get("cutting") {
                let machines = c.as_table().ok_or_else(|| format!("{at}: [cutting] isn't a table"))?;
                for (mach, mats) in machines {
                    for (mat, section) in mats.as_table().ok_or_else(|| format!("{at}: cutting.{mach} isn't a table"))? {
                        let here = format!("{at}, cutting for {mat} on {mach}");
                        let mut data = section.as_table().ok_or_else(|| format!("{here}: not a table"))?.clone();
                        let entity = data.remove("entity").and_then(|v| v.as_table().cloned()).ok_or_else(|| format!("{here}: no entity"))?;
                        let data_id = data.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        if !data.is_empty() {
                            l.insert("tool_cutting_data", &data, &[], &here)?;
                        }
                        let mut extra = vec![("tool_geometry_id", Value::Text(gid.clone()))];
                        if let (Some(id), false) = (data_id, entity.contains_key("tool_cutting_data_id")) {
                            extra.push(("tool_cutting_data_id", Value::Text(id)));
                        }
                        l.insert("tool_entity", &entity, &extra, &here)?;
                    }
                }
            }
            if let Some(b) = t.get("drill_bank").and_then(|v| v.as_table()) {
                let bid = b.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                l.insert("drill_bank_data", b, &[], &format!("{at}, drill bank"))?;
                if let Some(d) = t.get("drill") {
                    for row in tables_of(d, "drill")? {
                        l.insert("drill_bank_drill", row, &[("drill_bank_data_id", Value::Text(bid.clone()))], &format!("{at}, drill"))?;
                    }
                }
            }
        }
        for s in schema.iter().filter(|s| is(s, "CREATE TRIGGER") || is(s, "CREATE VIEW")) {
            conn.execute_batch(s).map_err(|e| format!("schema: {}", sql_err(e)))?;
        }
        conn.execute_batch("COMMIT").map_err(sql_err)?;
        let ok: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(sql_err)?;
        if ok != "ok" {
            return Err(format!("the rebuilt database fails SQLite's integrity check: {ok}"));
        }
        let fk: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).map_err(sql_err)?;
        // Vectric keeps its tool database in WAL mode.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0)).map_err(sql_err)?;
        let rows = l.rows;
        conn.close().map_err(|(_, e)| sql_err(e))?;
        Ok(ImportReport { tools, rows, foreign_key_problems: usize::try_from(fk).unwrap_or(0) })
    })();
    if result.is_err() {
        // Nothing half-made is left behind.
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for f in [file.to_path_buf(), file.with_file_name(format!("{name}-wal")), file.with_file_name(format!("{name}-shm"))] {
            let _ = std::fs::remove_file(f);
        }
    }
    super::remove_apple_double(file);
    result
}
