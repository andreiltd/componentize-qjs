//! Standalone WASIp3 runtime tests. Build with `cargo run -p xtask -- --coop-threads`.
#![cfg(feature = "component-model-async")]

mod common;

use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use common::{AsyncComponentInstance, TestCase, WasiCtxState, wasi_linker};
use componentize_qjs::Runtime;
use tokio::io::{AsyncReadExt, duplex};
use tokio::sync::{mpsc, oneshot};
use wasmtime::component::{
    Component, Destination, FutureConsumer, FutureReader, Instance, Lift, ResourceAny,
    ResourceTable, Source, StreamProducer, StreamReader, StreamResult, VecBuffer,
};
use wasmtime::{Config, Engine, Store, StoreContextMut};
use wasmtime_wasi::cli::AsyncStdoutStream;
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder};

/// Use the custom runtime path, not a fifth embedded runtime.
fn cooperative() -> TestCase {
    static RUNTIME: OnceLock<Vec<u8>> = OnceLock::new();
    let bytes = RUNTIME.get_or_init(|| {
        std::fs::read("target/runtime/runtime-coop-threads.wasm")
            .expect("build the runtime with cargo run -p xtask -- --coop-threads")
    });

    TestCase::new().runtime(Runtime::Custom(bytes))
}

/// Vary only component-model threading, leaving stackful async disabled.
fn engine(threading: bool) -> Engine {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.wasm_component_model_threading(threading);
    config.wasm_component_model_async_stackful(false);

    Engine::new(&config).unwrap()
}

/// Instantiate a cooperative component with the normal test WASI bindings.
async fn instantiate(wasm: &[u8]) -> AsyncComponentInstance {
    let component = Component::new(&engine(true), wasm).unwrap();

    AsyncComponentInstance::from_component(&component)
        .await
        .unwrap()
}

/// Use a bounded WASI output pipe instead of the harness's in-memory sink.
async fn instantiate_with_wasi(wasm: &[u8], wasi: WasiCtx) -> (Instance, Store<WasiCtxState>) {
    let engine = engine(true);
    let component = Component::new(&engine, wasm).unwrap();
    let mut store = Store::new(
        &engine,
        WasiCtxState {
            wasi,
            table: ResourceTable::new(),
        },
    );
    let instance = wasi_linker(&engine)
        .unwrap()
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();

    (instance, store)
}

/// Hold the input open until the host has received the synchronous result.
struct DelayedBytes(mpsc::UnboundedReceiver<Vec<u8>>);

impl StreamProducer<WasiCtxState> for DelayedBytes {
    type Item = u8;
    type Buffer = VecBuffer<u8>;

    fn poll_produce(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _store: StoreContextMut<'_, WasiCtxState>,
        mut destination: Destination<'_, u8, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if finish {
            return Poll::Ready(Ok(StreamResult::Cancelled));
        }

        let Some(bytes) = ready!(self.0.poll_recv(cx)) else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };

        destination.set_buffer(bytes.into());
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// Notify the host directly on delivery, without polling a guest export.
struct Completion<T>(Option<oneshot::Sender<T>>);

impl<T: Lift + Send + 'static> FutureConsumer<WasiCtxState> for Completion<T> {
    type Item = T;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        mut store: StoreContextMut<'_, WasiCtxState>,
        mut source: Source<'_, T>,
        finish: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut values = Vec::with_capacity(1);
        source.read(&mut store, &mut values)?;

        if let Some(value) = values.pop() {
            let _ = self.0.take().unwrap().send(value);
        } else if !finish {
            return Poll::Pending;
        }

        Poll::Ready(Ok(()))
    }
}

