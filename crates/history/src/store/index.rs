//! The index file: opening, schema, and putting a damaged one right.

use rusqlite::types::Value;

use super::*;

/// The version this build writes. Changes an older build can live with (it names its columns)
/// do not raise it, so going back to one keeps working: see `extend`.
pub(super) const SCHEMA_VERSION: i32 = 1;
const INDEX_FILE: &str = "index.sqlite";
/// A damaged index moved aside: kept until a rescan has filled the new one.
const CORRUPT_FILE: &str = "index.sqlite.corrupt";
/// Its presence says that a query found damage in the index: the next `open` repairs it.
const DAMAGED_FILE: &str = "index.damaged";
/// Its presence says that `tidy` has not been through this index from an older build yet.
const UNTIDY_FILE: &str = "index.untidy";

/// The index file itself is damaged, as opposed to locked, unreadable or out of disk space.
fn is_corrupt(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<rusqlite::Error>())
        .any(|e| {
            matches!(
                e.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            )
        })
}

fn migrate(conn: &Connection) -> anyhow::Result<()> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        bail!("history index schema {version} is newer than supported {SCHEMA_VERSION}");
    }
    if version < 1 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE COLLATE NOCASE,
                name TEXT NOT NULL,
                kind INTEGER NOT NULL,
                created INTEGER NOT NULL,
                width INTEGER NOT NULL DEFAULT 0,
                height INTEGER NOT NULL DEFAULT 0,
                app TEXT NOT NULL DEFAULT '',
                window_title TEXT NOT NULL DEFAULT '',
                starred INTEGER NOT NULL DEFAULT 0,
                ocr_text TEXT,
                bytes INTEGER NOT NULL DEFAULT 0,
                mode TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX items_created ON items(created DESC);
            CREATE INDEX items_app ON items(app COLLATE NOCASE);
            CREATE VIRTUAL TABLE items_fts USING fts5(
                ocr_text, window_title, app, name,
                content='items', content_rowid='id',
                tokenize='unicode61 remove_diacritics 2'
            );
            CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
                INSERT INTO items_fts(rowid, ocr_text, window_title, app, name)
                VALUES (new.id, new.ocr_text, new.window_title, new.app, new.name);
            END;
            CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
                INSERT INTO items_fts(items_fts, rowid, ocr_text, window_title, app, name)
                VALUES ('delete', old.id, old.ocr_text, old.window_title, old.app, old.name);
            END;
            CREATE TRIGGER items_au AFTER UPDATE OF ocr_text, window_title, app, name ON items BEGIN
                INSERT INTO items_fts(items_fts, rowid, ocr_text, window_title, app, name)
                VALUES ('delete', old.id, old.ocr_text, old.window_title, old.app, old.name);
                INSERT INTO items_fts(rowid, ocr_text, window_title, app, name)
                VALUES (new.id, new.ocr_text, new.window_title, new.app, new.name);
            END;",
        )?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// `extend` has been here.
fn extended(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('items') WHERE name = 'modified'",
        [],
        |r| r.get(0),
    )
}

/// What came after version 1 (Dec 2026), once per index: the new column marks it as done.
fn extend(conn: &Connection) -> anyhow::Result<()> {
    let tx = conn.unchecked_transaction()?;
    // When the file was last written (ms), 0 = not known yet: `rescan` tells an edited or
    // renamed file by it. The first index answers the totals without reading every row (the
    // sizes come after the recognized text; `bytes` first, so that no filter picks it), the
    // second finds the captures still to be read.
    tx.execute_batch(
        "ALTER TABLE items ADD COLUMN modified INTEGER NOT NULL DEFAULT 0;
         CREATE INDEX items_totals ON items(bytes, kind, starred);
         CREATE INDEX items_unread ON items(created DESC, id DESC)
             WHERE kind = 0 AND ocr_text IS NULL;",
    )?;
    mark_external(&tx)?;
    tx.commit()?;
    Ok(())
}

/// 0.1.0 to 0.1.3 indexed files they found in the folder without marking them as not theirs,
/// and 0.1.4 did so after a rebuild. Captures always had a mode. What was not edited here is
/// taken for the user's: retention must not delete it.
fn mark_external(conn: &Connection) -> anyhow::Result<()> {
    let unmarked: Vec<(ItemId, String)> = {
        let mut stmt = conn.prepare("SELECT id, path FROM items WHERE mode = ''")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, path) in unmarked {
        if !stinkshot_core::annotate::has_editable(Path::new(&path)) {
            conn.execute(
                "UPDATE items SET mode = ?2 WHERE id = ?1",
                params![id, EXTERNAL_MODE],
            )?;
        }
    }
    Ok(())
}

