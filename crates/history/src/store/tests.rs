use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "stinkshot-history-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
    let p = dir.join(name);
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, 7, 255])
    });
    img.save(&p).unwrap();
    p
}

fn new_item(path: PathBuf, app: &str, title: &str) -> NewItem {
    NewItem {
        path,
        app: app.into(),
        window_title: title.into(),
        mode: "region".into(),
        ..Default::default()
    }
}

fn text_query(t: &str) -> Query {
    Query {
        text: Some(t.into()),
        ..Default::default()
    }
}

fn set_text(h: &History, id: ItemId, text: &str) -> anyhow::Result<bool> {
    h.set_ocr_text(&h.get(id)?.unwrap(), text)
}

fn added_removed(h: &History) -> (u32, u32) {
    let r = h.rescan().unwrap();
    (r.added, r.removed)
}

fn set_created(h: &History, id: ItemId, ms: i64) {
    h.lock()
        .execute("UPDATE items SET created=?2 WHERE id=?1", params![id, ms])
        .unwrap();
}

#[test]
fn history_is_send_sync() {
    fn assert_ss<T: Send + Sync>() {}
    assert_ss::<History>();
}

#[test]
fn open_sets_wal_and_version() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let conn = h.lock();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let v: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, index::SCHEMA_VERSION);
    drop(conn);
    assert!(t.0.join(".stinkshot").join("index.sqlite").exists());
}

#[test]
fn reopen_keeps_data_and_newer_schema_rejected() {
    let t = Tmp::new();
    let id = {
        let h = History::open(&t.0).unwrap();
        let p = write_png(&t.0, "a.png", 4, 3);
        h.add(new_item(p, "x", "y")).unwrap()
    };
    {
        let h = History::open(&t.0).unwrap();
        assert!(h.get(id).unwrap().is_some());
        h.lock().pragma_update(None, "user_version", 99).unwrap();
    }
    assert!(History::open(&t.0).is_err());
}

#[test]
fn corrupt_index_is_rebuilt() {
    let t = Tmp::new();
    std::fs::create_dir_all(t.0.join(".stinkshot")).unwrap();
    std::fs::write(
        t.0.join(".stinkshot").join("index.sqlite"),
        vec![0x42u8; 4096],
    )
    .unwrap();
    write_png(&t.0, "a.png", 4, 3);
    let h = History::open(&t.0).unwrap();
    let aside = t.0.join(".stinkshot").join("index.sqlite.corrupt");
    assert!(aside.exists());
    assert_eq!(added_removed(&h), (1, 0));
    assert!(!aside.exists(), "its text does not stay around");
}

#[test]
fn add_get_find() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "shot.png", 20, 10);
    let id = h
        .add(new_item(p.clone(), "firefox", "Invoice - Mozilla"))
        .unwrap();
    let m = h.get(id).unwrap().unwrap();
    assert_eq!((m.width, m.height), (20, 10));
    assert_eq!(m.kind, ItemKind::Image);
    assert_eq!(m.app, "firefox");
    assert_eq!(m.mode, "region");
    assert_eq!(m.bytes, std::fs::metadata(&p).unwrap().len());
    assert_eq!(m.ocr_text, None);
    assert!(!m.starred);
    assert_eq!(h.find_by_path(&p).unwrap().unwrap().id, id);
    assert!(h.find_by_path(&t.0.join("nope.png")).unwrap().is_none());
    // `path` is COLLATE NOCASE: the default folder's spelling changed once.
    let upper = PathBuf::from(p.to_string_lossy().to_uppercase());
    assert_eq!(h.find_by_path(&upper).unwrap().unwrap().id, id);
    assert!(h.get(9999).unwrap().is_none());
    let id2 = h.add(new_item(p, "chrome", "other")).unwrap();
    assert_eq!(id, id2);
    assert_eq!(h.get(id).unwrap().unwrap().app, "chrome");
    assert_eq!(h.stats().unwrap().count, 1);
    assert!(h.add(new_item(t.0.join("missing.png"), "", "")).is_err());
}

#[test]
fn kind_inference_on_add() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let v = t.0.join("clip.mp4");
    std::fs::write(&v, b"not really video").unwrap();
    let id = h.add(new_item(v, "", "")).unwrap();
    assert_eq!(h.get(id).unwrap().unwrap().kind, ItemKind::Video);
    assert_eq!(h.pending_ocr(10).unwrap().len(), 0);
}

#[test]
fn fts_search_and_prefix() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let a = h
        .add(new_item(
            write_png(&t.0, "a.png", 4, 4),
            "excel",
            "Quarterly report",
        ))
        .unwrap();
    let b = h
        .add(new_item(write_png(&t.0, "b.png", 4, 4), "firefox", "Mail"))
        .unwrap();
    set_text(&h, b, "Please find the invoice number 12345 attached").unwrap();
    let ids = |q: &str| -> Vec<ItemId> {
        h.query(&text_query(q))
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect()
    };
    assert_eq!(ids("invo"), vec![b]);
    assert_eq!(ids("invoice 123"), vec![b]);
    assert_eq!(ids("invoice zzz"), Vec::<ItemId>::new());
    assert_eq!(ids("quart"), vec![a]);
    assert_eq!(ids("EXCEL"), vec![a]);
    assert_eq!(ids("b.png"), vec![b]);
    set_text(&h, b, "completely different").unwrap();
    assert!(ids("invoice").is_empty());
    assert_eq!(ids("differ"), vec![b]);
    h.delete(b).unwrap();
    assert!(ids("differ").is_empty());
}

#[test]
fn hostile_search_text_is_safe() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let id = h
        .add(new_item(
            write_png(&t.0, "a.png", 4, 4),
            "app",
            "say \"hello\" world",
        ))
        .unwrap();
    for q in [
        "\"",
        "\"\"",
        "AND",
        "OR",
        "NOT",
        "NEAR(",
        "*",
        "a*",
        "(",
        ")",
        "-",
        "x:y",
        "title:hello",
        "' OR 1=1 --",
        "hello\" OR \"",
        "^hello",
        "\u{0}",
        "   ",
        "!!!",
    ] {
        let r = h.query(&text_query(q));
        assert!(r.is_ok(), "query {q:?} failed: {:?}", r.err());
    }
    assert_eq!(h.query(&text_query("\"hello\" wor")).unwrap()[0].id, id);
    assert_eq!(h.query(&text_query("!!!")).unwrap().len(), 1);
    assert!(h.query(&text_query("app:nothing")).unwrap().is_empty());
}

