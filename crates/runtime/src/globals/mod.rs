//! JavaScript globals provided by the runtime independently of WIT bindings.
pub(crate) mod console;

use rquickjs::{CatchResultExt, Ctx};

/// Install globals before evaluating the shim and user modules.
pub(crate) fn register(ctx: &Ctx<'_>, stub_wasi: bool) -> Result<(), String> {
    console::register(ctx, stub_wasi)
        .catch(ctx)
        .map_err(|e| format!("Failed to install console: {e}"))
}
