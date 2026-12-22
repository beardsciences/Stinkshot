//! SQLite-backed implementation of `History`: items, search, stars and thumbnails. Opening
//! and repairing the index is in `index`, syncing it with the folder in `rescan`, deleting
//! old captures in `retention`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, bail};
use chrono::{DateTime, Local, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{ItemId, ItemKind, ItemMeta, NewItem, Query, Stats};

mod index;
mod rescan;
mod retention;
#[cfg(test)]
mod tests;

pub use rescan::Rescan;

const META_DIR: &str = ".stinkshot";
const THUMBS_DIR: &str = "thumbs";
const COLS: &str = "id, path, kind, created, width, height, app, window_title, starred, \
                    ocr_text, bytes, mode, modified";

/// Answered from the index `items_totals` alone, so it stays quick with many captures.
const STATS_SQL: &str = "SELECT COUNT(*), COALESCE(SUM(starred),0), \
                         COALESCE(SUM(kind IN (1,2)),0), COALESCE(SUM(bytes),0) FROM items";

/// The captures whose text has not been read, newest first, by the index `items_unread`.
fn unread_sql() -> String {
    format!(
        "SELECT {COLS} FROM items WHERE kind = 0 AND ocr_text IS NULL \
         ORDER BY created DESC, id DESC LIMIT ?1"
    )
}

/// The names of the files some rows stand for, kept in a file beside the index so that this
/// part of it survives a rebuild.
#[derive(Clone, Copy)]
struct NameList {
    file: &'static str,
    /// The condition the rows meet.
    rows: &'static str,
}

const STARRED: NameList = NameList {
    file: "starred.json",
    rows: "starred = 1",
};
/// Files this app did not make. They can have an edit sidecar too.
const EXTERNAL: NameList = NameList {
    file: "external.json",
    rows: "mode = 'external'",
};

pub struct History {
    folder: PathBuf,
    conn: Mutex<Connection>,
    /// The index was rebuilt after damage: the next `rescan` takes the files that have an
    /// edit sidecar and are not in the `EXTERNAL` list back as this app's captures instead of
    /// marking them `EXTERNAL_MODE`. Everything else stays external: retention must not
    /// delete a picture it cannot prove this app made.
    adopt: std::sync::atomic::AtomicBool,
}

/// `mode` of a file `rescan` found in the folder that this app did not index itself. The
/// folder may be one the user shares with other things (Pictures, Desktop), so retention
/// never deletes these.
pub const EXTERNAL_MODE: &str = "external";

fn kind_to_i(k: ItemKind) -> i64 {
    match k {
        ItemKind::Image => 0,
        ItemKind::Video => 1,
        ItemKind::Gif => 2,
    }
}

fn kind_from_i(i: i64) -> ItemKind {
    match i {
        1 => ItemKind::Video,
        2 => ItemKind::Gif,
        _ => ItemKind::Image,
    }
}

/// Kind by file extension; None for files the history does not track.
fn kind_for_path(path: &Path) -> Option<ItemKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => Some(ItemKind::Image),
        "mp4" => Some(ItemKind::Video),
        "gif" => Some(ItemKind::Gif),
        _ => None,
    }
}

/// Pixel size from the image header only (no full decode). (0, 0) when unreadable.
fn read_dimensions(path: &Path) -> (u32, u32) {
    let r = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(anyhow::Error::from)
        .and_then(|r| r.into_dimensions().map_err(anyhow::Error::from));
    match r {
        Ok(d) => d,
        Err(e) => {
            let ext = path.extension().unwrap_or_default().display();
            log::debug!("history: no dimensions for a .{ext} file: {e}");
            gif_header_dimensions(path).unwrap_or((0, 0))
        }
    }
}

/// Logical screen size straight from a GIF header, for files the decoder rejects.
fn gif_header_dimensions(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut buf = [0u8; 10];
    std::fs::File::open(path).ok()?.read_exact(&mut buf).ok()?;
    if &buf[..4] != b"GIF8" {
        return None;
    }
    Some((
        u32::from(u16::from_le_bytes([buf[6], buf[7]])),
        u32::from(u16::from_le_bytes([buf[8], buf[9]])),
    ))
}

fn file_created_ms(md: &std::fs::Metadata) -> i64 {
    md.created()
        .or_else(|_| md.modified())
        .map(|t| DateTime::<Local>::from(t).timestamp_millis())
        .unwrap_or_else(|_| Local::now().timestamp_millis())
}

