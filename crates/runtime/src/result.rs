//! Top-level WIT `result` boundary semantics.
//!
//! Nested WIT `result` values use the normal tagged-object representation.
//! Function returns, however, follow the JCO/ComponentizeJS convention:
//! `ok` is returned/resolved and `err` is thrown/rejected.

use rquickjs::function::This;
use rquickjs::object::Property;
use rquickjs::{
    CatchResultExt, CaughtError, CaughtResult, Constructor, Ctx, Function, Object, Persistent,
    Result, Value,
};
use wit_dylib_ffi::{Type, WitResult};

use crate::tagged::{decode_tagged, encode_tagged};
use crate::trivia::resolve_alias;

#[derive(Clone, Copy)]
enum ReturnShape {
    None,
    Plain,
    Result(WitResult),
}

/// JavaScript control-flow produced by lifting a top-level WIT `result`.
pub(crate) enum JsCompletion<'js> {
    /// Return/resolve with this value.
    Return(Value<'js>),
    /// Throw/reject with this value.
    Throw(Value<'js>),
}

impl<'js> JsCompletion<'js> {
    /// Convert into a synchronous JS return or throw.
    pub(crate) fn into_result(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        match self {
            Self::Return(value) => Ok(value),
            Self::Throw(reason) => Err(ctx.throw(reason)),
        }
    }

    /// Resolve or reject an in-context promise pair.
    pub(crate) fn settle(self, resolve: &Function<'js>, reject: &Function<'js>) -> Result<()> {
        match self {
            Self::Return(value) => {
                // A bare future inside an async import or another future must
                // cross this Promise boundary without thenable assimilation.
                resolve.call::<_, Value>((crate::futures::into_handle(value),))?;
            }
            Self::Throw(reason) => {
                reject.call::<_, Value>((reason,))?;
            }
        }
        Ok(())
    }

    /// Resolve or reject a promise pair saved across an async import boundary.
    pub(crate) fn settle_persistent(
        self,
        ctx: &Ctx<'js>,
        resolve: Persistent<Function<'static>>,
        reject: Persistent<Function<'static>>,
    ) {
        let resolve = resolve.restore(ctx).expect("restore promise resolver");
        let reject = reject.restore(ctx).expect("restore promise rejecter");

        self.settle(&resolve, &reject)
            .catch(ctx)
            .expect("Failed to settle promise");
    }
}

/// Adapter between canonical tagged `result` values and JS return/throw.
#[derive(Clone, Copy)]
pub(crate) struct ResultBoundary {
    shape: ReturnShape,
}

impl ResultBoundary {
    /// Create a boundary for a function return type.
    pub(crate) fn new(result: Option<Type>) -> Self {
        let shape = match result.map(resolve_alias) {
            Some(Type::Result(result)) => ReturnShape::Result(result),
            Some(_) => ReturnShape::Plain,
            None => ReturnShape::None,
        };

        Self { shape }
    }

    /// Lift a canonical import return into JS return/throw control flow.
    pub(crate) fn lift<'js>(
        &self,
        ctx: &Ctx<'js>,
        value: Option<Value<'js>>,
    ) -> Result<JsCompletion<'js>> {
        let value = value.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let ReturnShape::Result(result_ty) = self.shape else {
            return Ok(JsCompletion::Return(value));
        };

        let (discriminant, payload) = decode_tagged(
            ctx,
            value,
            "result",
            [
                ("ok", result_ty.ok().is_some()),
                ("err", result_ty.err().is_some()),
            ],
        )?;
        let payload = payload.unwrap_or_else(|| Value::new_undefined(ctx.clone()));

        if discriminant == 1 {
            Ok(JsCompletion::Throw(component_error_value(ctx, payload)?))
        } else {
            Ok(JsCompletion::Return(payload))
        }
    }

    /// Lower a synchronous JS export call into a canonical return value.
    pub(crate) fn lower_call<'js>(
        &self,
        ctx: &Ctx<'js>,
        result: Result<Value<'js>>,
    ) -> CaughtResult<'js, Option<Value<'js>>> {
        self.lower_caught(ctx, result.catch(ctx))
    }

    /// Lower a rejected async JS export into a canonical return value.
    pub(crate) fn lower_throw<'js>(
        &self,
        ctx: &Ctx<'js>,
        reason: Value<'js>,
    ) -> CaughtResult<'js, Option<Value<'js>>> {
        self.lower_caught(ctx, Err(CaughtError::Value(reason)))
    }

    /// Lower a successful sync or async export into a canonical return value.
    pub(crate) fn lower_value<'js>(
        &self,
        ctx: &Ctx<'js>,
        value: Value<'js>,
    ) -> CaughtResult<'js, Option<Value<'js>>> {
        match self.shape {
            ReturnShape::None => Ok(None),
            ReturnShape::Plain => Ok(Some(value)),
            ReturnShape::Result(ty) => {
                let payload = ty.ok().map(|_| value);
                encode_tagged(ctx, "ok", payload).catch(ctx).map(Some)
            }
        }
    }

    /// Only top-level WIT results turn thrown JS values into `err` cases.
    fn lower_caught<'js>(
        &self,
        ctx: &Ctx<'js>,
        result: CaughtResult<'js, Value<'js>>,
    ) -> CaughtResult<'js, Option<Value<'js>>> {
        match (result, self.shape) {
            (Ok(value), _) => self.lower_value(ctx, value),
            (Err(err), ReturnShape::Result(ty)) => {
                let err_ty = ty.err();
                let value = result_error_payload(ctx, err_ty, err)?;
                let payload = err_ty.map(|_| value);
                encode_tagged(ctx, "err", payload).catch(ctx).map(Some)
            }
            (Err(err), _) => Err(err),
        }
    }
}

