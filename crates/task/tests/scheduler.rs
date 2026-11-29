//! 调度器测试：资源池隔离、优先级、取消、超时与遗弃记账。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use task::{
    Cancel, Config, Priority, ProgressSink, ResourceClass, Scheduler, SubmitError, WaitOutcome,
};

fn sched() -> Scheduler {
    Scheduler::new(Config::default())
}

#[test]
fn runs_job_and_reports_progress() {
    let s = sched();
    let h = s
        .submit(
            ResourceClass::LocalIo,
            Priority::Interactive,
            |_c: &Cancel, p: &ProgressSink| {
                p.report(50, Some(100));
                Ok(())
            },
        )
        .expect("submit");

    assert_eq!(
        h.progress_receiver()
            .recv_timeout(Duration::from_secs(2))
            .expect("progress")
            .done,
        50
    );
    assert!(matches!(h.wait(Duration::from_secs(2)), WaitOutcome::Done(Ok(()))));
}

#[test]
fn enforces_local_concurrency() {
    let s = sched();
    let peak = Arc::new(AtomicUsize::new(0));
    let current = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let peak = peak.clone();
        let current = current.clone();
        handles.push(
            s.submit(
                ResourceClass::LocalIo,
                Priority::Interactive,
                move |_c: &Cancel, _p: &ProgressSink| {
                    let now = current.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(60));
                    current.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .expect("submit"),
        );
    }
    for h in handles {
        let _ = h.wait(Duration::from_secs(5));
    }
    assert!(peak.load(Ordering::SeqCst) <= 4, "LocalIo 并发峰值 {}", peak.load(Ordering::SeqCst));
}

