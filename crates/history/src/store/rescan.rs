//! Bringing the index in line with the folder, which other programs change too.

use super::*;

/// What a `rescan` found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rescan {
    pub added: u32,
    pub removed: u32,
    /// Files with a new name or folder, whose item was kept.
    pub renamed: u32,
    /// Files another program wrote to: their text and thumbnail are made again.
    pub changed: u32,
}

impl Rescan {
    pub fn is_empty(&self) -> bool {
        *self == Rescan::default()
    }
}

/// A file in the folder that the history tracks.
struct OnDisk {
    path: PathBuf,
    kind: ItemKind,
    bytes: i64,
    modified: i64,
    created: i64,
}

/// An indexed item, as far as a rescan needs it.
struct Row {
    id: ItemId,
    path: PathBuf,
    kind: ItemKind,
    bytes: i64,
    modified: i64,
}

/// Paths are compared like Windows does, without regard to case.
fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

impl History {
    /// Sync the index with the folder (png/jpg/webp/mp4/gif, not under .stinkshot).
    ///
    /// Files the user dropped in are added as `EXTERNAL_MODE`, except on the first pass over
    /// an index rebuilt after damage, where a file with an edit sidecar is this app's capture
    /// coming back. A file edited by another program has its text read again. A row whose file
    /// is gone is pointed at the file of that name here (the folder was moved, renamed or
    /// copied), or at the one new file with its size and time (it was renamed), so its app,
    /// title, text, star and edits are kept; otherwise it is dropped.
    pub fn rescan(&self) -> anyhow::Result<Rescan> {
        let r = self.rescan_inner();
        match &r {
            Ok(_) => self.drop_damaged_copy(),
            Err(e) => self.note_damage(e),
        }
        r
    }

    fn rescan_inner(&self) -> anyhow::Result<Rescan> {
        let mut found = Rescan::default();
        // Filesystem work first, without holding the database lock.
        let mut files = self.files_here()?;
        let mut gone = Vec::new();
        for row in self.rows()? {
            match files.remove(&key(&row.path)) {
                Some(f) => found.changed += u32::from(self.refresh_row(&row, &f)),
                // A row naming a file that is not in this folder goes too (the row only). One
                // that cannot be looked at (a drive that is waking up) stays.
                None if !self.owns(&row.path) || matches!(row.path.try_exists(), Ok(false)) => {
                    gone.push(row);
                }
                None => {}
            }
        }

        // What is left in `files` is not indexed.
        gone.retain(|row| match self.new_place(row, &mut files) {
            Some(f) => {
                let moved = self.point_at(row, &f);
                found.renamed += u32::from(moved);
                !moved
            }
            None => true,
        });
        // Two files that look the same cannot be told apart, so only a single match counts.
        let looks = |kind: ItemKind, bytes: i64, modified: i64| (kind_to_i(kind), bytes, modified);
        let mut same: HashMap<_, Vec<String>> = HashMap::new();
        for (k, f) in &files {
            let look = looks(f.kind, f.bytes, f.modified);
            same.entry(look).or_default().push(k.clone());
        }
        let mut wanted: HashMap<_, u32> = HashMap::new();
        for r in &gone {
            *wanted
                .entry(looks(r.kind, r.bytes, r.modified))
                .or_default() += 1;
        }
        gone.retain(|row| {
            let look = looks(row.kind, row.bytes, row.modified);
            let (Some([k]), Some(1), true) = (
                same.get(&look).map(Vec::as_slice),
                wanted.get(&look),
                row.modified != 0 && self.owns(&row.path),
            ) else {
                return true;
            };
            let Some(f) = files.remove(k) else {
                return true;
            };
            if !self.point_at(row, &f) {
                files.insert(k.clone(), f);
                return true;
            }
            if let Err(e) = stinkshot_core::annotate::move_editable(&row.path, &f.path) {
                log::warn!("history: edits of renamed item {} lost: {e:#}", row.id);
            }
            found.renamed += 1;
            false
        });

        found.added = self.add_found(files.into_values());
        for row in gone {
            self.remove_artifacts(row.id, &row.path);
            match self
                .lock()
                .execute("DELETE FROM items WHERE id = ?1", [row.id])
            {
                Ok(n) => found.removed += n as u32,
                Err(e) => log::warn!("history: rescan could not drop {}: {e}", row.id),
            }
        }
        if found.renamed > 0 {
            self.sync_names(STARRED);
            self.sync_names(EXTERNAL);
        }
        if found.removed + found.changed > 0 {
            self.checkpoint();
        }
        Ok(found)
    }

