//! WASIp3 cooperative workers for pending sync work and console output.

use std::ffi::c_void;
use std::ptr;
use std::thread;

use super::{TaskInner, TaskState, handle_event};
use crate::abi::{Event, waitable_set_wait};
use crate::{CtxExt, JsState, with_ctx};

unsafe extern "C" {
    fn __wasilibc_task_context_get() -> *mut c_void;
    fn __wasilibc_task_context_set(context: *mut c_void);
}

/// SDK 35 shares TLS between implicit threads. Its task hook saves this slot
/// across callback suspension instead of switching the whole TLS block.
pub(crate) fn save(task: TaskInner) {
    // SAFETY: the slot belongs exclusively to this task until its next callback.
    unsafe {
        assert!(__wasilibc_task_context_get().is_null());
        __wasilibc_task_context_set(Box::into_raw(Box::new(task)).cast());
    }
}

/// Take back the box left by `save` before running any more JavaScript.
pub(crate) fn take() -> TaskInner {
    // SAFETY: only `save` populates this slot, and we clear it before taking ownership.
    unsafe {
        let ptr = __wasilibc_task_context_get();
        assert!(!ptr.is_null(), "missing suspended task state");
        __wasilibc_task_context_set(ptr::null_mut());
        *Box::from_raw(ptr.cast())
    }
}

impl TaskState {
    /// Sync results return through wit-dylib, never through `task.return`.
    pub(crate) fn init_sync(&self) {
        self.activate(TaskInner {
            returned: true,
            ..TaskInner::default()
        });
    }
}

/// Drain jobs queued by the call and result lowering. Hand blocked operations
/// to a worker before post-return, where host calls are forbidden.
pub(crate) fn finish_sync() {
    let Some(task) = TaskState::run_until_blocked() else {
        return;
    };

    // Only the handle is Send. Release the map borrow before spawn can switch threads.
    let set = task.waitable_set.expect("worker has no waitable set");
    let previous = JsState::get().worker_tasks.borrow_mut().insert(set, task);
    assert!(previous.is_none(), "waitable set already has a worker");

    // Leave room for native frames in addition to QuickJS's 1 MiB stack limit.
    spawn(2 << 20, move || run(set));
}

/// Start a cooperative worker outside QuickJS and detach it without waiting.
pub(crate) fn spawn(stack_size: usize, work: impl FnOnce() + Send + 'static) {
    let worker = thread::Builder::new()
        .stack_size(stack_size)
        .spawn(work)
        .expect("failed to create a cooperative worker");

    drop(worker);
}

/// Claim the task once, then wait outside QuickJS between events.
fn run(set: u32) {
    let mut task = JsState::get()
        .worker_tasks
        .borrow_mut()
        .remove(&set)
        .expect("missing cooperative worker task");

    loop {
        let mut payload = [0; 2];
        // SAFETY: the task owns this set and the ABI writes two u32s on this stack.
        let code = unsafe { waitable_set_wait(set, payload.as_mut_ptr()) };

        with_ctx(|ctx| ctx.task().activate(task));
        handle_event(Event::decode(code, payload[0], payload[1]));

        let Some(next) = TaskState::run_until_blocked() else {
            return;
        };

        task = next;
    }
}