/// Both writes must return before receiving any bytes. Complete them in
/// reverse order without calling the guest again until both futures settle.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn sync_resource_writes_finish_without_tick() {
    let wasm = cooperative()
        .wit(
            r#"package test:vfs;
            interface tiny-fs {
                resource descriptor {
                    constructor();
                    write-via-stream: func(data: stream<u8>, offset: u64) -> future<result<_, string>>;
                    stored-length: async func() -> u32;
                }
            }
            world mini { export tiny-fs; }"#,
        )
        .script(
            r#"
            class Descriptor {
                writeViaStream(data, offset) {
                    const { readable, writable } = wit.Future();
                    (async () => {
                        let total = 0;
                        for await (const chunk of data) total += chunk.length;
                        this.total = total;
                        await writable.write({ tag: "ok" });
                        writable.drop();
                    })();
                    return readable;
                }
                async storedLength() { return this.total; }
            }
            export const tinyFs = { Descriptor };
            "#,
        )
        .stub_wasi()
        .componentize()
        .await
        .unwrap();

    let mut guest = instantiate(&wasm).await;
    let (instance, store) = guest.parts();

    let api = instance
        .get_export_index(&mut *store, None, "test:vfs/tiny-fs")
        .unwrap();

    let mut method = |name: &str| {
        let index = instance
            .get_export_index(&mut *store, Some(&api), name)
            .unwrap();
        instance.get_func(&mut *store, index).unwrap()
    };

    let ctor = method("[constructor]descriptor");
    let write = method("[method]descriptor.write-via-stream");
    let stored = method("[method]descriptor.stored-length");

    assert!(!write.ty(&*store).async_());

    let ctor = ctor.typed::<(), (ResourceAny,)>(&*store).unwrap();
    let write = write
        .typed::<(ResourceAny, StreamReader<u8>, u64), (FutureReader<Result<(), String>>,)>(&*store)
        .unwrap();

    let stored = stored.typed::<(ResourceAny,), (u32,)>(&*store).unwrap();
    let (first,) = ctor.call_async(&mut *store, ()).await.unwrap();
    let (second,) = ctor.call_async(&mut *store, ()).await.unwrap();
    let (send_a, recv_a) = mpsc::unbounded_channel();
    let (send_b, recv_b) = mpsc::unbounded_channel();

    let a = StreamReader::new(&mut *store, DelayedBytes(recv_a)).unwrap();
    let b = StreamReader::new(&mut *store, DelayedBytes(recv_b)).unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            let (status_a,) = write.call_concurrent(cx, (first, a, 0)).await.unwrap();
            let (status_b,) = write.call_concurrent(cx, (second, b, 0)).await.unwrap();
            let (tx_a, rx_a) = oneshot::channel();
            let (tx_b, rx_b) = oneshot::channel();

            cx.with(|access| status_a.pipe(access, Completion(Some(tx_a))))
                .unwrap();
            cx.with(|access| status_b.pipe(access, Completion(Some(tx_b))))
                .unwrap();

            send_b.send(vec![1, 2]).unwrap();
            drop(send_b);
            assert_eq!(rx_b.await.unwrap(), Ok(()));

            send_a.send(vec![3, 4, 5]).unwrap();
            send_a.send(vec![6, 7]).unwrap();
            drop(send_a);
            assert_eq!(rx_a.await.unwrap(), Ok(()));
        }),
    )
    .await
    .expect("the host must not need a tick export")
    .unwrap();

    assert_eq!(
        stored.call_async(&mut *store, (first,)).await.unwrap(),
        (5,)
    );
    assert_eq!(
        stored.call_async(&mut *store, (second,)).await.unwrap(),
        (2,)
    );
    first.resource_drop_async(&mut *store).await.unwrap();
    second.resource_drop_async(store).await.unwrap();
}

/// A result getter starts a write during lowering. Dropping its reader wakes
/// the worker, which settles two async exports with separate callback state.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn sync_result_jobs_wake_independent_async_callbacks() {
    /// The host closes `trigger` without reading it and waits for `count`.
    #[derive(wasmtime::component::ComponentType, Lift)]
    #[component(record)]
    struct Release {
        trigger: FutureReader<u32>,
        count: FutureReader<u32>,
    }

    let wasm = cooperative()
        .wit(
            r#"package test:callbacks;
            world callbacks {
                record release-result { trigger: future<u32>, count: future<u32> }
                export wait: async func(value: u32) -> u32;
                export release: func() -> release-result;
            }"#,
        )
        .script(
            r#"
            const pending = [];
            export function wait(value) {
                return new Promise(resolve => pending.push(() => resolve(value)));
            }
            export function release() {
                const { readable, writable } = wit.Future();
                return {
                    trigger: readable,
                    get count() {
                        return writable.write(0).then(consumed => {
                            writable.drop();
                            const count = pending.length;
                            while (pending.length) pending.pop()();
                            return consumed ? 0 : count;
                        });
                    },
                };
            }
            "#,
        )
        .componentize()
        .await
        .unwrap();

    let mut guest = instantiate(&wasm).await;
    let (instance, store) = guest.parts();
    let wait = instance
        .get_typed_func::<(u32,), (u32,)>(&mut *store, "wait")
        .unwrap();
    let release = instance
        .get_typed_func::<(), (Release,)>(&mut *store, "release")
        .unwrap();
    let first = wait.start_call_concurrent(&mut *store, (11,)).unwrap();
    let second = wait.start_call_concurrent(&mut *store, (22,)).unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            let (mut result,) = release.call_concurrent(cx, ()).await.unwrap();
            result.trigger.close_with(cx).unwrap();

            let (send, receive) = oneshot::channel();
            cx.with(|access| result.count.pipe(access, Completion(Some(send))))
                .unwrap();
            assert_eq!(receive.await.unwrap(), 2);
            assert_eq!(wait.finish_call_concurrent(cx, first).await.unwrap(), (11,));
            assert_eq!(
                wait.finish_call_concurrent(cx, second).await.unwrap(),
                (22,)
            );
        }),
    )
    .await
    .expect("both callbacks must resume")
    .unwrap();
}

