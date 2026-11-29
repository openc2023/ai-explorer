//! 回收站探针：在**普通终端**（非受限会话）里运行，验证：
//!   删除 → 文件进入系统回收站（可解析出原路径） → 按原路径还原。
//!
//! 用法：cargo run -p winrecycle --bin recycle_probe
//! 会真实写入并操作回收站，运行完自动清理。

use std::fs;
use std::path::PathBuf;

fn main() {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".to_string());
    let dir = PathBuf::from(home).join(format!("ae-recycle-probe-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create probe dir");

    let file = dir.join("recycle_probe.txt");
    fs::write(&file, b"payload").expect("write probe file");

    let before = winrecycle::entries().len();
    println!("回收站可解析条目（前）：{before}");

    match winrecycle::recycle(std::slice::from_ref(&file), &dir) {
        Ok(()) => println!("PASS 删除：已交给系统回收站"),
        Err(e) => {
            println!("FAIL 删除：{e}");
            println!("提示：如果在受限/沙箱会话里运行，写入 $Recycle.Bin 会被拒绝；请在普通终端重试。");
            let _ = fs::remove_dir_all(&dir);
            std::process::exit(1);
        }
    }

    if file.exists() {
        println!("FAIL 删除后原路径仍然存在");
        std::process::exit(1);
    }

    let entries = winrecycle::entries();
    println!("回收站可解析条目（后）：{}", entries.len());
    let Some(entry) = entries.iter().find(|e| e.original == file) else {
        println!("FAIL 回收站里找不到该文件的原路径记录");
        std::process::exit(1);
    };
    println!("PASS 记录：{}（数据文件存在={}）", entry.original.display(), entry.data_file.exists());

    match winrecycle::restore(&file) {
        Ok(p) => println!("PASS 还原：{p:?}"),
        Err(e) => {
            println!("FAIL 还原：{e}");
            std::process::exit(1);
        }
    }

    match fs::read(&file) {
        Ok(bytes) if bytes == b"payload" => println!("PASS 内容：还原后字节一致"),
        Ok(_) => {
            println!("FAIL 内容：还原后字节不一致");
            std::process::exit(1);
        }
        Err(e) => {
            println!("FAIL 内容：{e}");
            std::process::exit(1);
        }
    }

    // 打开一次资源管理器回收站，方便肉眼确认（失败不影响结论）
    let _ = std::process::Command::new("explorer.exe").arg("shell:RecycleBinFolder").spawn();

    let _ = fs::remove_dir_all(&dir);
    println!("\n全部通过：删除确实进入系统回收站，且能按原路径还原。");
}
