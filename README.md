# componentize-qjs

[![CI](https://github.com/andreiltd/componentize-qjs/actions/workflows/ci.yml/badge.svg)](https://github.com/andreiltd/componentize-qjs/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)

Convert JavaScript source code into
[WebAssembly components](https://component-model.bytecodealliance.org/) using
[QuickJS](https://github.com/quickjs-ng/quickjs).

## Overview

`componentize-qjs` takes a JavaScript source file and a
[WIT](https://component-model.bytecodealliance.org/design/wit.html) definition,
and produces a standalone WebAssembly component. By default it targets hosts
with WASI 0.3 (Preview 3) and component-model async support, such as
[Wasmtime](https://wasmtime.dev/). Use `--sync` for WASI 0.2 (Preview 2) hosts.

Under the hood it:

1. Embeds the [QuickJS](https://github.com/quickjs-ng/quickjs) engine (via
   [rquickjs](https://github.com/DelSkayn/rquickjs)) as the JavaScript
   runtime.
2. Uses [wit-dylib](https://crates.io/crates/wit-dylib) to generate WIT
   bindings that bridge the component model and the JS engine.
3. Snapshots the initialized JS state with
   [Wizer](https://github.com/bytecodealliance/wizer) so startup cost is paid at
   build time, not at runtime.
4. Prunes explicitly marked one-time setup code with Walrus and strips
   debug/build metadata from the snapshotted component.

## Prerequisites

Installing from crates.io requires Rust **1.97** or later and uses bundled
QuickJS runtimes. Building the default runtimes from source requires Rust
**1.100** or later for the `wasm32-wasip3` target.

## Installation

### Rust CLI (crates.io)

```bash
cargo install componentize-qjs-cli --locked
```

This installs the `componentize-qjs` command.

### Rust CLI (from source)

```bash
rustup target add wasm32-wasip2 wasm32-wasip3
cargo install --path . --locked
```

The build downloads WASI SDK 35 unless `WASI_SDK_PATH` points to an existing
installation. For a sync-only build, install just `wasm32-wasip2` and pass
`--no-default-features` to Cargo.

### Prebuilt CLI binaries

Prebuilt CLI archives are attached to each
[GitHub release](https://github.com/andreiltd/componentize-qjs/releases) for
Linux, macOS, and Windows.

### npm package

```bash
npm install componentize-qjs
```

This pulls in the right prebuilt native binding for your platform via the
`@andreiltd/componentize-qjs-binding-*` optional dependencies.

If you want to build from source run:

```bash
cd npm && npm install && npm run build
```

## Quick Start

**1. Define a WIT interface** (`hello.wit`):

```wit
package test:hello;

world hello {
    export greet: func(name: string) -> string;
}
```

**2. Implement it in JavaScript** (`hello.js`):

JavaScript sources are ES modules. Export WIT functions and interfaces directly
from the module.

```js
export function greet(name) {
    return `Hello, ${name}!`;
}
```

**3. Build the component:**

```bash
componentize-qjs --wit hello.wit --js hello.js -o hello.wasm
```

**4. Run it:**

```bash
wasmtime run --wasm component-model-async=y --wasi p3=y --invoke 'greet("World")' hello.wasm
# "Hello, World!"
```

The default and `--opt-size` runtimes now import WASI 0.3 even when all your
exports are synchronous. For a WASI 0.2-only host, build a synchronous WIT
world with `--sync` (optionally with `--opt-size`). Runtime selection does
not rewrite your WIT imports: if your world imports WASI 0.2 and you use the
default runtime, the host must provide both versions.

The componentizer no longer links a WASI Preview 1 adapter. Rebuild custom
runtimes that import `wasi_snapshot_preview1`, even if their only import from
that module is `reset_adapter_state`.

## CLI Reference

```
componentize-qjs [OPTIONS] --wit <WIT> --js <JS>
```

| Flag | Short | Description |
|---|---|---|
| `--wit <PATH>` | `-w` | Path to the WIT file or directory |
| `--js <PATH>` | `-j` | Path to the JavaScript source file |
| `--output <PATH>` | `-o` | Output path (default: `output.wasm`) |
| `--module-root <PATH>` | | Root directory exposed read-only during Wizer for resolving JavaScript imports |
| `--world <NAME>` | `-n` | World name when the WIT defines multiple worlds |
| `--stub-wasi` | | Replace WASI imports with trap stubs and make console methods no-ops |
| `--minify` | `-m` | Minify JS source before embedding |
| `--opt-size` | | Use the built-in QuickJS runtime optimized for size |
| `--sync` | | Use the non-async WASI 0.2 runtime instead of WASI 0.3 |
| `--runtime <PATH>` | | Custom QuickJS runtime Wasm module to embed |

### Cargo features

| Feature | Effect |
|---|---|
| `component-model-async` | (default) Embed the WASI 0.3 runtimes alongside the WASI 0.2 sync runtimes. Disable to embed only the sync runtimes |
| `opt-size` | Selects the bundled opt-size runtime when no runtime option is provided by the CLI or npm API |

Build with features:

```bash
cargo build --release --features opt-size
```

## Using Imports

WIT imports are available as ES module imports using their fully-qualified WIT
interface name:

```wit
// imports.wit
package local:test;

interface math {
    add: func(a: s32, b: s32) -> s32;
    multiply: func(a: s32, b: s32) -> s32;
}

world imports {
    import math;
    export double-add: func(a: s32, b: s32) -> s32;
}
```

```js
// imports.js
import math from "local:test/math";

export function doubleAdd(a, b) {
    const sum = math.add(a, b);
    return math.multiply(sum, 2);
}
```

JavaScript modules imported by the entry file are resolved during Wizer
initialization. Relative imports are resolved from the entry file path passed to
`--js`; bare package imports are resolved under the read-only module root. By
default the CLI uses the current directory when the entry file is under it, or
the entry file's parent directory otherwise. Use `--module-root <PATH>` to expose
a project root that contains shared files or `node_modules`.

## WIT Type Mappings

### Primitive Types

| WIT Type | JS Type | Notes |
|----------|---------|-------|
| `bool` | `boolean` | |
| `u8`, `u16`, `u32` | `number` | |
| `s8`, `s16`, `s32` | `number` | |
| `u64`, `s64` | `BigInt` | |
| `f32`, `f64` | `number` | |
| `char` | `string` | Must be exactly one Unicode scalar value |
| `string` | `string` | |

### Compound Types

| WIT Type | JS Type | Example |
|----------|---------|---------|
| `list<T>` (numeric `T`) | Matching typed array | `new Uint32Array([1, 2, 3])` for `list<u32>` |
| `list<T>` (other `T`) | `Array` | `["a", "b"]` for `list<string>` |
| `map<K, V>` | `Map` | `new Map([["key", value]])` |
| `tuple<T, U, ...>` | `Array` | `[42, "hello"]` |
| `option<T>` | `T \| undefined` (wrapped: `{ tag: "some"\|"none", val }`) | `undefined` for none (`null` is also accepted as none when passed to the host); wrapped when `T` is itself a bare option, as in jco: `option<option<T>>` is wrapped, `option<option<option<T>>>` is not |
| `result<T, E>` | top-level function result: return `T` or throw `E`; nested result: `{ tag: "ok"\|"err", val?: T\|E }` | `return 42` / `throw "error"` |
| `record { ... }` | `object` (camelCase keys) | `{ myField: 1 }` |
| `variant` | `{ tag: string, val?: T }` | `{ tag: "circle", val: 2.5 }` |
| `enum` | `string` (case name) | `"red"` |
| `flags` | `object` (camelCase booleans) | `{ read: true, write: false }` |
| `own<R>`, `borrow<R>` | resource object (methods on its prototype) | `input.blockingRead(n)` |

Numeric lists arrive as `Uint8Array`, `Int8Array`, `Uint16Array`, `Int16Array`,
`Uint32Array`, `Int32Array`, `BigUint64Array`, `BigInt64Array`, `Float32Array`
or `Float64Array`, including through type aliases. Only the numeric level of a
nested list is typed: `list<list<u32>>` arrives as an array of `Uint32Array`s.
When calling imports or returning from exports, JavaScript can also supply
ordinary arrays of numbers (or BigInts for `u64` and `s64`).

### Imported Resources

Imported resources are exposed as JavaScript classes. Resource methods are
called on the handle:

```js
import stdin from "wasi:cli/stdin@0.2.12";
import stdout from "wasi:cli/stdout@0.2.12";

const input = stdin.getStdin();     // an InputStream
const output = stdout.getStdout();  // an OutputStream

// Methods whose WIT return type is result<...> return the ok payload or throw.
const chunk = input.blockingRead(4096);   // method on the resource (len is a number)
output.blockingWriteAndFlush(chunk);
```

`[static]` methods are exposed on the resource class and `[constructor]` makes
the class callable with `new`.

Owned imported resources support `[Symbol.dispose]()` for deterministic
cleanup. Passing one to a WIT `own<T>` parameter transfers ownership and
invalidates the original wrapper. Borrowed wrappers expire when their component
call completes and cannot be transferred or disposed as owners. Resources lent
to an in-flight import remain alive and cannot be disposed or transferred until
that import completes. Ownership is restored for unconsumed stream/future writes
and for imported calls cancelled before they start. Await imports using an
incoming borrowed resource before returning from its export.

### Cancelling Async Imports

A pending async import exposes a `cancel()` method on its Promise. Calling it
requests cancellation of that import. If cancellation succeeds, the original
Promise rejects with `async import cancelled`; a call that finishes first may
still resolve normally. The enclosing export remains active, so its catch/finally
blocks can await further host operations.
Await the original Promise before releasing resources it borrowed.
Any export can call `cancel()`, including a synchronous one.

Calls that complete immediately may have no `cancel` method; use optional
chaining when completion timing is unknown. Repeated cancellation is harmless,
and a saved cancellation function cannot affect a later call that reuses the
same runtime handle.

```js
const pending = service.compute(input);
const abort = () => pending.cancel?.();
signal.addEventListener("abort", abort);
try {
    return await pending;
} finally {
    signal.removeEventListener("abort", abort);
    await service.release();
}
```

### Async Exports

Async exports are declared with the `async` keyword in WIT and implemented
as JavaScript `async` functions:

```wit
package example:greeting;

world greeter {
    export greet: async func(name: string) -> string;
}
```

```js
export async function greet(name) {
    // You can use await here
    await Promise.resolve();
    return `Hello, ${name}!`;
}
```

Exported resource methods and static methods may also be async. Implement them
as `async` members on the exported JavaScript class; resource constructors
remain synchronous:

```wit
package example:counter;

interface counter-api {
    resource counter {
        constructor(initial: u32);
        add: async func(value: u32) -> u32;
        create: static async func(initial: u32) -> counter;
    }
}

world counter {
    export counter-api;
}
```

```js
class Counter {
    constructor(initial) { this.value = initial; }
    async add(value) { this.value += value; return this.value; }
    static async create(initial) { return new this(initial); }
}

export const counterApi = { Counter };
```

### Promises in synchronous exports

Promise callbacks queued by a synchronous export run after its result has been
converted and before the call returns to the host. An async export can therefore
wait for a value that a synchronous callback delivers:

```wit
package example:inbox;

world inbox {
    export next-message: async func() -> string;
    export on-message: func(message: string);
}
```

```js
let deliver;

export async function nextMessage() {
    return new Promise(resolve => { deliver = resolve; });
}

export function onMessage(message) {
    deliver?.(message);
}
```

These callbacks cannot change the result of the synchronous export, but the host
receives it only after they have run. Borrowed resources passed to the export
have expired by then. If the call arrives while another export is waiting in the
middle of its JavaScript, for example in `cancel()`, the callbacks run once that
export continues.

A callback that blocks, such as a loop around `pollable.block()` from WASI 0.2,
keeps the call from returning. Start such a loop from an async export instead.
A synchronous export cannot wait for WASI 0.3 operations, and neither can these
callbacks. In a WASI 0.3 component, a `console` call therefore traps if the host
does not accept the output immediately.

With WASI 0.3 promise callbacks may start async imports and stream or future
operations, which complete while an async export is running: one that is already
waiting, or the next one the host calls. In a world without async exports the
host still performs these operations, but their Promises stay pending and
cancelling them has no effect. Use the standalone runtime described in the next
section for such a world. The bundled runtimes do not allow starting such
operations directly in the body of a synchronous export.

### Background work from synchronous exports

Prefer `async func` when you control the WIT. If an existing interface requires
a synchronous `func` to return a future or stream before its producer finishes,
use the standalone WASI 0.3 runtime. Pull it from GHCR with `wkg`. For a pinned
build, replace `latest` with the componentizer version without the leading `v`.

```bash
wkg oci pull ghcr.io/andreiltd/componentize-qjs/componentize-qjs-runtime-coop-threads:latest \
    -o runtime-coop-threads.wasm
componentize-qjs --runtime runtime-coop-threads.wasm \
    --wit mini.wit --js guest.js -o mini.wasm
```

To build from this checkout instead, run `cargo run --locked -p xtask -- --coop-threads`
and pass `target/runtime/runtime-coop-threads.wasm` to `--runtime`.

For example, `write-via-stream: func(data: stream<u8>, offset: u64) ->
future<result<_, string>>` can return a readable future immediately. The runtime
drains ready JavaScript jobs and starts a cooperative worker only if operations
are still pending. The worker can finish reading `data` and writing the future
without a `tick()` export. It does not execute JavaScript in parallel or extend
the lifetime of borrowed resources.

**Host requirement:** enable component-model async **and threading**, even for
scalar-only worlds or `--stub-wasi`. In Wasmtime, set
`config.wasm_component_model_async(true)` and
`config.wasm_component_model_threading(true)` and drive the store with
`run_concurrent` while awaiting results. Stackful async is not required.

The four bundled runtimes never start a worker. Select the standalone file with
`Runtime::Custom(&bytes)` in Rust or `runtime` / `runtimeBytes` in Node.js.

### Streams

Streams transfer a sequence of values between components. Lifted WIT streams
implement the JavaScript async-iterable protocol, and async or synchronous
iterables are lowered to WIT streams automatically. The stream type is inferred
from the function parameter or result:

```wit
package example:streaming;

world streaming {
    export uppercase: async func(input: stream<string>) -> stream<string>;
}
```

```js
export async function uppercase(input) {
    return (async function* () {
        for await (const value of input) {
            yield value.toUpperCase();
        }
    })();
}
```

Async iteration yields one element at a time, except for `stream<u8>`, which
yields bounded `Uint8Array` chunks to avoid one promise per byte.

Use the `wit.Stream` factory when direct access to both endpoints is needed. If
only one stream type exists in the WIT world, the type may be omitted:

```js
const { readable, writable } = wit.Stream(wit.Stream.U8);
await writable.writeAll(new Uint8Array([1, 2, 3]));
writable.drop();
```

`wit.Stream.from` adapts an iterable explicitly and exposes a completion
promise:

```js
const source = (async function* () {
    yield "one";
    yield "two";
})();
const { readable, completion } = wit.Stream.from(source, wit.Stream.STRING);
```

Available type constants (populated from WIT metadata):

| WIT type | Constant |
|----------|----------|
| `stream<u8>` / `future<u8>` | `wit.Stream.U8` / `wit.Future.U8` |
| `stream<u32>` / `future<u32>` | `wit.Stream.U32` / `wit.Future.U32` |
| `stream<string>` / `future<string>` | `wit.Stream.STRING` / `wit.Future.STRING` |
| `stream<f64>` / `future<f64>` | `wit.Stream.F64` / `wit.Future.F64` |

All constructors return `{ readable, writable }`.

**Complex element types** are also supported. The type constant is generated
recursively from the WIT type structure:

```js
// stream<result<string, u32>>
wit.Stream(wit.Stream.RESULT_STRING_U32);

// stream<option<u32>>
wit.Stream(wit.Stream.OPTION_U32);

// stream<tuple<u32, string>>
wit.Stream(wit.Stream.TUPLE_U32_STRING);

// Named record types use their WIT name:
// record point { x: f64, y: f64 }
// stream<point>
wit.Stream(wit.Stream.POINT);
```

Explicit WIT stream aliases are also exposed as constants:

```wit
type prompt-stream = stream<message-chunk>;
```

```js
wit.Stream(wit.Stream.PROMPT_STREAM);
```

Use `wit.Stream.types` or `wit.Future.types` to discover all available type
constants at runtime.

**StreamReadable methods:**

| Method | Returns | Description |
|--------|---------|-------------|
| `read(count?)` | `Promise<T[]>` (or `Uint8Array` for `u8`) | Read up to `count` values |
| `next()` | `Promise<IteratorResult<T>>` | Read the next value (`Uint8Array` chunk for `u8`) |
| `return()` | `Promise<IteratorResult<T>>` | End iteration and release the readable handle |
| `cancelRead()` | result or `undefined` | Cancel an in-progress read |
| `drop()` | `void` | Release the stream handle |
| `[Symbol.asyncIterator]()` | `StreamReadable` | Consume the stream with `for await...of` |

**StreamWritable methods:**

| Method | Returns | Description |
|--------|---------|-------------|
| `write(data)` | `Promise<number>` | Write values, returns count written |
| `writeOne(value)` | `Promise<number>` | Write exactly one value, including array-shaped WIT values |
| `writeAll(data)` | `Promise<number>` | Write all values, retrying as needed |
| `writeIterableItem(value)` | `Promise<boolean>` | Write one iterable yield, batching matching numeric typed arrays |
| `cancelWrite()` | result or `undefined` | Cancel an in-progress write |
| `drop()` | `void` | Release the stream handle |

`cancelRead()` and `cancelWrite()` return `undefined` when the cancellation
cannot finish right away, for example in a synchronous export. The Promise of
the cancelled operation settles later. Await it before starting another operation
on that endpoint or transferring it. The same applies to futures.

### Futures

A received `future<T>` is lazy. `await input`, `input.then(...)` and
`input.read()` share a single read. Passing an unread future directly to a WIT
import transfers the endpoint without reading it. In a JavaScript `async`
function, use `return input.handle` to do the same: `return input` would
implicitly await the value.

```wit
package example:async-value;

world async-value {
    export length: async func(input: future<string>) -> u32;
    export forward: async func(input: future<string>) -> future<string>;
    export uppercase: async func(input: future<string>) -> future<string>;
}
```

```js
export async function length(input) {
    return (await input).length;
}

export async function forward(input) {
    return input.handle;
}

export function uppercase(input) {
    return input.then(value => value.toUpperCase());
}
```

For `async func(...) -> future<T>`, a plain JavaScript function like `uppercase`
can return a `Promise<T>` immediately, before the payload is ready. An `async`
function waits for its own Promise to settle first. It can return either an
explicit handle or a payload, which the runtime wraps in a future.

`await` preserves WIT payloads: `future<result<T, E>>` yields a tagged
`ok` or `err` result, not a thrown WIT error. For `future<future<T>>`,
`const inner = await outer` gives you an explicit handle. Use `await inner.read()`
for the second read. A future returned directly by an `async` WIT import
likewise arrives as a handle after awaiting the call.

`wit.Future(type)` creates an explicit `{ readable, writable }` pair.
`wit.Future.from(value, type)` adapts a value or Promise and returns
`{ readable, completion }`. Both factories return non-thenable readable handles,
so an `async` function can return `readable` without consuming it. Use type
constants like `wit.Future.STRING`, or omit `type` when the world has just
one future type.

**Readable methods** (on both received futures and explicit handles):

| Method | Returns | Description |
|--------|---------|-------------|
| `read()` | `Promise<T>` | Read the single value, reusing the cached Promise |
| `cancelRead()` | result or `undefined` | Cancel the pending read. Unless a value arrives first, its Promise rejects and `read()` can be called again |
| `drop()` | `void` | Release the future handle |

**FutureWritable methods:**

| Method | Returns | Description |
|--------|---------|-------------|
| `write(value)` | `Promise<boolean>` | Write the value, returns success |
| `cancelWrite()` | result or `undefined` | Cancel an in-progress write |
| `drop()` | `void` | Release the future handle |

### Resource Cleanup

Owned imported resources, stream endpoints, and future endpoints support
[Explicit Resource Management](https://github.com/tc39/proposal-explicit-resource-management)
via `Symbol.dispose`. In environments that support `using`:

```js
{
    const stream = wit.Stream();
    using writable = stream.writable;
    using readable = stream.readable;
    // Each endpoint is disposed when leaving scope.
}
```

The factory's `{ readable, writable }` pair is not itself disposable.
Complete or cancel an endpoint's pending operation before leaving its `using`
scope or calling `.drop()`. If the cancellation has not finished yet, the handle
is released once it has.

The `writable` of a future can only be dropped once a write has delivered the
value or found that the reader is gone. Before that, `.drop()` throws if a write
is pending or being cancelled, and traps otherwise.

Host-requested task cancellation retains pending ABI buffers until the host
acknowledges each operation's completion or cancellation.

Otherwise, call `.drop()` explicitly to release handles.

## Snapshot Initialization

Snapshot creation uses a 1 GiB host-call copy budget to accommodate large module
graphs. This allowance belongs to the build-time initializer; execution hosts
continue to choose their own budgets for instantiated components.

## Node.js API

The npm package exposes both a CLI and a programmatic API.

### CLI

```bash
npx componentize-qjs --wit hello.wit --js hello.js -o hello.wasm
```

(Or, if you installed the package globally, just `componentize-qjs ...`.)

### Usage

```js
import { componentize } from "componentize-qjs";

const { component } = await componentize({
    witPath: "hello.wit",
    jsSource: "export function greet(name) { return `Hello, ${name}!`; }",
    optSize: true,
});
// component is a Buffer containing the WebAssembly component bytes
```

Set `sync: true` to target WASI 0.2 instead of WASI 0.3. You can combine it with
`optSize: true`. To supply a custom QuickJS runtime, use `runtime` (a Wasm file
path) or `runtimeBytes` instead of `sync` and `optSize`.

## Acknowledgments

This project builds on ideas and code from:

- [ComponentizeJS](https://github.com/dicej/componentize-js) by Joel Dice
- [lua-component-demo](https://github.com/alexcrichton/lua-component-demo) by Alex Crichton

## License

Licensed under [Apache-2.0](LICENSE).
