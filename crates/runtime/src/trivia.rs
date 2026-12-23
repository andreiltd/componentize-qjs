use crate::endpoint::EndpointError;
use crate::{CtxExt, with_ctx};

use heck::ToLowerCamelCase;
use rquickjs::function::IntoJsFunc;
use rquickjs::{Function, Object, Persistent, Result, Symbol, Value};
use wit_dylib_ffi::Type;

/// Follow named WIT aliases before choosing a JavaScript representation.
pub(crate) fn resolve_alias(mut ty: Type) -> Type {
    while let Type::Alias(alias) = ty {
        ty = alias.ty();
    }

    ty
}

impl From<EndpointError> for rquickjs::Error {
    /// Preserve JS-facing errors without coupling endpoint state to QuickJS.
    fn from(error: EndpointError) -> Self {
        let (from, message) = match error {
            EndpointError::NotIdle(kind) => (kind, "operation requires an idle endpoint"),
            EndpointError::WrongType(kind) => (kind, "matching WIT type"),
            EndpointError::InFlight(kind) => (kind, "cancel before dropping"),
            EndpointError::WriteInFlight => ("future", "await the write before dropping"),
            EndpointError::NotCancellable(kind) => (kind, "cancel without active operation"),
            EndpointError::Dropped => ("object", "already dropped"),
        };

        Self::new_from_js(from, message)
    }
}

/// Resolve a JS Promise with a saved result or `undefined`.
pub(crate) fn resolve_promise(
    resolve: Persistent<Function<'static>>,
    result: Option<Persistent<Value<'static>>>,
) {
    with_ctx(|ctx| {
        let resolve = resolve.restore(ctx).expect("restore promise resolver");
        let value = result.map_or_else(
            || Value::new_undefined(ctx.clone()),
            |value| value.restore(ctx).expect("restore promise result"),
        );

        resolve
            .call::<_, ()>((value,))
            .expect("Failed to resolve promise");
    });
}

/// Reject a JS Promise with a reason saved across an async operation.
pub(crate) fn reject_promise(
    reject: Persistent<Function<'static>>,
    reason: Persistent<Value<'static>>,
) {
    with_ctx(|ctx| {
        let reject = reject.restore(ctx).expect("restore promise rejecter");
        let reason = reason.restore(ctx).expect("restore promise rejection");

        reject
            .call::<_, ()>((reason,))
            .expect("Failed to reject promise");
    });
}

/// Expose one native function as both `drop` and `[Symbol.dispose]`.
pub(crate) fn register_dispose<'js, P>(
    prototype: &Object<'js>,
    dispose: impl IntoJsFunc<'js, P> + 'js,
) -> Result<()> {
    let ctx = prototype.ctx();
    let function = Function::new(ctx.clone(), dispose)?;
    prototype.set("drop", function.clone())?;

    let symbol: Object = ctx.globals().get("Symbol")?;
    let dispose: Symbol = symbol.get("dispose")?;
    prototype.set(dispose.as_atom(), function)
}

/// Convert a WIT function name to lower camel case, caching the result.
pub(crate) fn fn_lookup(ctx: &rquickjs::Ctx<'_>, name: &'static str) -> &'static str {
    let cache = ctx.fns();
    let mut map = cache.0.borrow_mut();

    map.entry(name)
        .or_insert_with(|| Box::leak(name.to_lower_camel_case().into_boxed_str()))
}

/// Extract the short name from a WIT interface path and convert to lower camel case.
pub(crate) fn iface_lookup(ctx: &rquickjs::Ctx<'_>, full_name: &'static str) -> &'static str {
    let short = full_name
        .rsplit_once('/')
        .map_or(full_name, |(_, short)| short);

    let short = short.split('@').next().unwrap_or(short);
    let cache = ctx.fns();
    let mut map = cache.0.borrow_mut();

    map.entry(full_name)
        .or_insert_with(|| Box::leak(short.to_lower_camel_case().into_boxed_str()))
}
