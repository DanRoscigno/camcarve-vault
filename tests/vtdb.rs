//! Editing Vectric .vtdb files in place, against a made-up Vectric 12 database built from
//! `tests/data/vectric-v12.sql` into a WAL-mode file, as Vectric keeps them.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use camcarve_vault::vtdb::{Cell, Dest, MaterialPick, Target, Vtdb};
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
            ("".into(), "Ball Nose (1/8\")".into(), false),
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
    // The backup is the file as it was, a database of its own, in WAL mode as Vectric keeps it
    // (header bytes 18 and 19 are 2), with nothing left beside it.
    let head = std::fs::read(&backup).unwrap();
    assert_eq!((head[18], head[19]), (2, 2), "the backup is in WAL mode");
    let name = backup.file_name().unwrap().to_string_lossy().into_owned();
    assert!(!backup.with_file_name(format!("{name}-wal")).exists() && !backup.with_file_name(format!("{name}-shm")).exists());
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

/// Each folder's entries' sibling orders, which must stay 0, 1, 2, … with no gaps or repeats.
fn orders(path: &Path) -> Vec<(Option<String>, Vec<i64>)> {
    let conn = Connection::open(path).unwrap();
    let mut st = conn.prepare("SELECT parent_group_id, sibling_order FROM tool_tree_entry ORDER BY parent_group_id, sibling_order").unwrap();
    let mut out: Vec<(Option<String>, Vec<i64>)> = Vec::new();
    for r in st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))).unwrap() {
        let (p, o) = r.unwrap();
        match out.last_mut() {
            Some((lp, list)) if *lp == p => list.push(o),
            _ => out.push((p, vec![o])),
        }
    }
    out
}

