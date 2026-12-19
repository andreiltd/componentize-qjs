use crate::CtxExt;
use crate::endpoint::EndpointError;
use crate::with_ctx;

use heck::ToLowerCamelCase;
use rquickjs::{Atom, Function, Object, Persistent, Symbol};
use rquickjs::{Result, Value, function::Rest};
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
            EndpointError::InFlight(kind) => (kind, "cancel and await before dropping"),
            EndpointError::NotCancellable(kind) => (kind, "cancel without active operation"),
            EndpointError::Dropped => ("object", "already dropped"),
        };

        Self::new_from_js(from, message)
    }
}

/// Coerce closure lifetimes so the returned `Value<'js>` gets the same
/// lifetime as the `Ctx<'js>` argument.
///
/// See: <https://github.com/rust-lang/rust/issues/97362>
pub(crate) fn coerce_fn<F>(f: F) -> F
where
    F: for<'js> Fn(rquickjs::Ctx<'js>, Rest<Value<'js>>) -> Result<Value<'js>>,
{
    f
}

/// Resolve a JS Promise by calling the stored resolve function with the given value.
pub(crate) fn resolve_promise(
    resolve: Persistent<Function<'static>>,
    result: Option<Persistent<Value<'static>>>,
) {
    with_ctx(|ctx| {
        let resolve_fn = resolve.restore(ctx).expect("restore promise resolver");
        let result_val = result.map_or(Value::new_undefined(ctx.clone()), |res| {
            res.restore(ctx).unwrap()
        });

        resolve_fn
            .call::<_, Value>((result_val,))
            .expect("Failed to resolve promise");
    });
}

pub(crate) fn reject_promise(
    reject: Persistent<Function<'static>>,
    reason: Persistent<Value<'static>>,
) {
    with_ctx(|ctx| {
        let reject_fn = reject.restore(ctx).expect("restore promise rejecter");
        let reason_val = reason.restore(ctx).unwrap();

        reject_fn
            .call::<_, Value>((reason_val,))
            .expect("Failed to reject promise");
    });
}

/// Get the well-known `Symbol.dispose`.
pub(crate) fn symbol_dispose<'js>(ctx: &rquickjs::Ctx<'js>) -> Result<Atom<'js>> {
    let symbol: Object = ctx.globals().get("Symbol")?;
    let dispose: Symbol = symbol.get("dispose")?;
    Ok(dispose.as_atom())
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