fn result_error_payload<'js>(
    ctx: &Ctx<'js>,
    err_ty: Option<Type>,
    err: CaughtError<'js>,
) -> CaughtResult<'js, Value<'js>> {
    let reason = match err {
        CaughtError::Exception(exception) => exception.into_value(),
        CaughtError::Value(reason) => reason,
        CaughtError::Error(err) => return Err(CaughtError::Error(err)),
    };

    let Some(obj) = reason.as_object() else {
        return Ok(reason);
    };

    if has_own_property(ctx, obj, "payload").catch(ctx)? {
        return obj.get("payload").catch(ctx);
    }

    if reason.is_error()
        && matches!(err_ty.map(resolve_alias), Some(Type::String))
        && let Ok(message) = obj.get::<_, rquickjs::String>("message")
    {
        return Ok(message.into_value());
    }

    if reason.is_error() {
        return Err(CaughtError::Value(reason));
    }

    Ok(reason)
}

fn has_own_property<'js>(ctx: &Ctx<'js>, obj: &Object<'js>, key: &str) -> Result<bool> {
    let ctor: Object = ctx.globals().get("Object")?;
    let proto: Object = ctor.get("prototype")?;
    let has_own_property: Function = proto.get("hasOwnProperty")?;

    has_own_property.call((This(obj.clone()), key))
}

fn component_error_value<'js>(ctx: &Ctx<'js>, payload: Value<'js>) -> Result<Value<'js>> {
    let is_string = payload.is_string();
    let message = if is_string {
        payload.get::<String>()?
    } else {
        let string_fn: Function = ctx.globals().get("String")?;
        let text: String = string_fn.call((payload.clone(),))?;
        format!("{text} (see error.payload)")
    };

    let ctor: Constructor = ctx.globals().get("Error")?;
    let error: Object = ctor.construct((message,))?;

    let payload_prop = if is_string {
        Property::from(payload)
    } else {
        Property::from(payload).enumerable()
    };

    error.prop("payload", payload_prop)?;
    Ok(error.into_value())
}