#[test]
fn filters_order_and_paging() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let mut ids = Vec::new();
    for i in 0..5 {
        let app = if i % 2 == 0 { "firefox" } else { "code" };
        let id = h
            .add(new_item(
                write_png(&t.0, &format!("{i}.png"), 4, 4),
                app,
                "",
            ))
            .unwrap();
        set_created(&h, id, 1_000_000 + i64::from(i) * 1000);
        ids.push(id);
    }
    let g = t.0.join("anim.gif");
    std::fs::write(&g, b"GIF89a\x04\x00\x03\x00").unwrap();
    let gid = h.add(new_item(g, "firefox", "")).unwrap();
    set_created(&h, gid, 500);
    h.set_starred(ids[1], true).unwrap();

    let all = h.query(&Query::default()).unwrap();
    assert_eq!(all.len(), 6);
    assert_eq!(all[0].id, ids[4]);
    assert_eq!(all[5].id, gid);

    let page = h
        .query(&Query {
            limit: 2,
            offset: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        page.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![ids[3], ids[2]]
    );
    let tail = h
        .query(&Query {
            offset: 4,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tail.len(), 2);

    let ff = h
        .query(&Query {
            app: Some("FireFox".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ff.len(), 4);
    let gifs = h
        .query(&Query {
            kind: Some(ItemKind::Gif),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(gifs.len(), 1);
    let st = h
        .query(&Query {
            starred_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].id, ids[1]);
    let since = h
        .query(&Query {
            since: Some(from_ms(1_002_000)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(since.len(), 3);
    let combo = h
        .query(&Query {
            app: Some("firefox".into()),
            since: Some(from_ms(1_002_000)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(combo.len(), 2);
    set_text(&h, ids[0], "needle").unwrap();
    let both = h
        .query(&Query {
            text: Some("needle".into()),
            app: Some("code".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(both.is_empty());
}

#[test]
fn apps_and_stats() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    for (i, app) in ["a", "b", "b", "", "c", "b", "a"].iter().enumerate() {
        h.add(new_item(
            write_png(&t.0, &format!("{i}.png"), 4, 4),
            app,
            "",
        ))
        .unwrap();
    }
    let v = t.0.join("v.mp4");
    std::fs::write(&v, b"12345").unwrap();
    let vid = h.add(new_item(v, "b", "")).unwrap();
    h.set_starred(vid, true).unwrap();
    assert_eq!(
        h.apps().unwrap(),
        vec![("b".into(), 4), ("a".into(), 2), ("c".into(), 1)]
    );
    let s = h.stats().unwrap();
    assert_eq!((s.count, s.starred, s.recordings), (8, 1, 1));
    assert!(s.bytes > 5);
    let empty = Tmp::new();
    assert_eq!(
        Stats::default(),
        History::open(&empty.0).unwrap().stats().unwrap()
    );
}

#[test]
fn many_items_star_and_delete_together() {
    let tmp = Tmp::new();
    let h = History::open(&tmp.0).unwrap();
    let ids: Vec<ItemId> = (0..12)
        .map(|i| {
            let p = write_png(&tmp.0, &format!("m{i}.png"), 8, 8);
            h.add(new_item(p, "a", "t")).unwrap()
        })
        .collect();
    let starred = || {
        let q = Query {
            starred_only: true,
            ..Default::default()
        };
        h.query(&q).unwrap().len()
    };
    let mirrored = || {
        std::fs::read_to_string(tmp.0.join(".stinkshot").join(STARRED.file))
            .unwrap()
            .matches(".png")
            .count()
    };
    h.set_starred_many(&ids[..10], true).unwrap();
    assert_eq!((starred(), mirrored()), (10, 10));
    h.set_starred_many(&ids[..2], false).unwrap();
    assert_eq!((starred(), mirrored()), (8, 8));

    // One that cannot go (its path is a folder now) is kept; the others still go.
    let stuck = h.get(ids[11]).unwrap().unwrap().path;
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir(&stuck).unwrap();
    assert!(h.delete_many(&ids[4..]).is_err());
    assert_eq!(h.stats().unwrap().count, 5);
    assert!(h.get(ids[11]).unwrap().is_some());
    assert!(h.get(ids[10]).unwrap().is_none());
    assert_eq!((starred(), mirrored()), (2, 2));
}

#[test]
fn star_touch_pending_ocr() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "a.png", 4, 4);
    let id = h.add(new_item(p.clone(), "", "")).unwrap();
    h.set_starred(id, true).unwrap();
    assert!(h.get(id).unwrap().unwrap().starred);
    h.set_starred(id, false).unwrap();
    assert!(!h.get(id).unwrap().unwrap().starred);

    assert_eq!(h.pending_ocr(10).unwrap().len(), 1);
    set_text(&h, id, "").unwrap();
    assert_eq!(h.get(id).unwrap().unwrap().ocr_text, Some(String::new()));
    assert!(h.pending_ocr(10).unwrap().is_empty());

    write_png(&t.0, "a.png", 30, 20);
    h.touch(id, 30, 20).unwrap();
    let m = h.get(id).unwrap().unwrap();
    assert_eq!((m.width, m.height), (30, 20));
    assert_eq!(m.ocr_text, None);
    assert_eq!(m.bytes, std::fs::metadata(&p).unwrap().len());
    assert_eq!(h.pending_ocr(10).unwrap().len(), 1);
    assert!(h.touch(777, 1, 1).is_err());
}

#[test]
fn pending_ocr_order_and_limit() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let mut ids = vec![];
    for i in 0..4 {
        let id = h
            .add(new_item(write_png(&t.0, &format!("{i}.png"), 2, 2), "", ""))
            .unwrap();
        set_created(&h, id, 1000 * (i64::from(i) + 1));
        ids.push(id);
    }
    let p = h.pending_ocr(2).unwrap();
    assert_eq!(
        p.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![ids[3], ids[2]]
    );
    assert_eq!(h.pending_ocr(0).unwrap().len(), 4);
}

#[test]
fn delete_removes_everything() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "a.png", 100, 50);
    let id = h.add(new_item(p.clone(), "", "")).unwrap();
    let thumb = h.thumbnail(id, 32).unwrap().unwrap();
    assert!(thumb.exists());
    h.delete(id).unwrap();
    assert!(!p.exists());
    assert!(!thumb.exists());
    assert!(h.get(id).unwrap().is_none());
    h.delete(id).unwrap();
    let p2 = write_png(&t.0, "b.png", 4, 4);
    let id2 = h.add(new_item(p2.clone(), "", "")).unwrap();
    std::fs::remove_file(&p2).unwrap();
    h.delete(id2).unwrap();
    assert!(h.get(id2).unwrap().is_none());
}

fn add_sized(
    h: &History,
    dir: &Path,
    name: &str,
    size: usize,
    created: i64,
    starred: bool,
) -> ItemId {
    let p = dir.join(name);
    std::fs::write(&p, vec![0u8; size]).unwrap();
    let id = h
        .add(NewItem {
            path: p,
            kind: Some(ItemKind::Image),
            width: 1,
            height: 1,
            ..Default::default()
        })
        .unwrap();
    set_created(h, id, created);
    h.set_starred(id, starred).unwrap();
    id
}

#[test]
fn retention_by_age_spares_starred() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let now = Local::now().timestamp_millis();
    let day = 86_400_000;
    let old = add_sized(&h, &t.0, "old.png", 10, now - 40 * day, false);
    let old_star = add_sized(&h, &t.0, "olds.png", 10, now - 400 * day, true);
    let fresh = add_sized(&h, &t.0, "fresh.png", 10, now - 2 * day, false);
    let edge = add_sized(&h, &t.0, "edge.png", 10, now - 29 * day, false);
    assert_eq!(h.apply_retention(0, 0, || ()).unwrap(), 0);
    assert_eq!(h.apply_retention(30, 0, || ()).unwrap(), 1);
    assert!(h.get(old).unwrap().is_none());
    assert!(!t.0.join("old.png").exists());
    assert!(h.get(old_star).unwrap().is_some());
    assert!(h.get(fresh).unwrap().is_some());
    assert!(h.get(edge).unwrap().is_some());
}

#[test]
fn retention_by_size_oldest_first() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let a = add_sized(&h, &t.0, "a.png", 100, 1000, false);
    let b = add_sized(&h, &t.0, "b.png", 100, 2000, true);
    let c = add_sized(&h, &t.0, "c.png", 100, 3000, false);
    let d = add_sized(&h, &t.0, "d.png", 100, 4000, false);
    // 400 total, cap 250: remove a, then c (oldest unstarred) -> 200.
    assert_eq!(h.apply_retention(0, 250, || ()).unwrap(), 2);
    assert!(h.get(a).unwrap().is_none());
    assert!(h.get(c).unwrap().is_none());
    assert!(h.get(b).unwrap().is_some());
    assert!(h.get(d).unwrap().is_some());
    // Cap below what starred items alone use: remove all unstarred, keep starred.
    assert_eq!(h.apply_retention(0, 50, || ()).unwrap(), 1);
    assert!(h.get(d).unwrap().is_none());
    assert!(h.get(b).unwrap().is_some());
    assert_eq!(h.apply_retention(0, 50, || ()).unwrap(), 0);
}

#[test]
fn retention_age_then_size() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let now = Local::now().timestamp_millis();
    let day = 86_400_000;
    add_sized(&h, &t.0, "old.png", 100, now - 90 * day, false);
    let m = add_sized(&h, &t.0, "mid.png", 100, now - 5 * day, false);
    let n = add_sized(&h, &t.0, "new.png", 100, now - day, false);
    assert_eq!(h.apply_retention(30, 150, || ()).unwrap(), 2);
    assert!(h.get(m).unwrap().is_none());
    assert!(h.get(n).unwrap().is_some());
}

#[test]
fn rescan_adds_and_removes() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    write_png(&t.0, "one.png", 12, 8);
    write_png(&t.0, "Two.PNG", 5, 5);
    std::fs::write(t.0.join("clip.mp4"), b"mp4").unwrap();
    std::fs::write(t.0.join("anim.gif"), b"GIF89a\x07\x00\x09\x00\x00\x00\x00").unwrap();
    std::fs::write(t.0.join("notes.txt"), b"x").unwrap();
    std::fs::write(t.0.join(".hidden.png"), b"x").unwrap();
    std::fs::create_dir_all(t.0.join("sub")).unwrap();
    write_png(&t.0.join("sub"), "nested.png", 2, 2);
    write_png(&t.0.join(".stinkshot"), "inside.png", 2, 2);
    assert_eq!(added_removed(&h), (4, 0));
    assert_eq!(added_removed(&h), (0, 0));
    let one = h.find_by_path(&t.0.join("one.png")).unwrap().unwrap();
    assert_eq!((one.width, one.height, one.kind), (12, 8, ItemKind::Image));
    let two = h.find_by_path(&t.0.join("Two.PNG")).unwrap().unwrap();
    assert_eq!(two.kind, ItemKind::Image);
    let clip = h.find_by_path(&t.0.join("clip.mp4")).unwrap().unwrap();
    assert_eq!(clip.kind, ItemKind::Video);
    let gif = h.find_by_path(&t.0.join("anim.gif")).unwrap().unwrap();
    assert_eq!((gif.kind, gif.width, gif.height), (ItemKind::Gif, 7, 9));
    h.set_starred(one.id, true).unwrap();
    h.rescan().unwrap();
    assert!(h.get(one.id).unwrap().unwrap().starred);

    std::fs::remove_file(t.0.join("clip.mp4")).unwrap();
    write_png(&t.0, "three.png", 3, 3);
    assert_eq!(added_removed(&h), (1, 1));
    assert!(h.find_by_path(&t.0.join("clip.mp4")).unwrap().is_none());
    assert_eq!(h.stats().unwrap().count, 4);
}

#[test]
fn thumbnails_generate_cache_and_refresh() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "big.png", 400, 200);
    let id = h.add(new_item(p, "", "")).unwrap();
    let th = h.thumbnail(id, 100).unwrap().unwrap();
    assert_eq!(
        th,
        t.0.join(".stinkshot")
            .join("thumbs")
            .join(format!("{id}.png"))
    );
    assert_eq!(read_dimensions(&th), (100, 50));
    h.thumbnail(id, 200).unwrap().unwrap();
    assert_eq!(read_dimensions(&th), (200, 100));
    h.thumbnail(id, 50).unwrap().unwrap();
    assert_eq!(read_dimensions(&th), (200, 100));
    let small = write_png(&t.0, "small.png", 10, 10);
    let sid = h.add(new_item(small, "", "")).unwrap();
    let st = h.thumbnail(sid, 300).unwrap().unwrap();
    assert_eq!(read_dimensions(&st), (10, 10));
    h.touch(id, 400, 200).unwrap();
    assert!(!th.exists());
    assert!(h.thumbnail(12345, 64).unwrap().is_none());
}

#[test]
fn stars_survive_a_corrupt_index_and_retention_spares_them() {
    let t = Tmp::new();
    let p = write_png(&t.0, "keep.png", 4, 4);
    let other = write_png(&t.0, "other.png", 4, 4);
    // Both were edited in the app, which is what a rebuilt index knows them by.
    give_sidecar(&p);
    give_sidecar(&other);
    {
        let h = History::open(&t.0).unwrap();
        let id = h.add(new_item(p.clone(), "", "")).unwrap();
        h.set_starred(id, true).unwrap();
        h.thumbnail(id, 32).unwrap().unwrap();
    }
    let db = t.0.join(".stinkshot").join("index.sqlite");
    std::fs::write(&db, b"this is not a database at all, not even close").unwrap();
    let h = History::open(&t.0).unwrap();
    assert!(!t.0.join(".stinkshot").join("thumbs").exists());
    assert_eq!(h.rescan().unwrap().added, 2);
    assert!(h.find_by_path(&p).unwrap().unwrap().starred);
    assert!(
        !h.find_by_path(&t.0.join("other.png"))
            .unwrap()
            .unwrap()
            .starred
    );
    // Everything is "old", but the star keeps the file through retention.
    std::thread::sleep(std::time::Duration::from_millis(5));
    h.apply_retention(0, 1, || ()).unwrap();
    assert!(p.exists());
    assert!(!t.0.join("other.png").exists());
}

#[test]
fn retention_spares_files_it_did_not_create() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let own = write_png(&t.0, "own.png", 4, 4);
    h.add(new_item(own.clone(), "", "")).unwrap();
    // Dropped into the folder by something else.
    let photo = write_png(&t.0, "photo.png", 4, 4);
    assert_eq!(added_removed(&h), (1, 0));
    assert_eq!(h.find_by_path(&photo).unwrap().unwrap().mode, EXTERNAL_MODE);
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(h.apply_retention(0, 1, || ()).unwrap(), 1);
    assert!(!own.exists());
    assert!(photo.exists());
}

#[test]
fn an_index_that_cannot_be_opened_is_left_alone() {
    let t = Tmp::new();
    let meta = t.0.join(".stinkshot");
    // Not a damaged file: something that cannot be opened at all.
    std::fs::create_dir_all(meta.join("index.sqlite")).unwrap();
    assert!(History::open(&t.0).is_err());
    assert!(meta.join("index.sqlite").is_dir());
    assert!(!meta.join("index.sqlite.corrupt").exists());
}

#[test]
fn retention_counts_sidecars_and_thumbnails() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let a = write_png(&t.0, "a.png", 40, 40);
    let b = write_png(&t.0, "b.png", 40, 40);
    let ia = h.add(new_item(a.clone(), "", "")).unwrap();
    h.add(new_item(b, "", "")).unwrap();
    let flat = std::fs::metadata(&a).unwrap().len();
    let base = stinkshot_core::Rgba::new(40, 40);
    let mut doc = stinkshot_core::annotate::Doc::new(40, 40);
    doc.add(
        stinkshot_core::annotate::ShapeKind::Line {
            from: stinkshot_core::geom::PtF { x: 0.0, y: 0.0 },
            to: stinkshot_core::geom::PtF { x: 5.0, y: 5.0 },
        },
        stinkshot_core::annotate::Style::default(),
    );
    stinkshot_core::annotate::save_editable(&a, &base, &doc).unwrap();
    // Flat files alone (2 * flat) fit this cap; with a's sidecar they do not.
    let removed = h.apply_retention(0, flat * 2 + 1, || ()).unwrap();
    assert_eq!(removed, 1);
    assert!(h.get(ia).unwrap().is_none());
}

