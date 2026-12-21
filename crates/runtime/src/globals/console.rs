//! Native console methods backed by WASI standard streams.

use std::io::{self, Write};

#[cfg(all(feature = "coop-threads", target_env = "p3"))]
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};

use rquickjs::function::Rest;
use rquickjs::{CatchResultExt, Coerced, Ctx, Function, Object, Result, Value};

/// Per-component console queue shared by cooperative tasks.
///
/// A WASI write can suspend the caller and let another export enter QuickJS.
/// Console methods enqueue formatted lines so a single writer can write them
/// in order outside QuickJS.
#[cfg(all(feature = "coop-threads", target_env = "p3"))]
#[derive(Default)]
pub(crate) struct Output {
    /// Pending `(stderr, line)` pairs, including the trailing newline.
    /// `true` selects stderr and `false` selects stdout.
    lines: RefCell<VecDeque<(bool, String)>>,
    /// Set before spawning the writer and cleared when it finishes draining.
    /// The queue can be empty while the writer is still sending the last line.
    writing: Cell<bool>,
}

#[cfg(all(feature = "coop-threads", target_env = "p3"))]
impl Output {
    /// Queue a complete line without suspending the active JavaScript task.
    fn write(&self, stderr: bool, line: String) {
        self.lines.borrow_mut().push_back((stderr, line));
    }

    /// Claim the queue before starting a writer, since thread creation can yield.
    pub(crate) fn start_writer(&self) {
        if self.lines.borrow().is_empty() || self.writing.replace(true) {
            return;
        }

        // Keep the WASI SDK's 128 KiB stack rather than Rust's 2 MiB default.
        crate::task::coop::spawn(128 << 10, || crate::JsState::get().console.drain());
    }

    /// Write outside QuickJS. A WASI write can suspend and let another export run,
    /// so neither a queue borrow nor an active JS task may span the write.
    pub(crate) fn drain(&self) {
        loop {
            let line = self.lines.borrow_mut().pop_front();
            let Some((stderr, text)) = line else {
                break;
            };

            emit(stderr, &text);
        }

        self.writing.set(false);
    }
}

/// Zero-sized console output for runtimes that write directly to WASI.
#[cfg(not(all(feature = "coop-threads", target_env = "p3")))]
#[derive(Default)]
pub(crate) struct Output;

#[cfg(not(all(feature = "coop-threads", target_env = "p3")))]
impl Output {
    /// Write each line synchronously in the calling task.
    fn write(&self, stderr: bool, line: String) {
        emit(stderr, &line);
    }

    /// Direct writes need no background worker.
    pub(crate) fn start_writer(&self) {}

    /// Direct writes leave no queued diagnostics after initialization.
    pub(crate) fn drain(&self) {}
}

/// Install console before module evaluation, without touching WASI in stubbed components.
pub(crate) fn register<'js>(ctx: &Ctx<'js>, stub_wasi: bool) -> Result<()> {
    let globals = ctx.globals();

    // A root WIT import named `console` must remain callable.
    let console = match globals.get::<_, Option<Object>>("console")? {
        Some(import) => import,
        None => Object::new(ctx.clone())?,
    };

    let writer = |stderr| {
        if stub_wasi {
            Function::new(ctx.clone(), || ())
        } else {
            Function::new(ctx.clone(), move |args: Rest<Value<'js>>| {
                write_line(&args.0, stderr);
            })
        }
    };

    let log = writer(false)?;
    let warn = writer(true)?;
    console.set("log", log.clone())?;
    console.set("info", log.clone())?;
    console.set("debug", log)?;
    console.set("warn", warn.clone())?;
    console.set("error", warn)?;
    globals.set("console", console)
}

/// Keep formatting exceptions and stream errors from interrupting the caller.
fn write_line(args: &[Value<'_>], stderr: bool) {
    let mut line = String::new();

    for (index, value) in args.iter().enumerate() {
        if index != 0 {
            line.push(' ');
        }

        match format_arg(value).catch(value.ctx()) {
            Ok(text) => line.push_str(&text),
            Err(_) => line.push_str("[unprintable]"),
        }
    }

    line.push('\n');
    crate::JsState::get().console.write(stderr, line);
}

/// Console output is best effort, including when the host closes the stream.
fn emit(stderr: bool, line: &str) {
    if stderr {
        let _ = io::stderr().write_all(line.as_bytes());
    } else {
        let _ = io::stdout().write_all(line.as_bytes());
    }
}

/// Use QuickJS's JSON representation for objects and preserve error messages and frames.
fn format_arg(value: &Value<'_>) -> Result<String> {
    if let Some(symbol) = value.as_symbol() {
        let description = symbol
            .description()?
            .get::<Option<String>>()?
            .unwrap_or_default();

        return Ok(format!("Symbol({description})"));
    }

    if value.is_object()
        && !value.is_error()
        && let Some(json) = value.ctx().json_stringify(value)?
    {
        return json.to_string();
    }

    let mut text = value.get::<Coerced<String>>()?.0;

    if value.is_big_int() {
        text.push('n');
    }

    if let Some(error) = value.as_exception()
        && let Some(stack) = error.get::<_, Option<String>>("stack")?
        && !stack.is_empty()
    {
        text.push('\n');
        text.push_str(stack.trim_end_matches('\n'));
    }

    Ok(text)
}
