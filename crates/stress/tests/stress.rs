//! 压力测试。全部 `#[ignore]`，用 release 显式运行：
//!
//! ```powershell
//! cargo test --release -p stress -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 规模可用环境变量调整：`AE_STRESS_MFT`（默认 1,000,000）、`AE_STRESS_FILES`（默认 50,000）、
//! `AE_STRESS_RENAME`（默认 5,000）、`AE_STRESS_COPY_FILES`（默认 2,000）、`AE_STRESS_COPY_MB`（默认 256）。
//! 每项都给出耗时并对“日常可用”设断言上限，超限即失败（上限按 release、普通 SSD 设定）。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use task::Cancel;

fn env_n(key: &str, default: usize) -> usize {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("stress-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn report(name: &str, d: Duration, extra: &str) {
    eprintln!("[压测] {name:<28} {:>10.1} ms  {extra}", ms(d));
}

/// 合成一棵像真实磁盘的树：约 1/12 是目录，文件名混合中英文、扩展名、数字。
fn synthetic_records(n: usize) -> Vec<(u64, u64, String, u8)> {
    const EXT: [&str; 12] = ["rs", "js", "md", "txt", "png", "jpg", "docx", "pdf", "json", "dll", "exe", "mp4"];
    const WORDS: [&str; 10] = ["report", "main", "index", "资料", "照片", "build", "node", "config", "备份", "README"];
    let mut out = Vec::with_capacity(n);
    let mut dirs: Vec<u64> = vec![5];
    for i in 0..n {
        let frn = 1000 + i as u64;
        let parent = dirs[(i.wrapping_mul(2654435761)) % dirs.len()];
        let w = WORDS[i % WORDS.len()];
        if i % 12 == 0 {
            out.push((frn, parent, format!("{w}_dir{i}"), mft::FLAG_DIR));
            dirs.push(frn);
        } else {
            let hidden = if i % 97 == 0 { mft::FLAG_HIDDEN } else { 0 };
            out.push((frn, parent, format!("{w}-{i}.{}", EXT[i % EXT.len()]), hidden));
        }
    }
    out
}

#[test]
#[ignore = "压力测试：cargo test --release -p stress -- --ignored --nocapture"]
fn mft_index_million_scale() {
    let n = env_n("AE_STRESS_MFT", 1_000_000);
    let records = synthetic_records(n);

    let t = Instant::now();
    let mut idx = mft::MftIndex::from_records("C:", 5, records);
    let build = t.elapsed();
    report("MFT 内存索引构建", build, &format!("{n} 项"));

    // 查询：常见子串、多关键词、通配符、无命中（最坏情况：全扫）
    let mut worst = Duration::ZERO;
    for q in ["report", "照片 png", "*.docx", "main-99", "zzzz_no_hit"] {
        let t = Instant::now();
        let (hits, total) = idx.query(q, false, 500);
        let d = t.elapsed();
        worst = worst.max(d);
        report(&format!("查询 \"{q}\""), d, &format!("命中 {total}，返回 {}", hits.len()));
    }
    assert!(worst < Duration::from_millis(400), "百万级单次查询应 < 400ms，实际 {worst:?}");

    // 增量：1 万次新建/改名 + 一批 1 万个删除
    let t = Instant::now();
    for i in 0..10_000u64 {
        idx.upsert(5_000_000 + i, 1000, &format!("new-file-{i}.txt"), 0);
    }
    for i in 0..10_000u64 {
        idx.upsert(1001 + i * 3, 1000, &format!("renamed-{i}.md"), 0);
    }
    let up = t.elapsed();
    report("增量 2 万次新建/改名", up, "");
    let dels: Vec<(u64, String)> = (0..10_000).map(|i| (1000u64, format!("new-file-{i}.txt"))).collect();
    let t = Instant::now();
    let removed = idx.delete_names(&dels);
    let del = t.elapsed();
    report("批量删除（一次扫描）", del, &format!("删除 {removed}"));
    assert_eq!(removed, 10_000);
    assert!(up < Duration::from_secs(2) && del < Duration::from_secs(2), "增量应在 2 秒内");

    // 落盘与加载（启动时加载速度决定“打开即搜”）
    let dir = scratch("mft");
    let f = dir.join("c.mft");
    let t = Instant::now();
    idx.save(&f).unwrap();
    let save = t.elapsed();
    let size = fs::metadata(&f).unwrap().len();
    report("落盘（含压实）", save, &format!("{:.1} MB", size as f64 / 1048576.0));
    let t = Instant::now();
    let back = mft::MftIndex::load(&f).unwrap();
    let load = t.elapsed();
    report("加载", load, &format!("{} 项", back.len()));
    assert_eq!(back.len(), idx.len());
    assert!(load < Duration::from_secs(3), "百万级加载应 < 3 秒");
    let _ = fs::remove_dir_all(dir);
}

fn make_files(dir: &Path, n: usize, per_dir: usize) -> Duration {
    let t = Instant::now();
    for i in 0..n {
        let sub = dir.join(format!("d{:04}", i / per_dir));
        if i % per_dir == 0 {
            fs::create_dir_all(&sub).unwrap();
        }
        fs::write(sub.join(format!("file-{i:06}.txt")), b"x").unwrap();
    }
    t.elapsed()
}

#[test]
#[ignore = "压力测试：cargo test --release -p stress -- --ignored --nocapture"]
fn directory_index_real_files() {
    let n = env_n("AE_STRESS_FILES", 50_000);
    let dir = scratch("index");
    let gen = make_files(&dir, n, 500);
    report("生成测试文件", gen, &format!("{n} 个"));

    let mut idx = index::Index::new(&dir);
    let t = Instant::now();
    idx.build(&Cancel::new(), |_| {}).unwrap();
    let build = t.elapsed();
    report("目录索引全量扫描", build, &format!("{} 项", idx.len()));
    assert!(idx.len() >= n);

    let t = Instant::now();
    let hits = idx.query("file-0499", false, 100);
    let q = t.elapsed();
    report("目录索引查询", q, &format!("命中 {}", hits.len()));
    assert!(q < Duration::from_millis(500));
    let _ = fs::remove_dir_all(dir);
}

#[test]
#[ignore = "压力测试：cargo test --release -p stress -- --ignored --nocapture"]
fn batch_rename_and_reverse() {
    let n = env_n("AE_STRESS_RENAME", 5_000);
    let dir = scratch("rename");
    for i in 0..n {
        fs::write(dir.join(format!("IMG_{i:05}.jpg")), b"x").unwrap();
    }
    let items: Vec<rename::Item> = (0..n)
        .map(|i| {
            let name = format!("IMG_{i:05}.jpg");
            rename::Item { path: dir.join(&name), name }
        })
        .collect();
    let rule = rename::Rule {
        template: "旅行_{n}".into(),
        width: 5,
        ..Default::default()
    };
    let t = Instant::now();
    let plan = rename::plan(&items, &rule).unwrap();
    report("批量重命名：生成计划", t.elapsed(), &format!("{} 项", plan.ops.len()));
    let t = Instant::now();
    rename::apply(&plan, &Cancel::new(), |_, _| {}).unwrap();
    let apply = t.elapsed();
    report("批量重命名：执行", apply, "");
    assert!(dir.join("旅行_00001.jpg").exists());
    let t = Instant::now();
    rename::apply_reverse(&plan, &Cancel::new()).unwrap();
    report("批量重命名：撤销", t.elapsed(), "");
    assert!(dir.join("IMG_00000.jpg").exists());
    assert!(apply < Duration::from_secs(30), "5000 项重命名应 < 30 秒");
    let _ = fs::remove_dir_all(dir);
}

#[test]
#[ignore = "压力测试：cargo test --release -p stress -- --ignored --nocapture"]
fn copy_tree_many_small_and_one_large() {
    let n = env_n("AE_STRESS_COPY_FILES", 2_000);
    let mb = env_n("AE_STRESS_COPY_MB", 256);
    let dir = scratch("copy");
    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    make_files(&src, n, 200);
    let big = vec![0x5Au8; 1 << 20];
    {
        use std::io::Write;
        let mut f = fs::File::create(src.join("big.bin")).unwrap();
        for _ in 0..mb {
            f.write_all(&big).unwrap();
        }
    }
    let spec = transfer::TreeSpec {
        src: src.clone(),
        dst: dir.join("dst"),
        conflict: transfer::Conflict::Rename,
        verify: true,
        resume: false,
    };
    let t = Instant::now();
    transfer::copy_tree(&spec, &Cancel::new(), &transfer::Control::default(), |_, _| {}).unwrap();
    let d = t.elapsed();
    let total_mb = mb as f64 + n as f64 / 1048576.0;
    report(
        "目录树复制（含 SHA-256 校验）",
        d,
        &format!("{n} 小文件 + {mb} MB，{:.0} MB/s，{:.0} 文件/s", total_mb / d.as_secs_f64(), n as f64 / d.as_secs_f64()),
    );
    let copied = dir.join("dst");
    assert!(copied.join("big.bin").exists() || copied.join("src").join("big.bin").exists());
    let _ = fs::remove_dir_all(dir);
}