/// Rewrites the search index and the file. False when the old file is still in use, so what
/// was in it is too.
fn rewrite(db: &Path) -> rusqlite::Result<bool> {
    let conn = Connection::open(db)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", [])?;
    conn.execute_batch("VACUUM")?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0).map(|busy| busy == 0)
    })
}

/// `folder`, with drive letters resolved, is on another computer.
fn on_network(folder: &Path) -> bool {
    let full = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    is_unc(&full.to_string_lossy())
}

fn is_unc(path: &str) -> bool {
    match path.strip_prefix(r"\\?\") {
        Some(rest) => rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")),
        None => path.starts_with(r"\\") && !path.starts_with(r"\\."),
    }
}

fn open_connection(db: &Path) -> anyhow::Result<Connection> {
    let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // The write-ahead log shares memory between its users, which a network drive cannot do:
    // two PCs with the same folder could damage the index.
    let (journal, synchronous) = if db.parent().is_some_and(on_network) {
        ("DELETE", "FULL")
    } else {
        ("WAL", "NORMAL")
    };
    // journal_mode returns a row, so it cannot go through execute().
    let sql = format!("PRAGMA journal_mode = {journal}");
    let mode: String = conn.query_row(&sql, [], |r| r.get(0))?;
    log::debug!("history: journal mode {mode}");
    conn.pragma_update(None, "synchronous", synchronous)?;
    // Deleted rows are overwritten with zeros, so the OCR text and window title of a
    // deleted capture do not stay readable in the index file.
    conn.pragma_update(None, "secure_delete", "ON")?;
    let new: bool = conn.query_row("PRAGMA user_version", [], |r| {
        r.get::<_, i32>(0).map(|v| v == 0)
    })?;
    migrate(&conn)?;
    if !extended(&conn)? {
        // Noted before the column says that everything is done.
        if !new {
            let _ = std::fs::write(db.with_file_name(UNTIDY_FILE), b"");
        }
        extend(&conn)?;
    }
    // The same for the search index: without this FTS5 only marks a deleted row's words
    // as gone and keeps them until a later merge. The setting is stored in the index
    // (readable by SQLite 3.42 and later; every build of this app bundles a newer one).
    if let Err(e) = conn.execute(
        "INSERT INTO items_fts(items_fts, rank) VALUES('secure-delete', 1)",
        [],
    ) {
        log::warn!("history: search index secure-delete not set: {e}");
    }
    Ok(conn)
}

