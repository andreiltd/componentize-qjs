//! Shared export lookup, argument binding, invocation, and async completion.

use heck::ToUpperCamelCase;
use rquickjs::function::{Args, Constructor, Rest};
use rquickjs::{Ctx, Exception, Function, Object, Persistent, Value};
use wit_dylib_ffi::{ExportFunction, Type};

use crate::trivia::{fn_lookup, iface_lookup, resolve_alias};
use crate::wit_imports::{FuncKind, classify};
use crate::{CtxExt, coerce_fn};

/// A resolved export with its arguments and JavaScript receiver already bound.
pub(crate) enum ExportCall<'js> {
    /// A freestanding function, resource method, or static method.
    Function(Function<'js>, Args<'js>),
    /// A resource constructor, invoked with JavaScript construction semantics.
    Constructor(Constructor<'js>, Args<'js>),
}

impl<'js> ExportCall<'js> {
    /// Invoke the resolved function or resource constructor.
    pub(crate) fn invoke(self) -> rquickjs::Result<Value<'js>> {
        match self {
            Self::Function(function, args) => function.call_arg(args),
            Self::Constructor(constructor, args) => constructor.construct_args(args),
        }
    }

    /// Invoke an async export and attach its canonical completion callbacks.
    ///
    /// For a direct `future<T>` result, an ordinary function can hand off the
    /// payload Promise immediately. An `async` function's Promise represents
    /// the call itself and can still resolve to an explicit endpoint.
    pub(crate) fn invoke_async(self, ctx: &Ctx<'js>, func: ExportFunction) -> rquickjs::Result<()> {
        let direct_future = match (&self, func.result().map(resolve_alias)) {
            (Self::Function(function, _), Some(Type::Future(_))) => {
                // SAFETY: QuickJS only inspects the class of this live function.
                !unsafe { rquickjs::qjs::JS_IsAsyncFunction(function.as_raw()) }
            }
            _ => false,
        };

        let completion = ctx.task().completion();
        // Native promise resolution assimilates thenables, accepts immediate
        // values, and ignores repeated settlements and throws after settlement.
        let (promise, resolve, reject) = ctx.promise()?;

        match self.invoke() {
            Ok(value) if direct_future => {
                let completion = completion.upgrade().expect("active export");
                let val = Persistent::save(ctx, value);

                completion.borrow_mut().settle(func, val, false);
                return Ok(());
            }
            Ok(value) => resolve.call::<_, ()>((value,))?,
            Err(rquickjs::Error::Exception) => reject.call::<_, ()>((ctx.catch(),))?,
            Err(error) => return Err(error),
        }

        let fulfilled = completion.clone();
        let then = promise.then()?;

        let resolve = Function::new(
            ctx.clone(),
            coerce_fn(move |ctx: Ctx<'_>, args: Rest<Value<'_>>| {
                let value = args
                    .0
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));

                // Record settlement for the owning export; another task may be draining jobs.
                if let Some(fulfilled) = fulfilled.upgrade() {
                    fulfilled
                        .borrow_mut()
                        .settle(func, Persistent::save(&ctx, value), false);
                }
                Ok(Value::new_undefined(ctx))
            }),
        )?;

        let reject = Function::new(
            ctx.clone(),
            coerce_fn(move |ctx: Ctx<'_>, args: Rest<Value<'_>>| {
                let reason = args
                    .0
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));

                if let Some(completion) = completion.upgrade() {
                    completion
                        .borrow_mut()
                        .settle(func, Persistent::save(&ctx, reason), true);
                }
                Ok(Value::new_undefined(ctx))
            }),
        )?;

        let mut args = Args::new(ctx.clone(), 2);
        args.this(promise)?;
        args.push_arg(resolve)?;
        args.push_arg(reject)?;
        then.call_arg(args)
    }
}

/// Resolve an export's namespace/member and bind its receiver and arguments.
///
/// Resource methods consume the first canonical argument as `this`; static
/// methods bind their class instead. Other exports preserve every argument.
pub(crate) fn prepare_export<'js>(
    ctx: &Ctx<'js>,
    func: ExportFunction,
    mut values: impl ExactSizeIterator<Item = Persistent<Value<'static>>>,
) -> rquickjs::Result<ExportCall<'js>> {
    let kind = classify(func.name());

    let receiver = if matches!(kind, FuncKind::Method { .. }) {
        let recv = values
            .next()
            .ok_or_else(|| Exception::throw_type(ctx, "no resource method receiver"))?
            .restore(ctx)?;
        Some(recv)
    } else {
        None
    };

    let mut args = Args::new(ctx.clone(), values.len());

    for val in values {
        args.push_arg(val.restore(ctx)?)?;
    }

    match kind {
        FuncKind::Constructor { resource } => {
            let scope = export_scope(ctx, func.interface())?;
            let ctor = scope.get(resource.to_upper_camel_case())?;
            Ok(ExportCall::Constructor(ctor, args))
        }
        FuncKind::Method { method, .. } => {
            let recv = receiver.expect("method receiver was consumed above");
            let obj = recv.as_object().ok_or_else(|| {
                Exception::throw_type(ctx, "resource method receiver is not an object")
            })?;
            let func = obj.get(fn_lookup(ctx, method))?;
            args.this(recv)?;
            Ok(ExportCall::Function(func, args))
        }
        FuncKind::Static { resource, method } => {
            let scope = export_scope(ctx, func.interface())?;
            let class: Object = scope.get(resource.to_upper_camel_case())?;
            let function = class.get(fn_lookup(ctx, method))?;
            args.this(class)?;
            Ok(ExportCall::Function(function, args))
        }
        FuncKind::Freestanding => {
            let scope = export_scope(ctx, func.interface())?;
            let function = scope.get(fn_lookup(ctx, func.name()))?;
            Ok(ExportCall::Function(function, args))
        }
    }
}

/// Select the root or interface-scoped user module namespace.
fn export_scope<'js>(ctx: &Ctx<'js>, ifc: Option<&'static str>) -> rquickjs::Result<Object<'js>> {
    let exports = ctx.user_module().exports(ctx)?;

    match ifc {
        Some(ifc) => exports.get(iface_lookup(ctx, ifc)),
        None => Ok(exports),
    }
}
