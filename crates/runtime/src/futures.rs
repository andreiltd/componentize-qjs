//! component-model future operations using rquickjs classes.
use rquickjs::class::{Class, JsClass, Trace};
use rquickjs::function::{Rest, This};
use rquickjs::object::Accessor;
use rquickjs::{CatchResultExt, Ctx, Function, Object, Persistent, Promise, Value};
use rquickjs::{JsLifetime, function};

use crate::CtxExt;
use crate::abi::{CopyResult, is_blocked_raw, unpack_copy_result};
use crate::buffer::BufferGuard;
use crate::endpoint::CopyEnd;
use crate::result::JsCompletion;
use crate::task::Pending;
use crate::{QjsCallContext, resolve_promise, symbol_dispose, with_ctx};

/// A received future is awaitable, but its underlying endpoint must not be:
/// resolving a Promise with a thenable would read it instead of transferring it.
#[derive(Trace, JsLifetime)]
struct FutureView<'js> {
    handle: Class<'js, FutureReadable<'js>>,
}

impl<'js> JsClass<'js> for FutureView<'js> {
    const NAME: &'static str = "FutureView";
    type Mutable = rquickjs::class::Readable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<Object<'js>>> {
        let proto = Object::new(ctx.clone())?;
        let handle = |this: This<Class<'js, Self>>| this.0.borrow().handle.clone();
        let read = move |this, ctx| future_read(This(handle(this)), ctx);
        let cancel = move |this, ctx| future_cancel_read(This(handle(this)), ctx);
        let dispose = move |this, ctx| future_drop_readable(This(handle(this)), ctx);
        let then = move |this, ctx, callbacks: Rest<Value<'js>>| {
            let promise = read(this, ctx)?;
            promise.then()?.call::<_, Value>((This(promise), callbacks))
        };

        proto.prop("handle", Accessor::from(handle))?;
        proto.set("then", Function::new(ctx.clone(), then)?)?;
        proto.set("read", Function::new(ctx.clone(), read)?)?;
        proto.set("cancelRead", Function::new(ctx.clone(), cancel)?)?;

        let drop_fn = Function::new(ctx.clone(), dispose)?;
        proto.set("drop", drop_fn.clone())?;
        proto.set(symbol_dispose(ctx)?, drop_fn)?;

        Ok(Some(proto))
    }

    fn constructor(_ctx: &Ctx<'js>) -> rquickjs::Result<Option<function::Constructor<'js>>> {
        Ok(None)
    }
}

/// Unwrap only native views, without looking up properties on user thenables.
pub(crate) fn into_handle(value: Value<'_>) -> Value<'_> {
    if let Ok(view) = Class::<FutureView>::from_value(&value) {
        return view.borrow().handle.clone().into_value();
    }

    value
}

#[derive(Trace, JsLifetime)]
pub(crate) struct FutureReadable<'js> {
    #[qjs(skip_trace)]
    pub(crate) end: CopyEnd,
    promise: Option<Promise<'js>>,
}

impl FutureReadable<'_> {
    fn new(type_index: u32, handle: u32) -> Self {
        Self {
            end: CopyEnd::new_future(type_index, handle),
            promise: None,
        }
    }
}

impl<'js> JsClass<'js> for FutureReadable<'js> {
    const NAME: &'static str = "FutureReadable";
    type Mutable = rquickjs::class::Writable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<Object<'js>>> {
        let proto = Object::new(ctx.clone())?;
        proto.set("read", Function::new(ctx.clone(), future_read)?)?;
        proto.set(
            "cancelRead",
            Function::new(ctx.clone(), future_cancel_read)?,
        )?;

        let drop_fn = Function::new(ctx.clone(), future_drop_readable)?;
        proto.set("drop", drop_fn.clone())?;

        let dispose_sym = symbol_dispose(ctx)?;
        proto.set(dispose_sym, drop_fn)?;

        Ok(Some(proto))
    }

    fn constructor(_ctx: &Ctx<'js>) -> rquickjs::Result<Option<function::Constructor<'js>>> {
        Ok(None)
    }
}

#[derive(Trace, JsLifetime)]
pub(crate) struct FutureWritable {
    #[qjs(skip_trace)]
    pub(crate) end: CopyEnd,
}

