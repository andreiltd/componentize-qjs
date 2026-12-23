# Runtime Intrinsics Reference

This document describes the bridge identifiers and module-state conventions
that componentize-qjs uses to connect WIT with quickjs. These are internal
implementation details; user code should be written as an ES module and should
prefer explicit `import`/`export` syntax plus the public `wit.*` API where
possible.

## Naming Conventions

| Category | Convention | Examples |
|---|---|---|
| Internal namespace | `__cqjs` prefix | `__cqjs.makeStream()` |
| Hidden properties | `__cqjs_` prefix | `__cqjs_handle` |
| Public API | `wit.*` namespace | `wit.Stream`, `wit.Future` |
| JS classes | PascalCase | `StreamReadable`, `FutureWritable` |
| Prototype methods | camelCase | `read`, `cancelRead`, `writeAll` |
| WIT functions → JS | lowerCamelCase | `myFunction` from `my-function` |
| WIT resources → JS | UpperCamelCase class | `InputStream` from `input-stream` |
| Type constants | UPPER_SNAKE_CASE | `wit.Stream.U8`, `wit.Future.RESULT_STRING_U32` |

---

## `globalThis.__cqjs`: Internal Namespace

A frozen object containing all internal bridge functions. Installed during
WIT binding registration and not intended for direct use by application code.

### `__cqjs.makeStream(typeIndex)`

Create a new stream pair. Returns `{ readable, writable }` where `readable`
is a `StreamReadable` instance and `writable` is a `StreamWritable` instance.

- typeIndex (`number`) : Index into the WIT stream type table.
- Returns : `{ readable: StreamReadable, writable: StreamWritable }`

### `__cqjs.makeFuture(typeIndex)`

Create a new future pair. Returns `{ readable, writable }` where `readable`
is a `FutureReadable` instance and `writable` is a `FutureWritable` instance.

- typeIndex (`number`) : Index into the WIT future type table.
- Returns : `{ readable: FutureReadable, writable: FutureWritable }`

### `__cqjs.getMemoryUsage()`

Return quickjs engine memory statistics.

- Returns : Object with the following fields:
  - `mallocSize` : Total bytes allocated via malloc
  - `mallocCount` : Number of active malloc allocations
  - `memoryUsedSize` : Total memory used by the JS engine
  - `objCount` : Number of live JS objects
  - `strCount` : Number of live JS strings
  - `atomCount` : Number of live atoms (interned strings)
  - `atomSize` : Total bytes used by atoms
  - `propCount` : Number of live properties
  - `shapeCount` : Number of live shapes (hidden classes)
  - `arrayCount` : Number of live arrays

### `__cqjs.runGc()`

Trigger a quickjs garbage collection cycle.

- Returns : `undefined`

## Export Dispatch

`crates/runtime/src/exports.rs` resolves and invokes both sync and async exports.
Resource methods take their receiver from the first canonical argument and
preserve the remaining argument order. Async calls activate their task before
export lookup, then attach fulfillment/rejection callbacks to signal
`task.return`; no JavaScript wrapper table is created.

For an async export returning `future<T>` directly, an ordinary JS function's
return value bypasses Promise resolution. This lets the runtime transfer a
received endpoint unread or start a producer for a still-pending `Promise<T>`.
For a JS `async` function the call Promise settles first. In both cases
lowering checks for an explicit endpoint before adapting a payload, so a
numeric payload cannot be mistaken for a canonical handle.

`wit-dylib` lowers the result of a synchronous export after the JS call. When the
last result value has been lowered, the runtime releases incoming borrows and
drains ready jobs. This happens before canonical post-return, where host calls
are forbidden.

In the bundled runtimes a synchronous export has no task of its own, because it
cannot wait for host events. While jobs are drained, the runtime activates the
task of a suspended async export, preferring one that has not returned yet. That
task then owns the operations the jobs start. If no export is suspended, they
belong to the task of the next async export. The WASI 0.2 runtimes have no async
operations and drain jobs without a task.

The standalone `--coop-threads` runtime activates a task for the synchronous
export itself, from before the JS call until the jobs are drained. If operations
block, the runtime passes the task's waitable-set handle to a detached Rust
thread. The thread can start before `spawn` returns, so the task must already be
stored. The worker resumes it for each event, waits outside QuickJS, and exits
when no operations remain.

`TaskState` stores suspended tasks by waitable-set handle. Async exports use
callbacks, and the implicit thread of each one keeps only that handle to find its
task again.