#[test]
fn video_thumbnail_only_when_stored() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let v = t.0.join("v.mp4");
    std::fs::write(&v, b"x").unwrap();
    let id = h.add(new_item(v, "", "")).unwrap();
    assert!(h.thumbnail(id, 64).unwrap().is_none());
    let mut px = stinkshot_core::Rgba::new(8, 6);
    px.data.iter_mut().for_each(|b| *b = 200);
    h.store_thumbnail(id, &px).unwrap();
    let th = h.thumbnail(id, 64).unwrap().unwrap();
    assert_eq!(read_dimensions(&th), (8, 6));
    let bad = stinkshot_core::Rgba {
        width: 4,
        height: 4,
        data: vec![0; 3],
    };
    assert!(h.store_thumbnail(id, &bad).is_err());
}

#[test]
fn fts_expression_shapes() {
    assert_eq!(fts_expression("invo"), Some("\"invo\"*".into()));
    assert_eq!(fts_expression("a b"), Some("\"a\" \"b\"*".into()));
    assert_eq!(
        fts_expression("it's-ok"),
        Some("\"it\" \"s\" \"ok\"*".into())
    );
    assert_eq!(fts_expression("   "), None);
}

#[test]
fn concurrent_use() {
    let t = Tmp::new();
    let h = std::sync::Arc::new(History::open(&t.0).unwrap());
    let mut joins = vec![];
    for i in 0..4 {
        let h = h.clone();
        let dir = t.0.clone();
        joins.push(std::thread::spawn(move || {
            for j in 0..5 {
                let p = write_png(&dir, &format!("t{i}_{j}.png"), 3, 3);
                h.add(new_item(p, "app", "")).unwrap();
                h.query(&Query::default()).unwrap();
            }
        }));
    }
    for j in joins {
        j.join().unwrap();
    }
    assert_eq!(h.stats().unwrap().count, 20);
}

