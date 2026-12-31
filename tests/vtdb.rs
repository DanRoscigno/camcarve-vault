//! Editing Vectric .vtdb files in place, against a made-up Vectric 12 database built from
//! `tests/data/vectric-v12.sql` into a WAL-mode file, as Vectric keeps them.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use camcarve_vault::vtdb::{Cell, Target, Vtdb};
use rusqlite::Connection;

const SCHEMA: &str = include_str!("data/vectric-v12.sql");

fn fixture(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("vault-vtdb-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Tools.vtdb");
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "journal_mode", "wal").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    path
}

/// Every row of every table, as text: what "the rest of the file is untouched" is checked by.
fn dump(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let mut out = Vec::new();
    for t in tables {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{t}\" ORDER BY rowid")).unwrap();
        let n = st.column_count();
        let rows: Vec<String> = st
            .query_map([], |r| {
                let cells: Vec<String> = (0..n).map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap())).collect();
                Ok(format!("{t}: {}", cells.join(" | ")))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out.extend(rows);
    }
    out
}

fn sql_one<T: rusqlite::types::FromSql>(path: &Path, sql: &str) -> T {
    Connection::open(path).unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn tree_lists_tools_in_folder_order() {
    let path = fixture("tree");
    let db = Vtdb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), Some(13));
    let tools = db.tools().unwrap();
    let got: Vec<(String, String, bool)> = tools.iter().map(|t| (t.path.join("/"), t.name.clone(), t.entry.is_some())).collect();
    assert_eq!(
        got,
        vec![
            ("Library/End Mills".into(), "End Mill (1/4\")".into(), true),
            ("Library/Carving/V-Bits".into(), "V-Bit 90 6mm".into(), true),
            // The entry's own name wins over the geometry's.
            ("Library/Carving".into(), "My tapered".into(), true),
            ("Library".into(), "Ogee 3/4\"".into(), true),
            // A geometry no entry points at is still listed.
            ("".into(), "{Tool Type} ({Diameter|F}{Units Short})".into(), false),
        ]
    );
}

#[test]
fn tools_are_found_by_id_entry_prefix_or_name() {
    let path = fixture("find");
    let db = Vtdb::open(&path).unwrap();
    assert_eq!(db.find("geo-vb").unwrap().geometry, "geo-vb");
    assert_eq!(db.find("t-tbn").unwrap().geometry, "geo-tbn");
    assert_eq!(db.find("my TAPERED").unwrap().geometry, "geo-tbn");
    assert_eq!(db.find("geo-f").unwrap().geometry, "geo-form");
    // Too short a prefix finds nothing; an ambiguous one names the candidates.
    assert!(db.find("geo").unwrap_err().contains("no tool"));
    assert!(db.find("geo-").unwrap_err().contains("could be any of 5 tools"));
}

#[test]
fn a_tool_shows_its_geometry_and_cutting_rows() {
    let path = fixture("show");
    let db = Vtdb::open(&path).unwrap();
    let t = db.tool("geo-em").unwrap();
    assert_eq!(t.geometry.get("diameter"), &Cell::Real(0.25));
    assert_eq!(t.cutting.len(), 2);
    let oak = t.cutting.iter().find(|c| c.material.as_ref().is_some_and(|m| m.name == "Oak")).unwrap();
    assert_eq!(oak.machine.as_ref().unwrap().name, "Shop Router");
    assert_eq!(oak.data.get("feed_rate"), &Cell::Real(100.0));
    let any = t.cutting.iter().find(|c| c.material.is_none()).unwrap();
    assert_eq!(any.data.get("tool_number"), &Cell::Int(3));
    // A blob is reported by size only.
    assert_eq!(db.tool("geo-form").unwrap().geometry.get("outline"), &Cell::Blob(5));
}

#[test]
fn an_edit_changes_only_the_named_columns_and_backs_up_first() {
    let path = fixture("edit");
    let before = dump(&path);
    let mut db = Vtdb::open(&path).unwrap();
    let r = db.set(&Target::Cutting("cut-em-oak".into()), &[("feed_rate".into(), "90".into()), ("notes".into(), "".into())]).unwrap();
    assert_eq!(r.changed.len(), 2);
    assert_eq!(r.changed[0].before, Cell::Real(100.0));
    assert_eq!(r.changed[0].after, Cell::Real(90.0));
    assert_eq!(r.changed[1].after, Cell::Null);
    let backup = r.backup.expect("the first write of the day backs up");
    assert!(backup.file_name().unwrap().to_string_lossy().starts_with("Tools.vtdb.20"));
    // The backup is the file as it was, a database of its own.
    assert_eq!(dump(&backup), before);
    drop(db);

    // Everything but the two cells is as it was.
    let after = dump(&path);
    let differ: Vec<(&String, &String)> = before.iter().zip(&after).filter(|(a, b)| a != b).collect();
    assert_eq!(before.len(), after.len());
    assert_eq!(differ.len(), 1, "{differ:?}");
    assert!(differ[0].1.contains("Real(90.0)") && differ[0].1.starts_with("tool_cutting_data: Text(\"cut-em-oak\")"));
    assert_eq!(sql_one::<String>(&path, "PRAGMA journal_mode"), "wal");
    assert_eq!(sql_one::<String>(&path, "PRAGMA integrity_check"), "ok");

    // A second write the same day keeps the first backup.
    let mut db = Vtdb::open(&path).unwrap();
    let r = db.set(&Target::Geometry("geo-em".into()), &[("diameter".into(), "0.255".into()), ("name_format".into(), "Upcut 1/4\"".into())]).unwrap();
    assert!(r.backup.is_none());
    assert_eq!(dump(&backup), before);
    assert_eq!(db.tool("geo-em").unwrap().tool.name, "Upcut 1/4\"");
}