---

## `globalThis.wit` : Public Stream/Future API

The user-facing API for creating streams and futures from JavaScript.
Installed by the generated JS shim (see `crates/core/src/codegen.rs`).

### `wit.Stream(type)`

Create a new stream pair for the given type constant.

```js
const { readable, writable } = wit.Stream(wit.Stream.U8);
```

If only one stream type exists in the WIT world, `type` may be omitted.

### `wit.Stream.from(iterable, type)`

Create a stream backed by a synchronous or asynchronous iterable. Returns
`{ readable, completion }`, where `completion` settles when the iterable has
finished or its producer fails. The `type` may be omitted if only one stream
type exists.

WIT function boundaries use this adapter automatically. When a JavaScript
iterable is passed to or returned from a WIT function, the expected stream type
comes from that function's signature. Iterable adaptation requires an active
task, which a synchronous export has only in the cooperative runtime.

### `wit.Future(type)`

Create a new future pair for the given type constant.

```js
const { readable, writable } = wit.Future(wit.Future.STRING);
```

If only one future type exists in the WIT world, `type` may be omitted.

### `wit.Future.from(value, type)`

Adapt a value or Promise to a WIT future. Returns `{ readable, completion }`.
Return `readable` to hand off the future from a JS `async` function without
waiting for the payload. `completion` tracks the producer, not the read.

### Type Constants

Type constants are generated for each stream/future element type found in
the WIT world. They are available as static properties on `wit.Stream` and
`wit.Future`, and also via the `.types` map for runtime discovery. The numeric
value is an internal index into the runtime WIT stream/future table; user code
should pass the generated constant rather than hard-coding the index.

Named aliases for stream and future types are emitted as additional constants
for the same internal index. For example, `type prompt-stream =
stream<message>` adds `wit.Stream.PROMPT_STREAM`.

| Constant Pattern | Example | WIT Type |
|---|---|---|
| Primitives | `U8`, `STRING`, `BOOL` | `u8`, `string`, `bool` |
| Named types | `MY_TYPE` | `my-type` (user-defined) |
| Options | `OPTION_U32` | `option<u32>` |
| Results | `RESULT_STRING_U32` | `result<string, u32>` |
| Tuples | `TUPLE_U32_STRING` | `tuple<u32, string>` |
| Lists | `LIST_U8` | `list<u8>` |
| Maps | `MAP_STRING_U32` | `map<string, u32>` |
| Nested streams/futures | `STREAM_U8`, `FUTURE_STRING` | `stream<u8>`, `future<string>` |
| Unit | `UNIT` | (no payload) |

Constants for anonymous composite payloads are named recursively. For example,
`stream<result<string, u32>>` produces `wit.Stream.RESULT_STRING_U32`, and
`stream<stream<u8>>` produces `wit.Stream.STREAM_U8`. True self-recursive WIT
type cycles are rejected by `wit-parser`, so the runtime only needs to support
finite nested type graphs here.

If two payload types would produce the same local constant name, the generated
shim qualifies the duplicate names with their owner. For example, if
`test:dupe/left.point` and `test:dupe/right.point` are both used as stream
payloads, the constants are emitted as `TEST_DUPE_LEFT_POINT` and
`TEST_DUPE_RIGHT_POINT` rather than overwriting `POINT`.

---

## JS Classes

Native quickjs classes registered on `globalThis` via `Class::define`.
These are not user-constructible : instances are created internally by
`__cqjs.makeStream()`, `__cqjs.makeFuture()`, and WIT type lifting.

### `StreamReadable`

Readable endpoint of a component-model stream.

| Method | Description |
|---|---|
| `read(count?)` | Read up to `count` items (default 1). Returns a Promise resolving to an Array (or Uint8Array for `stream<u8>`). |
| `next()` | Read the next async-iterator value. `stream<u8>` yields bounded `Uint8Array` chunks. |
| `return()` | End iteration and release the readable handle. |
| `cancelRead()` | Cancel an in-progress async read. Returns `{ progress, result }` or `undefined` if the operation settles later. |
| `drop()` | Drop the readable end, releasing the underlying handle. |
| `[Symbol.asyncIterator]()` | Return this readable as a one-shot async iterator. |
| `[Symbol.dispose]()` | Alias for `drop()`. |

### `StreamWritable`

Writable endpoint of a component-model stream.