/// An edit sidecar like the app writes for an annotated capture.
fn give_sidecar(path: &Path) {
    let base = stinkshot_core::Rgba::new(4, 4);
    let mut doc = stinkshot_core::annotate::Doc::new(4, 4);
    doc.add(
        stinkshot_core::annotate::ShapeKind::Line {
            from: stinkshot_core::geom::PtF { x: 0.0, y: 0.0 },
            to: stinkshot_core::geom::PtF { x: 3.0, y: 3.0 },
        },
        stinkshot_core::annotate::Style::default(),
    );
    stinkshot_core::annotate::save_editable(path, &base, &doc).unwrap();
}

fn all(h: &History) -> Vec<ItemMeta> {
    h.query(&Query::default()).unwrap()
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

#[test]
fn a_rebuilt_index_does_not_take_over_the_users_own_files() {
    let t = Tmp::new();
    // The folder is shared with other things: a photo and a clip the user put there.
    let photo = write_png(&t.0, "holiday.png", 4, 4);
    let clip = t.0.join("birthday.mp4");
    std::fs::write(&clip, vec![0u8; 5000]).unwrap();
    // And one capture the app made and edited.
    let own = write_png(&t.0, "Stinkshot_1.png", 4, 4);
    give_sidecar(&own);
    std::fs::create_dir_all(t.0.join(".stinkshot")).unwrap();
    std::fs::write(
        t.0.join(".stinkshot").join("index.sqlite"),
        vec![0x42u8; 4096],
    )
    .unwrap();
    let h = History::open(&t.0).unwrap();
    assert_eq!(added_removed(&h), (3, 0));
    assert_eq!(h.find_by_path(&photo).unwrap().unwrap().mode, EXTERNAL_MODE);
    assert_eq!(h.find_by_path(&clip).unwrap().unwrap().mode, EXTERNAL_MODE);
    assert_eq!(h.find_by_path(&own).unwrap().unwrap().mode, "");
    // Everything is years old and far over the cap.
    for m in all(&h) {
        set_created(&h, m.id, 1000);
    }
    assert_eq!(h.apply_retention(1, 1, || ()).unwrap(), 1);
    assert!(photo.exists());
    assert!(clip.exists());
    assert!(!own.exists());
    // A later rescan (files dropped in afterwards) never adopts.
    let later = write_png(&t.0, "later.png", 4, 4);
    give_sidecar(&later);
    h.rescan().unwrap();
    assert_eq!(h.find_by_path(&later).unwrap().unwrap().mode, EXTERNAL_MODE);
}

#[test]
fn the_size_cap_does_not_count_files_it_cannot_remove() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let a = add_sized(&h, &t.0, "a.png", 100, 1000, false);
    let b = add_sized(&h, &t.0, "b.png", 100, 2000, false);
    // Far bigger than the cap, and not this app's.
    std::fs::write(t.0.join("movie.mp4"), vec![0u8; 50_000]).unwrap();
    assert_eq!(added_removed(&h), (1, 0));
    // Own captures use 200 of 250: nothing to do.
    assert_eq!(h.apply_retention(0, 250, || ()).unwrap(), 0);
    assert!(h.get(a).unwrap().is_some());
    assert!(h.get(b).unwrap().is_some());
    // Over the cap on their own: oldest goes, the external file stays.
    assert_eq!(h.apply_retention(0, 150, || ()).unwrap(), 1);
    assert!(h.get(a).unwrap().is_none());
    assert!(h.get(b).unwrap().is_some());
    assert!(t.0.join("movie.mp4").exists());
}

