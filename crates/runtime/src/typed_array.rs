//! Numeric WIT list and stream conversions using QuickJS typed arrays.
#![allow(unsafe_code)]

use std::ptr::NonNull;

use rquickjs::{Error, Exception, Result, TypedArray, Value};
use wit_dylib_ffi::{List, Stream};

use crate::buffer::BufferGuard;

/// Bind the Rust scalar for a numeric WIT element, falling back for other types.
/// QuickJS casts and constructors need concrete types: rquickjs does not export
/// the `TypedArrayItem` bound.
macro_rules! with_numeric_type {
    ($ty:expr, $element:ident, $body:expr, $fallback:expr $(,)?) => {{
        macro_rules! apply {
            ($primitive:ty) => {{
                type $element = $primitive;
                $body
            }};
        }

        use wit_dylib_ffi::Type;

        match $crate::trivia::resolve_alias($ty) {
            Type::U8 => apply!(u8),
            Type::S8 => apply!(i8),
            Type::U16 => apply!(u16),
            Type::S16 => apply!(i16),
            Type::U32 => apply!(u32),
            Type::S32 => apply!(i32),
            Type::U64 => apply!(u64),
            Type::S64 => apply!(i64),
            Type::F32 => apply!(f32),
            Type::F64 => apply!(f64),
            _ => $fallback,
        }
    }};
}

pub(crate) use with_numeric_type;

/// Copy a matching typed array, leaving ordinary lists to element-wise lowering.
pub(crate) fn copy_list(value: &Value<'_>, ty: List) -> Result<Option<(BufferGuard, usize)>> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };

    with_numeric_type!(
        ty.ty(),
        T,
        object
            .as_typed_array::<T>()
            .map(|array| copy_to_buffer(array, align_of::<T>())),
        None,
    )
    .transpose()
}

/// Copy a matching stream batch using the canonical payload alignment.
pub(crate) fn copy_stream_batch(
    value: &Value<'_>,
    ty: Stream,
) -> Result<Option<(BufferGuard, usize)>> {
    let Some((object, element)) = value.as_object().zip(ty.ty()) else {
        return Ok(None);
    };

    with_numeric_type!(
        element,
        T,
        object.as_typed_array::<T>().map(|array| {
            assert_eq!(ty.abi_payload_size(), size_of::<T>());
            assert!(ty.abi_payload_align() >= align_of::<T>());

            copy_to_buffer(array, ty.abi_payload_align())
        }),
        None,
    )
    .transpose()
}

/// Count matching batch elements without reading the JS `length` property.
pub(crate) fn stream_batch_len(value: &Value<'_>, ty: Stream) -> Result<Option<usize>> {
    let Some((object, element)) = value.as_object().zip(ty.ty()) else {
        return Ok(None);
    };

    with_numeric_type!(
        element,
        T,
        object.as_typed_array::<T>().map(checked_view),
        None,
    )
    .transpose()
    .map(|view| view.map(|(_, count)| count))
}

/// Copy just the visible bytes of a checked view before JavaScript can run again.
fn copy_to_buffer<T>(array: &TypedArray<'_, T>, align: usize) -> Result<(BufferGuard, usize)> {
    let (bytes, count) = checked_view(array)?;
    let byte_len = bytes.len();
    let buffer = BufferGuard::new_uninit(byte_len, align);

    if byte_len > 0 {
        // SAFETY: the runtime is single-threaded and this Rust allocation
        // cannot execute JS. The source stays live until the disjoint copy
        // finishes; no JS-backed pointer or slice escapes this function.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.cast::<u8>().as_ptr(), buffer.ptr(), byte_len);
        }
    }

    Ok((buffer, count))
}

/// Validate the native view and convert its byte length to an element count.
fn checked_view<T>(array: &TypedArray<'_, T>) -> Result<(NonNull<[u8]>, usize)> {
    let bytes = array.as_raw().ok_or_else(|| {
        if array.ctx().has_exception() {
            Error::Exception
        } else {
            Exception::throw_type(array.ctx(), "typed array backing store is unavailable")
        }
    })?;

    let width = size_of::<T>();

    if width == 0 || !bytes.len().is_multiple_of(width) {
        return Err(Exception::throw_type(
            array.ctx(),
            "invalid typed array element layout",
        ));
    }

    Ok((bytes, bytes.len() / width))
}
