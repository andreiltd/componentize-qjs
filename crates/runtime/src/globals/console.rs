//! Native console methods backed by WASI standard streams.

use std::io::{self, Write};

use rquickjs::function::Rest;
use rquickjs::{CatchResultExt, Coerced, Ctx, Function, Object, Result, Value};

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