#[test]
fn a_moved_folder_keeps_its_metadata() {
    let outer = Tmp::new();
    let before = outer.0.join("Shots");
    let after = outer.0.join("Screenshots");
    std::fs::create_dir_all(&before).unwrap();
    let id = {
        let h = History::open(&before).unwrap();
        let p = write_png(&before, "a.png", 6, 4);
        let id = h.add(new_item(p, "firefox", "Invoice")).unwrap();
        h.set_starred(id, true).unwrap();
        set_text(&h, id, "total due").unwrap();
        id
    };
    std::fs::rename(&before, &after).unwrap();
    let h = History::open(&after).unwrap();
    // Until the rescan the row names a file that is not in this folder: not handed out.
    assert!(h.get(id).unwrap().is_none());
    assert_eq!(added_removed(&h), (0, 0));
    let m = h.get(id).unwrap().unwrap();
    assert_eq!(m.path, after.join("a.png"));
    assert_eq!(
        (m.app.as_str(), m.mode.as_str(), m.starred),
        ("firefox", "region", true)
    );
    assert_eq!(m.ocr_text.as_deref(), Some("total due"));
    assert_eq!(h.query(&text_query("due")).unwrap().len(), 1);
    assert_eq!(all(&h).len(), 1);
}

#[test]
fn rows_from_another_folder_are_never_deleted_or_handed_out() {
    let outer = Tmp::new();
    let original = outer.0.join("Original");
    let copy = outer.0.join("Copy");
    std::fs::create_dir_all(&original).unwrap();
    let (kept, only_there) = {
        let h = History::open(&original).unwrap();
        let kept = h
            .add(new_item(write_png(&original, "kept.png", 4, 4), "a", ""))
            .unwrap();
        let only = h
            .add(new_item(write_png(&original, "only.png", 4, 4), "b", ""))
            .unwrap();
        for id in [kept, only] {
            set_created(&h, id, 1000);
        }
        (kept, only)
    };
    // The user copies the folder and points the app at the copy; one file did not
    // come along.
    copy_tree(&original, &copy);
    std::fs::remove_file(copy.join("only.png")).unwrap();
    let h = History::open(&copy).unwrap();
    // The copied index still names the files of the original folder.
    assert!(all(&h).is_empty());
    assert!(h.get(kept).unwrap().is_none());
    assert!(h.thumbnail(kept, 32).unwrap().is_none());
    assert!(h.pending_ocr(0).unwrap().is_empty());
    h.delete(kept).unwrap();
    assert_eq!(h.apply_retention(1, 1, || ()).unwrap(), 0);
    assert!(original.join("kept.png").exists());
    assert!(original.join("only.png").exists());
    // The rescan points the row at the file here, and forgets the one that is not.
    assert_eq!(added_removed(&h), (0, 1));
    assert_eq!(h.get(kept).unwrap().unwrap().path, copy.join("kept.png"));
    assert!(h.get(only_there).unwrap().is_none());
    assert_eq!(h.stats().unwrap().count, 1);
    // Now retention works on the copy, and only on the copy.
    assert_eq!(h.apply_retention(1, 0, || ()).unwrap(), 1);
    assert!(!copy.join("kept.png").exists());
    assert!(original.join("kept.png").exists());
    assert!(original.join("only.png").exists());
}