#[test]
fn interactive_jumps_ahead_of_queued_background() {
    // Index 池只有 1 个交互线程 + 1 个后台线程，便于构造排队。
    let s = sched();
    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    let (release_tx, release_rx) = mpsc::channel::<()>();
    let hold = s
        .submit(
            ResourceClass::Index,
            Priority::Interactive,
            move |_c: &Cancel, _p: &ProgressSink| {
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        )
        .expect("hold");

    for i in 0..3 {
        let order = order.clone();
        s.submit(
            ResourceClass::Index,
            Priority::Background,
            move |_c: &Cancel, _p: &ProgressSink| {
                order.lock().unwrap().push(if i == 0 { "bg1" } else { "bg-later" });
                std::thread::sleep(Duration::from_millis(120));
                Ok(())
            },
        )
        .expect("bg");
    }
    std::thread::sleep(Duration::from_millis(20));

    let order_i = order.clone();
    let inter = s
        .submit(
            ResourceClass::Index,
            Priority::Interactive,
            move |_c: &Cancel, _p: &ProgressSink| {
                order_i.lock().unwrap().push("interactive");
                Ok(())
            },
        )
        .expect("interactive");

    release_tx.send(()).unwrap();
    assert!(matches!(inter.wait(Duration::from_secs(2)), WaitOutcome::Done(Ok(()))));

    let log = order.lock().unwrap();
    let ip = log.iter().position(|x| *x == "interactive").expect("interactive");
    if let Some(later) = log.iter().position(|x| *x == "bg-later") {
        assert!(ip < later, "交互应优先，实际 {log:?}");
    }
    drop(log);
    let _ = hold.wait(Duration::from_secs(3));
}

#[test]
fn cancel_before_start_never_runs() {
    let s = sched();
    let ran = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let blocker = s
        .submit(
            ResourceClass::Index,
            Priority::Interactive,
            move |_c: &Cancel, _p: &ProgressSink| {
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        )
        .expect("blocker");

    let ran2 = ran.clone();
    let queued = s
        .submit(
            ResourceClass::Index,
            Priority::Interactive,
            move |_c: &Cancel, _p: &ProgressSink| {
                ran2.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .expect("queued");

    queued.cancel();
    release_tx.send(()).unwrap();

    assert!(matches!(queued.wait(Duration::from_secs(2)), WaitOutcome::CancelledQueued));
    assert!(!ran.load(Ordering::SeqCst));
    let _ = blocker.wait(Duration::from_secs(2));
}

#[test]
fn timeout_marks_abandoned_then_clears() {
    let s = sched();
    let h = s
        .submit(
            ResourceClass::Preview,
            Priority::Interactive,
            |_c: &Cancel, _p: &ProgressSink| {
                std::thread::sleep(Duration::from_millis(300));
                Ok(())
            },
        )
        .expect("submit");

    std::thread::sleep(Duration::from_millis(20));
    assert!(matches!(
        h.wait(Duration::from_millis(50)),
        WaitOutcome::Timeout { running: true }
    ));
    assert_eq!(s.abandoned(ResourceClass::Preview), 1);

    let deadline = Instant::now() + Duration::from_secs(3);
    while s.abandoned(ResourceClass::Preview) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(s.abandoned(ResourceClass::Preview), 0);
}

#[test]
fn busy_only_affects_its_own_pool() {
    let mut config = Config::default();
    config.max_abandoned_per_class = 1;
    let s = Scheduler::new(config);

    let (release_tx, release_rx) = mpsc::channel::<()>();
    let hang = s
        .submit(
            ResourceClass::RemoteIo,
            Priority::Interactive,
            move |_c: &Cancel, _p: &ProgressSink| {
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        )
        .expect("hang");

    assert!(matches!(
        hang.wait(Duration::from_millis(50)),
        WaitOutcome::Timeout { running: true }
    ));

    // 远程池饱和：再提交远程任务应 Busy。
    let err = s
        .submit(ResourceClass::RemoteIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .unwrap_err();
    assert!(matches!(err, SubmitError::Busy { .. }), "实际 {err:?}");

    // 但本地池不受影响。
    let local = s
        .submit(ResourceClass::LocalIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .expect("本地应可用");
    assert!(matches!(local.wait(Duration::from_secs(2)), WaitOutcome::Done(Ok(()))));

    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while s.abandoned(ResourceClass::RemoteIo) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn shutdown_rejects_new_tasks() {
    let s = sched();
    let _ = s
        .submit(ResourceClass::LocalIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .expect("warm");
    s.shutdown();
    let err = s
        .submit(ResourceClass::LocalIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .unwrap_err();
    assert!(matches!(err, SubmitError::Closed));
}


#[test]
fn queue_cap_rejects_overflow() {
    let mut config = Config::default();
    config.max_queue = 4;
    let s = Scheduler::new(config);

    // 占满 LocalIo 的 4 个交互线程。
    let mut releases = Vec::new();
    let mut blockers = Vec::new();
    for _ in 0..4 {
        let (tx, rx) = mpsc::channel::<()>();
        releases.push(tx);
        blockers.push(
            s.submit(
                ResourceClass::LocalIo,
                Priority::Interactive,
                move |_c: &Cancel, _p: &ProgressSink| {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                    Ok(())
                },
            )
            .expect("blocker"),
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while s.queued(ResourceClass::LocalIo) > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(s.queued(ResourceClass::LocalIo), 0, "blockers 应已全部开始执行");

    let mut queued = Vec::new();
    for _ in 0..4 {
        queued.push(
            s.submit(ResourceClass::LocalIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
                .expect("应能排满队列"),
        );
    }

    let err = s
        .submit(ResourceClass::LocalIo, Priority::Interactive, |_c: &Cancel, _p: &ProgressSink| Ok(()))
        .unwrap_err();
    assert!(matches!(err, SubmitError::QueueFull { .. }), "实际 {err:?}");

    for tx in releases {
        let _ = tx.send(());
    }
    for h in queued {
        let _ = h.wait(Duration::from_secs(2));
    }
    for b in blockers {
        let _ = b.wait(Duration::from_secs(2));
    }
}