impl FutureWritable {
    fn new(type_index: u32, handle: u32) -> Self {
        Self {
            end: CopyEnd::new_future(type_index, handle),
        }
    }
}

impl<'js> JsClass<'js> for FutureWritable {
    const NAME: &'static str = "FutureWritable";
    type Mutable = rquickjs::class::Writable;

    fn prototype(ctx: &Ctx<'js>) -> rquickjs::Result<Option<Object<'js>>> {
        let proto = Object::new(ctx.clone())?;
        proto.set("write", Function::new(ctx.clone(), future_write)?)?;
        proto.set(
            "cancelWrite",
            Function::new(ctx.clone(), future_cancel_write)?,
        )?;

        let drop_fn = Function::new(ctx.clone(), future_drop_writable)?;
        proto.set("drop", drop_fn.clone())?;

        let dispose_sym = symbol_dispose(ctx)?;
        proto.set(dispose_sym, drop_fn)?;

        Ok(Some(proto))
    }

    fn constructor(_ctx: &Ctx<'js>) -> rquickjs::Result<Option<function::Constructor<'js>>> {
        Ok(None)
    }
}

pub(crate) fn register_future_classes(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    Class::<FutureView>::define(&ctx.globals())?;
    Class::<FutureReadable>::define(&ctx.globals())?;
    Class::<FutureWritable>::define(&ctx.globals())?;
    Ok(())
}

/// Lift an incoming endpoint without starting a read.
pub(crate) fn lift_future<'js>(
    ctx: &Ctx<'js>,
    type_index: u32,
    handle: u32,
) -> rquickjs::Result<Value<'js>> {
    let handle = Class::instance(ctx.clone(), FutureReadable::new(type_index, handle))?;
    let view = Class::instance(ctx.clone(), FutureView { handle })?;

    Ok(view.into_value())
}

pub(crate) fn make_future<'js>(ctx: Ctx<'js>, type_index: u32) -> rquickjs::Result<Value<'js>> {
    let ty = ctx
        .wit()
        .iter_futures()
        .nth(type_index as usize)
        .ok_or_else(|| rquickjs::Exception::throw_range(&ctx, "unknown WIT future type"))?;

    let handles = unsafe { ty.new()() };
    let tx_handle = (handles >> 32) as u32;
    let rx_handle = (handles & 0xFFFF_FFFF) as u32;

    let tx = Class::instance(ctx.clone(), FutureWritable::new(type_index, tx_handle))?;
    let rx = Class::instance(ctx.clone(), FutureReadable::new(type_index, rx_handle))?;

    let result = rquickjs::Object::new(ctx)?;
    result.set("writable", tx.into_inner())?;
    result.set("readable", rx)?;

    Ok(result.into_value())
}

/// Adapt a Promise or already-settled payload using the signature's future type.
pub(crate) fn lower_future_value<'js>(
    ctx: &Ctx<'js>,
    type_index: u32,
    value: Value<'js>,
) -> rquickjs::Result<u32> {
    if !ctx.task().is_active() {
        return Err(rquickjs::Error::new_from_js(
            value.type_name(),
            "WIT future lowering requires an active async call",
        ));
    }

    let wit: Object = ctx.globals().get("wit")?;
    let future: Function = wit.get("Future")?;
    let from: Function = future.get("from")?;
    let pair: Object = from.call((value, type_index))?;
    let readable: Value = pair.get("readable")?;
    let readable = Class::<FutureReadable>::from_value(&readable)?;
    let handle = readable.borrow_mut().end.begin_transfer(type_index)?;

    Ok(handle)
}