fn assert_tidy(path: &Path) {
    assert_eq!(sql_one::<String>(path, "PRAGMA integrity_check"), "ok");
    assert_eq!(sql_one::<i64>(path, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    for (parent, list) in orders(path) {
        assert_eq!(list, (0..list.len() as i64).collect::<Vec<_>>(), "sibling orders under {parent:?}");
    }
}

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn folders_are_added_with_their_parents_and_removed_when_empty() {
    let path = fixture("folders");
    let mut db = Vtdb::open(&path).unwrap();
    let (id, backup) = db.add_folder("Library/Carving/Signs/Large").unwrap();
    assert!(id.is_some() && backup.is_some());
    // Already there: nothing to do.
    assert_eq!(db.add_folder("library/CARVING/signs").unwrap(), (None, None));
    let large = db.find_folder("Library/Carving/Signs/Large").unwrap().unwrap();
    assert!(id.as_deref() == Some(large.as_str()));
    assert!(db.remove_folder("Library/Carving/Signs").unwrap_err().contains("isn't empty"));
    db.remove_folder("Library/Carving/Signs/Large").unwrap();
    db.remove_folder("Library/Carving/Signs").unwrap();
    assert!(db.find_folder("Library/Carving/Signs").unwrap_err().contains("no folder"));
    assert!(db.remove_folder("Library/End Mills").unwrap_err().contains("isn't empty"));
    assert!(db.add_folder("Library//x").unwrap_err().contains("isn't a folder path"));
    assert_eq!(db.find_folder("/").unwrap(), None);
    drop(db);
    assert_tidy(&path);
}

#[test]
fn a_tool_is_added_then_given_cutting_data() {
    let path = fixture("add");
    let mut db = Vtdb::open(&path).unwrap();
    let mills = db.find_folder("Library/End Mills").unwrap();
    assert!(db.add_tool(mills.clone(), &kv(&[("name_format", "Downcut"), ("units", "in")])).unwrap_err().contains("needs tool_type"));
    let added =
        db.add_tool(mills, &kv(&[("name_format", "Downcut 1/4\""), ("tool_type", "end mill"), ("units", "in"), ("diameter", "0.25")])).unwrap();
    // Vectric's id spelling.
    assert_eq!(added.geometry.len(), 36);
    assert_eq!(added.geometry.matches('-').count(), 4);
    let t = db.tool(&added.geometry).unwrap();
    assert_eq!(t.tool.path, vec!["Library", "End Mills"]);
    assert_eq!(t.geometry.get("tool_type"), &Cell::Int(1));
    assert_eq!(t.geometry.get("units"), &Cell::Int(1));
    assert!(t.cutting.is_empty());

    // Empty, in the tool's units; then a copy of it; then a machine-wide row for its number.
    db.add_cutting(&added.geometry, None, Some("oak"), None, &kv(&[("feed_rate", "80"), ("spindle_speed", "16000")])).unwrap();
    db.add_cutting(&added.geometry, Some("Shop Router"), Some("MDF"), Some(Some("Oak")), &kv(&[("feed_rate", "120")])).unwrap();
    db.add_cutting(&added.geometry, None, None, None, &kv(&[("tool_number", "9")])).unwrap();
    let t = db.tool(&added.geometry).unwrap();
    let oak = t.cutting_for(Some("Oak"), None).unwrap();
    assert_eq!(
        (oak.data.get("rate_units"), oak.data.get("length_units"), oak.data.get("feed_rate")),
        (&Cell::Int(4), &Cell::Int(1), &Cell::Real(80.0))
    );
    let mdf = t.cutting_for(Some("mdf"), Some("shop router")).unwrap();
    assert_eq!((mdf.data.get("spindle_speed"), mdf.data.get("feed_rate")), (&Cell::Int(16000), &Cell::Real(120.0)));
    assert_eq!(t.cutting_for(None, None).unwrap().data.get("tool_number"), &Cell::Int(9));

    assert!(db.add_cutting(&added.geometry, None, Some("Oak"), None, &[]).unwrap_err().contains("already has cutting data for Oak"));
    assert!(db.add_cutting(&added.geometry, None, None, None, &[]).unwrap_err().contains("already has cutting data for any material"));
    assert!(db.add_cutting(&added.geometry, None, Some("Walnut"), None, &[]).unwrap_err().contains("no material 'Walnut'"));
    assert!(db.add_cutting(&added.geometry, Some("CNC 2"), Some("Oak"), None, &[]).unwrap_err().contains("no machine 'CNC 2'"));
    drop(db);
    assert_tidy(&path);
}

#[test]
fn a_copy_lands_after_the_original_with_its_own_rows() {
    let path = fixture("copy");
    let mut db = Vtdb::open(&path).unwrap();
    let copy = db.copy_tool("geo-vb", None, Some("V-Bit 90 spare")).unwrap();
    let tools: Vec<String> = db.tools().unwrap().iter().map(|t| t.name.clone()).collect();
    assert_eq!(&tools[1..3], &["V-Bit 90 6mm".to_string(), "V-Bit 90 spare".to_string()]);
    let (a, b) = (db.tool("geo-vb").unwrap(), db.tool(&copy.geometry).unwrap());
    assert_eq!(b.geometry.get("included_angle"), a.geometry.get("included_angle"));
    assert_eq!(b.cutting.len(), 1);
    assert_ne!(b.cutting[0].entity, a.cutting[0].entity);
    assert_ne!(b.cutting[0].data.get("id"), a.cutting[0].data.get("id"));
    assert_eq!(b.cutting[0].data.get("feed_rate"), a.cutting[0].data.get("feed_rate"));

    // Changing the copy leaves the original alone.
    let cut = b.cutting[0].data.get("id").as_str().unwrap().to_string();
    db.set(&Target::Cutting(cut), &kv(&[("feed_rate", "1500")])).unwrap();
    assert_eq!(db.tool("geo-vb").unwrap().cutting[0].data.get("feed_rate"), &Cell::Real(2000.0));

    // Into another folder, keeping the entry's own name and notes; and a blob comes along.
    let tbn = db.copy_tool("t-tbn", Some(db.find_folder("Library/End Mills").unwrap()), None).unwrap();
    let t = db.tool(&tbn.geometry).unwrap();
    assert_eq!((t.tool.name.as_str(), t.tool.path.join("/")), ("My tapered", "Library/End Mills".to_string()));
    let form = db.copy_tool("geo-form", None, None).unwrap();
    assert_eq!(db.tool(&form.geometry).unwrap().geometry.get("outline"), &Cell::Blob(5));
    drop(db);
    assert_tidy(&path);
}

#[test]
fn removing_a_tool_takes_its_rows_and_closes_the_gap() {
    let path = fixture("remove");
    let mut db = Vtdb::open(&path).unwrap();
    db.remove_tool("t-vb").unwrap();
    assert!(db.find("geo-vb").is_err());
    // The Vault holds the file while it has it open (exclusive locking): close it to look.
    drop(db);
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(*) FROM tool_entity WHERE tool_geometry_id = 'geo-vb'"), 0);
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(*) FROM tool_cutting_data WHERE id = 'cut-vb-mdf'"), 0);
    let mut db = Vtdb::open(&path).unwrap();
    // Removing entries from the top and from inside folders; assert_tidy checks the orders.
    db.remove_tool("geo-form").unwrap();
    db.remove_tool("geo-loose").unwrap();
    // The other tools' rows are untouched.
    assert_eq!(db.tool("geo-em").unwrap().cutting.len(), 2);

    // Removing one cutting row keeps the rest.
    let t = db.tool("geo-em").unwrap();
    let any = t.cutting_for(None, None).unwrap().entity.clone();
    db.remove_cutting(&any).unwrap();
    let t = db.tool("geo-em").unwrap();
    assert_eq!(t.cutting.len(), 1);
    assert!(t.cutting_for(Some("oak"), None).is_ok());
    drop(db);
    assert_tidy(&path);
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(*) FROM tool_tree_entry WHERE parent_group_id = 't-root'"), 2);
}

#[test]
fn cli_add_copy_and_remove() {
    let path = fixture("cli-add");
    let f = path.to_str().unwrap();
    let run = |args: &[&str]| {
        let mut all = vec!["vtdb"];
        all.extend_from_slice(args);
        cli(&all)
    };
    let (ok, out, err) = run(&["add-folder", f, "Library/Spirals"]);
    assert!(ok && out.contains("added the folder"), "{err}");
    let (ok, out, err) = run(&["add", f, "--folder", "Library/Spirals", "name_format=Spiral 6mm", "tool_type=end mill", "units=mm", "diameter=6"]);
    assert!(ok && out.contains("added 'Spiral 6mm'") && out.contains("add-cutting"), "{out}{err}");
    let (ok, _, err) = run(&["add-cutting", f, "spiral 6mm", "--material", "MDF", "feed_rate=1800", "spindle_speed=18000"]);
    assert!(ok, "{err}");
    let (ok, out, err) = run(&["copy", f, "spiral 6mm", "--name", "Spiral 6mm B"]);
    assert!(ok && out.contains("in Library / Spirals, with its cutting data"), "{out}{err}");
    let (ok, out, _) = run(&["tree", f]);
    assert!(out.contains("  Spirals/\n    Spiral 6mm  [") && out.contains("    Spiral 6mm B  ["), "{out}");
    let (ok2, _, err) = run(&["remove-cutting", f, "Spiral 6mm B", "--material", "mdf"]);
    assert!(ok && ok2, "{err}");
    let (ok, _, err) = run(&["remove", f, "Spiral 6mm B"]);
    assert!(ok, "{err}");
    let (ok, _, err) = run(&["remove-folder", f, "Library/Spirals"]);
    assert!(!ok && err.contains("isn't empty"), "{err}");
    let (ok, _, err) = run(&["add", f, "name_format=x", "tool_type=1", "units=0"]);
    assert!(!ok && err.contains("--folder"), "{err}");
    assert_tidy(&path);
}

#[test]
fn a_drill_bank_goes_with_its_tool() {
    let path = fixture("banks");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO drill_bank_data VALUES ('bank-1', 2, 1, 32.0, 0, 0, 0, 0);
             INSERT INTO drill_bank_drill (id, drill_bank_data_id, global_index, horizontal_index, vertical_index, user_drill_number, on_horizontal, on_vertical, diameter)
               VALUES ('drill-1', 'bank-1', 0, 0, 0, 1, 1, 0, 5.0), ('drill-2', 'bank-1', 1, 1, 0, 2, 1, 0, 5.0);
             UPDATE tool_geometry SET drill_bank_data_id = 'bank-1' WHERE id = 'geo-em';",
        )
        .unwrap();
    let mut db = Vtdb::open(&path).unwrap();
    let copy = db.copy_tool("geo-em", None, None).unwrap();
    let bank = db.tool(&copy.geometry).unwrap().geometry.get("drill_bank_data_id").as_str().unwrap().to_string();
    assert_ne!(bank, "bank-1");
    // The Vault holds the file while it has it open (exclusive locking): close it to look.
    drop(db);
    assert_eq!(sql_one::<i64>(&path, &format!("SELECT COUNT(*) FROM drill_bank_drill WHERE drill_bank_data_id = '{bank}'")), 2);
    Vtdb::open(&path).unwrap().remove_tool("geo-em").unwrap();
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(*) FROM drill_bank_data WHERE id = 'bank-1'"), 0);
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(*) FROM drill_bank_drill WHERE drill_bank_data_id = 'bank-1'"), 0);
    assert_eq!(sql_one::<i64>(&path, &format!("SELECT COUNT(*) FROM drill_bank_drill WHERE drill_bank_data_id = '{bank}'")), 2);
    assert_tidy(&path);
}

#[test]
fn batch_saves_folders_by_parent_and_fingerprints() {
    let path = fixture("batch");
    let mut db = Vtdb::open(&path).unwrap();
    let before = db.fingerprint().unwrap();
    assert_eq!(db.fingerprint().unwrap(), before, "a fingerprint is stable while nothing changes");

    let sets = vec![
        (Target::Geometry("geo-em".into()), kv(&[("diameter", "0.3"), ("notes", "upcut")])),
        (Target::Cutting("cut-em-oak".into()), kv(&[("feed_rate", "fast")])),
    ];
    assert!(db.set_many(&sets).unwrap_err().contains("takes a number"));
    assert_eq!(db.fingerprint().unwrap(), before, "a refused batch changes nothing");
    let sets = vec![
        (Target::Geometry("geo-em".into()), kv(&[("diameter", "0.3"), ("notes", "upcut")])),
        (Target::Cutting("cut-em-oak".into()), kv(&[("feed_rate", "90")])),
        (Target::Entry("t-mills".into()), kv(&[("name", "Spirals")])),
    ];
    // The fixture's notes already say "upcut", so that one is no change: diameter, feed and the rename.
    assert_eq!(db.set_many(&sets).unwrap().0, 3);
    assert_ne!(db.fingerprint().unwrap(), before);
    assert_eq!(db.find_folder("Library/Spirals").unwrap().as_deref(), Some("t-mills"));
    // An entry's ids and order aren't edited.
    assert!(db.set(&Target::Entry("t-mills".into()), &kv(&[("sibling_order", "5")])).unwrap_err().contains("the row's id"));

    let (id, _) = db.add_folder_in(Some("t-root"), "Signs").unwrap();
    assert_eq!(db.find_folder("Library/Signs").unwrap(), Some(id));
    assert!(db.add_folder_in(Some("t-root"), "signs").unwrap_err().contains("already a folder 'signs'"));
    assert!(db.add_folder_in(Some("t-em"), "x").unwrap_err().contains("no folder with id"));
    assert!(db.add_folder_in(None, "a/b").unwrap_err().contains("without \"/\""));
    drop(db);
    assert_tidy(&path);
}

/// Each folder's contents by name, in order, as `tree` shows them.
fn names_in(db: &Vtdb, folder: &str) -> Vec<String> {
    let id = db.find_folder(folder).unwrap();
    let tree = db.tree().unwrap();
    let tools = db.tools().unwrap();
    let mut kids: Vec<_> = tree.iter().filter(|n| n.parent == id).collect();
    kids.sort_by_key(|n| n.order);
    kids.iter()
        .map(|n| match &n.geometry {
            Some(g) => tools.iter().find(|t| &t.geometry == g).unwrap().name.clone(),
            None => format!("{}/", n.name),
        })
        .collect()
}

#[test]
fn tools_and_folders_move() {
    let path = fixture("move");
    let mut db = Vtdb::open(&path).unwrap();
    assert_eq!(names_in(&db, "Library"), ["End Mills/", "Carving/", "Ogee 3/4\""]);
    assert_eq!(names_in(&db, "Library/Carving"), ["V-Bits/", "My tapered"]);

    // Up and down within a folder.
    db.move_tool("geo-form", &Dest::At(Some("t-root".into()), 0)).unwrap();
    assert_eq!(names_in(&db, "Library"), ["Ogee 3/4\"", "End Mills/", "Carving/"]);
    db.move_tool("geo-form", &Dest::After("t-mills".into())).unwrap();
    assert_eq!(names_in(&db, "Library"), ["End Mills/", "Ogee 3/4\"", "Carving/"]);
    db.move_tool("geo-form", &Dest::At(Some("t-root".into()), 99)).unwrap();
    assert_eq!(names_in(&db, "Library"), ["End Mills/", "Carving/", "Ogee 3/4\""]);

    // Into another folder, before an entry there; the old folder closes up.
    db.move_tool("geo-em", &Dest::Before("t-tbn".into())).unwrap();
    assert_eq!(names_in(&db, "Library/Carving"), ["V-Bits/", "End Mill (1/4\")", "My tapered"]);
    assert!(names_in(&db, "Library/End Mills").is_empty());
    // To the end of a folder, and to the top of the tree.
    db.move_tool("geo-em", &Dest::End(Some("t-mills".into()))).unwrap();
    assert_eq!(names_in(&db, "Library/End Mills"), ["End Mill (1/4\")"]);
    db.move_tool("geo-vb", &Dest::End(None)).unwrap();
    assert_eq!(db.find("geo-vb").unwrap().path, Vec::<String>::new());

    // A folder moves with what is in it.
    db.move_folder("Library/Carving", &Dest::At(Some("t-mills".into()), 0)).unwrap();
    assert_eq!(names_in(&db, "Library/End Mills"), ["Carving/", "End Mill (1/4\")"]);
    assert_eq!(db.find("t-tbn").unwrap().path, ["Library", "End Mills", "Carving"]);

    // Refused: into itself or below itself, into a tool, next to itself, the top.
    assert!(db.move_folder("Library/End Mills", &Dest::End(Some("t-vbits".into()))).unwrap_err().contains("into itself"));
    assert!(db.move_folder("Library", &Dest::End(Some("t-root".into()))).unwrap_err().contains("into itself"));
    assert!(db.move_tool("geo-form", &Dest::End(Some("t-em".into()))).unwrap_err().contains("can't hold other entries"));
    assert!(db.move_tool("geo-form", &Dest::Before("t-form".into())).unwrap_err().contains("next to itself"));
    assert!(db.move_folder("/", &Dest::End(None)).unwrap_err().contains("can't be moved"));

    // A tool in no folder gets a place in the tree.
    db.move_tool("geo-loose", &Dest::After("t-em".into())).unwrap();
    let loose = db.find("geo-loose").unwrap();
    assert!(loose.entry.is_some());
    assert_eq!(names_in(&db, "Library/End Mills"), ["Carving/", "End Mill (1/4\")", "Ball Nose (1/8\")"]);
    drop(db);
    assert_tidy(&path);
}

#[test]
fn cli_move() {
    let path = fixture("cli-move");
    let f = path.to_str().unwrap();
    let run = |args: &[&str]| {
        let mut all = vec!["vtdb"];
        all.extend_from_slice(args);
        cli(&all)
    };
    let (ok, out, err) = run(&["move", f, "geo-em", "--folder", "Library/Carving", "--position", "1"]);
    assert!(ok && out.contains("moved 'End Mill (1/4\")' to Library / Carving"), "{out}{err}");
    let (ok, out, err) = run(&["move-folder", f, "Library/Carving/V-Bits", "--after", "Library/End Mills"]);
    assert!(ok && out.contains("moved 'V-Bits' to Library"), "{out}{err}");
    let (ok, out, err) = run(&["move", f, "my tapered", "--before", "geo-form"]);
    assert!(ok && out.contains("to Library"), "{out}{err}");
    let db = Vtdb::open(&path).unwrap();
    assert_eq!(names_in(&db, "Library"), ["End Mills/", "V-Bits/", "Carving/", "My tapered", "Ogee 3/4\""]);
    assert_eq!(names_in(&db, "Library/Carving"), ["End Mill (1/4\")"]);
    drop(db);
    for (args, why) in [
        (vec!["move", f, "geo-em"], "say where"),
        (vec!["move", f, "geo-em", "--position", "2"], "--position goes with --folder"),
        (vec!["move", f, "geo-em", "--folder", "Library", "--position", "0"], "1 is the first"),
        (vec!["move", f, "geo-em", "--before", "nothing-like-it"], "no tool or folder"),
        (vec!["move-folder", f, "Library", "--folder", "Library/Carving"], "into itself"),
    ] {
        let (ok, _, err) = run(&args);
        assert!(!ok && err.contains(why), "{args:?}: {err}");
    }
    assert_tidy(&path);
}

/// Vectric keeps NAME-shm while it has the database open; the Vault then refuses the file, and its
/// own connections (exclusive locking) leave no -shm or -wal behind.
#[test]
fn a_database_open_in_vectric_is_refused_and_the_vault_leaves_no_shm() {
    let path = fixture("in-use");
    let shm = path.with_file_name("Tools.vtdb-shm");
    let wal = path.with_file_name("Tools.vtdb-wal");
    {
        let mut db = Vtdb::open(&path).unwrap();
        db.set(&Target::Geometry("geo-em".into()), &kv(&[("notes", "downcut")])).unwrap();
        assert!(!shm.exists(), "no -shm while the Vault has the file");
    }
    assert!(!shm.exists() && !wal.exists(), "nothing left once it closes");
    assert_eq!(sql_one::<String>(&path, "SELECT notes FROM tool_geometry WHERE id = 'geo-em'"), "downcut");

    std::fs::write(&shm, b"").unwrap();
    let Err(e) = Vtdb::open(&path) else { panic!("opened a file Vectric has open") };
    assert!(e.contains("Tools.vtdb is open in another program") && e.contains("close Aspire or VCarve"), "{e}");
    let (ok, _, err) = cli(&["vtdb", "tree", path.to_str().unwrap()]);
    assert!(!ok && err.contains("is open in another program"), "{err}");
    std::fs::remove_file(&shm).unwrap();
    assert!(Vtdb::open(&path).is_ok());
}

/// A name template is shown filled in, as Vectric shows it; the stored template is kept.
#[test]
fn name_templates_are_shown_filled_in() {
    let path = fixture("templates");
    let db = Vtdb::open(&path).unwrap();
    let loose = db.tools().unwrap().into_iter().find(|t| t.geometry == "geo-loose").unwrap();
    assert_eq!(loose.name, "Ball Nose (1/8\")");
    assert_eq!(db.find("Ball Nose (1/8\")").unwrap().geometry, "geo-loose");
    drop(db);
    assert_eq!(sql_one::<String>(&path, "SELECT name_format FROM tool_geometry WHERE id = 'geo-loose'"), "{Tool Type} ({Diameter|F}{Units Short})");
}

#[test]
fn materials_are_added_renamed_and_removed_when_unused() {
    let path = fixture("materials");
    let mut db = Vtdb::open(&path).unwrap();
    let names = |db: &Vtdb| db.materials().unwrap().into_iter().map(|m| m.name).collect::<Vec<_>>();
    let (id, backup) = db.add_material("Baltic Birch").unwrap();
    assert!(backup.is_some(), "the day's first change backs up");
    assert_eq!(id.len(), 36, "a Vectric-style UUID");
    assert_eq!(names(&db), ["Baltic Birch", "MDF", "Oak"]);
    assert_eq!(db.uses("material").unwrap().get("mat-oak"), Some(&1));

    // Names are checked ignoring case, and can't be blank or padded.
    for (bad, why) in [("oak", "already a material called 'Oak'"), ("  ", "can't be blank"), (" Pine", "starts or ends with a space")] {
        assert!(db.add_material(bad).unwrap_err().contains(why), "{bad:?}");
    }
    let r = db.set(&Target::Material(id.clone()), &kv(&[("name", "Birch Ply")])).unwrap();
    assert_eq!(r.changed.len(), 1);
    assert!(db.set(&Target::Material(id.clone()), &kv(&[("name", "mdf")])).unwrap_err().contains("already a material called 'MDF'"));
    // Renaming to itself in another case is allowed: the other name is its own.
    db.set(&Target::Material("mat-oak".into()), &kv(&[("name", "OAK")])).unwrap();
    assert_eq!(db.find_material("oak").unwrap().id, "mat-oak");

    // A material cutting rows use stays; an unused one goes.
    let e = db.remove_material("OAK").unwrap_err();
    assert!(e.contains("'OAK' has 1 cutting row: remove them first"), "{e}");
    assert_eq!(db.remove_material("Birch Ply").unwrap().0, "Birch Ply");
    assert_eq!(names(&db), ["MDF", "OAK"]);
    drop(db);
    assert_tidy(&path);
}

#[test]
fn machines_are_edited_and_removed_when_unused() {
    let path = fixture("machines");
    Connection::open(&path).unwrap().execute("INSERT INTO machine (id, name, dimensions_units) VALUES ('mach-2', 'Old Router', 0)", []).unwrap();
    let mut db = Vtdb::open(&path).unwrap();
    let r = db.set(&Target::Machine("mach-1".into()), &kv(&[("name", "Big Router"), ("max_width", "60"), ("make", "")])).unwrap();
    assert_eq!(r.changed.len(), 3);
    let m = db.machine("big router").unwrap();
    assert_eq!(m.get("max_width").to_string(), "60");
    assert!(m.get("make").is_null(), "an empty value clears it");
    assert!(db.set(&Target::Machine("mach-2".into()), &kv(&[("name", "BIG ROUTER")])).unwrap_err().contains("already a machine called"));
    assert!(db.set(&Target::Machine("mach-2".into()), &kv(&[("id", "x")])).unwrap_err().contains("can't be edited"));
    assert_eq!(db.uses("machine").unwrap().get("mach-1"), Some(&3));
    assert!(db.remove_machine("Big Router").unwrap_err().contains("has 3 cutting rows"));
    assert_eq!(db.remove_machine("Old Router").unwrap().0, "Old Router");
    assert_eq!(db.machines().unwrap().len(), 1);
    drop(db);
    assert_tidy(&path);
}

#[test]
fn cli_machines_and_materials() {
    let path = fixture("cli-mm");
    let f = path.to_str().unwrap();
    let run = |args: &[&str]| {
        let mut all = vec!["vtdb"];
        all.extend_from_slice(args);
        cli(&all)
    };
    let (ok, out, _) = run(&["machines", f]);
    assert!(ok && out.contains("Shop Router  [mach-1]  3 cutting rows"), "{out}");
    let (ok, out, _) = run(&["materials", f]);
    assert!(ok && out.contains("Oak  [mat-oak]  1 cutting row\n"), "{out}");
    let (ok, out, err) = run(&["add-material", f, "Walnut"]);
    assert!(ok && out.contains("added the material 'Walnut'; give tools cutting data for it with add-cutting"), "{out}{err}");
    let (ok, out, _) = run(&["rename-material", f, "walnut", "Black Walnut"]);
    assert!(ok && out.contains("renamed the material 'Walnut' to 'Black Walnut'"), "{out}");
    let (ok, out, _) = run(&["set-machine", f, "Shop Router", "model=R3"]);
    assert!(ok && out.contains("Shop Router: model R2 → R3"), "{out}");
    let (ok, out, _) = run(&["machine", f, "mach-1"]);
    assert!(ok && out.contains("model") && out.contains("R3"), "{out}");
    let (ok, out, _) = run(&["remove-material", f, "Black Walnut"]);
    assert!(ok && out.contains("removed the material 'Black Walnut'"), "{out}");
    for (args, why) in [
        (vec!["remove-material", f, "Oak"], "has 1 cutting row"),
        (vec!["remove-machine", f, "Shop Router"], "has 3 cutting rows"),
        (vec!["rename-material", f, "Oak"], "what should it be called"),
        (vec!["set-machine", f, "Shop Router"], "nothing to change"),
        (vec!["add-material", f, "mdf"], "already a material called 'MDF'"),
        (vec!["machine", f, "Lathe"], "no machine 'Lathe'"),
    ] {
        let (ok, _, err) = run(&args);
        assert!(!ok && err.contains(why), "{args:?}: {err}");
    }
    assert_tidy(&path);
}

fn machine_rows(path: &Path, machine: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut st = conn
        .prepare(
            "SELECT e.tool_geometry_id || '/' || coalesce(e.material_id, 'any') || ' feed ' || coalesce(c.feed_rate, 0) || ' #' || coalesce(c.tool_number, 0)
             FROM tool_entity e JOIN tool_cutting_data c ON c.id = e.tool_cutting_data_id WHERE e.machine_id = ?1 ORDER BY 1",
        )
        .unwrap();
    st.query_map([machine], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn a_machines_cutting_data_copies_to_another() {
    let path = fixture("copy-cutting");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO machine (id, name) VALUES ('mach-2', 'Second Router');
             INSERT INTO tool_cutting_data (id, rate_units, length_units, feed_rate, tool_number) VALUES ('cut-em-oak-2', 4, 1, 11, 9);
             INSERT INTO tool_entity (id, material_id, machine_id, tool_geometry_id, tool_cutting_data_id)
               VALUES ('ent-em-oak-2', 'mat-oak', 'mach-2', 'geo-em', 'cut-em-oak-2');",
        )
        .unwrap();
    let first = machine_rows(&path, "mach-1");
    let mut db = Vtdb::open(&path).unwrap();

    // A dry run counts and writes nothing.
    let r = db.copy_machine_cutting("Shop Router", "Second Router", &MaterialPick::All, None, false, true).unwrap();
    assert_eq!((r.copied, r.replaced, r.skipped, r.tools), (2, 0, 1, 2));
    // One material, in one folder.
    let r = db.copy_machine_cutting("Shop Router", "mach-2", &MaterialPick::One("mdf".into()), Some("Library/End Mills"), false, false).unwrap();
    assert_eq!(r.copied, 0, "the MDF row is a V-bit's, outside End Mills");
    let r = db.copy_machine_cutting("Shop Router", "mach-2", &MaterialPick::Any, None, false, false).unwrap();
    assert_eq!((r.copied, r.skipped), (1, 0));
    assert!(r.backup.is_some());
    let r = db.copy_machine_cutting("Shop Router", "mach-2", &MaterialPick::All, None, false, false).unwrap();
    assert_eq!((r.copied, r.replaced, r.skipped), (1, 0, 2), "the V-bit's MDF row; Oak and any are kept");
    drop(db);
    let second = machine_rows(&path, "mach-2");
    assert_eq!(second.len(), 3);
    assert!(second.contains(&"geo-em/mat-oak feed 11.0 #9".to_string()), "the row it had is kept: {second:?}");
    assert_eq!(machine_rows(&path, "mach-1"), first, "the source is untouched");
    // Copies are new rows: changing one leaves the original alone.
    assert_eq!(sql_one::<i64>(&path, "SELECT COUNT(DISTINCT tool_cutting_data_id) FROM tool_entity"), 6);

    // Replace overwrites what the target had, keeping its row ids.
    let mut db = Vtdb::open(&path).unwrap();
    let r = db.copy_machine_cutting("Shop Router", "Second Router", &MaterialPick::All, None, true, false).unwrap();
    assert_eq!((r.copied, r.replaced, r.skipped), (0, 3, 0));
    drop(db);
    assert_eq!(machine_rows(&path, "mach-2"), first);
    assert_eq!(sql_one::<String>(&path, "SELECT tool_cutting_data_id FROM tool_entity WHERE id = 'ent-em-oak-2'"), "cut-em-oak-2");

    let mut db = Vtdb::open(&path).unwrap();
    assert!(db.copy_machine_cutting("Shop Router", "shop router", &MaterialPick::All, None, false, false).unwrap_err().contains("both the machine"));
    assert!(db.copy_machine_cutting("Shop Router", "Lathe", &MaterialPick::All, None, false, false).unwrap_err().contains("no machine 'Lathe'"));
    drop(db);
    assert_tidy(&path);
}

#[test]
fn cli_copy_cutting() {
    let path = fixture("cli-copy-cutting");
    Connection::open(&path).unwrap().execute("INSERT INTO machine (id, name) VALUES ('mach-2', 'Second Router')", []).unwrap();
    let f = path.to_str().unwrap();
    let run = |args: &[&str]| {
        let mut all = vec!["vtdb", "copy-cutting", f];
        all.extend_from_slice(args);
        cli(&all)
    };
    let (ok, out, err) = run(&["--from", "Shop Router", "--to", "Second Router", "--dry-run"]);
    assert!(
        ok && out.contains("would copy 3 cutting rows from 'Shop Router' to 'Second Router' (2 tools)") && out.contains("nothing written"),
        "{out}{err}"
    );
    assert!(machine_rows(&path, "mach-2").is_empty());
    let (ok, out, _) = run(&["--from", "Shop Router", "--to", "Second Router", "--material", "oak"]);
    assert!(ok && out.contains("copied 1 cutting row from"), "{out}");
    let (ok, out, _) = run(&["--from", "Shop Router", "--to", "Second Router"]);
    assert!(
        ok && out.contains("copied 2 cutting rows") && out.contains("kept 1 cutting row 'Second Router' already had; overwrite them with --replace"),
        "{out}"
    );
    let (ok, _, err) = run(&["--to", "Second Router"]);
    assert!(!ok && err.contains("copy from which machine"), "{err}");
    assert_eq!(machine_rows(&path, "mach-2"), machine_rows(&path, "mach-1"));
    assert_tidy(&path);
}

/// Every row of every table, sorted: the same for two databases with the same contents, whatever
/// order their rows went in.
fn contents(path: &Path) -> Vec<String> {
    let mut rows = dump(path);
    rows.sort();
    let conn = Connection::open(path).unwrap();
    let mut schema: Vec<String> = conn
        .prepare("SELECT type || ' ' || name || ': ' || coalesce(sql, '') FROM sqlite_master")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    schema.sort();
    schema.extend(rows);
    schema
}

fn export_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vault-export-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn files_under(dir: &Path) -> Vec<String> {
    fn walk(d: &Path, root: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[test]
fn export_and_import_keep_everything() {
    let path = fixture("export");
    // A drill bank, a row no tool uses, and text that needs escaping.
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO drill_bank_data VALUES ('bank-1', 2, 1, 32.0, 0, 0, 0, 0);
             INSERT INTO drill_bank_drill (id, drill_bank_data_id, global_index, horizontal_index, vertical_index, user_drill_number, on_horizontal, on_vertical, diameter)
               VALUES ('drill-2', 'bank-1', 1, 1, 0, 2, 1, 0, 5.0), ('drill-1', 'bank-1', 0, 0, 0, 1, 1, 0, 5.0);
             UPDATE tool_geometry SET drill_bank_data_id = 'bank-1', notes = 'line one
line \"two\" \\ tab	end' WHERE id = 'geo-em';
             INSERT INTO tool_cutting_data (id, rate_units, length_units, feed_rate) VALUES ('cut-orphan', 1, 0, 1e-7);",
        )
        .unwrap();
    let dir = export_dir("keep");
    let r = Vtdb::open(&path).unwrap().export(&dir).unwrap();
    assert_eq!((r.tools, r.folders, r.removed), (5, 4, 0));
    assert_eq!(
        files_under(&dir),
        [
            "database.toml",
            "tools/(not in the tree)/Ball Nose (1-8″).toml",
            "tools/Library/Carving/My tapered.toml",
            "tools/Library/Carving/V-Bits/V-Bit 90 6mm.toml",
            "tools/Library/End Mills/End Mill (1-4″).toml",
            "tools/Library/Ogee 3-4″.toml",
        ]
    );
    let em = std::fs::read_to_string(dir.join("tools/Library/End Mills/End Mill (1-4″).toml")).unwrap();
    assert!(em.starts_with("# Library / End Mills / End Mill (1/4\")\n"), "{em}");
    assert!(em.contains("tool_type = 1  # end mill\n") && em.contains("units = 1  # inches\n"), "{em}");
    assert!(em.contains("[cutting.\"Shop Router\".Oak]\nrate_units = "), "a section's values come right after its header: {em}");
    assert!(em.contains("[[drill]]"), "{em}");
    let form = std::fs::read_to_string(dir.join("tools/Library/Ogee 3-4″.toml")).unwrap();
    assert!(form.contains("outline = { hex = \"0102030405\" }"), "{form}");
    let db_text = std::fs::read_to_string(dir.join("database.toml")).unwrap();
    assert!(db_text.contains("[[unattached.tool_cutting_data]]") && db_text.contains("feed_rate = 1e-7"), "{db_text}");

    // Import rebuilds the same database, in WAL mode, and exporting it changes nothing.
    let back = path.with_file_name("Back.vtdb");
    let r = camcarve_vault::vtdb::import(&dir, &back).unwrap();
    assert_eq!((r.tools, r.foreign_key_problems), (5, 0));
    assert_eq!(contents(&back), contents(&path));
    let head = std::fs::read(&back).unwrap();
    assert_eq!((head[18], head[19]), (2, 2), "WAL mode, as Vectric keeps it");
    let r = Vtdb::open(&back).unwrap().export(&dir).unwrap();
    assert_eq!((r.changed, r.removed), (0, 0), "the same database writes the same files");

    // Import never writes over a file, and leaves nothing behind when it fails.
    let e = camcarve_vault::vtdb::import(&dir, &back).unwrap_err();
    assert!(e.contains("exists; import to a new file"), "{e}");
    let bad = dir.join("tools/Library/Ogee 3-4″.toml");
    std::fs::write(&bad, form.replace("tool_type = 8", "tool_tipe = 8")).unwrap();
    let broken = path.with_file_name("Broken.vtdb");
    let e = camcarve_vault::vtdb::import(&dir, &broken).unwrap_err();
    assert!(e.contains("Ogee 3-4″.toml") && e.contains("no column 'tool_tipe'"), "{e}");
    assert!(!broken.exists());
}

#[test]
fn an_export_changes_only_what_changed() {
    let path = fixture("export-diff");
    let dir = export_dir("diff");
    Vtdb::open(&path).unwrap().export(&dir).unwrap();
    std::fs::write(dir.join("README.md"), "mine").unwrap();
    std::fs::write(dir.join("tools/notes.txt"), "mine too").unwrap();
    let em = dir.join("tools/Library/End Mills/End Mill (1-4″).toml");
    let before = std::fs::read_to_string(&em).unwrap();

    let mut db = Vtdb::open(&path).unwrap();
    let oak = db.tool("geo-em").unwrap().cutting_for(Some("oak"), None).unwrap().data.get("id").as_str().unwrap().to_string();
    db.set(&Target::Cutting(oak), &kv(&[("feed_rate", "55")])).unwrap();
    let r = db.export(&dir).unwrap();
    assert_eq!((r.changed, r.removed), (1, 0), "only the tool's file");
    let after = std::fs::read_to_string(&em).unwrap();
    let changed: Vec<(&str, &str)> = before.lines().zip(after.lines()).filter(|(a, b)| a != b).collect();
    assert_eq!(changed.len(), 1, "one line: {changed:?}");
    assert!(changed[0].1 == "feed_rate = 55.0", "{changed:?}");

    // A removed tool's file goes; files the export didn't write stay.
    db.remove_tool("geo-vb").unwrap();
    let r = db.export(&dir).unwrap();
    assert_eq!(r.removed, 1);
    assert!(!dir.join("tools/Library/Carving/V-Bits").exists(), "an emptied folder goes too");
    assert!(dir.join("README.md").exists() && dir.join("tools/notes.txt").exists());

    // Two tools that would share a file each get their id's start.
    db.copy_tool("geo-em", None, None).unwrap();
    db.export(&dir).unwrap();
    let mills: Vec<String> = files_under(&dir).into_iter().filter(|f| f.starts_with("tools/Library/End Mills/")).collect();
    assert_eq!(mills.len(), 2);
    assert!(mills.iter().any(|f| f.ends_with("End Mill (1-4″) [geo-em].toml")), "{mills:?}");
    drop(db);

    // A folder of other files isn't written into.
    let other = export_dir("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("x.txt"), "").unwrap();
    let e = Vtdb::open(&path).unwrap().export(&other).unwrap_err();
    assert!(e.contains("has files but no database.toml"), "{e}");
}

#[test]
fn cli_export_and_import() {
    let path = fixture("cli-export");
    let dir = export_dir("cli");
    let (f, d) = (path.to_str().unwrap(), dir.to_str().unwrap());
    let (ok, out, err) = cli(&["vtdb", "export", f, d]);
    assert!(ok && out.contains("exported 5 tools and 4 folders to") && out.contains("6 files written"), "{out}{err}");
    let (ok, out, _) = cli(&["vtdb", "export", f, d]);
    assert!(ok && out.contains("no file changed"), "{out}");
    let back = path.with_file_name("Back.vtdb");
    let (ok, out, err) = cli(&["vtdb", "import", d, back.to_str().unwrap()]);
    assert!(ok && out.contains("5 tools") && out.contains("close the Tool Database window, then put it in place"), "{out}{err}");
    assert_eq!(contents(&back), contents(&path));
    let (ok, _, err) = cli(&["vtdb", "import", d, f]);
    assert!(!ok && err.contains("exists"), "{err}");
}