/// When the file was last written, in ms.
fn file_modified_ms(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .map(|t| DateTime::<Local>::from(t).timestamp_millis())
        .unwrap_or(0)
}

fn from_ms(ms: i64) -> DateTime<Local> {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Local::now)
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn row_to_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<ItemMeta> {
    Ok(ItemMeta {
        id: r.get(0)?,
        path: PathBuf::from(r.get::<_, String>(1)?),
        kind: kind_from_i(r.get(2)?),
        created: from_ms(r.get(3)?),
        width: r.get::<_, i64>(4)?.max(0) as u32,
        height: r.get::<_, i64>(5)?.max(0) as u32,
        app: r.get(6)?,
        window_title: r.get(7)?,
        starred: r.get::<_, i64>(8)? != 0,
        ocr_text: r.get(9)?,
        bytes: r.get::<_, i64>(10)?.max(0) as u64,
        mode: r.get(11)?,
        modified: r.get(12)?,
    })
}

/// Turn user text into a safe FTS5 expression: every word quoted (so operators and
/// punctuation are inert), AND-ed, with a prefix match on the last word. None if the text
/// has no searchable word.
fn fts_expression(text: &str) -> Option<String> {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let last = words.len().checked_sub(1)?;
    let parts: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            if i == last {
                format!("\"{w}\"*")
            } else {
                format!("\"{w}\"")
            }
        })
        .collect();
    Some(parts.join(" "))
}

fn write_png_atomic(dest: &Path, img: &image::RgbaImage) -> anyhow::Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = dest.with_extension("png.tmp");
    img.save_with_format(&tmp, image::ImageFormat::Png)
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, dest).with_context(|| format!("replace {}", dest.display()))?;
    Ok(())
}