/// Share one pending or settled read between the endpoint and its awaitable view.
fn future_read<'js>(
    this: This<Class<'js, FutureReadable<'js>>>,
    ctx: Ctx<'js>,
) -> rquickjs::Result<Promise<'js>> {
    {
        let readable = this.0.borrow();

        if let Some(promise) = &readable.promise {
            return Ok(promise.clone());
        }

        if !readable.end.has_handle() {
            return Err(rquickjs::Exception::throw_type(
                &ctx,
                "future already dropped or transferred",
            ));
        }
    }

    ctx.task().ensure_active(&ctx)?;
    let (handle, type_index) = this.0.borrow().end.begin_op()?;

    let (promise, resolve, reject) = ctx.promise()?;
    this.0.borrow_mut().promise = Some(promise.clone());
    let ty = ctx.wit().future(type_index as usize);

    let buffer = BufferGuard::new_zeroed(ty.abi_payload_size(), ty.abi_payload_align());
    let mut call = QjsCallContext::default();

    let code = unsafe { ty.read()(handle, buffer.ptr().cast()) };

    if is_blocked_raw(code) {
        this.0.borrow_mut().end.mark_blocked();
        let pending = Pending::FutureRead {
            call,
            buffer,
            resolve: Persistent::save(&ctx, resolve),
            reject: Persistent::save(&ctx, reject),
            wrapper: Persistent::save(&ctx, this.0.into_inner().into_value()),
        };

        ctx.task().register(handle, pending);
    } else {
        finish_read(&ctx, &this.0, &mut call, buffer, code)?.settle(&resolve, &reject)?;
    }

    Ok(promise)
}

/// Finish any future read: update its cached promise, then lift or reject.
///
/// The ABI buffer is released after lifting. The caller retains the conversion
/// context through promise settlement so its resource guards remain alive.
fn finish_read<'js>(
    ctx: &Ctx<'js>,
    class: &Class<'js, FutureReadable<'js>>,
    call: &mut QjsCallContext,
    buffer: BufferGuard,
    code: u32,
) -> rquickjs::Result<JsCompletion<'js>> {
    let (_, result) = unpack_copy_result(code).expect("future read completion must not block");
    let (type_index, finished) = {
        let mut readable = class.borrow_mut();
        readable.end.mark_completed(result);

        let finished = if result == CopyResult::Cancelled {
            readable.promise = None;
            None
        } else {
            readable.end.begin_drop()?
        };

        (readable.end.type_index(), finished)
    };

    let ty = ctx.wit().future(type_index as usize);

    // A terminal read can release the endpoint; the cached Promise serves later reads.
    if let Some(handle) = finished {
        unsafe { ty.drop_readable()(handle) };
    }

    let completion = match result {
        CopyResult::Completed => {
            unsafe { ty.lift(call, buffer.ptr()) };

            let val = call
                .maybe_pop_value(ctx)?
                .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
            JsCompletion::Return(val)
        }
        CopyResult::Dropped | CopyResult::Cancelled => {
            let message = if result == CopyResult::Dropped {
                "future writer dropped"
            } else {
                "future read cancelled"
            };

            let reason = rquickjs::String::from_str(ctx.clone(), message)?.into_value();
            JsCompletion::Throw(reason)
        }
    };

    drop(buffer);
    Ok(completion)
}

/// Finish any future write, committing ownership only if its value was consumed.
fn finish_write<'js>(
    ctx: &Ctx<'js>,
    class: &Class<'js, FutureWritable>,
    call: &mut QjsCallContext,
    buffer: BufferGuard,
    code: u32,
) -> Value<'js> {
    let (_, result) = unpack_copy_result(code).expect("future write completion must not block");
    let success = result == CopyResult::Completed;
    drop(buffer);

    call.complete_transfers(usize::from(success));
    class.borrow_mut().end.mark_completed(result);
    Value::new_bool(ctx.clone(), success)
}

pub(crate) fn future_cancel_read<'js>(
    this: This<Class<'js, FutureReadable<'js>>>,
    ctx: Ctx<'js>,
) -> rquickjs::Result<Value<'js>> {
    let (handle, type_index) = this.0.borrow().end.begin_cancel()?;
    let ty = ctx.wit().future(type_index as usize);

    ctx.task().unjoin(handle);
    let code = unsafe { ty.cancel_read()(handle) };

    match unpack_copy_result(code) {
        None => {
            ctx.task().rejoin(handle);
            this.0.borrow_mut().end.mark_cancel_blocked();
            Ok(Value::new_undefined(ctx))
        }
        Some((_progress, result)) => {
            handle_read_event(handle, code);
            Ok(Value::new_number(ctx, result as u32 as f64))
        }
    }
}

