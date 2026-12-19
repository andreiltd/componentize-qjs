//! Stream convenience algorithms, separate from native ABI reads and writes.

use std::cell::Cell;

use rquickjs::class::Class;
use rquickjs::function::{Opt, This};
use rquickjs::{Ctx, Function, Object, Value};

use super::{StreamWritable, stream_write_one};
use crate::CtxExt;
use crate::typed_array;

/// Install the public convenience methods on the writable prototype.
pub(super) fn register<'js>(ctx: &Ctx<'js>, prototype: &Object<'js>) -> rquickjs::Result<()> {
    prototype.set("writeAll", Function::new(ctx.clone(), stream_write_all)?)?;
    prototype.set(
        "writeIterableItem",
        Function::new(ctx.clone(), stream_write_iterable_item)?,
    )
}

/// Write matching typed arrays as batches and all other iterable items as scalars.
///
/// Inspect the endpoint without retaining its borrow across writes, dispatch the
/// appropriate writer, then map its progress to a promise of full completion.
fn stream_write_iterable_item<'js>(
    this: This<Class<'js, StreamWritable>>,
    ctx: Ctx<'js>,
    data: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let (type_index, closed) = {
        let writable = this.0.borrow();
        (writable.end.type_index(), writable.end.is_closed())
    };

    if closed {
        let result = Value::new_number(ctx.clone(), 0.0);
        return map_write_completion(ctx, result, 1);
    }

    let ty = ctx.wit().stream(type_index as usize);
    let batch_len = typed_array::stream_batch_len(&data, ty)?;
    let expected = batch_len.unwrap_or(1);

    let result = if batch_len.is_some() {
        stream_write_all(this, ctx.clone(), data)?
    } else {
        stream_write_one(this, ctx.clone(), data)?
    };

    map_write_completion(ctx, result, expected)
}

/// Map an immediate or promised write count to a promise of full completion.
fn map_write_completion<'js>(
    ctx: Ctx<'js>,
    result: Value<'js>,
    expected: usize,
) -> rquickjs::Result<Value<'js>> {
    let Some(promise) = result.as_object() else {
        let written: usize = result.get()?;
        let (promise, resolve, _) = ctx.promise()?;

        resolve.call::<_, ()>((written == expected,))?;
        return Ok(promise.into_value());
    };

    let then: Function = promise.get("then")?;
    let complete = Function::new(ctx, move |count| {
        write_count(count).map(|written| written == expected)
    })?;

    then.call((This(result), complete))
}

/// A custom thenable can invoke its callback without a write count.
fn write_count(Opt(count): Opt<usize>) -> rquickjs::Result<usize> {
    count.ok_or_else(|| rquickjs::Error::new_from_js("undefined", "write count"))
}

/// Write an entire buffer, preserving immediate completion for empty or closed writes.
fn stream_write_all<'js>(
    this: This<Class<'js, StreamWritable>>,
    ctx: Ctx<'js>,
    buffer: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    write_all_step(ctx, this.0, buffer, 0)
}

/// Write a suffix, retain its JS values, and continue after the promise settles.
///
/// Validate progress before slicing, stop on closure, and consume captured values
/// only once even when a custom writer supplies its own thenable.
fn write_all_step<'js>(
    ctx: Ctx<'js>,
    stream: Class<'js, StreamWritable>,
    buffer: Value<'js>,
    total: usize,
) -> rquickjs::Result<Value<'js>> {
    if stream.borrow().end.is_closed() {
        return Ok(Value::new_number(ctx, total as f64));
    }

    let buffer_len = write_all_buffer_len(&buffer)?;

    if buffer_len == 0 {
        return Ok(Value::new_number(ctx, total as f64));
    }

    let write: Function = stream.get("write")?;
    let result: Value = write.call((This(stream.clone()), buffer.clone()))?;
    let promise = result
        .as_object()
        .ok_or_else(|| rquickjs::Error::new_from_js("value", "promise"))?;
    let then: Function = promise.get("then")?;

    let pending = Cell::new(Some((stream, buffer)));
    let next = move |ctx: Ctx<'js>, count| {
        let count = write_count(count)?;
        let (stream, buffer) = pending
            .take()
            .ok_or_else(|| rquickjs::Error::new_from_js("undefined", "write buffer"))?;
        let buffer_len = write_all_buffer_len(&buffer)?;

        if count > buffer_len {
            return Err(rquickjs::Exception::throw_range(
                &ctx,
                &format!("stream write reported {count} items for a {buffer_len}-item buffer"),
            ));
        }

        if stream.borrow().end.is_closed() {
            return Ok(Value::new_number(ctx, (total + count) as f64));
        }

        if count == 0 {
            return Err(rquickjs::Exception::throw_range(
                &ctx,
                "stream write made no progress",
            ));
        }

        let obj = buffer
            .as_object()
            .ok_or_else(|| rquickjs::Error::new_from_js(buffer.type_of().as_str(), "array"))?;
        let slice: Function = obj.get("slice")?;
        let suffix = slice.call((This(buffer), count))?;

        write_all_step(ctx, stream, suffix, total + count)
    };

    then.call((This(result), Function::new(ctx, next)?))
}

/// Preserve native array lengths and checked numeric conversion for writeAll.
fn write_all_buffer_len(value: &Value<'_>) -> rquickjs::Result<usize> {
    if let Some(array) = value.as_array() {
        return Ok(array.len());
    }

    let object = value
        .as_object()
        .ok_or_else(|| rquickjs::Error::new_from_js(value.type_of().as_str(), "array"))?;

    object.get("length")
}
