//! 调度器行为测试：并发上限、优先级、取消、超时与遗弃计数。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use task::{Cancel, Config, Priority, Progress, ProgressSink, Scheduler, SubmitError, WaitOutcome};

fn cfg(interactive: usize, background: usize) -> Config {
    Config {
        interactive_workers: interactive,
        background_workers: background,
        max_abandoned: 8,
    }
}

#[test]
fn runs_job_and_reports_progress() {
    let sched = Scheduler::new(cfg(2, 1));
    let handle = sched
        .submit(Priority::Interactive, |_cancel: &Cancel, sink: &ProgressSink| {
            sink.report(50, Some(100));
            std::thread::sleep(Duration::from_millis(20));
            sink.report(100, Some(100));
            Ok(())
        })
        .expect("submit");

    let first = handle
        .progress_receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("progress");
    assert_eq!(first, Progress { done: 50, total: Some(100) });

    match handle.wait(Duration::from_secs(2)) {
        WaitOutcome::Done(Ok(())) => {}
        other => panic!("应完成，实际 {other:?}"),
    }
}

#[test]
fn enforces_interactive_concurrency() {
    let sched = Scheduler::new(cfg(2, 1));
    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..6 {
        let current = current.clone();
        let peak = peak.clone();
        handles.push(
            sched
                .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
                    let now = current.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(80));
                    current.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .expect("submit"),
        );
    }

    for h in handles {
        assert!(matches!(h.wait(Duration::from_secs(5)), WaitOutcome::Done(Ok(()))));
    }
    assert!(peak.load(Ordering::SeqCst) <= 2, "并发峰值 {}", peak.load(Ordering::SeqCst));
}

#[test]
fn interactive_jumps_ahead_of_queued_background() {
    let sched = Scheduler::new(cfg(1, 1));
    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    // 先占住交互线程，让后台任务在队列里排队。
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let hold = sched
        .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .expect("hold");

    for i in 0..3 {
        let order = order.clone();
        sched
            .submit(Priority::Background, move |_c: &Cancel, _p: &ProgressSink| {
                order
                    .lock()
                    .unwrap()
                    .push(if i == 0 { "bg1" } else { "bg-later" });
                std::thread::sleep(Duration::from_millis(150));
                Ok(())
            })
            .expect("bg");
    }

    // 让后台线程先拿到 bg1，再提交交互任务。
    std::thread::sleep(Duration::from_millis(30));

    let order_i = order.clone();
    let inter = sched
        .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
            order_i.lock().unwrap().push("interactive");
            Ok(())
        })
        .expect("interactive");

    // 释放交互线程：它应优先执行交互任务，而不是去捡排队的 bg2。
    release_tx.send(()).unwrap();

    assert!(matches!(inter.wait(Duration::from_secs(2)), WaitOutcome::Done(Ok(()))));
    {
        let log = order.lock().unwrap();
        let inter_pos = log.iter().position(|x| *x == "interactive").expect("interactive 应执行");
        let later_pos = log.iter().position(|x| *x == "bg-later");
        if let Some(later) = later_pos {
            assert!(inter_pos < later, "交互任务应排在后台任务前，实际 {log:?}");
        }
    }

    let _ = hold.wait(Duration::from_secs(3));
}

#[test]
fn cancel_before_start_never_runs() {
    let sched = Scheduler::new(cfg(1, 1));
    let ran = Arc::new(AtomicBool::new(false));

    let (release_tx, release_rx) = mpsc::channel::<()>();
    let blocker = sched
        .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .expect("blocker");

    let ran2 = ran.clone();
    let queued = sched
        .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
            ran2.store(true, Ordering::SeqCst);
            Ok(())
        })
        .expect("queued");

    queued.cancel();
    release_tx.send(()).unwrap();

    assert!(matches!(
        queued.wait(Duration::from_secs(2)),
        WaitOutcome::CancelledQueued
    ));
    assert!(!ran.load(Ordering::SeqCst), "取消的任务不应执行");

    let _ = blocker.wait(Duration::from_secs(2));
}

#[test]
fn timeout_marks_abandoned_then_clears() {
    let sched = Scheduler::new(cfg(1, 1));

    let handle = sched
        .submit(Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| {
            // 故意无视取消：模拟不可中断的阻塞 IO。
            std::thread::sleep(Duration::from_millis(400));
            Ok(())
        })
        .expect("submit");

    match handle.wait(Duration::from_millis(50)) {
        WaitOutcome::Timeout { running } => assert!(running, "应报告仍在运行"),
        other => panic!("应超时，实际 {other:?}"),
    }
    assert_eq!(sched.abandoned(), 1, "超时后应计为遗弃线程");

    // 等它自然结束，遗弃计数应回落。
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while sched.abandoned() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(sched.abandoned(), 0, "任务结束后遗弃计数应清零");
}

#[test]
fn busy_when_too_many_abandoned() {
    let mut config = cfg(1, 1);
    config.max_abandoned = 1;
    let sched = Scheduler::new(config);

    let (release_tx, release_rx) = mpsc::channel::<()>();
    let hang = sched
        .submit(Priority::Interactive, move |_c: &Cancel, _p: &ProgressSink| {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .expect("hang");

    assert!(matches!(
        hang.wait(Duration::from_millis(50)),
        WaitOutcome::Timeout { running: true }
    ));

    let err = sched
        .submit(Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .unwrap_err();
    assert!(matches!(err, SubmitError::Busy { .. }), "实际 {err:?}");

    release_tx.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while sched.abandoned() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn shutdown_rejects_new_tasks() {
    let sched = Scheduler::new(cfg(1, 1));
    sched.shutdown();
    let err = sched
        .submit(Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .unwrap_err();
    assert!(matches!(err, SubmitError::Closed));
}
