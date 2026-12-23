//! WASIp3 cooperative workers for pending sync work and console output.

use std::ffi::c_void;
use std::ptr;
use std::thread;

use super::{TaskInner, TaskState, handle_event};
use crate::abi::{Event, waitable_set_wait};
use crate::{CtxExt, with_ctx};

unsafe extern "C" {
    fn __wasilibc_task_context_get() -> *mut c_void;
    fn __wasilibc_task_context_set(context: *mut c_void);
}

/// SDK 35 shares TLS between implicit threads. Its task hook saves this slot
/// across callback suspension instead of switching the whole TLS block.
pub(crate) fn save(set: u32) {
    // SAFETY: the slot belongs exclusively to this task until its next callback.
    unsafe {
        assert!(__wasilibc_task_context_get().is_null());
        __wasilibc_task_context_set(ptr::without_provenance_mut(set as usize));
    }
}

/// Clear the waitable set left by `save` before running any more JavaScript.
pub(crate) fn take() -> u32 {
    // SAFETY: only `save` populates this slot, and the value is never dereferenced.
    unsafe {
        let set = __wasilibc_task_context_get();
        assert!(!set.is_null(), "missing suspended task state");
        __wasilibc_task_context_set(ptr::null_mut());
        set.addr() as u32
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
    let Some(set) = TaskState::run_until_blocked() else {
        return;
    };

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

/// Wait for events outside QuickJS until the task is finished.
fn run(set: u32) {
    loop {
        let mut payload = [0; 2];
        // SAFETY: the task owns this set and the ABI writes two u32s on this stack.
        let code = unsafe { waitable_set_wait(set, payload.as_mut_ptr()) };

        with_ctx(|ctx| ctx.task().resume(set));
        handle_event(Event::decode(code, payload[0], payload[1]));

        if TaskState::run_until_blocked().is_none() {
            return;
        }
    }
}