fn future_drop_readable<'js>(
    this: This<Class<'js, FutureReadable<'js>>>,
    ctx: Ctx<'js>,
) -> rquickjs::Result<()> {
    let (handle, type_index) = {
        let mut readable = this.0.borrow_mut();
        let handle = readable.end.begin_drop()?;
        readable.promise = None;
        (handle, readable.end.type_index())
    };

    if let Some(handle) = handle {
        let ty = ctx.wit().future(type_index as usize);
        unsafe { ty.drop_readable()(handle) };
    }

    Ok(())
}

fn future_write<'js>(
    this: This<Class<'js, FutureWritable>>,
    ctx: Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    ctx.task().ensure_active(&ctx)?;
    let (handle, type_index) = this.0.borrow().end.begin_op()?;

    let (promise, resolve, _reject) = ctx.promise()?;
    let ty = ctx.wit().future(type_index as usize);

    let buffer = BufferGuard::new_zeroed(ty.abi_payload_size(), ty.abi_payload_align());

    let mut call = QjsCallContext::default();
    call.push_value(&ctx, value);
    unsafe { ty.lower(&mut call, buffer.ptr()) };

    let code = unsafe { ty.write()(handle, buffer.ptr().cast()) };

    if is_blocked_raw(code) {
        this.0.borrow_mut().end.mark_blocked();
        let pending = Pending::FutureWrite {
            call,
            buffer,
            resolve: Persistent::save(&ctx, resolve),
            wrapper: Persistent::save(&ctx, this.0.into_inner().into_value()),
        };
        ctx.task().register(handle, pending);
    } else {
        let result = finish_write(&ctx, &this.0, &mut call, buffer, code);

        resolve
            .call::<_, Value>((result,))
            .expect("resolve future write");
    }

    Ok(promise.into_value())
}

pub(crate) fn future_cancel_write<'js>(
    this: This<Class<'js, FutureWritable>>,
    ctx: Ctx<'js>,
) -> rquickjs::Result<Value<'js>> {
    let (handle, type_index) = this.0.borrow().end.begin_cancel()?;
    let ty = ctx.wit().future(type_index as usize);
    ctx.task().unjoin(handle);
    let code = unsafe { ty.cancel_write()(handle) };

    match unpack_copy_result(code) {
        None => {
            ctx.task().rejoin(handle);
            this.0.borrow_mut().end.mark_cancel_blocked();
            Ok(Value::new_undefined(ctx))
        }
        Some((_progress, result)) => {
            handle_write_event(handle, code);
            Ok(Value::new_number(ctx, result as u32 as f64))
        }
    }
}

fn future_drop_writable<'js>(
    this: This<Class<'js, FutureWritable>>,
    ctx: Ctx<'js>,
) -> rquickjs::Result<()> {
    let (handle, type_index) = {
        let mut writable = this.0.borrow_mut();
        (writable.end.begin_drop()?, writable.end.type_index())
    };

    if let Some(handle) = handle {
        let ty = ctx.wit().future(type_index as usize);
        unsafe { ty.drop_writable()(handle) };
    }
    Ok(())
}

/// Handle a future-write completion event in the async callback.
pub(crate) fn handle_write_event(handle: u32, result: u32) {
    let pending = with_ctx(|ctx| ctx.task().take(handle));

    let Pending::FutureWrite {
        mut call,
        buffer,
        resolve,
        wrapper,
    } = pending
    else {
        unreachable!("expected FutureWrite pending");
    };

    let result = with_ctx(|ctx| {
        let w = wrapper.restore(ctx).unwrap();
        let class = Class::<FutureWritable>::from_value(&w).unwrap();
        let value = finish_write(ctx, &class, &mut call, buffer, result);
        Some(Persistent::save(ctx, value))
    });

    resolve_promise(resolve, result);
}

/// Handle a future-read completion event in the async callback.
pub(crate) fn handle_read_event(handle: u32, result: u32) {
    let pending = with_ctx(|ctx| ctx.task().take(handle));

    let Pending::FutureRead {
        mut call,
        buffer,
        resolve,
        reject,
        wrapper,
    } = pending
    else {
        unreachable!("expected FutureRead pending");
    };

    with_ctx(|ctx| {
        let value = wrapper.restore(ctx).unwrap();
        let class = Class::<FutureReadable>::from_value(&value).unwrap();

        finish_read(ctx, &class, &mut call, buffer, result)
            .catch(ctx)
            .expect("Failed to finish future read")
            .settle_persistent(ctx, resolve, reject);
    });
}