#[test]
fn refused_edits_change_nothing() {
    let path = fixture("refuse");
    let before = dump(&path);
    let mut db = Vtdb::open(&path).unwrap();
    let geo = Target::Geometry("geo-form".into());
    let cases: [(&[(&str, &str)], &str); 8] = [
        (&[("outline", "")], "binary data"),
        (&[("id", "x")], "the row's id"),
        (&[("drill_bank_data_id", "x")], "a link to another row"),
        (&[("diameter", "wide")], "takes a number"),
        (&[("num_flutes", "2.5")], "whole number"),
        (&[("name_format", "")], "must have a value"),
        (&[("colour", "red")], "has no column 'colour'"),
        // All or nothing: a good change beside a bad one is not made either.
        (&[("diameter", "1"), ("tool_type", "x")], "whole number"),
    ];
    for (changes, why) in cases {
        let changes: Vec<(String, String)> = changes.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let err = db.set(&geo, &changes).unwrap_err();
        assert!(err.contains(why), "{changes:?}: {err}");
    }
    assert!(db.set(&Target::Geometry("nope".into()), &[("diameter".into(), "1".into())]).unwrap_err().contains("no row"));
    drop(db);
    assert_eq!(dump(&path), before);
}

#[test]
fn not_a_vectric_database() {
    let dir = fixture("not").parent().unwrap().to_path_buf();
    let plain = dir.join("plain.vtdb");
    Connection::open(&plain).unwrap().execute_batch("CREATE TABLE t (x)").unwrap();
    assert!(Vtdb::open(&plain).err().unwrap().contains("isn't a Vectric tool database"));
    let junk = dir.join("junk.vtdb");
    std::fs::write(&junk, b"not sqlite at all, just some bytes that go on long enough").unwrap();
    assert!(Vtdb::open(&junk).err().unwrap().contains("isn't an SQLite database"));
    assert!(Vtdb::open(&dir.join("missing.vtdb")).err().unwrap().contains("doesn't exist"));
}

fn cli(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_camcarve-vault")).args(args).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn cli_tree_show_and_set() {
    let path = fixture("cli");
    let f = path.to_str().unwrap();
    let (ok, out, _) = cli(&["vtdb", "tree", f]);
    assert!(ok);
    assert!(out.contains("Library/\n  End Mills/\n    End Mill (1/4\")  [geo-em] end mill"), "{out}");

    let (ok, out, _) = cli(&["vtdb", "show", f, "geo-em"]);
    assert!(ok);
    assert!(out.contains("cutting data, Oak on Shop Router (lengths in inches, feeds in in/min)"), "{out}");

    let (ok, out, err) = cli(&["vtdb", "set", f, "geo-em", "feed_rate=95", "--material", "oak"]);
    assert!(ok, "{err}");
    assert!(out.contains("backed up to") && out.contains("feed_rate 100 → 95"), "{out}");
    let (ok, out, err) = cli(&["vtdb", "set", f, "geo-em", "tool_number=4", "--material", "any", "--machine", "Shop Router"]);
    assert!(ok, "{err}");
    assert!(out.contains("tool_number 3 → 4") && !out.contains("backed up"), "{out}");
    let (ok, out, _) = cli(&["vtdb", "set", f, "geo-em", "diameter=0.25"]);
    assert!(ok && out.contains("no change"), "{out}");
    assert_eq!(sql_one::<f64>(&path, "SELECT feed_rate FROM tool_cutting_data WHERE id = 'cut-em-oak'"), 95.0);

    let (ok, _, err) = cli(&["vtdb", "set", f, "geo-em", "feed_rate=1", "--material", "MDF"]);
    assert!(!ok && err.contains("no cutting data for MDF"), "{err}");
    let (ok, _, err) = cli(&["vtdb", "set", f, "geo-em", "feed_rate=1", "--machine", "Shop Router"]);
    assert!(!ok && err.contains("give --material too"), "{err}");
    let (ok, _, err) = cli(&["vtdb", "set", f, "geo-em", "diameter"]);
    assert!(!ok && err.contains("isn't COLUMN=VALUE"), "{err}");
}
