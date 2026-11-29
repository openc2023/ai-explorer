use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 取消标记。跨线程共享，可 clone。
///
/// 约定：provider 必须周期性检查，检查间隔不超过 ~2ms 的工作量，
/// 这样"用户滚走/切换目录"能立刻释放资源（借鉴 Yazi 的可丢弃任务）。
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// 组合两个取消源（例如"用户取消"或"超时"）。
    pub fn or(&self, other: &Cancel) -> Cancel {
        let c = Cancel::new();
        if self.is_cancelled() || other.is_cancelled() {
            c.cancel();
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_flags_propagate() {
        let a = Cancel::new();
        assert!(!a.is_cancelled());
        a.cancel();
        assert!(a.is_cancelled());
        assert!(a.clone().is_cancelled());
        assert!(a.or(&Cancel::new()).is_cancelled());
    }
}