    fn files_here(&self) -> anyhow::Result<HashMap<String, OnDisk>> {
        let entries = std::fs::read_dir(&self.folder)
            .with_context(|| format!("read {}", self.folder.display()))?;
        let mut files = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(kind) = kind_for_path(&path) else {
                continue;
            };
            let Ok(md) = entry.metadata() else { continue };
            if !md.is_file() || file_name_of(&path).starts_with('.') {
                continue;
            }
            let file = OnDisk {
                kind,
                bytes: md.len() as i64,
                modified: file_modified_ms(&md),
                created: file_created_ms(&md),
                path,
            };
            files.insert(key(&file.path), file);
        }
        Ok(files)
    }

    fn rows(&self) -> anyhow::Result<Vec<Row>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT id, path, kind, bytes, modified FROM items")?;
        let rows = stmt.query_map([], |r| {
            Ok(Row {
                id: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                kind: kind_from_i(r.get(2)?),
                bytes: r.get(3)?,
                modified: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Notes what another program did to the file of `row`. Returns whether the picture may
    /// be another one now.
    fn refresh_row(&self, row: &Row, f: &OnDisk) -> bool {
        if (row.bytes, row.modified) == (f.bytes, f.modified) {
            return false;
        }
        // Same time, other size: this app compressed it again, which keeps the time (and an
        // index from an older build does not have the time yet). The picture is the same.
        let changed = if row.modified == 0 {
            row.bytes != f.bytes
        } else {
            row.modified != f.modified
        };
        // A capture saved while this ran is newer than what was read above: `AND` leaves it be.
        let unchanged_since = "id = ?1 AND bytes = ?4 AND modified = ?5";
        let r = if changed {
            let (w, h) = match f.kind {
                ItemKind::Video => (0, 0),
                _ => read_dimensions(&f.path),
            };
            // An edited picture may no longer show what was read from it.
            self.lock().execute(
                &format!(
                    "UPDATE items SET bytes = ?2, modified = ?3, ocr_text = NULL, \
                     width = IIF(?6 > 0, ?6, width), height = IIF(?7 > 0, ?7, height) \
                     WHERE {unchanged_since}"
                ),
                params![row.id, f.bytes, f.modified, row.bytes, row.modified, w, h],
            )
        } else {
            self.lock().execute(
                &format!("UPDATE items SET bytes = ?2, modified = ?3 WHERE {unchanged_since}"),
                params![row.id, f.bytes, f.modified, row.bytes, row.modified],
            )
        };
        match r {
            Ok(n) if n > 0 && changed => {
                if f.kind != ItemKind::Video {
                    let _ = std::fs::remove_file(self.thumb_path(row.id));
                }
                true
            }
            Ok(_) => false,
            Err(e) => {
                log::warn!("history: rescan could not refresh {}: {e}", row.id);
                false
            }
        }
    }

    /// The file of the same name in this folder, for a row that names one elsewhere.
    fn new_place(&self, row: &Row, files: &mut HashMap<String, OnDisk>) -> Option<OnDisk> {
        let here = self.folder.join(row.path.file_name()?);
        files.remove(&key(&here))
    }

    fn point_at(&self, row: &Row, f: &OnDisk) -> bool {
        let r = self.lock().execute(
            "UPDATE items SET path = ?2, name = ?3 WHERE id = ?1",
            params![
                row.id,
                f.path.to_string_lossy().as_ref(),
                file_name_of(&f.path)
            ],
        );
        if let Err(e) = &r {
            log::warn!("history: rescan could not re-point {}: {e}", row.id);
        }
        r.is_ok()
    }

    /// Indexes files that are new here. Returns how many.
    fn add_found(&self, files: impl Iterator<Item = OnDisk>) -> u32 {
        let stars = self.saved_names(STARRED);
        let adopt = self
            .adopt
            .swap(false, std::sync::atomic::Ordering::Relaxed)
            .then(|| self.saved_names(EXTERNAL));
        let mut added = 0;
        for f in files {
            let name = file_name_of(&f.path);
            let listed = name.to_lowercase();
            // Edits alone do not make it this app's: the user may have edited their own.
            let own = adopt.as_ref().is_some_and(|theirs| {
                !theirs.contains(&listed) && stinkshot_core::annotate::has_editable(&f.path)
            });
            let (w, h) = match f.kind {
                ItemKind::Video => (0, 0),
                _ => read_dimensions(&f.path),
            };
            let r = self.lock().execute(
                "INSERT OR IGNORE INTO items \
                 (path, name, kind, created, width, height, bytes, modified, starred, mode) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    f.path.to_string_lossy().as_ref(),
                    name,
                    kind_to_i(f.kind),
                    f.created,
                    w,
                    h,
                    f.bytes,
                    f.modified,
                    stars.contains(&listed),
                    if own { "" } else { EXTERNAL_MODE }
                ],
            );
            match r {
                Ok(n) => added += n as u32,
                Err(e) => log::warn!("history: rescan could not add a file: {e}"),
            }
        }
        added
    }
}
