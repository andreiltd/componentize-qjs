//! WASI SDK cooperative pthreads for pending sync work and console output.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr;

use super::{TaskInner, TaskState, handle_event};
use crate::abi::{Event, waitable_set_wait};
use crate::{CtxExt, with_ctx};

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
    if let Some(task) = TaskState::run_until_blocked() {
        // Leave room for native frames in addition to QuickJS's 1 MiB stack limit.
        spawn(Some(2 << 20), move || run(task));
    }
}

/// Start a detached worker outside QuickJS. `pthread_create` can switch threads
/// before returning, but these workers never run in parallel.
pub(crate) fn spawn<F: FnOnce() + 'static>(stack_size: Option<usize>, work: F) {
    /// Take ownership of the closure once on the new thread's stack.
    extern "C" fn start<F: FnOnce()>(arg: *mut c_void) -> *mut c_void {
        // SAFETY: `spawn` passes a boxed closure of this exact type.
        let work = unsafe { *Box::from_raw(arg.cast::<F>()) };
        work();
        ptr::null_mut()
    }

    let mut attr = MaybeUninit::uninit();
    let mut thread = MaybeUninit::uninit();

    // SAFETY: these are cooperative threads in one unshared Wasm instance,
    // not parallel OS threads. The worker takes sole ownership of the closure.
    unsafe {
        assert_eq!(libc::pthread_attr_init(attr.as_mut_ptr()), 0);
        let mut attr = attr.assume_init();

        if let Some(size) = stack_size {
            assert_eq!(libc::pthread_attr_setstacksize(&mut attr, size), 0);
        }

        let detached = libc::PTHREAD_CREATE_DETACHED;
        assert_eq!(libc::pthread_attr_setdetachstate(&mut attr, detached), 0);

        let arg = Box::into_raw(Box::new(work)).cast();
        let status = libc::pthread_create(thread.as_mut_ptr(), &attr, start::<F>, arg);
        libc::pthread_attr_destroy(&mut attr);
        assert_eq!(status, 0, "failed to create a cooperative worker");
    }
}

/// Wait outside QuickJS and dispatch each event with its owning task active.
fn run(mut task: TaskInner) {
    loop {
        let set = task.waitable_set.expect("worker has no waitable set");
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
