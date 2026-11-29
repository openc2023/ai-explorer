//! 故障注入探针：执行目录移动的复制阶段，然后等待父进程强杀。
//!
//! 用法（cargo test 通过 `CARGO_BIN_EXE_move_probe` 找到本程序）：
//!
//! ```text
//! move_probe <src> <dst> --wait-for-kill
//! ```
//!
//! 复制阶段会持续写移动日志；父进程看到日志后用 `TerminateProcess` 终止本进程。
//! 这不会执行任何清理（不删临时文件、不写收尾状态），用来验证 `resume_move`
//! 在真实强杀后的恢复能力。若命中复制途中，日志里只有已完成文件——恢复流程
//! 必须重新扫描源目录补上剩余文件。

use std::path::PathBuf;
use std::time::Duration;

use task::Cancel;
use transfer::{move_copy_phase, Control, MoveSpec};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("用法：move_probe <src> <dst> [--wait-for-kill]");
        std::process::exit(2);
    }

    let src = PathBuf::from(&args[0]);
    let dst = PathBuf::from(&args[1]);
    let wait_for_kill = args.iter().any(|a| a == "--wait-for-kill");

    let spec = MoveSpec {
        src,
        dst,
        verify: true,
        force_two_phase: true,
    };
    let journal = move_copy_phase(&spec, &Cancel::new(), &Control::default(), |_, _| {})
        .expect("复制阶段失败");
    eprintln!("journal={}", journal.display());

    if wait_for_kill {
        loop {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