impl History {
    /// Writes a name list, best effort.
    fn sync_names(&self, list: NameList) {
        let names: Vec<String> = {
            let conn = self.lock();
            let sql = format!("SELECT path FROM items WHERE {}", list.rows);
            let Ok(mut stmt) = conn.prepare(&sql) else {
                return;
            };
            let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
                return;
            };
            rows.flatten()
                .map(|p| file_name_of(Path::new(&p)).to_lowercase())
                .collect()
        };
        let path = self.folder.join(META_DIR).join(list.file);
        let result = serde_json::to_vec(&names)
            .map_err(anyhow::Error::from)
            .and_then(|json| {
                let tmp = path.with_extension("json.tmp");
                std::fs::write(&tmp, json)?;
                std::fs::rename(&tmp, &path)?;
                Ok(())
            });
        if let Err(e) = result {
            log::warn!("history: could not write {}: {e:#}", list.file);
        }
    }

    /// The names in a list, in lower case.
    fn saved_names(&self, list: NameList) -> HashSet<String> {
        let path = self.folder.join(META_DIR).join(list.file);
        std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn thumb_path(&self, id: ItemId) -> PathBuf {
        self.folder
            .join(META_DIR)
            .join(THUMBS_DIR)
            .join(format!("{id}.png"))
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// True when `path` is a file directly in this history folder. The index stores
    /// absolute paths, so an index copied or moved from elsewhere (or a damaged one) can
    /// name files in another folder; those rows are never handed out, deleted or opened.
    /// A name with a wildcard is refused too: the shell would expand it when recycling. So is
    /// any file that is not an image, video or GIF by its extension: Open hands the path to
    /// the shell, which would run an `.exe`, `.lnk` or script a damaged index named.
    pub fn owns(&self, path: &Path) -> bool {
        let same = |a: &Path, b: &Path| {
            let key = |p: &Path| -> Vec<String> {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                    .collect()
            };
            key(a) == key(b)
        };
        let name = file_name_of(path);
        !name.is_empty()
            && !name.contains(['*', '?'])
            && kind_for_path(path).is_some()
            && path.parent().is_some_and(|dir| same(dir, &self.folder))
    }

    /// Moves the write-ahead log into the index file and empties it, best effort, so what
    /// was just deleted is not left readable in the log.
    fn checkpoint(&self) {
        if let Err(e) = self.lock().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
            log::debug!("history: checkpoint: {e}");
        }
    }

    /// Index a file already written into the folder. Fills bytes/created from the file.
    /// Adding a path that is already indexed refreshes that row and returns its id.
    pub fn add(&self, item: NewItem) -> anyhow::Result<ItemId> {
        let md = std::fs::metadata(&item.path)
            .with_context(|| format!("stat {}", item.path.display()))?;
        let kind = item
            .kind
            .or_else(|| kind_for_path(&item.path))
            .unwrap_or(ItemKind::Image);
        let (mut w, mut h) = (item.width, item.height);
        if (w == 0 || h == 0) && kind != ItemKind::Video {
            (w, h) = read_dimensions(&item.path);
        }
        let path = item.path.to_string_lossy().into_owned();
        let name = file_name_of(&item.path);
        let (created, modified) = (file_created_ms(&md), file_modified_ms(&md));
        let bytes = md.len() as i64;
        let conn = self.lock();
        let existing: Option<(ItemId, bool)> = conn
            .query_row(
                "SELECT id, starred FROM items WHERE path = ?1",
                [&path],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        if let Some((id, was_starred)) = existing {
            // A new capture under a name the index still knew: nothing of the old one
            // carries over. The time is the last write, because Windows gives a file
            // recreated under a recently deleted name the old creation time.
            let written = if modified != 0 { modified } else { created };
            conn.execute(
                "UPDATE items SET kind=?2, width=?3, height=?4, app=?5, window_title=?6, \
                 mode=?7, bytes=?8, name=?9, ocr_text=NULL, created=?10, modified=?11, \
                 starred=0 WHERE id=?1",
                params![
                    id,
                    kind_to_i(kind),
                    w,
                    h,
                    item.app,
                    item.window_title,
                    item.mode,
                    bytes,
                    name,
                    written,
                    modified
                ],
            )?;
            drop(conn);
            self.checkpoint();
            let _ = std::fs::remove_file(self.thumb_path(id));
            if was_starred {
                self.sync_names(STARRED);
            }
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO items (path, name, kind, created, width, height, app, window_title, \
             bytes, mode, modified) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                path,
                name,
                kind_to_i(kind),
                created,
                w,
                h,
                item.app,
                item.window_title,
                bytes,
                item.mode,
                modified
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get(&self, id: ItemId) -> anyhow::Result<Option<ItemMeta>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                &format!("SELECT {COLS} FROM items WHERE id = ?1"),
                [id],
                row_to_meta,
            )
            .optional()?
            .filter(|m| self.owns(&m.path)))
    }

    pub fn find_by_path(&self, path: &Path) -> anyhow::Result<Option<ItemMeta>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                &format!("SELECT {COLS} FROM items WHERE path = ?1"),
                [path.to_string_lossy().as_ref()],
                row_to_meta,
            )
            .optional()?
            .filter(|m| self.owns(&m.path)))
    }

    pub fn query(&self, q: &Query) -> anyhow::Result<Vec<ItemMeta>> {
        let mut sql = format!("SELECT {COLS} FROM items WHERE 1=1");
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(expr) = q.text.as_deref().and_then(fts_expression) {
            sql.push_str(" AND id IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?)");
            args.push(expr.into());
        }
        if let Some(app) = &q.app {
            sql.push_str(" AND app = ? COLLATE NOCASE");
            args.push(app.clone().into());
        }
        if let Some(k) = q.kind {
            sql.push_str(" AND kind = ?");
            args.push(kind_to_i(k).into());
        }
        if q.starred_only {
            sql.push_str(" AND starred = 1");
        }
        if let Some(since) = q.since {
            sql.push_str(" AND created >= ?");
            args.push(since.timestamp_millis().into());
        }
        sql.push_str(" ORDER BY created DESC, id DESC");
        if q.limit > 0 {
            sql.push_str(" LIMIT ? OFFSET ?");
            args.push((q.limit as i64).into());
            args.push((q.offset as i64).into());
        } else if q.offset > 0 {
            sql.push_str(" LIMIT -1 OFFSET ?");
            args.push((q.offset as i64).into());
        }
        let conn = self.lock();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_meta)?;
        let mut items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        items.retain(|m| self.owns(&m.path));
        Ok(items)
    }

    /// Distinct apps with item counts, most frequent first. Items without an app are
    /// not listed.
    pub fn apps(&self) -> anyhow::Result<Vec<(String, u64)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT app, COUNT(*) AS n FROM items WHERE app <> '' \
             GROUP BY app COLLATE NOCASE ORDER BY n DESC, app COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// `recordings` counts videos and GIFs.
    pub fn stats(&self) -> anyhow::Result<Stats> {
        let conn = self.lock();
        Ok(conn.query_row(STATS_SQL, [], |r| {
            Ok(Stats {
                count: r.get::<_, i64>(0)? as u64,
                starred: r.get::<_, i64>(1)? as u64,
                recordings: r.get::<_, i64>(2)? as u64,
                bytes: r.get::<_, i64>(3)? as u64,
            })
        })?)
    }

    pub fn set_starred(&self, id: ItemId, starred: bool) -> anyhow::Result<()> {
        self.set_starred_many(&[id], starred)
    }

    /// Stars (or unstars) several items in one transaction; the star file is written once.
    pub fn set_starred_many(&self, ids: &[ItemId], starred: bool) -> anyhow::Result<()> {
        {
            let mut conn = self.lock();
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare("UPDATE items SET starred = ?2 WHERE id = ?1")?;
                for id in ids {
                    stmt.execute(params![id, starred])?;
                }
            }
            tx.commit()?;
        }
        self.sync_names(STARRED);
        Ok(())
    }

    /// Keeps the text read from the file of `item`. Not when the file was saved again since
    /// `item` was queried (false): what was redacted meanwhile must not stay searchable, and
    /// the item is still pending.
    pub fn set_ocr_text(&self, item: &ItemMeta, text: &str) -> anyhow::Result<bool> {
        let n = self.lock().execute(
            "UPDATE items SET ocr_text = ?2 WHERE id = ?1 AND modified = ?3",
            params![item.id, text, item.modified],
        )?;
        Ok(n > 0)
    }

    /// File was re-saved (re-edit): refresh size/dimensions, clear OCR text so it re-indexes.
    pub fn touch(&self, id: ItemId, width: u32, height: u32) -> anyhow::Result<()> {
        let Some(item) = self.get(id)? else {
            bail!("history item {id} not found");
        };
        let md = std::fs::metadata(&item.path)
            .with_context(|| format!("stat {}", item.path.display()))?;
        self.lock().execute(
            "UPDATE items SET width=?2, height=?3, bytes=?4, modified=?5, ocr_text=NULL \
             WHERE id=?1",
            params![id, width, height, md.len() as i64, file_modified_ms(&md)],
        )?;
        // The old text is not left readable in the log either.
        self.checkpoint();
        let _ = std::fs::remove_file(self.thumb_path(id));
        if item.mode == EXTERNAL_MODE {
            // It may have edits now, by which a rebuilt index would take it for a capture.
            self.sync_names(EXTERNAL);
        }
        Ok(())
    }

    /// The file was re-compressed losslessly (same pixels, fewer bytes): refresh only its
    /// size. OCR text and the thumbnail stay valid.
    pub fn refresh_bytes(&self, id: ItemId) -> anyhow::Result<()> {
        let Some(item) = self.get(id)? else {
            bail!("history item {id} not found");
        };
        let md = std::fs::metadata(&item.path)
            .with_context(|| format!("stat {}", item.path.display()))?;
        self.lock().execute(
            "UPDATE items SET bytes=?2, modified=?3 WHERE id=?1",
            params![id, md.len() as i64, file_modified_ms(&md)],
        )?;
        Ok(())
    }

    /// Images with ocr_text NULL, newest first. `limit` 0 = no limit.
    pub fn pending_ocr(&self, limit: usize) -> anyhow::Result<Vec<ItemMeta>> {
        let lim: i64 = if limit == 0 { -1 } else { limit as i64 };
        let conn = self.lock();
        let mut stmt = conn.prepare(&unread_sql())?;
        let rows = stmt.query_map([lim], row_to_meta)?;
        let mut items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        items.retain(|m| self.owns(&m.path));
        Ok(items)
    }

    /// Removes the re-edit sidecar and thumbnail for a file, best effort.
    fn remove_artifacts(&self, id: ItemId, path: &Path) {
        let _ = std::fs::remove_file(self.thumb_path(id));
        if !self.owns(path) {
            // Its sidecars, if any, are in a folder that is not this history's.
            return;
        }
        // The sidecar layout belongs to core; a failure there must not block deletion.
        let r = std::panic::catch_unwind(|| stinkshot_core::annotate::delete_editable(path));
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log::warn!("history: delete sidecar for {id}: {e:#}"),
            Err(_) => log::warn!("history: delete sidecar for {id} panicked"),
        }
    }

    /// Deletes the file, its re-edit sidecar, thumbnail and index row. A row whose path is
    /// not a file of this folder (see `owns`) is left alone.
    pub fn delete(&self, id: ItemId) -> anyhow::Result<()> {
        self.delete_many(&[id])
    }

    /// `delete` for several items, with one checkpoint and one write of the star file. An
    /// item that fails is kept and the rest still go; the error is the first one.
    pub fn delete_many(&self, ids: &[ItemId]) -> anyhow::Result<()> {
        let mut first_err = None;
        let mut had_star = false;
        for &id in ids {
            let done = self.get(id).and_then(|item| match item {
                Some(item) => self.remove(&item).map(|()| item.starred),
                None => Ok(false),
            });
            match done {
                Ok(starred) => had_star |= starred,
                Err(e) => {
                    log::warn!("history: could not delete {id}: {e:#}");
                    first_err.get_or_insert(e);
                }
            }
        }
        if had_star {
            self.sync_names(STARRED);
        }
        self.checkpoint();
        first_err.map_or(Ok(()), Err)
    }

    /// The file, its artifacts and the row. The star file and the checkpoint are up to the
    /// caller.
    fn remove(&self, item: &ItemMeta) -> anyhow::Result<()> {
        match std::fs::remove_file(&item.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("delete {}", item.path.display()));
            }
        }
        self.remove_artifacts(item.id, &item.path);
        self.lock()
            .execute("DELETE FROM items WHERE id = ?1", [item.id])?;
        Ok(())
    }

    /// The thumbnail already on disk, if any. Never makes one, so it is safe on the UI
    /// thread.
    pub fn cached_thumbnail(&self, id: ItemId) -> Option<PathBuf> {
        let thumb = self.thumb_path(id);
        thumb.exists().then_some(thumb)
    }

    /// Cached thumbnail path (generate on first request; videos: None unless cached by
    /// `store_thumbnail`). `max_size` is the longest edge in pixels; a picture taller than
    /// wide is cut to its top (`Rgba::card_thumbnail`). An existing cached thumbnail at least
    /// that wide (or as wide as the source) is reused, and one older than the source file is
    /// regenerated.
    pub fn thumbnail(&self, id: ItemId, max_size: u32) -> anyhow::Result<Option<PathBuf>> {
        let Some(item) = self.get(id)? else {
            return Ok(None);
        };
        let thumb = self.thumb_path(id);
        let cached_dims = thumb.exists().then(|| read_dimensions(&thumb));
        if item.kind == ItemKind::Video {
            return Ok(cached_dims.map(|_| thumb));
        }
        let max_size = max_size.clamp(1, 4096);
        let src_md = std::fs::metadata(&item.path)
            .with_context(|| format!("stat {}", item.path.display()))?;
        if let Some((cw, _)) = cached_dims {
            let fresh = match (
                std::fs::metadata(&thumb).and_then(|m| m.modified()),
                src_md.modified(),
            ) {
                (Ok(t), Ok(s)) => t >= s,
                _ => false,
            };
            let (sw, _) = read_dimensions(&item.path);
            if fresh && cw >= max_size.min(sw) {
                return Ok(Some(thumb));
            }
        }
        let mut reader = image::ImageReader::open(&item.path)
            .and_then(|r| r.with_guessed_format())
            .with_context(|| format!("open {}", item.path.display()))?;
        // A long scrolling capture is larger than the decoder's default allowance.
        reader.limits(stinkshot_core::image::decode_limits());
        let img = reader
            .decode()
            .with_context(|| format!("decode {}", item.path.display()))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        let small =
            stinkshot_core::Rgba::from_raw(w, h, img.into_raw()).card_thumbnail(max_size, max_size);
        self.store_thumbnail(id, &small)?;
        Ok(Some(thumb))
    }

    pub fn store_thumbnail(&self, id: ItemId, thumb: &stinkshot_core::Rgba) -> anyhow::Result<()> {
        let img = image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.data.clone())
            .context("thumbnail buffer does not match its dimensions")?;
        write_png_atomic(&self.thumb_path(id), &img)
    }
}
