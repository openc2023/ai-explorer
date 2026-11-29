//! 大目录基准（手动运行）：
//!   $env:AE_BENCH_N = "20000"
//!   cargo test -p vfs --test bench_large -- --ignored --nocapture

use std::env;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use std::time::Instant;

use vfs::{Cancel, ListReq, LocalFs, Sort, SortKey, Vfs};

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
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
#[ignore = "会生成大量文件，按需手动运行"]
fn bench_large_dir() {
    let n: usize = env::var("AE_BENCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);

    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let dir: PathBuf = base.join(format!(
        "bench-{n}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    eprintln!("生成 {n} 个文件 ...");
    let t_create = Instant::now();
    for i in 0..n {
        std::fs::write(dir.join(format!("f{i:06}.dat")), b"x").unwrap();
    }
    eprintln!("生成耗时 {:?}", t_create.elapsed());

    let fs = LocalFs::new();
    let cancel = Cancel::new();

    // 1) 首次列举（含扫描 + 排序）
    let t0 = Instant::now();
    let page = block_on(fs.list(ListReq::new(&dir).limit(500), &cancel)).unwrap();
    let first_ms = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "首次一页(500)：{first_ms:.1} ms，total={:?}，返回 {} 条",
        page.total,
        page.entries.len()
    );

    // 2) 缓存命中后的翻页（模拟滚动加载）
    let t1 = Instant::now();
    let mut cursor = page.next;
    let mut pages = 1;
    let mut seen = page.entries.len();
    while let Some(c) = cursor {
        let p = block_on(fs.list(ListReq::new(&dir).limit(500).cursor(Some(c)), &cancel)).unwrap();
        seen += p.entries.len();
        pages += 1;
        cursor = p.next;
        if pages > 5000 {
            break;
        }
    }
    let total_ms = t1.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "缓存后翻页：{pages} 页 / 共 {seen} 条，用时 {total_ms:.1} ms（{:.2} ms/页）",
        total_ms / pages as f64
    );
    assert_eq!(seen, n);

    // 3) 非默认排序（大小降序）：索引排序的开销
    let t2 = Instant::now();
    let sort = Sort { key: SortKey::Size, desc: true, dirs_first: true };
    let _ = block_on(fs.list(ListReq::new(&dir).limit(500).sort(sort), &cancel)).unwrap();
    eprintln!("按大小降序首屏：{:.1} ms", t2.elapsed().as_secs_f64() * 1000.0);

    // 4) 排序状态下翻完全部页：验证"排序顺序被缓存、不是每页重排"
    let t3 = Instant::now();
    let mut cursor = block_on(fs.list(ListReq::new(&dir).limit(500).sort(sort), &cancel))
        .unwrap()
        .next;
    let mut pages = 1;
    while let Some(c) = cursor {
        let p = block_on(fs.list(ListReq::new(&dir).limit(500).sort(sort).cursor(Some(c)), &cancel))
            .unwrap();
        pages += 1;
        cursor = p.next;
    }
    eprintln!(
        "排序下翻页：{pages} 页，用时 {:.1} ms（{:.2} ms/页）",
        t3.elapsed().as_secs_f64() * 1000.0,
        t3.elapsed().as_secs_f64() * 1000.0 / pages as f64
    );

    let _ = std::fs::remove_dir_all(&dir);
}