| Method | Description |
|---|---|
| `write(data)` | Write a single item or array of items. Returns a Promise resolving to the number of items written. |
| `writeOne(value)` | Write exactly one item, including list and tuple values represented by JavaScript arrays. |
| `writeAll(buffer)` | Write all items from buffer, calling `write` repeatedly. Returns a Promise resolving to the total count written. |
| `writeIterableItem(value)` | Write one iterable yield. Matching numeric typed arrays are written as batches; all other values are written as one WIT item. Returns a Promise resolving to whether the complete value was written. |
| `cancelWrite()` | Cancel an in-progress async write. Returns `{ progress, result }` or `undefined` if the operation settles later. |
| `drop()` | Drop the writable end, releasing the underlying handle. |
| `[Symbol.dispose]()` | Alias for `drop()`. |

### `FutureView`

WIT futures lift to lazy thenables. The read-only `handle` property exposes
the underlying `FutureReadable`. `then(onFulfilled, onRejected)` chains off
its cached `read()` Promise; `read()`, `cancelRead()`, `drop()` and
`[Symbol.dispose]()` operate on that same endpoint. Passing a view directly
to WIT transfers the handle without invoking `then`.

When a future is itself the value resolving an async import or another
future's read, the runtime delivers its non-thenable handle instead. This
prevents JavaScript Promise resolution from implicitly consuming the endpoint.

### `FutureReadable`

Readable endpoint of a component-model future.
This object is not a thenable; `await readable.read()` obtains its payload.
The native class traces its cached read Promise so repeated reads share one
operation without hiding JavaScript references from the garbage collector.

| Method | Description |
|---|---|
| `read()` | Read the future value. Returns a Promise that resolves with the value or rejects if the writer was dropped/cancelled. |
| `cancelRead()` | Cancel an in-progress async read. Returns the `CopyResult` code or `undefined` if the operation settles later. |
| `drop()` | Drop the readable end. |
| `[Symbol.dispose]()` | Alias for `drop()`. |

A terminal read releases the canonical handle and keeps the settled Promise
until disposal. A cancelled read instead clears the cached Promise and keeps
the handle, allowing a new `read()` to retry, unless the endpoint was dropped in
the meantime. A completed future cannot be written a second time.

### `FutureWritable`

Writable endpoint of a component-model future.

| Method | Description |
|---|---|
| `write(value)` | Write a value to the future. Returns a Promise resolving to `true` on success, `false` otherwise. |
| `cancelWrite()` | Cancel an in-progress async write. Returns the `CopyResult` code or `undefined` if the operation settles later. |
| `drop()` | Drop the writable end. |
| `[Symbol.dispose]()` | Alias for `drop()`. |

All endpoint disposal methods use the well-known `Symbol.dispose`, not
`Symbol.for("dispose")`. Disposal and ownership transfer reject endpoints with
an in-progress operation. Once its cancellation has been requested, disposal is
accepted and the settling operation releases the handle. Ownership transfer has
to wait until the operation has settled.

The canonical ABI traps when the writable end of a future is dropped before a
write has delivered the value or found that the reader is gone. A cancelled write
does neither, so disposal is rejected until it settles. Another `write()` can then
deliver the value.

### Imported Resources

Imported resource wrappers store their resource type, handle, and ownership
state in native class data, not JavaScript properties. Their WIT-specific
prototypes inherit native disposal methods. Owned handles are invalidated on
transfer or explicit disposal; borrowed wrappers expire at the end of their
component call.

Outbound loans keep native owner state alive and block disposal or transfer until
the import completes. Own transfers remain reserved until consumption is known:
partial writes restore unconsumed resource wrappers, and imports cancelled before
starting restore their owned arguments. Incoming borrow guards reject scope exit
while a borrowing import remains outstanding.

The imported-resource registry and deferred-drop queue are initialized with the
JavaScript context, including for empty WIT worlds with no bindings to initialize.

Garbage-collection finalizers enqueue abandoned owned handles. Host destructors
run from safe runtime boundaries after QuickJS has left its finalizer, with no
Rust queue borrow held across a host call. Explicit disposal is preferred when
prompt cleanup is required.

### Task Cancellation

Cancellation unjoins each pending waitable before invoking its cancellation
intrinsic. An immediate completion uses the normal completion handler; a
blocked cancellation rejoins the waitable and retains its conversion context,
callbacks, and ABI buffer until completion.

