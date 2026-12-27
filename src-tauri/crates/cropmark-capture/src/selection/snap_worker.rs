//! 每个选区会话一个吸附线程:独占 `FrameSnap`,合并最新光标请求。
//!
//! UI 线程只 `submit` / `poll`,不等待、不 join。平台 `hit` 卡住时 `Drop`
//! 分离线程,最多留到进程退出,不阻塞下一次会话。

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
// poll_timeout 的签名只在测试构建编译;非测试构建保留导入会是 unused 警告。
#[cfg(test)]
use std::time::Duration;

use crate::snap::{FrameSnap, SnapRequest, SnapResult};

struct Slot {
    request: Option<SnapRequest>,
    stop: bool,
}

struct Mailbox {
    slot: Mutex<Slot>,
    slot_cv: Condvar,
    result: Mutex<Option<SnapResult>>,
    result_cv: Condvar,
    /// 结果已经能被 `poll` 取到之后,在 worker 线程调用。不得阻塞。
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 会话级吸附 worker。结果带请求的代际与光标。
pub struct SnapWorker {
    mailbox: Arc<Mailbox>,
    thread: Option<JoinHandle<()>>,
}

impl SnapWorker {
    pub fn spawn(snap: FrameSnap) -> Self {
        Self::spawn_with_wake(snap, None)
    }

    /// `wake` 在结果写入且 `poll` 可见之后于 worker 线程调用。
    /// 回调不得阻塞,也不得等待 UI 线程处理完这次唤醒。
    pub fn spawn_with_wake(snap: FrameSnap, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        let mailbox = Arc::new(Mailbox {
            slot: Mutex::new(Slot {
                request: None,
                stop: false,
            }),
            slot_cv: Condvar::new(),
            result: Mutex::new(None),
            result_cv: Condvar::new(),
            wake,
        });
        let shared = Arc::clone(&mailbox);
        let thread = thread::Builder::new()
            .name("cropmark-snap".to_string())
            .spawn(move || worker_loop(snap, shared))
            .ok();
        Self { mailbox, thread }
    }

    /// 提交查询。已有更旧的未处理请求会被盖掉;更旧的代际不会盖住更新的。
    pub fn submit(&self, request: SnapRequest) {
        {
            let mut slot = lock(&self.mailbox.slot);
            if slot.stop {
                return;
            }
            if !store_latest(&mut slot.request, request) {
                return;
            }
        }
        self.mailbox.slot_cv.notify_one();
    }

    /// 取走一份已完成的结果。没有则立即返回,不阻塞 UI。
    pub fn poll(&self) -> Option<SnapResult> {
        lock(&self.mailbox.result).take()
    }

    #[cfg(test)]
    pub(crate) fn poll_timeout(&self, timeout: Duration) -> Option<SnapResult> {
        use std::time::Instant;

        let mut result = lock(&self.mailbox.result);
        let started = Instant::now();
        loop {
            if let Some(result) = result.take() {
                return Some(result);
            }
            let remaining = timeout.checked_sub(started.elapsed())?;
            let (guard, status) = self
                .mailbox
                .result_cv
                .wait_timeout(result, remaining)
                .unwrap_or_else(|err| err.into_inner());
            result = guard;
            if status.timed_out() {
                return result.take();
            }
        }
    }
}

impl Drop for SnapWorker {
    fn drop(&mut self) {
        {
            let mut slot = lock(&self.mailbox.slot);
            slot.stop = true;
        }
        self.mailbox.slot_cv.notify_one();
        // `JoinHandle` 的 Drop 只分离,不 join。卡在平台 hit 时不能拖住会话退出。
        drop(self.thread.take());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

/// 保留代际更大(或相等)的请求。返回是否写入。
fn store_latest(slot: &mut Option<SnapRequest>, request: SnapRequest) -> bool {
    let replace = slot
        .map(|current| request.generation >= current.generation)
        .unwrap_or(true);
    if replace {
        *slot = Some(request);
    }
    replace
}

fn worker_loop(snap: FrameSnap, mailbox: Arc<Mailbox>) {
    loop {
        let Some(request) = wait_request(&mailbox) else {
            return;
        };
        let result = snap.query(request);
        if lock(&mailbox.slot).request.is_some() {
            continue;
        }
        publish(&mailbox, result);
    }
}

fn wait_request(mailbox: &Mailbox) -> Option<SnapRequest> {
    let mut slot = lock(&mailbox.slot);
    loop {
        if let Some(request) = slot.request.take() {
            return Some(request);
        }
        if slot.stop {
            return None;
        }
        slot = mailbox
            .slot_cv
            .wait(slot)
            .unwrap_or_else(|err| err.into_inner());
    }
}

fn publish(mailbox: &Mailbox, result: SnapResult) {
    let stored = {
        let mut slot = lock(&mailbox.result);
        let replace = slot
            .as_ref()
            .map(|current| result.generation >= current.generation)
            .unwrap_or(true);
        if replace {
            *slot = Some(result);
        }
        replace
    };
    mailbox.result_cv.notify_one();
    if stored {
        if let Some(wake) = &mailbox.wake {
            wake();
        }
    }
}