/// The worker owns the read, so it also asks the host to cancel it.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn sync_export_cancels_read_of_worker() {
    let wasm = cooperative()
        .wit(
            r#"package test:worker-cancellation;
            world cancellation {
                export open: func(data: stream<u8>) -> future<string>;
                export stop: func();
            }"#,
        )
        .script(
            r#"
            let input;
            export function open(data) {
                input = data;
                const { readable, writable } = wit.Future();
                (async () => {
                    const { length } = await input.read(1);
                    input.drop();
                    await writable.write(`${length} bytes`);
                    writable.drop();
                })();
                return readable;
            }
            export function stop() { input.cancelRead(); }
            "#,
        )
        .componentize()
        .await
        .unwrap();

    let mut guest = instantiate(&wasm).await;
    let (instance, store) = guest.parts();
    let open = instance
        .get_typed_func::<(StreamReader<u8>,), (FutureReader<String>,)>(&mut *store, "open")
        .unwrap();
    let stop = instance
        .get_typed_func::<(), ()>(&mut *store, "stop")
        .unwrap();
    let (send, receive) = mpsc::unbounded_channel();
    let data = StreamReader::new(&mut *store, DelayedBytes(receive)).unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            let (result,) = open.call_concurrent(cx, (data,)).await.unwrap();
            stop.call_concurrent(cx, ()).await.unwrap();

            let (tx, rx) = oneshot::channel();
            cx.with(|access| result.pipe(access, Completion(Some(tx))))
                .unwrap();
            assert_eq!(rx.await.unwrap(), "0 bytes");

            // The guest has dropped the stream as well.
            send.closed().await;
        }),
    )
    .await
    .expect("the worker must cancel its read")
    .unwrap();
}

/// A worker must keep processing stream events while its output is blocked.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn worker_stdout_backpressure_allows_sync_entry() {
    let wasm = cooperative()
        .wit(
            r#"package test:worker-output;
            world output {
                export open: func(data: stream<u8>) -> future<u32>;
                export ping: func() -> u32;
            }"#,
        )
        .script(
            r#"
            export function open(data) {
                const { readable, writable } = wit.Future();
                (async () => {
                    let total = 0;
                    for await (const chunk of data) {
                        total += chunk.length;
                        console.log("first");
                        console.log("second");
                    }
                    await writable.write(total);
                    writable.drop();
                })();
                return readable;
            }
            export function ping() {
                console.log("ping");
                return 42;
            }
            "#,
        )
        .componentize()
        .await
        .unwrap();

    let (mut reader, writer) = duplex(1);
    let wasi = WasiCtxBuilder::new()
        .stdout(AsyncStdoutStream::new(2, writer))
        .build();
    let (instance, mut store) = instantiate_with_wasi(&wasm, wasi).await;
    let open = instance
        .get_typed_func::<(StreamReader<u8>,), (FutureReader<u32>,)>(&mut store, "open")
        .unwrap();
    let ping = instance
        .get_typed_func::<(), (u32,)>(&mut store, "ping")
        .unwrap();
    let (send, receive) = mpsc::unbounded_channel();
    let data = StreamReader::new(&mut store, DelayedBytes(receive)).unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            let (result,) = open.call_concurrent(cx, (data,)).await.unwrap();
            send.send(vec![1, 2, 3]).unwrap();

            let expected = b"first\nsecond\nping\n";
            let mut output = vec![0; expected.len()];
            reader.read_exact(&mut output[..1]).await.unwrap();
            assert_eq!(ping.call_concurrent(cx, ()).await.unwrap(), (42,));

            drop(send);
            let (tx, rx) = oneshot::channel();
            cx.with(|access| result.pipe(access, Completion(Some(tx))))
                .unwrap();
            assert_eq!(rx.await.unwrap(), 3);

            reader.read_exact(&mut output[1..]).await.unwrap();
            assert_eq!(output, expected);
        }),
    )
    .await
    .expect("neither ping nor the stream worker should wait for stdout")
    .unwrap();
}