The intrinsic can wait for the host, which traps in a synchronous task. Only the
async export that owns an operation, or its cooperative worker, therefore invokes
it. Any other caller, including a synchronous export that runs during this wait,
marks the operation as cancelled and wakes the owner through its private stream.
If the operation completes before the owner makes the request, it settles normally.

Cancelled async imports reject their JavaScript Promises. During task
cancellation, new asynchronous operations are rejected and export completion
callbacks do not call `task.return`. The runtime acknowledges `task.cancel`
only after pending operations and their borrowed arguments have been released.

---

## rquickjs Integration

The `typed_array` module resolves WIT element aliases and shares one numeric
type mapping between lists and stream writes. Lifting a numeric list transfers
the canonical allocation to the matching QuickJS typed array. Lowering a list
or writing a stream batch copies the view into an aligned, Rust-owned ABI
buffer. For stream reads, only `u8` and its aliases use `Uint8Array` chunks.

The adapter uses `TypedArray::as_raw()`. The raw view supplies the
actual view offset and byte length; element counts do not read an overridable
JavaScript `length` property. No JavaScript executes between obtaining the raw
view and copying its bytes, and no JS-backed pointer survives the copy. Attached
empty views are valid; detached or out-of-bounds views report an error.

The custom job helper remains necessary: `Ctx::execute_pending_job()` still
loses exception status, while `Runtime::execute_pending_job()` would reacquire
the lock already held by `Context::with()`. `Promise::finish()` uses the same
lossy context method, so module evaluation retains its explicit job loop.
Likewise, rquickjs does not yet expose a typed `Symbol.dispose` constructor;
the runtime retrieves the well-known symbol from the global `Symbol` object.

## Hidden Object Properties

### `__cqjs_handle`

A numeric property used on exported, JS-backed WIT resources. Stores the
canonical component-model resource handle (`u32`). Imported resources instead
use native opaque state and never trust this property.

- Set/read by: `exported_resource_to_handle`.
- Removed: When an exported owned resource is lifted back to JS via
  `push_own`, since the handle is no longer valid.

## WIT Import/Export Naming

### Import Interfaces

User code imports WIT interfaces as ES modules using their full WIT path:

```js
import random from "wasi:random/random@0.2.6";

export function getRandomU64() {
  return random.getRandomU64();
}
```

The runtime resolves both the versioned specifier and the versionless alias
internally, for example `wasi:random/random@0.2.6` and `wasi:random/random`.
The resolved module is a native runtime module whose exports call the host WIT
imports directly.

### Import Functions

WIT function names are converted from kebab-case to lowerCamelCase:

| WIT Name | JS Name |
|---|---|
| `get-random-bytes` | `getRandomBytes` |
| `my-function` | `myFunction` |

### Import Types

Enums, variants, flags, and records have no standalone runtime object; they are
represented directly by their values. Resources are exposed as classes.

| WIT Category | JS Representation | Example |
|---|---|---|
| Enums | case-name string | `"variant-a"` |
| Variants | `{ tag, val }` (string tag) | `{ tag: "case-a", val }` |
| Flags | `{ name: boolean }` object | `{ flagA: true, flagB: false }` |
| Records | object, camelCase fields | `{ fieldName: value }` |
| Maps | `Map` | `new Map([["key", value]])` |
| Resources | class instance; methods on prototype | `input.blockingRead(n)` |

### Export Functions

Export functions are looked up from the evaluated user ES module namespace
using the same lowerCamelCase convention, optionally nested under the
lowerCamelCase exported interface name.

### Result / Variant / Enum / Flags / Option Protocol

Top-level function returns of WIT `result<T, E>` use JavaScript's exception
convention: return the `ok` payload directly, or throw the `err` payload. When a
WIT import returns `err`, JavaScript receives a thrown object with the payload on
`error.payload`.

Nested WIT `result` values and all `variant` values are represented as plain
objects with a string `tag`:

```js
// nested result<string, u32>
{ tag: "ok", val: "hello" }
{ tag: "err", val: 42 }

// variant (tag is the case name)
{ tag: "circle", val: "payload" }
{ tag: "none" }  // no payload case
```

`enum` values are case-name strings (`"variant-a"`), `flags` are
`{ camelCaseName: boolean }` objects, and `option<T>` is `T | undefined` —
except when `T` is itself a bare option, as in `option<option<T>>`: then it is
wrapped as `{ tag: "some", val } | { tag: "none" }` so that `none` and
`some(none)` stay distinct. A wrapped option is not bare, so
`option<option<option<T>>>` is bare again, as in jco.