#[test]
fn a_wildcard_path_in_the_index_is_inert() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let real = write_png(&t.0, "real.png", 4, 4);
    let id = h.add(new_item(real.clone(), "", "")).unwrap();
    // A damaged or crafted row: the shell would expand this to every PNG here.
    h.lock()
        .execute(
            "INSERT INTO items (path, name, kind, created) VALUES (?1, '*.png', 0, 1000)",
            [t.0.join("*.png").to_string_lossy().as_ref()],
        )
        .unwrap();
    let bad = h.lock().last_insert_rowid();
    assert!(!h.owns(&t.0.join("*.png")));
    assert!(!h.owns(&t.0.join("wh?t.png")));
    assert!(!h.owns(&t.0.join("sub").join("x.png")));
    assert!(!h.owns(&t.0));
    assert!(h.owns(&PathBuf::from(real.to_string_lossy().to_uppercase())));
    assert!(h.get(bad).unwrap().is_none());
    assert_eq!(all(&h).len(), 1);
    h.delete(bad).unwrap();
    assert_eq!(h.apply_retention(1, 0, || ()).unwrap(), 0);
    assert!(real.exists());
    assert_eq!(added_removed(&h), (0, 1));
    assert!(h.get(id).unwrap().is_some());
    assert_eq!(h.stats().unwrap().count, 1);
}

#[test]
fn a_row_naming_a_program_is_never_handed_out() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    // A damaged or crafted row pointing at a file Open would run.
    let mut ids = Vec::new();
    for name in ["setup.exe", "run.lnk", "x.bat", "a.png.cmd", "noext"] {
        std::fs::write(t.0.join(name), b"x").unwrap();
        h.lock()
            .execute(
                "INSERT INTO items (path, name, kind, created) VALUES (?1, ?2, 0, 1000)",
                params![t.0.join(name).to_string_lossy().as_ref(), name],
            )
            .unwrap();
        ids.push((name, h.lock().last_insert_rowid()));
    }
    for (name, id) in ids {
        assert!(!h.owns(&t.0.join(name)), "{name}");
        assert!(h.get(id).unwrap().is_none(), "{name}");
        assert!(h.find_by_path(&t.0.join(name)).unwrap().is_none());
        h.delete(id).unwrap();
        assert!(t.0.join(name).exists(), "{name} must not be deleted");
    }
    assert!(all(&h).is_empty());
    for ok in ["a.PNG", "b.jpeg", "c.webp", "d.mp4", "e.gif", "f.jpg"] {
        assert!(h.owns(&t.0.join(ok)), "{ok}");
    }
}

#[test]
fn adding_over_a_known_path_starts_the_item_afresh() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "shot.png", 8, 8);
    let id = h.add(new_item(p.clone(), "old", "old title")).unwrap();
    h.set_starred(id, true).unwrap();
    set_created(&h, id, 1000);
    // The file is replaced by a new capture under the same name.
    write_png(&t.0, "shot.png", 10, 6);
    assert_eq!(h.add(new_item(p, "new", "")).unwrap(), id);
    let m = h.get(id).unwrap().unwrap();
    assert!(!m.starred);
    assert!(m.created.timestamp_millis() > Local::now().timestamp_millis() - 60_000);
    assert_eq!((m.width, m.height, m.app.as_str()), (10, 6, "new"));
    assert!(h.saved_names(STARRED).is_empty());
}

#[test]
fn deleted_text_does_not_stay_in_the_index_files() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let on: i64 = h
        .lock()
        .query_row("PRAGMA secure_delete", [], |r| r.get(0))
        .unwrap();
    assert_eq!(on, 1);
    let p = write_png(&t.0, "a.png", 4, 4);
    let id = h
        .add(new_item(p, "bank", "Zyxwvut Account 99887766"))
        .unwrap();
    set_text(&h, id, "qqsecretphraseqq").unwrap();
    h.delete(id).unwrap();
    let meta = t.0.join(".stinkshot");
    let wal = std::fs::metadata(meta.join("index.sqlite-wal")).map(|m| m.len());
    assert_eq!(wal.unwrap_or(0), 0, "log emptied after a delete");
    let db = std::fs::read(meta.join("index.sqlite")).unwrap();
    let has = |needle: &[u8]| db.windows(needle.len()).any(|w| w == needle);
    assert!(!has(b"qqsecretphraseqq"));
    assert!(!has(b"99887766"));
}

#[test]
fn retention_preview_matches_apply_and_deletes_nothing() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let now = Local::now().timestamp_millis();
    let day = 86_400_000;
    add_sized(&h, &t.0, "old.png", 100, now - 90 * day, false);
    add_sized(&h, &t.0, "olds.png", 100, now - 90 * day, true);
    add_sized(&h, &t.0, "mid.png", 100, now - 5 * day, false);
    add_sized(&h, &t.0, "new.png", 100, now - day, false);
    assert_eq!(h.retention_preview(0, 0).unwrap(), (0, 0));
    assert_eq!(h.retention_preview(30, 0).unwrap(), (1, 100));
    // Age removes old; 300 left with a 250 cap: mid goes too (the starred one stays).
    assert_eq!(h.retention_preview(30, 250).unwrap(), (2, 200));
    assert_eq!(h.retention_preview(0, 250).unwrap(), (2, 200));
    assert_eq!(h.stats().unwrap().count, 4);
    assert!(t.0.join("old.png").exists());
    assert_eq!(h.apply_retention(30, 250, || ()).unwrap(), 2);
    assert_eq!(h.retention_preview(30, 250).unwrap(), (0, 0));
}

/// The index as builds up to 0.1.9 made it.
fn old_index(dir: &Path) {
    let h = History::open(dir).unwrap();
    h.lock()
        .execute_batch(
            "DROP INDEX items_totals; DROP INDEX items_unread; \
             ALTER TABLE items DROP COLUMN modified;",
        )
        .unwrap();
}

/// Age every item, so that retention takes all it may.
fn age_all(h: &History) {
    h.lock()
        .execute("UPDATE items SET created = 1000", [])
        .unwrap();
}

