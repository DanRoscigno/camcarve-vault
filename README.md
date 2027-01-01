# CAMCarve Vault

The standalone manager for a shop's tools, machines and materials, kept in the plain-JSON files
of [SolidCraft Routing](https://github.com/CAMCarve/routing), SolidCraft's ROUTING tab: its tool
libraries, its machine library and its material database. It was called tooldb up to 0.2.0. Manage
them in the browser, from a terminal, or from a script — without SolidCraft anywhere in sight.

The files are interchangeable: a tool library written here opens in SolidCraft Routing's Tool
Library panel, and one written there opens here; the same goes for `machines.json` and
`materials.json` and its Machines and Materials panels. Tool databases from the Carvepath plugins,
which SolidCraft Routing replaced, open here too.

The starters are SolidCraft's own files, byte for byte (`starters/`), so a new user has the same
things to work from in both: 19 materials, two machines (Generic GRBL router and xTool D1 Pro) and
14 tools with cutting data, the bits on the router and the laser on the D1. `camcarve-vault init`
makes a database with the tools.

## Build

Rust 1.100+:

```sh
cargo build --release                 # target/release/camcarve-vault and camcarve-vault-ui
```

This fork builds native binaries only: the upstream WebAssembly (WASI) build is dropped, so the
Vault can link the real SQLite library to edit Vectric tool databases.

Three dependencies: `serde`, `serde_json`, and `getrandom` for new ids.

## Web UI

The friendlier way in — a local web app for managing a whole folder of databases:

```sh
cargo build --release
./target/release/camcarve-vault-ui ~/path/to/tool-databases    # opens http://127.0.0.1:8717
```

`camcarve-vault-ui [FOLDER] [PORT] [--no-browser]` — FOLDER defaults to the current directory, PORT to 8717; `--no-browser` starts the server without opening a browser tab. The server
binds to 127.0.0.1 only; nothing leaves the machine. Other web pages open in the same browser
can't reach it either: it answers only requests addressed to `127.0.0.1` or `localhost` (no DNS
rebinding), refuses any `Origin` but its own, and takes only `application/json` bodies (which a
cross-site page can't send without a CORS preflight it never gets). Requests are capped at 8 MiB.
In the browser:

- a rail switches between **Tools**, **Machines** and **Materials**, each a searchable list beside an
  editor. Leaving one with unsaved changes asks first. An empty folder offers SolidCraft's starters
  for all three;
- **Tools** starts with the tool database: pick one of the folder's, or create, rename, close or
  delete one. **Open…** picks a `.json` file from anywhere: one already in the folder simply opens,
  any other joins the folder under a fresh name — an import never overwrites a library. It also
  takes a Vectric `.vtdb` (see [Vectric tool databases](#vectric-tool-databases)), converted into
  a new database named after it;
- add, edit, duplicate, and delete tools — geometry, the machines a tool is on with its number and
  cutting data for each (a laser's power, passes and air assist among them), group, notes, and
  display units. Machines and materials are picked from the folder's libraries, when it has them. **Groups…** adds empty groups
  or removes one, whose tools move to "Ungrouped"; **Material list…** is the database's own list
  of materials (SolidCraft Routing uses it only to spell a material's name, or when a job names no material: a job's materials come from the material database);
- **Materials** is the folder's `materials.json` (see [Materials](#materials)), with the cutting data
  every tool has for each one;
- **Machines** is the folder's `machines.json` (see [Machines](#machines)), with the tools on each
  machine. A machine name the tools use that is none of them is shown, with **Link to a machine…**;
- FOLDER may be SolidCraft's data folder or the `tool-libraries` folder in it: `materials.json` and
  `machines.json` are then the ones SolidCraft uses, above the tool databases;
- every save runs SolidCraft Routing's own checks first, and a refused change never touches the file;
- a save from a page whose copy is out of date (the file changed in another tab, from the CLI,
  or in SolidCraft) is refused rather than overwriting the newer file, and the page offers to
  load the current version.

The UI is one HTML file served by a std-only HTTP server — no web framework, no npm, no CDN. It
goes through the same `ops` the CLI uses, so the two can never disagree about what is valid.

## Use

```
camcarve-vault init    [FILE] [--empty] [--force]     make a new database (the starter tools, or --empty)
camcarve-vault list    [FILE] [--group G] [--machine M] [--json]
camcarve-vault show    [FILE] KEY [--machine M]       one tool in full, with its raw JSON
camcarve-vault add     [FILE] --name NAME [options]   add a tool
camcarve-vault edit    [FILE] KEY [options]           change a tool; only the options you give change
camcarve-vault delete  [FILE] KEY [--machine M]       remove a tool
camcarve-vault copy    [FILE] KEY [--as NAME] [--group G] [--machine M]
                                                      default "NAME copy", in the original's group
camcarve-vault import  [FILE] OTHER.json [--group G]  merge another database in
camcarve-vault import  [FILE] TOOLS.vtdb [--group G] [--machine M]
                                                      merge a Vectric tool database in (see below)
camcarve-vault export  [FILE] OUT.json [--group G] [--tool KEY] [--machine M] [--force]
camcarve-vault check   [FILE] [--materials FILE]       validate without changing; lists warnings
camcarve-vault material list    [--materials FILE] [--json]
camcarve-vault material add     [--materials FILE] --name NAME [options]
camcarve-vault material edit    [--materials FILE] KEY [options] [--no-cuts-like]
camcarve-vault material copy    [--materials FILE] KEY [--as NAME]
camcarve-vault material delete  [--materials FILE] KEY
camcarve-vault material restore-starters [--materials FILE]
camcarve-vault machine list     [--machines FILE] [--json]
camcarve-vault machine add      [--machines FILE] --name NAME [options]
camcarve-vault machine edit     [--machines FILE] KEY [options]
camcarve-vault machine copy     [--machines FILE] KEY [--as NAME]
camcarve-vault machine delete   [--machines FILE] KEY
camcarve-vault machine restore-starters [--machines FILE]
```

`FILE` defaults to `./solidcraft-tools.json`, or to `./carvepath-tools.json`, the Carvepath
plugins' old default, when only that one is there. `KEY` is a tool's id, its name in any case, or its
number on `--machine` (`7`, `T7`, `#7`); a bare number with no machine resolves when exactly one
tool carries it. Group names match in any case. Exit codes: 0 success, 1 an error, 2 usage: an
unknown option (`--diamter`), an option missing its value, or a stray argument (an unquoted
`--name 6 mm upcut`) stops the command before anything is read or written.

Tool options (`add`, `edit`):

| flag | meaning |
|---|---|
| `--name` | tool name (add: required; edit: rename, id unchanged) |
| `--group` | group to put it in (add: default `Ungrouped`; edit: moves the tool to that group) |
| `--notes` | free-form notes |
| `--units mm\|in` | how its sizes are shown (edit: `--no-units` clears) |
| `--kind` | `end_mill`, `ball_nose`, `bull_nose`, `tapered_ball_nose`, `v_bit`, `drill`, `thread_mill`, `laser` |
| `--diameter` | cutting diameter, mm |
| `--angle` | included angle, degrees |
| `--tip-diameter` / `--tip-radius` / `--corner-radius` | per-kind geometry, mm |
| `--flutes` / `--flute-length` | flutes; cutting length, mm |
| `--cutting` | `material,machine,pass_depth,stepover,rpm,feed,plunge_feed`, repeatable; empty trailing fields take SolidCraft Routing's defaults. A laser's row carries three more fields — `power_pct,passes,air_assist` (yes or no), refused on a cutter's row; a laser row needs its speed, an empty power takes 100% and empty passes 1 as SolidCraft Routing gives a new laser's, and a power or passes typed as 0 is refused: `--cutting "MDF,My laser,,,,300,,100,2,yes"` |
| `--number` | `machine,number`, repeatable; numbers run 1–9999, the range the host's engine takes, one tool per number on a machine |

Material options (`material add`, `material edit`):

| flag | meaning |
|---|---|
| `--name` | material name (add: required; edit: rename) |
| `--category` | `wood`, `plastic`, `metal`, `foam`, `composite`, `other` |
| `--other-name` | another name that finds it, repeatable (replaces the whole set) |
| `--thickness` | a sheet thickness, repeatable (replaces the whole set): a number is mm; inches may be typed as a fraction or decimal with `in` or `"` (`3/4in`, `0.75in`, `19mm`) — kept as mm |
| `--notes` / `--warning` | free-form notes; a hazard to show when it is picked |
| `--laser` | `yes`, `no` or `unknown` — whether a laser may cut it |
| `--cuts-like` | the material this one cuts like, by id or name (edit: `--no-cuts-like` takes the answer away) |

Examples:

```sh
camcarve-vault init shop.json
camcarve-vault add shop.json --name "6 mm upcut" --group EndMills --diameter 6 --flutes 2 \
    --cutting "MDF,My router,1.2,0.4,18000,2400,700"
camcarve-vault add shop.json --name "10 W laser" --kind laser --diameter 0.1 --flutes 0 \
    --cutting "MDF,My laser,,,,300,,100,2,yes"
camcarve-vault edit shop.json T7 --units mm --corner-radius 1.5
camcarve-vault export shop.json vbits.json --group V-Bits
camcarve-vault import shop.json second-shop.json
```

## Materials

A folder may hold `materials.json` beside its tool databases: the material database SolidCraft's
routing keeps per user — materials with a category, other names, sheet thicknesses, notes, a hazard
warning, the laser answer, and what each cuts like (`cuts_like`). The Vault manages it beside the tool
databases:

- The `material` commands above take `--materials FILE`; by default `./materials.json`. A new
  materials database is made with the starter set, never empty — SolidCraft never re-seeds a file
  that is there, so an empty `materials.json` would silently mean "this shop has no materials".
  `material restore-starters` makes the file, or adds the starters it lacks.
- The web UI's Materials section edits the folder's file — every field, with a `cuts_like`
  picker — under the same unsaved-changes guards and ETag/409 discipline as the tool editor: the
  host holds no lock on the file, so every save carries the version the page loaded and the server
  re-reads before writing. A tool database's own material list is under Tools › Material list….
- Removing a material there removes its cutting rows and name-list entries from every tool
  database of the folder, and says how many went where. The CLI's `material delete` touches only
  `materials.json`, and says what the tool databases still hold.
- `camcarve-vault check` reads the folder's material database when there is one and reports where the two
  kinds of file disagree: cutting rows no database material — nor any material it cuts like —
  answers (SolidCraft refuses the export for a tool whose only rows are like these), and
  names in a tool database's top-level `materials` list that the material database lacks. A material
  no tool has cutting data for is not a warning; `material list` and the Materials section show it.

## Machines

`machines.json` is SolidCraft's machine library: what each machine has (a spindle, a laser or both),
its controller and G-code output, home, travel and top speeds, and its default tool database. The
`machine` commands read and write it as SolidCraft does; `camcarve-vault --help` lists every option.

- They take `--machines FILE`; by default `./machines.json`. A new library is made with the starter
  machines, Generic GRBL router and xTool D1 Pro. `machine restore-starters` adds the ones it lacks.
- Tools are looked for in the file's folder and in the `tool-libraries` folder below it, which is
  where SolidCraft keeps them.
- Each machine has a hidden id that never changes, and a tool's cutting data and numbers are linked to
  it. So a rename keeps them; those that go by the old name alone are given the id first.
- `machine delete` leaves the tools as they are, and names those with cutting data or a number for
  the machine. A machine made later under the same name is another machine.
- A file that can't be read, or that a newer version wrote, is reported and never written over.
  Fields the Vault doesn't know are kept.

### Links by id

SolidCraft writes an optional `material_id` beside a cutting row's `material`, and a `machine_id`
beside a row's or tool number's `machine`. These are the ids of its material database and of its
machine library (`machines.json`, beside `materials.json`). A row with an id belongs to that
material or machine whatever either is called now, so a rename keeps every tool's data. A row
without one, from an older file or from the Carvepath plugins, goes by its name. The Vault follows the same rules:

- `camcarve-vault check`, the coherence report and a material's removal count a row with an id as that
  material's, and a row without one by its name.
- When the Vault saves an edited database, a row or number without an id gets one when its name finds
  exactly one material or machine. A row whose id finds its record, and whose name is none of
  that record's names, takes the record's current name, so the name stays current for anyone reading the file
  (SolidCraft Routing itself goes by the id). The
  database's name list goes with it. A name another record shares, or an id nothing has, is left
  as it is.
- The files are found beside the database, or, for a database in SolidCraft's own
  `tool-libraries` folder, in the data folder above it.
- `init` and a new database from the page are SolidCraft's starter tools, with an id of the
  database's own, and come linked to its starter machines and materials.

SolidCraft also gives each tool database a hidden top-level `id`, which a design and a machine
link to it by, so its file can be renamed. The Vault keeps it, and never lets two files share one:
an export carries none, and a file joining the folder whose id another database here has gives it
up for a new one. A database the Vault makes (`init`, **New**, **Open…**) has an id from the start.
SolidCraft gives one without an id a fresh one when it next opens it.

The tool library keeps its shape: its name list and cutting rows are what SolidCraft Routing reads
from it, and the material database is a file of its own beside it. The
removal described above is the one action here that edits the tool databases themselves.

## Vectric tool databases

A VCarve or Aspire (version 11 and later) tool database, a `.vtdb` file, can come into the Vault two
ways: **Open…** in the web UI makes a new database from it, and `camcarve-vault import shop.json
tools.vtdb --machine "My router"` merges it into one you have. `--machine` puts the Vectric
machine's tool numbers and cutting data on one of your machines; without it they stay on the
Vectric machine's name (`ShopBot`, say).

What comes over:

- The folder tree becomes tool groups, named by their path (`Imperial / V-Bits`).
- Ball nose, end mill, radiused end mill (a bull nose), V-bit, engraving (a V-bit with a flat
  tip), tapered ball nose and drill. Angles come over as they are: Vectric stores the included
  angle for every type, as SolidCraft Routing keeps it. (Aspire shows an engraving tool's and a
  tapered ball nose's as half of it, the side angle, and so does a name template's `{Side Angle}`.)
- Names, filling in Vectric's name templates (`{Tool Type} ({Diameter|F}{Units Short})` becomes
  `End Mill (1/4")`), and notes. A name used twice gets "(2)".
- Cutting data per material and machine, converted to mm and mm/min from whichever units Vectric
  kept it in, with the stepover as a fraction of the diameter (a tapered ball nose's: of its ball
  tip). Vectric's data for no particular material becomes data for any material.
- Tool numbers per machine. Vectric lets two tools share a number; SolidCraft Routing refuses a
  library with two tools on one number on a machine, so a later tool with a taken number keeps none.
- Every material, and the machines the tools use.

What doesn't, and is listed after the import: form tools and diamond drags (the Vault has no tool kind for
them; SolidCraft Routing's Quick Engrave cuts a diamond drag with a V-bit), cutting rows missing a feed, speed or pass depth, and repeated tool numbers. A row
with no stepover gets 0.4. The Vault reads the SQLite file itself (`src/sqlite.rs`, read-only).

## Editing Vectric tool databases in place

`camcarve-vault vtdb` edits an Aspire or VCarve 11/12 `.vtdb` itself, without converting it: an edit
changes only the columns it names, on the one row it names, and every other row, column and table
(drill banks, name formats, form-tool outlines, columns a later Vectric adds) stays exactly as it was.

```sh
camcarve-vault vtdb tree MyTools.vtdb                       # folders and tools, with short ids
camcarve-vault vtdb show MyTools.vtdb 74f3                  # a tool's geometry and cutting data
camcarve-vault vtdb set  MyTools.vtdb 74f3 diameter=0.255 notes="re-measured"
camcarve-vault vtdb set  MyTools.vtdb 74f3 feed_rate=90 plunge_rate=30 --material Hardwood
camcarve-vault vtdb set  MyTools.vtdb 74f3 tool_number=7 --material any

camcarve-vault vtdb add-folder MyTools.vtdb "MyTools/End Mills/Downcut"
camcarve-vault vtdb add  MyTools.vtdb --folder "MyTools/End Mills/Downcut" \
    name_format='1/4" Downcut' tool_type="end mill" units=in diameter=0.25 num_flutes=2
camcarve-vault vtdb add-cutting MyTools.vtdb '1/4" Downcut' --material Hardwood \
    feed_rate=80 plunge_rate=20 spindle_speed=16000 stepdown=0.1 stepover=0.1
camcarve-vault vtdb add-cutting MyTools.vtdb '1/4" Downcut' --material any tool_number=4
camcarve-vault vtdb copy MyTools.vtdb 74f3 --name "Uptown Jenny (spare)"
camcarve-vault vtdb remove-cutting MyTools.vtdb 74f3 --material Hardwood
camcarve-vault vtdb remove MyTools.vtdb 6fe5
camcarve-vault vtdb remove-folder MyTools.vtdb "MyTools/Spare"

camcarve-vault vtdb move MyTools.vtdb 74f3 --folder "MyTools/Ball Nose" --position 1
camcarve-vault vtdb move MyTools.vtdb 74f3 --after ef03
camcarve-vault vtdb move-folder MyTools.vtdb "MyTools/Surfacing" --before "MyTools/End Mills"

camcarve-vault vtdb machines MyTools.vtdb                  # each with how many cutting rows use it
camcarve-vault vtdb machine  MyTools.vtdb "Shop Router"    # every column of one machine
camcarve-vault vtdb set-machine MyTools.vtdb "Shop Router" name="Big Router" max_width=48
camcarve-vault vtdb copy-cutting MyTools.vtdb --from "Shop Router" --to "Big Router" --dry-run
camcarve-vault vtdb materials MyTools.vtdb
camcarve-vault vtdb add-material MyTools.vtdb "Baltic Birch"
camcarve-vault vtdb rename-material MyTools.vtdb "Baltic Birch" "Birch Ply"
camcarve-vault vtdb remove-material MyTools.vtdb "Birch Ply"
```

A new tool starts with no cutting data. `add-cutting` gives it a row for a material (or `any`,
the machine-wide row), on the database's only machine or the one named with `--machine`. The row
starts empty in the tool's units (inches and in/min, or mm and mm/min), or as a copy of another
of its rows with `--copy-from`. A copy brings all of a tool's cutting data, and its drill bank,
under new ids. Removing a tool removes its cutting data and drill bank; a folder is removed only
when empty. `move` and `move-folder` put a tool or a folder (with everything in it) into a
folder, at its end or at `--position N` (1 the first), or `--before` / `--after` a tool or a folder;
a folder can't go inside itself, and a tool in no folder is given a place.

Materials can be added, renamed and removed; machines renamed, their details changed (make, model,
controller, size), and removed. A machine or material that cutting rows use can't be removed, and
two can't share a name, ignoring case. Machines aren't added here: Aspire keeps the rest of a
machine's setup (its post processor, for one) outside the tool database, so a new machine comes
from Aspire.

`copy-cutting` copies one machine's cutting data to another: for each tool, the rows the target
machine lacks are made as copies (tool numbers included), and the rows it has are kept, or
overwritten with `--replace`. `--material` limits it to one material (`any`: the machine-wide rows),
and `--folder` to the tools in a folder. `--dry-run` says what it would do and writes nothing. `tool_type`, `units` and
`rate_units` take words as well as Vectric's codes (`end mill`, `v bit`, `in`, `mm/min`, …).
Names that are Vectric templates (`{Tool Type} ({Diameter|F}{Units Short})`) are shown filled in,
as Vectric shows them (`Ball Nose (1/8")`); the template itself is kept.

### Aspire's or VCarve's own tool database

Aspire and VCarve keep the tool database they use in
`C:\ProgramData\Vectric\<Aspire or VCarve>\V<version>\ToolDatabase\tools.vtdb`. From the Mac side of
Parallels that is, for Aspire 12.5 on a VM named "Windows 11":

```sh
T="/Volumes/[C] Windows 11.hidden/ProgramData/Vectric/Aspire/V12.5/ToolDatabase/tools.vtdb"
camcarve-vault vtdb tree "$T"
camcarve-vault-ui "$(dirname "$T")"     # the page, on that folder
```

**Close Aspire's Tool Database window first,** and any tool picker (VCarve's too). Aspire opens
the database only while something needs it, keeping a `tools.vtdb-shm` file beside it meanwhile,
and the Vault refuses the file until that is gone. Aspire itself can stay open (checked with Aspire
12.5: an edit made with the window closed shows when it is opened again). File locks don't reach across a
Parallels shared folder, so that file is the only sign the Mac side has that Vectric is using the
database; edits made under a running Aspire could be lost, or lose Aspire's. If neither program
is running and the file stays, open and close the database in Aspire once, or delete
`tools.vtdb-shm`. (The Mac's own `sqlite3` command leaves one behind too.)

The Vault opens a `.vtdb` with SQLite's exclusive locking: it keeps the write-ahead log's index
in its own memory rather than in a shared `-shm` file, which can't work between the Mac and
Windows (over a Parallels shared folder SQLite can't open such a file otherwise), and it holds
the database from its first read until it closes it. The daily backup lands beside the file,
`tools.vtdb.YYYY-MM-DD.bak`, in WAL mode as Vectric keeps the database, so restoring it is a rename
(with the Tool Database window closed); as well as Aspire's own backups in `...\V<version>\Backups\ToolDatabase`.

### Keeping a tool database in git

A `.vtdb` is a binary file, so a pull request can only say that it changed. `vtdb export` writes
it as text instead, in a folder to keep in a git repository:

```sh
camcarve-vault vtdb export "$T" ~/tool-db            # database.toml, and tools/<folders>/<tool>.toml
camcarve-vault vtdb import ~/tool-db Restored.vtdb   # the same database again, as a new file
```

- `tools/` has one file per tool, in folders named like the tool tree (a `/` in a name becomes
  `-`, and `"` becomes `″`). It has the tool's place in the tree, its geometry, its cutting data
  per machine and material (`[cutting."Shop Router".Hardwood]`), and its drill bank. Codes carry
  a comment (`tool_type = 1  # end mill`, `rate_units = 4  # in/min`).
- `database.toml` has everything else: the schema, machines, materials, folders, Vectric's other
  tables, and any row no tool uses.
- Nothing is lost: every row and column, ids included, comes back with `import`. A key that
  isn't there is NULL. Checked on Aspire 12.5's and VCarve Desktop 12.5's databases: the rebuilt
  database has the same rows, schema and settings, in WAL mode.
- The files are written in a fixed order, so exporting an unchanged database changes no file,
  and a change shows as the lines it changed: a new feed rate is one line, with its section's
  header just above it. Moving a tool renames its file. A removed tool's file is deleted; other
  files in the folder (a README, `.git`) are left alone.
- `export` writes only into an empty folder or an earlier export. `import` writes only a new
  file: put it in place of Aspire's with the Tool Database window closed.

A round of changes, then: edit in Aspire or with the Vault, `vtdb export` into the repository,
commit, and open a pull request.

### In the browser

`camcarve-vault-ui FOLDER` also serves **Vectric** (the rail's last button, or `/vectric`): the
folder's `.vtdb` files, each as Vectric's own tree of folders and tools beside an editor.

- A tool shows the fields Vectric's own form shows for its type (a V-bit's angle and flat
  diameter; an engraving tool's or tapered ball nose's side angle, which is half the included angle
  Vectric stores, as Aspire shows it; …), in its units, and its cutting data one row at a
  time: a material's, or the machine-wide row with the tool number. The stepover and clearance
  stepover can be typed as a percentage of the diameter, and the chip load is worked out as Aspire does. **All fields**
  shows every column Vectric keeps, as stored.
- **Save** writes every change to the tool in one transaction, behind the day's backup; a refused
  value names the field and changes nothing. Leaving a tool with unsaved changes asks first.
- Drag a tool or a folder in the tree to move it: on a tool, the top half drops before it and the
  bottom half after; on a folder, the edges drop beside it and the middle into it. **↑** / **↓**
  move the selected tool or folder one place in its folder, and **Move…** to any folder.
- **Machines & materials** lists the machines, with their details to edit, and the materials, to
  add, rename or remove, each with how many cutting rows use it. **Copy cutting data to…** on a
  machine copies its rows to another machine, saying first how many it will make.
- **＋ Tool** and **＋ Folder** add to the selected folder (or the selected tool's); a tool has
  **Copy…** and **Remove…**, a folder can be renamed, and removed when empty. **Add cutting
  data…** starts a row empty in the tool's units or as a copy of any of its rows.
- The address keeps the file and the selection (`/vectric#file=MyTools.vtdb&tool=…`), so a reload
  or a bookmark comes back to the same tool.
- A change made since the page loaded the database (another tab, the command line, Vectric) is
  never overwritten: the save is refused and the page offers to reload. Close Aspire and VCarve
  before editing.

Values are Vectric's own columns, in the row's own units as `show` prints them. `--material any` is
the machine-wide row, where Vectric keeps the tool number. Ids and links between rows, and outlines,
can't be edited. **Close Aspire and VCarve first**: they may write their copy back over the change.

Each write first backs the file up to `NAME.vtdb.YYYY-MM-DD.bak` beside it (once a day, by the UTC date), then runs
in one transaction committed only if SQLite's integrity and foreign-key checks pass. Vectric keeps
its databases in WAL mode (recent changes sit in `NAME.vtdb-wal` until SQLite folds them in): copy
a `.vtdb` by hand only with Vectric closed. The file stays in Vectric's mode.

## Guarantees

- **SolidCraft Routing's checks run before every write.** Anything it would refuse — duplicate ids,
  empty names, zero or NaN diameters, zero feeds, a laser row without its speed, or with a power
  not above 0 or not at most 100 — is caught here first, and a refused operation never touches
  the file.
- **The Vault makes nothing SolidCraft Routing would quietly get wrong**, though it accepts it:
  - V-bit and tapered ball nose angles above 0° and below 180°; drill points above 0°, at most
    180°;
  - a V-bit's tip narrower than the bit, a tapered ball nose's tip radius under half the
    diameter, a bull nose's corner radius at most half;
  - stepover above 0 and at most 1 (a fraction of the diameter; for a tapered ball nose, of its
    ball tip's diameter, as SolidCraft Routing reads it);
  - one tool per name (a copy is "NAME copy", an import "NAME (imported)"), and one tool per
    number on each machine, which SolidCraft Routing requires too before it opens or saves a
    library — numbers run 1 to 9999, the range the host's engine takes (a copy
    takes the next free number; an import leaves taken ones off);
  - a laser's passes within 1 to 100, the range SolidCraft Routing's tool commands take: a row newly given
    outside it is refused, one already in a file stays and earns a warning from `check`. A laser
    needs no flutes, and its row no rpm, plunge or pass depth — SolidCraft Routing's own check asks a
    laser's row only for its speed and its power.

  Problems already in a file are left alone until you change that part of the tool, so a file
  SolidCraft or the Carvepath plugins wrote never becomes uneditable here; `camcarve-vault check` lists them as warnings.
- **Writes are atomic and durable**: check, then write a hidden temporary file beside the
  database, flush it to disk, give it the original's permissions, then rename it into place. An
  interrupted or refused write never leaves a half-written database where a good one was.
- **`export` never overwrites by surprise**: not the database being exported, and not an
  existing file without `--force`.
- **Fields the Vault doesn't know are kept.** If a newer SolidCraft adds fields, a save here writes
  them back unchanged instead of dropping them, and SolidCraft Routing keeps the Vault's in the same way.
- **The tool library's format never changes.** What SolidCraft Routing reads from it — its
  tools, their cutting rows and its material name list — keeps its shape; the folder's `materials.json` is a file of
  its own, managed beside the tool databases, and
  `check` reports where the two disagree (see [Materials](#materials)). The one action that edits
  the tool databases themselves is removing a material in the Materials section: its cutting rows
  and name-list entries go with it in every database of the folder.
- **Output shape matches SolidCraft Routing's**: pretty JSON, no trailing newline, same field names,
  same defaults, and new ids random GUIDs, as SolidCraft makes them. Verified byte-for-byte against
  carvepath 0.2.4's engine in both directions, the laser fields carvepath 0.3.0 and later add
  against the engine's own source. The starters are SolidCraft's, byte for byte.

## The format, and why it is duplicated

The schema lives in `src/db.rs` and mirrors SolidCraft Routing's tool library
(`crates/feature-routing/src/library.rs`, which took it over from Carvepath 0.5.0) field for field,
default for default. This tool is deliberately standalone: it does not depend on SolidCraft's tree,
so the format knowledge is duplicated by necessity. If SolidCraft Routing ever changes the format,
`db.rs` and the
fixture in `tests/db.rs` change together.

One database file, in outline:

```json
{
  "version": 1,
  "materials": ["MDF"],
  "machines": ["My router"],
  "groups": [
    { "name": "End Mills", "tools": [
      { "id": "6-mm-upcut", "name": "6 mm upcut", "notes": "",
        "geometry": { "kind": "end_mill", "diameter": 6.0, "angle_deg": 90.0,
                      "tip_diameter": 0.0, "tip_radius": 0.0, "corner_radius": 0.0,
                      "flutes": 2, "flute_length": 0.0 },
        "cutting": [ { "material": "MDF", "machine": "My router",
                       "pass_depth": 1.2, "stepover": 0.4,
                       "rpm": 18000.0, "feed": 2400.0, "plunge_feed": 700.0 } ],
        "numbers": [ { "machine": "My router", "number": 13 } ],
        "units": "mm" } ] }
  ]
}
```

`units` is omitted when absent (worked out from the name). A SolidCraft design's tools are linked
to their library tool by its *id*, so ids are never reused or rewritten except when an import would
collide, and the report says so.

## Tests

```sh
cargo test                                # unit + end-to-end (real binary, real files)
cargo clippy --all-targets -- -D warnings
```

`tests/db.rs` pins the format against a hand-written Carvepath file and against
`tests/data/carvepath-starter.json`, which Carvepath 0.5.0's engine wrote, and holds the starters to
SolidCraft's files in `starters/`. To change a starter, change SolidCraft's and copy its file here. `tests/cli.rs`
drives the actual binary; `tests/server.rs` drives the web API over
real sockets, cross-site and oversized requests and stale saves included.

## Releases

Push a tag `vX.Y.Z` matching `Cargo.toml`'s version, with a `## X.Y.Z` section in
`CHANGELOG.md` (its release notes). `.github/workflows/release.yml` tests on Linux, macOS and
Windows, then publishes `camcarve-vault` and `camcarve-vault-ui` for Linux (x86_64), macOS (Apple silicon and
Intel) and Windows (x86_64), and `SHA256SUMS`. Run the workflow
by hand to build everything without publishing.

## License

Apache-2.0, the same license as Carvepath — see `LICENSE` and `NOTICE`. The UI's logo is
the Carvepath plugins' Tool Database icon, reused under the same license.