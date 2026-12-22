//! Deleting old captures: the age limit and the size cap from Settings > History.

use super::*;

impl History {
    /// Remove non-starred items older than `keep_days` (0 = no age limit), then oldest
    /// non-starred until total bytes <= `max_bytes` (0 = no cap). Returns removed count.
    /// The byte total includes starred items, which are never removed. Files this app did
    /// not create (`EXTERNAL_MODE`) are neither removed nor counted: the cap is on what
    /// Stinkshot keeps, and a total it cannot bring down would cost every own capture.
    /// What `guard` returns is held around each deletion, not for the whole pass, which can
    /// take long on a big or slow folder.
    pub fn apply_retention<G>(
        &self,
        keep_days: u32,
        max_bytes: u64,
        guard: impl Fn() -> G,
    ) -> anyhow::Result<u32> {
        let (removed, _) = self.retain(keep_days, max_bytes, |id| {
            let _held = guard();
            self.expire(id).unwrap_or_else(|e| {
                log::warn!("history: retention could not delete {id}: {e:#}");
                false
            })
        })?;
        if removed > 0 {
            self.checkpoint();
        }
        Ok(removed)
    }

    /// What `apply_retention(keep_days, max_bytes)` would remove right now, without removing
    /// anything: `(items, bytes freed)`. Stats files like it does, so call it from a worker
    /// thread.
    pub fn retention_preview(&self, keep_days: u32, max_bytes: u64) -> anyhow::Result<(u32, u64)> {
        let (count, freed) = self.retain(keep_days, max_bytes, |_| true)?;
        Ok((count, u64::try_from(freed).unwrap_or(0)))
    }

    /// Calls `take` for each item that has to go, oldest first; it says whether the item
    /// went. Returns how many did and the bytes that frees.
    fn retain(
        &self,
        keep_days: u32,
        max_bytes: u64,
        mut take: impl FnMut(ItemId) -> bool,
    ) -> anyhow::Result<(u32, i64)> {
        if keep_days == 0 && max_bytes == 0 {
            return Ok((0, 0));
        }
        let cutoff = (keep_days > 0)
            .then(|| Local::now().timestamp_millis() - i64::from(keep_days) * 86_400_000);
        let rows: Vec<(ItemId, PathBuf, i64, i64, bool)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(
                "SELECT id, path, bytes, created, starred FROM items WHERE mode <> ?1 \
                 ORDER BY created ASC, id ASC",
            )?;
            let rows = stmt.query_map([EXTERNAL_MODE], |r| {
                Ok((
                    r.get(0)?,
                    PathBuf::from(r.get::<_, String>(1)?),
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let (mut count, mut freed, mut total) = (0u32, 0i64, 0i64);
        let mut rest: Vec<(ItemId, i64)> = Vec::new();
        for (id, path, bytes, created, starred) in rows {
            let old = !starred && cutoff.is_some_and(|c| created < c);
            if !self.owns(&path) || (!old && max_bytes == 0) {
                continue;
            }
            let size = self.disk_size(id, &path, bytes);
            if old && take(id) {
                count += 1;
                freed = freed.saturating_add(size);
                continue;
            }
            total = total.saturating_add(size);
            if !starred && !old {
                rest.push((id, size));
            }
        }
        let cap = i64::try_from(max_bytes).unwrap_or(i64::MAX);
        for (id, size) in rest {
            if max_bytes == 0 || total <= cap {
                break;
            }
            if take(id) {
                count += 1;
                freed = freed.saturating_add(size);
                total -= size;
            }
        }
        Ok((count, freed))
    }

    /// Deletes an item whose time has come, unless it was starred since the pass began.
    fn expire(&self, id: ItemId) -> anyhow::Result<bool> {
        match self.get(id)? {
            Some(item) if !item.starred => self.remove(&item).map(|()| true),
            _ => Ok(false),
        }
    }

    /// Bytes a row really occupies: the file plus its re-edit sidecars and thumbnail.
    fn disk_size(&self, id: ItemId, path: &Path, bytes: i64) -> i64 {
        let side: u64 = stinkshot_core::annotate::editable_files(path)
            .iter()
            .chain(std::iter::once(&self.thumb_path(id)))
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        bytes.saturating_add(i64::try_from(side).unwrap_or(i64::MAX))
    }
}