#[test]
fn files_an_old_build_indexed_unmarked_are_never_deleted() {
    let t = Tmp::new();
    let own = write_png(&t.0, "Stinkshot_1.png", 4, 4);
    let photo = write_png(&t.0, "holiday.png", 5, 5);
    let edited = write_png(&t.0, "edited.png", 6, 6);
    give_sidecar(&edited);
    old_index(&t.0);
    {
        let db = Connection::open(t.0.join(".stinkshot").join("index.sqlite")).unwrap();
        for (p, mode) in [(&own, "region"), (&photo, ""), (&edited, "")] {
            db.execute(
                "INSERT INTO items (path, name, kind, created, mode) VALUES (?1, 'x', 0, 1000, ?2)",
                params![p.to_string_lossy().as_ref(), mode],
            )
            .unwrap();
        }
    }
    let h = History::open(&t.0).unwrap();
    let mode = |p: &Path| h.find_by_path(p).unwrap().unwrap().mode;
    assert_eq!(mode(&own), "region");
    assert_eq!(mode(&photo), EXTERNAL_MODE);
    assert_eq!(mode(&edited), "");
    assert_eq!(h.apply_retention(1, 0, || ()).unwrap(), 2);
    assert!(photo.exists());
    assert!(!own.exists());
    drop(h);
    // Once: a later start does not look again.
    let h = History::open(&t.0).unwrap();
    assert_eq!(all(&h).len(), 1);
}

#[test]
fn an_older_build_can_still_use_the_index() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    // How 0.1.9 adds a row: it does not know the new column.
    let p = write_png(&t.0, "a.png", 4, 4);
    h.lock()
        .execute(
            "INSERT INTO items (path, name, kind, created, width, height, app, window_title, \
             bytes, mode) VALUES (?1,'a.png',0,1000,4,4,'x','y',?2,'region')",
            params![
                p.to_string_lossy().as_ref(),
                std::fs::metadata(&p).unwrap().len() as i64
            ],
        )
        .unwrap();
    let id = h.find_by_path(&p).unwrap().unwrap().id;
    set_text(&h, id, "words").unwrap();
    assert!(h.rescan().unwrap().is_empty());
    let m = h.get(id).unwrap().unwrap();
    assert_ne!(m.modified, 0);
    assert_eq!(m.ocr_text.as_deref(), Some("words"));
}

#[test]
fn a_renamed_capture_keeps_everything() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "Stinkshot_1.png", 8, 6);
    give_sidecar(&p);
    let id = h.add(new_item(p.clone(), "firefox", "Invoice")).unwrap();
    h.set_starred(id, true).unwrap();
    set_text(&h, id, "total due").unwrap();
    let to = t.0.join("July invoice.png");
    std::fs::rename(&p, &to).unwrap();
    // Something else is new too.
    write_png(&t.0, "other.png", 9, 9);
    let found = h.rescan().unwrap();
    assert_eq!((found.added, found.renamed, found.removed), (1, 1, 0));
    let m = h.get(id).unwrap().unwrap();
    assert_eq!(m.path, to);
    assert_eq!(
        (m.app.as_str(), m.mode.as_str(), m.starred),
        ("firefox", "region", true)
    );
    assert_eq!(h.query(&text_query("due")).unwrap().len(), 1);
    assert_eq!(h.query(&text_query("July")).unwrap().len(), 1);
    assert!(stinkshot_core::annotate::has_editable(&to));
    assert!(stinkshot_core::annotate::editable_files(&p).is_empty());
    assert!(h.saved_names(STARRED).contains("july invoice.png"));
}

#[test]
fn files_that_look_the_same_are_not_guessed_apart() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let (a, b) = (t.0.join("a.png"), t.0.join("b.png"));
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for p in [&a, &b] {
        std::fs::write(p, vec![0u8; 50]).unwrap();
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(when).unwrap();
        h.add(new_item(p.clone(), "app", "")).unwrap();
    }
    std::fs::rename(&a, t.0.join("c.png")).unwrap();
    std::fs::rename(&b, t.0.join("d.png")).unwrap();
    let found = h.rescan().unwrap();
    assert_eq!((found.added, found.renamed, found.removed), (2, 0, 2));
    assert!(all(&h).iter().all(|m| m.mode == EXTERNAL_MODE));
}

#[test]
fn a_file_edited_elsewhere_is_read_again() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "a.png", 8, 6);
    let id = h.add(new_item(p.clone(), "", "")).unwrap();
    set_text(&h, id, "old words").unwrap();
    let thumb = h.thumbnail(id, 64).unwrap().unwrap();
    assert!(h.rescan().unwrap().is_empty());

    // Compressed again: other size, same time and picture.
    let written = std::fs::metadata(&p).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&p).unwrap();
    bytes.extend([0u8; 10]);
    std::fs::write(&p, &bytes).unwrap();
    let f = std::fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(written).unwrap();
    drop(f);
    assert!(h.rescan().unwrap().is_empty());
    let m = h.get(id).unwrap().unwrap();
    assert_eq!(m.bytes, bytes.len() as u64);
    assert!(m.ocr_text.is_some() && thumb.exists());

    // Cropped in Paint.
    write_png(&t.0, "a.png", 5, 4);
    let f = std::fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(written + std::time::Duration::from_secs(9))
        .unwrap();
    drop(f);
    assert_eq!(h.rescan().unwrap().changed, 1);
    let m = h.get(id).unwrap().unwrap();
    assert_eq!((m.width, m.height, m.ocr_text), (5, 4, None));
    assert!(!thumb.exists());
    assert_eq!(h.query(&text_query("old")).unwrap().len(), 0);
}

#[test]
fn text_read_before_an_edit_is_not_kept() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "a.png", 8, 6);
    let id = h.add(new_item(p.clone(), "", "")).unwrap();
    let read = h.pending_ocr(1).unwrap().remove(0);
    // Redacted and saved while the text of the old picture was being read.
    let f = std::fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3))
        .unwrap();
    drop(f);
    h.touch(id, 8, 6).unwrap();
    assert!(!h.set_ocr_text(&read, "secret").unwrap());
    assert_eq!(h.query(&text_query("secret")).unwrap().len(), 0);
    assert_eq!(h.pending_ocr(1).unwrap().len(), 1);
}