/// `open_connection`, tried again a few times on a failure that may pass (the file locked
/// by a scanner or a backup, a network drive waking up).
fn open_patiently(db: &Path) -> anyhow::Result<Connection> {
    let mut tries = 0;
    loop {
        match open_connection(db) {
            Ok(c) => return Ok(c),
            Err(e) => {
                tries += 1;
                if tries >= 3 || is_corrupt(&e) || e.to_string().contains("newer than supported") {
                    return Err(e);
                }
                log::warn!("history: index not opened ({e:#}); trying again");
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        }
    }
}

/// The whole index reads fine, after rebuilding the search part (it can be made again from
/// the rest).
fn repaired(conn: &Connection) -> bool {
    let _ = conn.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", []);
    conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
        .is_ok_and(|s| s == "ok")
}

/// Copies the rows that can still be read from the damaged index `from`, so captures keep
/// their app, title, text, star and whether this app made them. Returns how many.
fn salvage(from: &Path, to: &Connection) -> anyhow::Result<u32> {
    let old = Connection::open_with_flags(from, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = old.prepare(
        "SELECT path, name, kind, created, width, height, app, window_title, starred, \
         ocr_text, bytes, mode FROM items",
    )?;
    let mut rows = stmt.query([])?;
    let tx = to.unchecked_transaction()?;
    let mut n = 0;
    // The first row that cannot be read ends it: SQLite cannot go on behind damage.
    while let Ok(Some(r)) = rows.next() {
        let copied = tx.execute(
            "INSERT OR IGNORE INTO items (path, name, kind, created, width, height, app, \
             window_title, starred, ocr_text, bytes, mode) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params_from_iter((0..12).map(|i| r.get(i).unwrap_or(Value::Null))),
        );
        n += copied.unwrap_or(0) as u32;
    }
    mark_external(&tx)?;
    tx.commit()?;
    Ok(n)
}

impl History {
    /// Creates the folder and index if needed; migrates schema. A damaged index is repaired,
    /// or moved aside and made anew with the rows that can still be read (run `rescan` to add
    /// the rest). Any other failure to open it (locked, no access, disk full) is an error and
    /// leaves the index alone.
    pub fn open(folder: &Path) -> anyhow::Result<History> {
        let meta = folder.join(META_DIR);
        std::fs::create_dir_all(&meta).with_context(|| format!("create {}", meta.display()))?;
        let db = meta.join(INDEX_FILE);
        let mut fresh = !db.exists();
        let mut rebuilt = false;
        let noted = meta.join(DAMAGED_FILE);
        let conn = match open_patiently(&db) {
            Ok(c) if !noted.exists() || repaired(&c) => c,
            Err(e) if !is_corrupt(&e) => return Err(e),
            damaged => {
                drop(damaged);
                log::warn!("history: index damaged; rebuilding");
                rebuilt = true;
                let bad = meta.join(CORRUPT_FILE);
                // The log beside it belongs to the damaged file.
                for tail in ["", "-wal", "-shm"] {
                    let from = meta.join(format!("{INDEX_FILE}{tail}"));
                    let to = meta.join(format!("{CORRUPT_FILE}{tail}"));
                    let _ = std::fs::remove_file(&to);
                    if from.exists() {
                        std::fs::rename(&from, &to).context("move damaged index aside")?;
                    }
                }
                fresh = true;
                let conn = open_connection(&db)?;
                match salvage(&bad, &conn) {
                    Ok(n) => log::info!("history: {n} rows read from the damaged index"),
                    Err(e) => log::info!("history: nothing readable in the damaged index: {e:#}"),
                }
                conn
            }
        };
        let _ = std::fs::remove_file(&noted);
        if fresh {
            // Thumbnails are keyed by item id and ids restart in a new index, so every
            // cached thumbnail now belongs to a different (or no) item.
            let _ = std::fs::remove_dir_all(meta.join(THUMBS_DIR));
        }
        let h = History {
            folder: folder.to_path_buf(),
            conn: Mutex::new(conn),
            adopt: std::sync::atomic::AtomicBool::new(rebuilt),
        };
        if !fresh {
            // Index from an older build: write the lists, so a later rebuild has them.
            for list in [STARRED, EXTERNAL] {
                if !meta.join(list.file).exists() {
                    h.sync_names(list);
                }
            }
        }
        Ok(h)
    }

    /// Notes when `e` says that the index is damaged; the next `open` then repairs it.
    pub fn note_damage(&self, e: &anyhow::Error) {
        if is_corrupt(e) {
            let noted = self.folder.join(META_DIR).join(DAMAGED_FILE);
            if let Err(e) = std::fs::write(&noted, b"") {
                log::warn!("history: could not note the damage: {e}");
            }
        }
    }

    /// Rewrites an index from an older build without what builds before 0.1.4 left in it (they
    /// did not overwrite the text of deleted captures). Once per index and slow with many
    /// captures, so not part of `open`; it has its own connection, so queries go on meanwhile.
    pub fn tidy(&self) {
        let meta = self.folder.join(META_DIR);
        let note = meta.join(UNTIDY_FILE);
        if !note.exists() {
            return;
        }
        match rewrite(&meta.join(INDEX_FILE)) {
            Ok(true) => {
                let _ = std::fs::remove_file(note);
            }
            Ok(false) => log::info!("history: index in use, tidied later"),
            Err(e) => log::warn!("history: could not tidy the index: {e}"),
        }
    }

    /// The damaged index moved aside has done its part: its text must not stay around.
    pub(super) fn drop_damaged_copy(&self) {
        for tail in ["", "-wal", "-shm"] {
            let p = self
                .folder
                .join(META_DIR)
                .join(format!("{CORRUPT_FILE}{tail}"));
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_paths_are_recognized() {
        for p in [r"\\nas\shots", r"\\?\UNC\nas\shots\2026", r"\\?\unc\nas\x"] {
            assert!(is_unc(p), "{p}");
        }
        for p in [
            r"C:\shots",
            r"\\?\C:\shots",
            r"\\.\pipe\x",
            "/home/a",
            "shots",
        ] {
            assert!(!is_unc(p), "{p}");
        }
    }
}
