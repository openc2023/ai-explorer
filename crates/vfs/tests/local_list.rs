//! 本地 provider 的行为测试。
//!
//! 注意：测试目录放在 `CARGO_TARGET_TMPDIR`（工作区内），不写系统临时目录。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use vfs::{Cancel, Kind, ListReq, LocalFs, Sort, SortKey, Vfs, VfsError};

fn block_on<F: Future>(mut fut: F) -> F::Output {
    fn noop(_: *const ()) {}
    static VTABLE: RawWakerVTable =
        RawWakerVTable::new(|p| RawWaker::new(p, &VTABLE), noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut pinned = unsafe { std::pin::Pin::new_unchecked(&mut fut) };
    loop {
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            // provider 内部是同步实现，一次轮询就应完成；yield 只是兜底。
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!("vfs-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn file(&self, name: &str, bytes: usize) {
        std::fs::write(self.dir.join(name), vec![0u8; bytes]).unwrap();
    }

    fn subdir(&self, name: &str) {
        std::fs::create_dir_all(self.dir.join(name)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn list_all(dir: &Path, limit: usize) -> Vec<String> {
    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let req = ListReq::new(dir).limit(limit).cursor(cursor.clone());
        let page = block_on(fs.list(req, &cancel)).expect("list failed");
        names.extend(page.entries.into_iter().map(|e| e.name));
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    names
}

#[test]
fn pagination_covers_everything_once() {
    let s = Scratch::new("page");
    for i in 0..120 {
        s.file(&format!("f{i:03}.txt"), 1);
    }
    for d in ["zdir", "adir", "mdir"] {
        s.subdir(d);
    }

    let names = list_all(&s.dir, 25);
    assert_eq!(names.len(), 123, "所有条目都应被列举且不重复");

    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 123, "不允许出现重复条目");

    // 目录优先：第一页前三项必须是目录。
    for n in &names[..3] {
        assert!(["zdir", "adir", "mdir"].contains(&n.as_str()), "首项应为目录，实际 {n}");
    }
}

#[test]
fn natural_sort_orders_numbers_by_value() {
    let s = Scratch::new("natural");
    s.file("file10.txt", 1);
    s.file("file2.txt", 1);
    s.file("File1.txt", 1);

    let names = list_all(&s.dir, 10);
    assert_eq!(names, vec!["File1.txt", "file2.txt", "file10.txt"]);
}

#[test]
fn sorts_by_size_desc() {
    let s = Scratch::new("size");
    s.file("small.bin", 1);
    s.file("big.bin", 500);
    s.file("mid.bin", 50);

    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let sort = Sort { key: SortKey::Size, desc: true, dirs_first: true };
    let page = block_on(fs.list(ListReq::new(&s.dir).limit(10).sort(sort), &cancel)).unwrap();
    let names: Vec<_> = page.entries.into_iter().map(|e| e.name).collect();
    assert_eq!(names, vec!["big.bin", "mid.bin", "small.bin"]);
}

#[test]
fn dirs_stay_first_even_when_desc() {
    let s = Scratch::new("dirsfirst");
    s.file("a_file.txt", 1);
    s.subdir("b_dir");

    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let sort = Sort { key: SortKey::Name, desc: true, dirs_first: true };
    let page = block_on(fs.list(ListReq::new(&s.dir).limit(10).sort(sort), &cancel)).unwrap();
    assert_eq!(page.entries[0].name, "b_dir");
    assert_eq!(page.entries[0].kind, Kind::Dir);
}

#[test]
fn cancelled_before_start_returns_cancelled() {
    let s = Scratch::new("cancel");
    s.file("x.txt", 1);

    let fs = LocalFs::new();
    let cancel = Cancel::new();
    cancel.cancel();
    let err = block_on(fs.list(ListReq::new(&s.dir), &cancel)).unwrap_err();
    assert_eq!(err, VfsError::Cancelled);
    assert!(err.is_cancelled());
}

#[test]
fn missing_dir_is_not_found() {
    let s = Scratch::new("missing");
    let missing = s.dir.join("nope");
    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let err = block_on(fs.list(ListReq::new(&missing), &cancel)).unwrap_err();
    assert_eq!(err, VfsError::NotFound);
}

#[test]
fn stat_reports_size_and_kind() {
    let s = Scratch::new("stat");
    s.file("data.bin", 42);
    s.subdir("child");

    let fs = LocalFs::new();
    let cancel = Cancel::new();

    let file = block_on(fs.stat(&s.dir.join("data.bin"), &cancel)).unwrap();
    assert_eq!(file.kind, Kind::File);
    assert_eq!(file.size, Some(42));
    assert!(file.mtime_ms.is_some());

    let dir = block_on(fs.stat(&s.dir.join("child"), &cancel)).unwrap();
    assert_eq!(dir.kind, Kind::Dir);
    assert_eq!(dir.size, None, "目录大小应为未知而不是 0");
}

#[test]
fn caps_are_declared() {
    let fs = LocalFs::new();
    let caps = fs.caps();
    assert!(caps.read && caps.write && caps.random_read && caps.watch);
    assert!(caps.recycle_bin);
}

#[test]
fn empty_dir_returns_empty_page() {
    let s = Scratch::new("empty");
    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let page = block_on(fs.list(ListReq::new(&s.dir), &cancel)).unwrap();
    assert!(page.entries.is_empty());
    assert_eq!(page.next, None);
    assert_eq!(page.total, Some(0));
    assert!(!page.truncated);
}

#[test]
fn sorted_paging_is_globally_consistent() {
    let s = Scratch::new("sorted");
    for i in 0..60u64 {
        s.file(&format!("f{i:02}.bin"), (i + 1) as usize);
    }

    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let sort = Sort { key: SortKey::Size, desc: true, dirs_first: true };

    let mut cursor: Option<String> = None;
    let mut seen: Vec<u64> = Vec::new();
    loop {
        let req = ListReq::new(&s.dir).limit(7).sort(sort).cursor(cursor);
        let page = block_on(fs.list(req, &cancel)).unwrap();
        seen.extend(page.entries.iter().map(|e| e.size.unwrap()));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }

    assert_eq!(seen.len(), 60);
    let expected: Vec<u64> = (1..=60).rev().collect();
    assert_eq!(seen, expected, "跨页排序结果应整体降序且不重不漏");
}

#[test]
fn quick_filter_matches_substring_and_wildcard_with_paging() {
    let s = Scratch::new("filter");
    for name in ["Report.docx", "report-old.TXT", "notes.md", "main.rs", "Readme.MD"] {
        s.file(name, 1);
    }
    let fs = LocalFs::new();
    let cancel = Cancel::new();
    let list = |f: &str, limit: usize, cursor: Option<String>| {
        block_on(fs.list(
            ListReq::new(&s.dir).limit(limit).cursor(cursor).filter(Some(f.to_string())),
            &cancel,
        ))
        .unwrap()
    };
    let page = list("REPORT", 10, None);
    assert_eq!(page.total, Some(2));
    let page = list("*.md", 10, None);
    let mut names: Vec<_> = page.entries.iter().map(|e| e.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["Readme.MD".to_string(), "notes.md".to_string()]);
    // 分页按过滤后的结果计
    let first = list("e", 2, None);
    assert_eq!(first.entries.len(), 2);
    assert!(first.next.is_some());
    let total = first.total.unwrap();
    let second = list("e", 10, first.next.clone());
    assert_eq!(2 + second.entries.len() as u64, total);
    // 空过滤 = 不过滤
    let all = block_on(fs.list(ListReq::new(&s.dir).filter(Some("  ".into())), &cancel)).unwrap();
    assert_eq!(all.total, Some(5));
}