#[test]
fn text_of_a_re_edited_capture_leaves_the_files() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let p = write_png(&t.0, "a.png", 8, 6);
    let id = h.add(new_item(p, "", "")).unwrap();
    set_text(&h, id, "qqhiddenphraseqq").unwrap();
    h.touch(id, 8, 6).unwrap();
    let meta = t.0.join(".stinkshot");
    for f in ["index.sqlite", "index.sqlite-wal"] {
        let b = std::fs::read(meta.join(f)).unwrap_or_default();
        let needle = b"qqhiddenphraseqq";
        assert!(!b.windows(needle.len()).any(|w| w == needle), "{f}");
    }
}

#[test]
fn a_star_given_during_retention_counts() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let a = h
        .add(new_item(write_png(&t.0, "a.png", 4, 4), "", ""))
        .unwrap();
    let b = h
        .add(new_item(write_png(&t.0, "b.png", 4, 4), "", ""))
        .unwrap();
    age_all(&h);
    // The user stars b while a is being deleted.
    let removed = h.apply_retention(1, 0, || h.set_starred(b, true).unwrap());
    assert_eq!(removed.unwrap(), 1);
    assert!(h.get(a).unwrap().is_none());
    assert!(t.0.join("b.png").exists());
}

#[test]
fn the_users_own_file_stays_theirs_after_an_edit_and_a_rebuild() {
    let t = Tmp::new();
    let photo = write_png(&t.0, "photo.png", 4, 4);
    {
        let h = History::open(&t.0).unwrap();
        h.rescan().unwrap();
        // Edited in Stinkshot, which leaves a sidecar.
        give_sidecar(&photo);
        let id = h.find_by_path(&photo).unwrap().unwrap().id;
        h.touch(id, 4, 4).unwrap();
    }
    let db = t.0.join(".stinkshot").join("index.sqlite");
    std::fs::write(&db, b"this is not a database at all, not even close").unwrap();
    let h = History::open(&t.0).unwrap();
    assert_eq!(added_removed(&h), (1, 0));
    assert_eq!(h.find_by_path(&photo).unwrap().unwrap().mode, EXTERNAL_MODE);
}

#[test]
fn a_damaged_index_keeps_what_can_be_read() {
    let t = Tmp::new();
    let meta = t.0.join(".stinkshot");
    let p = write_png(&t.0, "a.png", 4, 4);
    {
        let h = History::open(&t.0).unwrap();
        let id = h.add(new_item(p.clone(), "firefox", "Invoice")).unwrap();
        set_text(&h, id, "total due").unwrap();
        // Damage that only a query meets: the page of an index, not the start of the file.
        let root: i64 = h
            .lock()
            .query_row(
                "SELECT rootpage FROM sqlite_master WHERE name = 'items_created'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let size: i64 = h
            .lock()
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        drop(h);
        let mut b = std::fs::read(meta.join("index.sqlite")).unwrap();
        let at = ((root - 1) * size) as usize;
        b[at..at + size as usize].fill(0x5a);
        std::fs::write(meta.join("index.sqlite"), b).unwrap();
    }
    // It opens, but the list cannot be read. The next start puts it right.
    let h = History::open(&t.0).unwrap();
    let e = h.query(&Query::default()).unwrap_err();
    h.note_damage(&e);
    assert!(meta.join("index.damaged").exists());
    drop(h);
    let h = History::open(&t.0).unwrap();
    assert!(!meta.join("index.damaged").exists());
    let m = all(&h).remove(0);
    assert_eq!(
        (m.app.as_str(), m.mode.as_str(), m.ocr_text.as_deref()),
        ("firefox", "region", Some("total due"))
    );
    assert!(h.rescan().unwrap().is_empty());
    assert_eq!(h.query(&text_query("due")).unwrap().len(), 1);
    assert!(!meta.join("index.sqlite.corrupt").exists());
}

#[test]
fn a_long_page_has_a_usable_thumbnail() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let id = h
        .add(new_item(write_png(&t.0, "page.png", 300, 6000), "", ""))
        .unwrap();
    // As an older build made it: the whole page in 5 px.
    let strip = stinkshot_core::Rgba::new(5, 100);
    h.store_thumbnail(id, &strip).unwrap();
    let th = h.thumbnail(id, 100).unwrap().unwrap();
    assert_eq!(read_dimensions(&th), (100, 100));
    let made = std::fs::metadata(&th).unwrap().modified().unwrap();
    h.thumbnail(id, 100).unwrap();
    assert_eq!(std::fs::metadata(&th).unwrap().modified().unwrap(), made);
}

#[test]
fn totals_and_unread_captures_do_not_read_every_row() {
    let t = Tmp::new();
    let h = History::open(&t.0).unwrap();
    let conn = h.lock();
    let plan = |sql: &str| -> String {
        conn.query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get(3))
            .unwrap()
    };
    for (sql, index) in [
        (STATS_SQL.to_string(), "COVERING INDEX items_totals"),
        (unread_sql().replace("?1", "25"), "INDEX items_unread"),
    ] {
        let p = plan(&sql);
        assert!(p.contains(index), "{p}");
    }
}

#[test]
fn text_an_old_build_left_in_the_file_is_tidied_away() {
    let t = Tmp::new();
    old_index(&t.0);
    let db = t.0.join(".stinkshot").join("index.sqlite");
    let needle = b"qqleftbehindqq";
    let in_file = || {
        let b = std::fs::read(&db).unwrap();
        b.windows(needle.len()).any(|w| w == needle)
    };
    {
        // A capture deleted the way 0.1.3 did it: its text stays in the freed page.
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "PRAGMA secure_delete = OFF;
             INSERT INTO items_fts(items_fts, rank) VALUES('secure-delete', 0);
             INSERT INTO items (path, name, kind, created, mode, ocr_text)
                 VALUES ('gone', 'gone', 0, 1, 'region', 'qqleftbehindqq');
             DELETE FROM items;",
        )
        .unwrap();
        c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
    }
    assert!(in_file());
    let h = History::open(&t.0).unwrap();
    let kept = h
        .add(new_item(write_png(&t.0, "a.png", 4, 4), "firefox", ""))
        .unwrap();
    h.tidy();
    assert!(!in_file());
    assert!(!t.0.join(".stinkshot").join("index.untidy").exists());
    assert_eq!(h.query(&text_query("firefox")).unwrap()[0].id, kept);
}