/// An async export can be settled by a sibling while stdout is still blocked.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn async_stdout_backpressure_allows_sync_settlement() {
    let wasm = cooperative()
        .wit(
            r#"package test:async-output;
            world output {
                export wait: async func() -> u32;
                export settle: func();
            }"#,
        )
        .script(
            r#"
            let done;
            export function wait() {
                const pending = new Promise(resolve => { done = resolve; });
                console.log("waiting");
                return pending;
            }
            export function settle() { done(17); }
            "#,
        )
        .componentize()
        .await
        .unwrap();

    let (mut reader, writer) = duplex(1);
    let wasi = WasiCtxBuilder::new()
        .stdout(AsyncStdoutStream::new(2, writer))
        .build();
    let (instance, mut store) = instantiate_with_wasi(&wasm, wasi).await;
    let wait = instance
        .get_typed_func::<(), (u32,)>(&mut store, "wait")
        .unwrap();
    let settle = instance
        .get_typed_func::<(), ()>(&mut store, "settle")
        .unwrap();
    let pending = wait.start_call_concurrent(&mut store, ()).unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            let mut output = [0; b"waiting\n".len()];
            reader.read_exact(&mut output[..1]).await.unwrap();
            settle.call_concurrent(cx, ()).await.unwrap();
            assert_eq!(
                wait.finish_call_concurrent(cx, pending).await.unwrap(),
                (17,)
            );
            reader.read_exact(&mut output[1..]).await.unwrap();
            assert_eq!(&output, b"waiting\n");
        }),
    )
    .await
    .expect("the pending export must survive a blocked stdout write")
    .unwrap();
}

/// A sync call cannot wait on a full pipe even if it has no other pending work.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn sync_stderr_backpressure_does_not_block_return() {
    let wasm = cooperative()
        .wit("package test:sync-output; world output { export log: func(); }")
        .script(r#"export function log() { console.warn("warning"); }"#)
        .componentize()
        .await
        .unwrap();

    let (mut reader, writer) = duplex(1);
    let wasi = WasiCtxBuilder::new()
        .stderr(AsyncStdoutStream::new(2, writer))
        .build();
    let (instance, mut store) = instantiate_with_wasi(&wasm, wasi).await;
    let log = instance
        .get_typed_func::<(), ()>(&mut store, "log")
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(10),
        store.run_concurrent(async move |cx| {
            log.call_concurrent(cx, ()).await.unwrap();
            let mut output = [0; b"warning\n".len()];
            reader.read_exact(&mut output).await.unwrap();
            assert_eq!(&output, b"warning\n");
        }),
    )
    .await
    .expect("a synchronous log must return before the host reads stderr")
    .unwrap();
}

/// Wizer must capture queued diagnostics even when initialization fails.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn initialization_error_includes_console_output() {
    let Err(error) = cooperative()
        .wit("package test:diagnostics; world empty {}")
        .script(r#"console.warn("loading settings"); throw new Error("missing file");"#)
        .componentize()
        .await
    else {
        panic!("module initialization should fail");
    };

    let message = format!("{error:#}");
    assert!(message.contains("loading settings"), "{message}");
    assert!(message.contains("missing file"), "{message}");
}

/// The custom library needs threading even for WIT without async types.
#[tokio::test]
#[ignore = "requires the standalone --coop-threads runtime"]
async fn scalar_component_requires_threading() {
    let wasm = cooperative()
        .wit("package test:scalar; world scalar { export answer: func() -> u32; }")
        .script("console.log('init'); export function answer() { console.log(42); return 42; }")
        .componentize()
        .await
        .unwrap();

    let Err(err) = Component::new(&engine(false), &wasm) else {
        panic!("cooperative task context unexpectedly accepted without threading");
    };
    let message = format!("{err:#}");
    assert!(
        message.contains("`context.get` immediate must be zero: 1"),
        "{message}"
    );

    let mut guest = instantiate(&wasm).await;
    assert_eq!(
        guest.call1_async("answer", &[]).await.unwrap(),
        wasmtime::component::Val::U32(42)
    );
    assert_eq!(guest.stdout_bytes(), b"42\n");
}
