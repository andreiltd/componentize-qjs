//! Async component model tests for componentize-qjs.
//! Value conversions share compiled code; resource and metadata-order tests remain standalone.
#![cfg(feature = "component-model-async")]

mod common;

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use common::{AsyncComponentInstance, TestCase, WasiCtxState, wasi_linker};
use tokio::sync::oneshot;
use wasmtime::component::{
    Component, Destination, FutureConsumer, FutureReader, Lift, ResourceTable, Source,
    StreamConsumer, StreamProducer, StreamReader, StreamResult, Val, VecBuffer,
};
use wasmtime::{AsContextMut, Store, StoreContextMut};
use wasmtime_wasi::WasiCtxBuilder;

async fn component() -> AsyncComponentInstance {
    static COMPONENT: tokio::sync::OnceCell<Component> = tokio::sync::OnceCell::const_new();
    let component = COMPONENT
        .get_or_init(|| async {
            TestCase::new()
                .wit(include_str!("wit/all/all-async.wit"))
                .script(include_str!("js/all-async.js"))
                .compile_async()
                .await
                .expect("failed to compile all-async fixture")
        })
        .await;

    AsyncComponentInstance::from_component(component)
        .await
        .expect("failed to instantiate all-async fixture")
}

#[tokio::test]
async fn test_all_async_instances_are_isolated() {
    let mut first = component().await;
    let mut second = component().await;
    assert_eq!(
        first.call1_async("next-count", &[]).await.unwrap(),
        Val::U32(1)
    );
    assert_eq!(
        first.call1_async("next-count", &[]).await.unwrap(),
        Val::U32(2)
    );
    assert_eq!(
        second.call1_async("next-count", &[]).await.unwrap(),
        Val::U32(1)
    );

    drop(first);
    assert_eq!(
        component()
            .await
            .call1_async("next-count", &[])
            .await
            .unwrap(),
        Val::U32(1)
    );
}

#[tokio::test]
async fn test_async_echo_u32() {
    let mut instance = component().await;

    let result = instance
        .call1_async("echo-u32", &[Val::U32(42)])
        .await
        .unwrap();
    assert_eq!(result, Val::U32(42));
}

#[tokio::test]
async fn test_async_echo_string() {
    let mut instance = component().await;

    let result = instance
        .call1_async("echo-string", &[Val::String("hello async".into())])
        .await
        .unwrap();
    assert_eq!(result, Val::String("hello async".into()));
}

#[tokio::test]
async fn test_async_echo_bool() {
    let mut instance = component().await;

    let result = instance
        .call1_async("echo-bool", &[Val::Bool(true)])
        .await
        .unwrap();
    assert_eq!(result, Val::Bool(true));
}

#[tokio::test]
async fn test_async_void_function() {
    let mut instance = component().await;

    let results = instance.call_async("do-nothing", &[], 0).await.unwrap();
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_async_with_await() {
    let mut instance = component().await;

    let result = instance
        .call1_async("delayed-echo", &[Val::U32(99)])
        .await
        .unwrap();
    assert_eq!(result, Val::U32(100));
}

/// World-level async imports must survive Wizer's unknown-import stubbing.
///
/// Link a yielding host implementation only after snapshotting, then call it
/// repeatedly through an async export to exercise suspension and task cleanup.
#[tokio::test]
async fn test_async_custom_wit_root_import() {
    let component = TestCase::new()
        .wit(
            r#"
            package test:async-root-import;

            world async-root-import {
                import host-add: async func(left: u32, right: u32) -> u32;
                export add-twice: async func(left: u32, right: u32) -> u32;
            }
            "#,
        )
        .script(
            r#"
            export async function addTwice(left, right) {
                const sum = await hostAdd(left, right);
                return await hostAdd(sum, right);
            }
            "#,
        )
        .compile_async()
        .await
        .expect("custom async root imports should survive snapshotting");

    let engine = component.engine();
    let mut store = Store::new(
        engine,
        WasiCtxState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    let mut linker = wasi_linker(engine).unwrap();
    linker
        .root()
        .func_wrap_concurrent("host-add", |_, (left, right): (u32, u32)| {
            Box::pin(async move {
                tokio::task::yield_now().await;
                Ok((left + right,))
            })
        })
        .unwrap();

    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let add_twice = instance
        .get_typed_func::<(u32, u32), (u32,)>(&mut store, "add-twice")
        .unwrap();

    for (left, right, expected) in [(4, 5, 14), (2, 3, 8)] {
        let (result,) = add_twice
            .call_async(&mut store, (left, right))
            .await
            .unwrap();

        assert_eq!(result, expected);
    }
}

/// Interface-scoped async imports preserve results, rejections, and void returns.
///
/// Snapshot without host implementations, then await yielding host calls through
/// JavaScript and verify both result branches and the notification side effects.
#[tokio::test]
async fn test_async_custom_wit_interface_imports() {
    let component = TestCase::new()
        .wit(
            r#"
            package test:async-interface-import;

            interface host {
                transform: async func(value: string, fail: bool) -> result<string, string>;
                notify: async func(value: string);
            }

            world async-interface-import {
                import host;
                export transform: async func(value: string, fail: bool) -> result<string, string>;
            }
            "#,
        )
        .script(
            r#"
            import host from "test:async-interface-import/host";

            export async function transform(value, fail) {
                const result = await host.transform(value, fail);
                await host.notify(result);
                return result;
            }
            "#,
        )
        .compile_async()
        .await
        .expect("custom async interface imports should survive snapshotting");

    let engine = component.engine();
    let mut store = Store::new(
        engine,
        WasiCtxState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    let mut linker = wasi_linker(engine).unwrap();

    let notifications = Arc::new(Mutex::new(Vec::new()));
    let host_notifications = Arc::clone(&notifications);
    let mut host = linker.instance("test:async-interface-import/host").unwrap();
    host.func_wrap_concurrent("transform", |_, (value, fail): (String, bool)| {
        Box::pin(async move {
            tokio::task::yield_now().await;

            let result = if fail {
                Err(format!("rejected {value}"))
            } else {
                Ok(format!("processed {value}"))
            };

            Ok((result,))
        })
    })
    .unwrap();
    host.func_wrap_concurrent("notify", move |_, (value,): (String,)| {
        let notifications = Arc::clone(&host_notifications);

        Box::pin(async move {
            tokio::task::yield_now().await;
            notifications.lock().unwrap().push(value);
            Ok(())
        })
    })
    .unwrap();

    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let transform = instance
        .get_typed_func::<(String, bool), (Result<String, String>,)>(&mut store, "transform")
        .unwrap();

    for (value, fail, expected) in [
        ("first", false, Ok("processed first".to_string())),
        ("second", true, Err("rejected second".to_string())),
        ("third", false, Ok("processed third".to_string())),
    ] {
        let (result,) = transform
            .call_async(&mut store, (value.to_string(), fail))
            .await
            .unwrap();

        assert_eq!(result, expected);
    }

    assert_eq!(
        *notifications.lock().unwrap(),
        ["processed first", "processed third"]
    );
}

/// Export getters can start async operations before the function is invoked.
#[tokio::test]
async fn test_async_export_lookup_has_active_task() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:async-lookup;

            interface api {
                compute: async func(left: u32, right: u32) -> u32;
            }

            world async-lookup {
                export api;
                export unused-future: async func() -> future<u32>;
            }
            "#,
        )
        .script(
            r#"
            export const api = {
                get compute() {
                    if ("asyncExports" in __cqjs) {
                        throw new Error("legacy async wrapper table is still installed");
                    }

                    const { readable, writable } = wit.Future();
                    const read = readable.read();
                    const write = writable.write(1);

                    return async (left, right) => {
                        const offset = await read;

                        if (!await write) throw new Error("future write was not consumed");

                        readable.drop();
                        writable.drop();
                        return left * 10 + right + offset;
                    };
                },
            };

            export async function unusedFuture() {
                throw new Error("not called");
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (component, store) = instance.parts();
    let api = component
        .get_export_index(&mut *store, None, "test:async-lookup/api")
        .expect("api interface not found");
    let compute = component
        .get_export_index(&mut *store, Some(&api), "compute")
        .expect("compute export not found");
    let compute = component.get_func(&mut *store, compute).unwrap();

    for (left, right, expected) in [(4, 2, 43), (8, 3, 84)] {
        let mut results = [Val::Bool(false)];

        compute
            .call_async(
                &mut *store,
                &[Val::U32(left), Val::U32(right)],
                &mut results,
            )
            .await
            .unwrap();

        assert_eq!(results[0], Val::U32(expected));
    }
}

/// Direct dispatch preserves thenable receivers and synchronous settlement.
#[tokio::test]
async fn test_async_export_thenables() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:async-thenables;

            world async-thenables {
                export settle: async func(value: u32, fail: bool) -> result<u32, string>;
                export settle-void: async func();
                export immediate: async func(fail: bool) -> result<u32, string>;
                export broken: async func() -> result<u32, string>;
            }
            "#,
        )
        .script(
            r#"
            export function settle(value, fail) {
                return {
                    value,
                    fail,
                    then(resolve, reject) {
                        if (this.fail) {
                            reject("expected failure");
                            resolve(99);
                        } else {
                            resolve(this.value);
                            reject("ignored rejection");
                        }
                        resolve(100);
                        throw new Error("ignored throw after settlement");
                    },
                };
            }

            export function settleVoid() {
                return { then(resolve) { resolve(); } };
            }
            export function immediate(fail) {
                if (fail) throw "expected failure";
                return 42;
            }
            export function broken() {
                return { get then() { throw "getter failed"; } };
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    for fail in [false, true, false] {
        let result = instance
            .call1_async("settle", &[Val::U32(42), Val::Bool(fail)])
            .await
            .unwrap();
        let expected = if fail {
            Err(Some(Box::new(Val::String("expected failure".into()))))
        } else {
            Ok(Some(Box::new(Val::U32(42))))
        };

        assert_eq!(result, Val::Result(expected.clone()));
        assert_eq!(
            instance
                .call1_async("immediate", &[Val::Bool(fail)])
                .await
                .unwrap(),
            Val::Result(expected),
        );
    }

    assert_eq!(
        instance.call1_async("broken", &[]).await.unwrap(),
        Val::Result(Err(Some(Box::new(Val::String("getter failed".into()))))),
    );

    assert!(
        instance
            .call_async("settle-void", &[], 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_async_exported_resource_members() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:async-resource;

            interface counter-api {
                resource counter {
                    constructor(initial: u32);
                    add: async func(value: u32) -> u32;
                    get-value: func() -> u32;
                    create: static async func(initial: u32) -> counter;
                    round-trip: static async func(value: counter) -> counter;
                    try-fail: async func() -> result<u32, string>;
                }
            }

            world async-resource-test {
                export counter-api;
            }
            "#,
        )
        .script(
            r#"
            class Counter {
                constructor(initial) {
                    this.value = initial;
                }

                async add(value) {
                    await Promise.resolve();
                    this.value += value;
                    return this.value;
                }

                getValue() {
                    return this.value;
                }

                static async create(initial) {
                    await Promise.resolve();
                    return new this(initial);
                }

                static async roundTrip(value) {
                    await Promise.resolve();
                    return value;
                }

                async tryFail() {
                    await Promise.resolve();
                    throw "expected failure";
                }
            }

            export const counterApi = { Counter };
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (component, store) = instance.parts();
    let iface_idx = component
        .get_export_index(&mut *store, None, "test:async-resource/counter-api")
        .expect("interface export not found");

    let ctor_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[constructor]counter")
        .expect("[constructor]counter not found");

    let ctor = component.get_func(&mut *store, ctor_idx).unwrap();
    let mut results = [Val::Bool(false)];

    ctor.call_async(&mut *store, &[Val::U32(40)], &mut results)
        .await
        .unwrap();

    let counter = results[0].clone();

    let add_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[method]counter.add")
        .expect("[method]counter.add not found");

    let add = component.get_func(&mut *store, add_idx).unwrap();
    let mut results = [Val::Bool(false)];

    add.call_async(&mut *store, &[counter.clone(), Val::U32(2)], &mut results)
        .await
        .unwrap();

    assert_eq!(results[0], Val::U32(42));

    let get_value_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[method]counter.get-value")
        .expect("[method]counter.get-value not found");

    let get_value = component.get_func(&mut *store, get_value_idx).unwrap();
    let mut results = [Val::Bool(false)];

    get_value
        .call_async(&mut *store, std::slice::from_ref(&counter), &mut results)
        .await
        .unwrap();

    assert_eq!(results[0], Val::U32(42));

    let create_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[static]counter.create")
        .expect("[static]counter.create not found");

    let create = component.get_func(&mut *store, create_idx).unwrap();
    let mut results = [Val::Bool(false)];

    create
        .call_async(&mut *store, &[Val::U32(7)], &mut results)
        .await
        .unwrap();
    let created = results[0].clone();

    let mut results = [Val::Bool(false)];
    get_value
        .call_async(&mut *store, &[created], &mut results)
        .await
        .unwrap();

    assert_eq!(results[0], Val::U32(7));

    let try_fail_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[method]counter.try-fail")
        .expect("[method]counter.try-fail not found");

    let try_fail = component.get_func(&mut *store, try_fail_idx).unwrap();
    let mut results = [Val::Bool(false)];

    try_fail
        .call_async(&mut *store, std::slice::from_ref(&counter), &mut results)
        .await
        .unwrap();

    assert_eq!(
        results[0],
        Val::Result(Err(Some(Box::new(Val::String("expected failure".into())))))
    );

    let round_trip_idx = component
        .get_export_index(&mut *store, Some(&iface_idx), "[static]counter.round-trip")
        .expect("[static]counter.round-trip not found");
    let round_trip = component.get_func(&mut *store, round_trip_idx).unwrap();
    let mut results = [Val::Bool(false)];

    round_trip
        .call_async(&mut *store, &[counter], &mut results)
        .await
        .unwrap();
    let returned = results[0].clone();

    get_value
        .call_async(&mut *store, std::slice::from_ref(&returned), &mut results)
        .await
        .unwrap();
    assert_eq!(results[0], Val::U32(42));

    let Val::Resource(returned) = returned else {
        panic!("expected returned resource");
    };
    returned.resource_drop_async(&mut *store).await.unwrap();
}

#[tokio::test]
async fn test_async_method_only_resource_interface() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:method-only-resource;

            interface types {
                resource blob {
                    peek: func() -> u32;
                    read: async func() -> u32;
                }
            }

            interface factory {
                use types.{blob};
                make: func(value: u32) -> blob;
            }

            world method-only-resource {
                export types;
                export factory;
            }
            "#,
        )
        .script(
            r#"
            class Blob {
                constructor(value) {
                    this.value = value;
                }

                peek() {
                    return this.value;
                }

                async read() {
                    await Promise.resolve();
                    return this.value;
                }
            }

            export const factory = {
                make(value) {
                    return new Blob(value);
                },
            };
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (component, store) = instance.parts();
    let factory_idx = component
        .get_export_index(&mut *store, None, "test:method-only-resource/factory")
        .expect("factory interface export not found");

    let make_idx = component
        .get_export_index(&mut *store, Some(&factory_idx), "make")
        .expect("factory.make not found");

    let make = component.get_func(&mut *store, make_idx).unwrap();
    let mut results = [Val::Bool(false)];

    make.call_async(&mut *store, &[Val::U32(9)], &mut results)
        .await
        .unwrap();

    let blob = results[0].clone();

    let types_idx = component
        .get_export_index(&mut *store, None, "test:method-only-resource/types")
        .expect("types interface export not found");

    let peek_idx = component
        .get_export_index(&mut *store, Some(&types_idx), "[method]blob.peek")
        .expect("[method]blob.peek not found");

    let peek = component.get_func(&mut *store, peek_idx).unwrap();
    let mut results = [Val::Bool(false)];

    peek.call_async(&mut *store, std::slice::from_ref(&blob), &mut results)
        .await
        .unwrap();
    assert_eq!(results[0], Val::U32(9));

    let read_idx = component
        .get_export_index(&mut *store, Some(&types_idx), "[method]blob.read")
        .expect("[method]blob.read not found");

    let read = component.get_func(&mut *store, read_idx).unwrap();
    let mut results = [Val::Bool(false)];

    read.call_async(&mut *store, &[blob], &mut results)
        .await
        .unwrap();
    assert_eq!(results[0], Val::U32(9));
}

#[tokio::test]
async fn test_async_echo_record() {
    let mut instance = component().await;

    let input = Val::Record(vec![
        ("x".to_string(), Val::Float64(1.5)),
        ("y".to_string(), Val::Float64(2.5)),
    ]);
    let result = instance.call1_async("echo-point", &[input]).await.unwrap();

    match result {
        Val::Record(fields) => {
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0].0, "x");
            assert_eq!(fields[1].0, "y");
            assert_eq!(fields[0].1, Val::Float64(3.0));
            assert_eq!(fields[1].1, Val::Float64(5.0));
        }
        other => panic!("expected Record, got {:?}", other),
    }
}

#[tokio::test]
async fn test_async_echo_option() {
    let mut instance = component().await;

    // Some case
    let result = instance
        .call1_async("echo-option", &[Val::Option(Some(Box::new(Val::U32(42))))])
        .await
        .unwrap();
    assert_eq!(result, Val::Option(Some(Box::new(Val::U32(42)))));

    // None case
    let result = instance
        .call1_async("echo-option", &[Val::Option(None)])
        .await
        .unwrap();
    assert_eq!(result, Val::Option(None));
}

#[tokio::test]
async fn test_async_echo_result() {
    let mut instance = component().await;

    // Ok case
    let result = instance
        .call1_async("safe-divide", &[Val::Float64(10.0), Val::Float64(2.0)])
        .await
        .unwrap();
    assert_eq!(result, Val::Result(Ok(Some(Box::new(Val::Float64(5.0))))));

    // Error case
    let result = instance
        .call1_async("safe-divide", &[Val::Float64(10.0), Val::Float64(0.0)])
        .await
        .unwrap();
    assert_eq!(
        result,
        Val::Result(Err(Some(Box::new(Val::String("division by zero".into())))))
    );
}

#[tokio::test]
async fn test_async_echo_list() {
    let mut instance = component().await;

    let input = Val::List(vec![Val::U32(1), Val::U32(2), Val::U32(3)]);
    let result = instance.call1_async("double-list", &[input]).await.unwrap();
    assert_eq!(
        result,
        Val::List(vec![Val::U32(2), Val::U32(4), Val::U32(6)])
    );
}

#[tokio::test]
async fn test_stream_create_and_return_u8() {
    // Verify stream<u8> factory creates valid stream handles
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-u8;
            world stream-u8 {
                export make-stream: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream();
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_create_and_return_u32() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-u32;
            world stream-u32 {
                export make-stream: async func() -> stream<u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream();
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_create_and_return_string() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-string;
            world stream-string {
                export make-stream: async func() -> stream<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream();
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_object_return_shape() {
    // Verify the factory returns { readable, writable } not [writable, readable]
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-shape;
            world stream-shape {
                export check-shape: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function checkShape() {
                const pair = wit.Stream();
                // Verify it's an object with named properties
                if (pair.readable === undefined) throw new Error("missing readable");
                if (pair.writable === undefined) throw new Error("missing writable");
                if (typeof pair.readable.read !== 'function') throw new Error("readable missing read");
                if (typeof pair.writable.write !== 'function') throw new Error("writable missing write");
                pair.writable.drop();
                return pair.readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("check-shape", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_enum_factory() {
    // Verify wit.Stream(wit.Stream.U8) works with enum constants
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-enum;
            world stream-enum {
                export check-enum: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function checkEnum() {
                const { readable, writable } = wit.Stream(wit.Stream.U8);
                if (readable === undefined) throw new Error("missing readable");
                if (writable === undefined) throw new Error("missing writable");
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("check-enum", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_future_enum_factory() {
    // Verify wit.Future(wit.Future.STRING) works with enum constants
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-enum;
            world future-enum {
                export check-enum: async func() -> future<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function checkEnum() {
                const { readable, writable } = wit.Future(wit.Future.STRING);
                if (readable === undefined) throw new Error("missing readable");
                if (writable === undefined) throw new Error("missing writable");
                writable.write("test");
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("check-enum", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_record_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-record;
            world stream-record {
                record point { x: f64, y: f64 }
                export make-stream: async func() -> stream<point>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                // Use the named record type constant
                const { readable, writable } = wit.Stream(wit.Stream.POINT);
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_map_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-map;
            world stream-map {
                export make-stream: async func() -> stream<map<string, u32>>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream(wit.Stream.MAP_STRING_U32);
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_named_stream_alias_constants() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-alias;

            world stream-alias {
                type prompt-stream = stream<string>;
                type response-stream = stream<string>;

                export stream-indexes: func() -> tuple<u32, u32>;
                export unused-prompt: async func() -> prompt-stream;
                export unused-response: async func() -> response-stream;
            }
            "#,
        )
        .script(
            r#"
            export function streamIndexes() {
                return [wit.Stream.PROMPT_STREAM, wit.Stream.RESPONSE_STREAM];
            }

            export async function unusedPrompt() {
                throw new Error("not called");
            }

            export async function unusedResponse() {
                throw new Error("not called");
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("stream-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_named_stream_alias_constants_match_metadata_order() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-alias-order;

            interface streams {
                type bytes = stream<u8>;
                type texts = stream<string>;

                unused-texts: async func() -> texts;
                unused-bytes: async func() -> bytes;
            }

            world stream-alias-order {
                export streams;
                export inspect: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export const streams = {
                async unusedTexts() {
                    throw new Error("not called");
                },

                async unusedBytes() {
                    throw new Error("not called");
                },
            };

            export function inspect() {
                return [wit.Stream.BYTES, wit.Stream.TEXTS];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("inspect", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_multiple_stream_type_constants_are_ordered() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:multi-stream;
            world multi-stream {
                export make-bytes: async func() -> stream<u8>;
                export make-ints: async func() -> stream<u32>;
                export stream-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeBytes() {
                const { readable, writable } = wit.Stream(wit.Stream.U8);
                writable.drop();
                return readable;
            }

            export async function makeInts() {
                const { readable, writable } = wit.Stream(wit.Stream.U32);
                writable.drop();
                return readable;
            }

            export function streamIndexes() {
                return [wit.Stream.U8, wit.Stream.U32];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("stream-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_mixed_export_stream_type_constants_match_metadata_order() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:mixed-stream;

            interface streams {
                make-bytes: async func() -> stream<u8>;
            }

            world mixed-stream {
                export streams;
                export make-ints: async func() -> stream<u32>;
                export stream-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export const streams = {
                async makeBytes() {
                    const { readable, writable } = wit.Stream(wit.Stream.U8);
                    writable.drop();
                    return readable;
                },
            };

            export async function makeInts() {
                const { readable, writable } = wit.Stream(wit.Stream.U32);
                writable.drop();
                return readable;
            }

            export function streamIndexes() {
                return [wit.Stream.U32, wit.Stream.U8];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("stream-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_nested_stream_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:nested-stream;
            world nested-stream {
                export make-nested: async func() -> stream<stream<u8>>;
                export stream-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeNested() {
                const { readable, writable } = wit.Stream(wit.Stream.STREAM_U8);
                writable.drop();
                return readable;
            }

            export function streamIndexes() {
                return [wit.Stream.U8, wit.Stream.STREAM_U8];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("stream-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_duplicate_named_stream_payloads_get_qualified_constants() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:dupe;

            interface left {
                record point { x: u32 }
                make-left: async func() -> stream<point>;
            }

            interface right {
                record point { y: u32 }
                make-right: async func() -> stream<point>;
            }

            world duplicate-stream-names {
                export left;
                export right;
                export stream-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export const left = {
                async makeLeft() {
                    const { readable, writable } = wit.Stream(wit.Stream.TEST_DUPE_LEFT_POINT);
                    writable.drop();
                    return readable;
                },
            };

            export const right = {
                async makeRight() {
                    const { readable, writable } = wit.Stream(wit.Stream.TEST_DUPE_RIGHT_POINT);
                    writable.drop();
                    return readable;
                },
            };

            export function streamIndexes() {
                return [wit.Stream.TEST_DUPE_LEFT_POINT, wit.Stream.TEST_DUPE_RIGHT_POINT];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("stream-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_multiple_future_type_constants_are_ordered() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:multi-future;
            world multi-future {
                export make-string: async func() -> future<string>;
                export make-int: async func() -> future<u32>;
                export future-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeString() {
                const { readable, writable } = wit.Future(wit.Future.STRING);
                writable.drop();
                return readable;
            }

            export async function makeInt() {
                const { readable, writable } = wit.Future(wit.Future.U32);
                writable.drop();
                return readable;
            }

            export function futureIndexes() {
                return [wit.Future.STRING, wit.Future.U32];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("future-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_mixed_export_future_type_constants_match_metadata_order() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:mixed-future;

            interface futures {
                make-string: async func() -> future<string>;
            }

            world mixed-future {
                export futures;
                export make-int: async func() -> future<u32>;
                export future-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export const futures = {
                async makeString() {
                    const { readable, writable } = wit.Future(wit.Future.STRING);
                    writable.drop();
                    return readable;
                },
            };

            export async function makeInt() {
                const { readable, writable } = wit.Future(wit.Future.U32);
                writable.drop();
                return readable;
            }

            export function futureIndexes() {
                return [wit.Future.U32, wit.Future.STRING];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("future-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_nested_future_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:nested-future;
            world nested-future {
                export make-nested: async func() -> future<future<string>>;
                export future-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeNested() {
                const { readable, writable } = wit.Future(wit.Future.FUTURE_STRING);
                writable.drop();
                return readable;
            }

            export function futureIndexes() {
                return [wit.Future.STRING, wit.Future.FUTURE_STRING];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("future-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_duplicate_named_future_payloads_get_qualified_constants() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:dupe-future;

            interface left {
                record point { x: u32 }
                make-left: async func() -> future<point>;
            }

            interface right {
                record point { y: u32 }
                make-right: async func() -> future<point>;
            }

            world duplicate-future-names {
                export left;
                export right;
                export future-indexes: func() -> tuple<u32, u32>;
            }
            "#,
        )
        .script(
            r#"
            export const left = {
                async makeLeft() {
                    const { readable, writable } = wit.Future(wit.Future.TEST_DUPE_FUTURE_LEFT_POINT);
                    writable.drop();
                    return readable;
                },
            };

            export const right = {
                async makeRight() {
                    const { readable, writable } = wit.Future(wit.Future.TEST_DUPE_FUTURE_RIGHT_POINT);
                    writable.drop();
                    return readable;
                },
            };

            export function futureIndexes() {
                return [wit.Future.TEST_DUPE_FUTURE_LEFT_POINT, wit.Future.TEST_DUPE_FUTURE_RIGHT_POINT];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let result = instance.call1_async("future-indexes", &[]).await.unwrap();
    assert_eq!(result, Val::Tuple(vec![Val::U32(0), Val::U32(1)]));
}

#[tokio::test]
async fn test_stream_result_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-result;
            world stream-result {
                export make-stream: async func() -> stream<result<string, u32>>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream(wit.Stream.RESULT_STRING_U32);
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_option_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-option;
            world stream-option {
                export make-stream: async func() -> stream<option<u32>>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream(wit.Stream.OPTION_U32);
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_tuple_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-tuple;
            world stream-tuple {
                export make-stream: async func() -> stream<tuple<u32, string>>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream(wit.Stream.TUPLE_U32_STRING);
                writable.drop();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-stream", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_future_result_type_constant() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-result;
            world future-result {
                export make-future: async func() -> future<result<string, string>>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeFuture() {
                const { readable, writable } = wit.Future(wit.Future.RESULT_STRING_STRING);
                writable.write({ tag: "ok", val: "hello" });
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-future", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_stream_build_with_input_output() {
    // Verify component builds when WIT has stream params and returns
    let _instance = TestCase::new()
        .wit(
            r#"
            package test:stream-io;
            world stream-io {
                export echo-bytes: async func(input: stream<u8>) -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function echoBytes(input) {
                const { readable, writable } = wit.Stream();
                (async () => {
                    const data = await input.read(1024);
                    await writable.write(data);
                    writable.drop();
                })();
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();
}

#[tokio::test]
async fn test_stream_write_uint8_array() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-typed;
            world stream-typed {
                export round-trip-u8: async func(input: stream<u8>) -> list<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripU8(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                await writable.write(new Uint8Array([97, 98, 99, 0, 255]));
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, ByteProducer::new(vec![])).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<u8>,), (Vec<u8>,)>(&mut *store, "round-trip-u8")
        .unwrap();
    let (bytes,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(bytes, vec![97, 98, 99, 0, 255]);
}

#[tokio::test]
async fn test_stream_write_all_uint8_array() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-write-all;
            world stream-write-all {
                export round-trip-u8: async func(input: stream<u8>) -> list<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripU8(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                const total = await writable.writeAll(new Uint8Array([97, 98, 99, 0, 255]));
                if (total !== 5) throw new Error(`writeAll returned ${total}, expected 5`);
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, ByteProducer::new(vec![])).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<u8>,), (Vec<u8>,)>(&mut *store, "round-trip-u8")
        .unwrap();
    let (bytes,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(bytes, vec![97, 98, 99, 0, 255]);
}

#[tokio::test]
async fn test_stream_write_all_array() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-write-all-array;
            world stream-write-all-array {
                export round-trip-array: async func(input: stream<u8>) -> list<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripArray(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                const total = await writable.writeAll([10, 20, 30]);
                if (total !== 3) throw new Error(`writeAll returned ${total}, expected 3`);
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, ByteProducer::new(vec![])).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<u8>,), (Vec<u8>,)>(&mut *store, "round-trip-array")
        .unwrap();
    let (bytes,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(bytes, vec![10, 20, 30]);
}

#[tokio::test]
async fn test_stream_write_all_rejects_invalid_or_stalled_writes() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-write-all-errors;
            world stream-write-all-errors {
                export rejects-invalid-buffer: async func() -> bool;
                export rejects-no-progress: async func() -> bool;
                export unused-stream: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function rejectsInvalidBuffer() {
                const { readable, writable } = wit.Stream();
                try {
                    await writable.writeAll(42);
                    return false;
                } catch {
                    return true;
                } finally {
                    writable.drop();
                    readable.drop();
                }
            }

            export async function rejectsNoProgress() {
                const { readable, writable } = wit.Stream();
                const data = [1];
                data.slice = () => [];
                writable.write = async () => 0;
                try {
                    await writable.writeAll(data);
                    return false;
                } catch {
                    return true;
                } finally {
                    writable.drop();
                    readable.drop();
                }
            }

            export async function unusedStream() {
                throw new Error("not called");
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    assert_eq!(
        instance
            .call1_async("rejects-invalid-buffer", &[])
            .await
            .unwrap(),
        Val::Bool(true)
    );
    assert_eq!(
        instance
            .call1_async("rejects-no-progress", &[])
            .await
            .unwrap(),
        Val::Bool(true)
    );
}

/// Exercise native retry and completion behavior with controlled JavaScript writes.
#[tokio::test]
async fn test_stream_helpers_preserve_completion_shapes() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-helper-completions;
            world stream-helper-completions {
                export verify-helpers: async func();
                export unused-stream: async func() -> stream<u8>;
            }
            "#,
        )
        .script(include_str!("js/stream-helpers.js"))
        .build_async()
        .await
        .unwrap();

    instance.call_async("verify-helpers", &[], 0).await.unwrap();
}

/// Preserve iterable completion promises and distinguish batches from tuple values.
///
/// Tuple items use a host consumer because Wasmtime does not support
/// intra-component stream copies with non-numeric payloads.
#[tokio::test]
async fn test_stream_iterable_item_completion_shapes() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-iterable-item;
            world stream-iterable-item {
                export bytes: async func() -> list<u8>;
                export tuple-item: async func() -> stream<tuple<u8, u8>>;
                export tuple-completed: async func() -> bool;
                export unused-bytes: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            let tupleCompletion;

            export async function bytes() {
                const { readable, writable } = wit.Stream(wit.Stream.U8);
                const empty = writable.writeIterableItem(new Uint8Array());
                if (!(empty instanceof Promise) || await empty !== true) {
                    throw new Error("empty batch must resolve true");
                }

                const read = readable.read(2);
                const written = writable.writeIterableItem(new Uint8Array([6, 7]));
                if (!(written instanceof Promise) || await written !== true) {
                    throw new Error("complete batch must resolve true");
                }

                const data = await read;
                writable.drop();
                readable.drop();

                const closed = writable.writeIterableItem([1, 2]);
                if (!(closed instanceof Promise) || await closed !== false) {
                    throw new Error("closed stream must resolve false");
                }

                return Array.from(data);
            }

            export async function tupleItem() {
                const { readable, writable } = wit.Stream(wit.Stream.TUPLE_U8_U8);
                tupleCompletion = writable.writeIterableItem([1, 2]).then(complete => {
                    writable.drop();
                    return complete;
                });
                return readable;
            }

            export async function tupleCompleted() {
                return await tupleCompletion;
            }

            export async function unusedBytes() {
                throw new Error("type declaration only");
            }

            "#,
        )
        .build_async()
        .await
        .unwrap();

    assert_eq!(
        instance.call1_async("bytes", &[]).await.unwrap(),
        Val::List(vec![Val::U8(6), Val::U8(7)])
    );
    let output = Arc::new(Mutex::new(Vec::new()));
    let (inst, store) = instance.parts();
    let func = inst
        .get_typed_func::<(), (StreamReader<(u8, u8)>,)>(&mut *store, "tuple-item")
        .unwrap();
    let (reader,) = func.call_async(&mut *store, ()).await.unwrap();
    reader
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&output),
                expected: 1,
            },
        )
        .unwrap();
    store
        .as_context_mut()
        .run_concurrent(async |_| {
            while output.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

    assert_eq!(&*output.lock().unwrap(), &[(1, 2)]);
    assert_eq!(
        instance.call1_async("tuple-completed", &[]).await.unwrap(),
        Val::Bool(true)
    );
}

#[tokio::test]
async fn test_stream_write_uint32_array() {
    // Verify the typed-array fast path handles wider primitive element types
    // (Uint32Array → stream<u32>): element-count semantics, not byte count.
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-typed-u32;
            world stream-typed-u32 {
                export round-trip-u32: async func(input: stream<u32>) -> list<u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripU32(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                await writable.write(new Uint32Array([1, 2, 3, 4294967295]));
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, EmptyProducer::<u32>::new()).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<u32>,), (Vec<u32>,)>(&mut *store, "round-trip-u32")
        .unwrap();
    let (values,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(values, vec![1, 2, 3, 4_294_967_295]);
}

/// Iterable items matching an aliased scalar are batches, including offset views.
#[tokio::test]
async fn test_aliased_stream_numeric_batches() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:sample-stream;
            world sample-stream {
                type word = u32;
                type sample = word;
                export samples: async func() -> list<sample>;
                export unused-stream: async func() -> stream<sample>;
            }
            "#,
        )
        .script(
            r#"
            export async function samples() {
                const batch = new Uint32Array([0, 4294967295, 7]).subarray(1);
                const { readable, completion } = wit.Stream.from([batch]);
                const samples = await readable.read(2);
                readable.drop();
                await completion;
                return samples;
            }

            export function unusedStream() { throw new Error("type declaration only"); }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    assert_eq!(
        instance.call1_async("samples", &[]).await.unwrap(),
        Val::List(vec![Val::U32(u32::MAX), Val::U32(7)])
    );
}

#[tokio::test]
async fn test_stream_write_int32_array() {
    // Verify the signed flavor (Int32Array → stream<s32>).
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-typed-s32;
            world stream-typed-s32 {
                export round-trip-s32: async func(input: stream<s32>) -> list<s32>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripS32(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                await writable.write(new Int32Array([-2147483648, -1, 0, 1, 2147483647]));
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, EmptyProducer::<i32>::new()).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<i32>,), (Vec<i32>,)>(&mut *store, "round-trip-s32")
        .unwrap();
    let (values,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(values, vec![-2_147_483_648, -1, 0, 1, 2_147_483_647]);
}

#[tokio::test]
async fn test_stream_write_plain_array_still_works() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-typed;
            world stream-typed {
                export round-trip-array: async func(input: stream<u8>) -> list<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function roundTripArray(input) {
                input.drop();
                const { readable, writable } = wit.Stream();
                const readPromise = readable.read(1024);
                await writable.write([10, 20, 30]);
                writable.drop();
                const data = await readPromise;
                readable.drop();
                return Array.from(data);
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, ByteProducer::new(vec![])).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<u8>,), (Vec<u8>,)>(&mut *store, "round-trip-array")
        .unwrap();
    let (bytes,) = func.call_async(&mut *store, (reader,)).await.unwrap();
    assert_eq!(bytes, vec![10, 20, 30]);
}

#[tokio::test]
async fn test_blocked_stream_write_keeps_lowered_payload_alive() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-write-lifetime;

            world stream-write-lifetime {
                export make-stream: async func() -> stream<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeStream() {
                const { readable, writable } = wit.Stream();
                void writable.write("lowered payload remains valid").then(() => writable.drop());
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let values = Arc::new(Mutex::new(Vec::new()));
    let (inst, store) = instance.parts();
    let func = inst
        .get_typed_func::<(), (StreamReader<String>,)>(&mut *store, "make-stream")
        .unwrap();
    let (reader,) = func.call_async(&mut *store, ()).await.unwrap();
    reader
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&values),
                expected: 1,
            },
        )
        .unwrap();
    store
        .as_context_mut()
        .run_concurrent(async |_| {
            while values.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

    assert_eq!(
        &*values.lock().unwrap(),
        &["lowered payload remains valid".to_string()]
    );
}

#[tokio::test]
async fn test_blocked_future_write_keeps_lowered_payload_alive() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-write-lifetime;

            world future-write-lifetime {
                export make-future: async func() -> future<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeFuture() {
                const { readable, writable } = wit.Future();
                void writable.write("lowered payload remains valid").then(() => writable.drop());
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let value = Arc::new(Mutex::new(None));
    let (inst, store) = instance.parts();
    let func = inst
        .get_typed_func::<(), (FutureReader<String>,)>(&mut *store, "make-future")
        .unwrap();
    let (reader,) = func.call_async(&mut *store, ()).await.unwrap();
    reader
        .pipe(
            &mut *store,
            StringFutureConsumer {
                value: Arc::clone(&value),
            },
        )
        .unwrap();
    store
        .as_context_mut()
        .run_concurrent(async |_| {
            while value.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

    assert_eq!(
        value.lock().unwrap().as_deref(),
        Some("lowered payload remains valid")
    );
}

#[tokio::test]
async fn test_stream_async_iterable_round_trip_infers_type() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-iterable;

            world stream-iterable {
                export transform: async func(input: stream<string>) -> stream<string>;
                export unused: async func() -> stream<u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function transform(input) {
                return (async function* () {
                    for await (const value of input) {
                        yield value.toUpperCase();
                    }
                })();
            }

            export async function unused() {
                throw new Error("not called");
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let output = Arc::new(Mutex::new(Vec::new()));
    let (inst, store) = instance.parts();
    let input =
        StreamReader::new(&mut *store, StringProducer::new(["hello", "from quickjs"])).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<String>,), (StreamReader<String>,)>(
            &mut *store,
            "transform",
        )
        .unwrap();
    let (reader,) = func.call_async(&mut *store, (input,)).await.unwrap();
    reader
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&output),
                expected: 2,
            },
        )
        .unwrap();
    store
        .as_context_mut()
        .run_concurrent(async |_| {
            while output.lock().unwrap().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

    assert_eq!(
        &*output.lock().unwrap(),
        &["HELLO".to_string(), "FROM QUICKJS".to_string()]
    );
}

#[tokio::test]
async fn test_stream_async_iterable_batches_byte_arrays() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-byte-iterable;

            world stream-byte-iterable {
                export bytes: async func() -> stream<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function bytes() {
                return (async function* () {
                    yield new Uint8Array([1, 2, 3]);
                    yield new Uint8Array([4, 5]);
                })();
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let output = Arc::new(Mutex::new(Vec::new()));
    let (inst, store) = instance.parts();
    let func = inst
        .get_typed_func::<(), (StreamReader<u8>,)>(&mut *store, "bytes")
        .unwrap();
    let (reader,) = func.call_async(&mut *store, ()).await.unwrap();
    reader
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&output),
                expected: 5,
            },
        )
        .unwrap();
    store
        .as_context_mut()
        .run_concurrent(async |_| {
            while output.lock().unwrap().len() < 5 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

    assert_eq!(&*output.lock().unwrap(), &[1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn test_stream_async_iterator_return_cancels_pending_read() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:stream-iterator-return;

            world stream-iterator-return {
                export cancel: async func(input: stream<string>) -> bool;
            }
            "#,
        )
        .script(
            r#"
            export async function cancel(input) {
                const next = input.next();
                const returned = await input.return();
                const cancelled = await next;
                return returned.done && cancelled.done;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let input = StreamReader::new(&mut *store, StalledStringProducer).unwrap();
    let func = inst
        .get_typed_func::<(StreamReader<String>,), (bool,)>(&mut *store, "cancel")
        .unwrap();
    let (done,) = func.call_async(&mut *store, (input,)).await.unwrap();
    assert!(done);
}

#[tokio::test]
async fn test_future_create_and_return_u32() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-u32;
            world future-u32 {
                export make-future: async func() -> future<u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeFuture() {
                const { readable, writable } = wit.Future();
                // Fire-and-forget write: completes when host reads the future
                writable.write(42);
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-future", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

/// Immediate, callback, and cancelled reads must share promise/ownership semantics.
#[tokio::test]
async fn test_future_read_completion_and_retry_paths() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-completion;
            world future-completion {
                export exercise: async func() -> list<u32>;
                export unused-future: async func() -> future<u32>;
            }
            "#,
        )
        .script(
            r#"
            export async function exercise() {
                const values = [];

                for (const readFirst of [true, false]) {
                    const { readable, writable } = wit.Future();
                    let read, write;

                    if (readFirst) {
                        read = readable.read();
                        write = writable.write(10);
                    } else {
                        write = writable.write(20);
                        read = readable.read();
                    }

                    if (read !== readable.read()) throw new Error("read promise not cached");
                    values.push(await read);
                    if (!await write) throw new Error("write was not consumed");
                    if (read !== readable.read()) throw new Error("completed promise not cached");
                    readable.drop();
                    writable.drop();
                }

                const { readable, writable } = wit.Future();
                const cancelled = readable.read();
                const cancellation = cancelled.catch(reason => String(reason));
                readable.cancelRead();

                if (await cancellation !== "future read cancelled") {
                    throw new Error("cancellation did not reject the original read");
                }

                const retry = readable.read();
                if (retry === cancelled) throw new Error("cancelled promise was reused");
                if (!await writable.write(30)) throw new Error("retry write was not consumed");
                values.push(await retry);
                readable.drop();
                writable.drop();

                return values;
            }

            export async function unusedFuture() {
                throw new Error("not called");
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    assert_eq!(
        instance.call1_async("exercise", &[]).await.unwrap(),
        Val::List(vec![Val::U32(10), Val::U32(20), Val::U32(30)])
    );
}

#[tokio::test]
async fn test_future_create_and_return_string() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-string;
            world future-string {
                export make-future: async func() -> future<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function makeFuture() {
                const { readable, writable } = wit.Future();
                writable.write("hello from future");
                return readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("make-future", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn test_future_object_return_shape() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:future-shape;
            world future-shape {
                export check-shape: async func() -> future<string>;
            }
            "#,
        )
        .script(
            r#"
            export async function checkShape() {
                const pair = wit.Future();
                if (pair.readable === undefined) throw new Error("missing readable");
                if (pair.writable === undefined) throw new Error("missing writable");
                if (typeof pair.readable.read !== 'function') throw new Error("readable missing read");
                if (typeof pair.writable.write !== 'function') throw new Error("writable missing write");
                pair.writable.write("test");
                return pair.readable;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let results = instance.call_async("check-shape", &[], 1).await.unwrap();
    assert_eq!(results.len(), 1);
}

/// Neither passing the view directly nor returning its handle should poll the producer.
#[tokio::test]
async fn test_future_forwarding_is_lazy() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut instance = component().await;
    let (inst, store) = instance.parts();
    let polled = Arc::new(AtomicBool::new(false));
    let started = Arc::clone(&polled);
    let input = FutureReader::new(&mut *store, async move {
        started.store(true, Ordering::SeqCst);
        wasmtime::error::Ok(42u32)
    })
    .unwrap();
    let pass = inst
        .get_typed_func::<(FutureReader<u32>,), (FutureReader<u32>,)>(&mut *store, "pass-future")
        .unwrap();
    let forward = inst
        .get_typed_func::<(FutureReader<u32>,), (FutureReader<u32>,)>(&mut *store, "forward-future")
        .unwrap();
    let read = inst
        .get_typed_func::<(FutureReader<u32>,), (u32,)>(&mut *store, "read-future")
        .unwrap();

    let (passed,) = pass.call_async(&mut *store, (input,)).await.unwrap();
    let (forwarded,) = forward.call_async(&mut *store, (passed,)).await.unwrap();
    assert!(!polled.load(Ordering::SeqCst));
    assert_eq!(read.call_async(store, (forwarded,)).await.unwrap(), (42,));
    assert!(polled.load(Ordering::SeqCst));
}

/// Cancellation through the view rejects the chained read, not a second operation.
#[tokio::test]
async fn test_future_view_cancellation() {
    let mut instance = component().await;
    let (inst, store) = instance.parts();
    let input =
        FutureReader::new(&mut *store, std::future::pending::<wasmtime::Result<u32>>()).unwrap();
    let cancel = inst
        .get_typed_func::<(FutureReader<u32>,), (String,)>(&mut *store, "cancel-future")
        .unwrap();

    let (reason,) = cancel.call_async(store, (input,)).await.unwrap();
    assert_eq!(reason, "future read cancelled");
}

/// The outer read must deliver the inner endpoint, not assimilate its payload.
#[tokio::test]
async fn test_nested_future_read_preserves_handle() {
    let mut instance = component().await;
    let (inst, store) = instance.parts();
    let inner = FutureReader::new(&mut *store, async { wasmtime::error::Ok(42u32) }).unwrap();
    let outer = FutureReader::new(&mut *store, async move { wasmtime::error::Ok(inner) }).unwrap();
    let read = inst
        .get_typed_func::<(FutureReader<FutureReader<u32>>,), (u32,)>(
            &mut *store,
            "read-nested-future",
        )
        .unwrap();

    assert_eq!(read.call_async(store, (outer,)).await.unwrap(), (42,));
}

/// A resolved integer is a payload, not a raw canonical future handle.
#[tokio::test]
async fn test_future_async_export_returns_promised_payload() {
    let mut instance = component().await;
    let (inst, store) = instance.parts();
    let make = inst
        .get_typed_func::<(u32,), (FutureReader<u32>,)>(&mut *store, "make-future")
        .unwrap();
    let read = inst
        .get_typed_func::<(FutureReader<u32>,), (u32,)>(&mut *store, "read-future")
        .unwrap();

    let (output,) = make.call_async(&mut *store, (u32::MAX,)).await.unwrap();
    assert_eq!(
        read.call_async(store, (output,)).await.unwrap(),
        (u32::MAX,)
    );
}

/// A plain JS function can hand off a future before its payload is available.
#[tokio::test]
async fn test_future_export_returns_pending_promise() {
    let mut instance = component().await;
    let (inst, store) = instance.parts();
    let (send, receive) = tokio::sync::oneshot::channel::<u32>();
    let input = FutureReader::new(&mut *store, receive).unwrap();
    let map = inst
        .get_typed_func::<(FutureReader<u32>,), (FutureReader<u32>,)>(&mut *store, "map-future")
        .unwrap();
    let read = inst
        .get_typed_func::<(FutureReader<u32>,), (u32,)>(&mut *store, "read-future")
        .unwrap();

    let (output,) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        map.call_async(&mut *store, (input,)),
    )
    .await
    .expect("the export must return before its input settles")
    .unwrap();

    send.send(41).unwrap();
    assert_eq!(read.call_async(store, (output,)).await.unwrap(), (42,));
}

#[tokio::test]
async fn test_async_multiple_awaits() {
    let mut instance = component().await;

    let result = instance
        .call1_async("chain", &[Val::U32(10)])
        .await
        .unwrap();
    assert_eq!(result, Val::U32(13));
}

#[tokio::test]
async fn test_async_error_in_promise() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:async-error;
            world async-error {
                export might-fail: async func(fail: bool) -> u32;
            }
            "#,
        )
        .script(
            r#"
            export async function mightFail(fail) {
                if (fail) {
                    throw new Error("intentional failure");
                }
                return 42;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    // Success case
    let result = instance
        .call1_async("might-fail", &[Val::Bool(false)])
        .await
        .unwrap();
    assert_eq!(result, Val::U32(42));

    let result = instance
        .call_async("might-fail", &[Val::Bool(true)], 1)
        .await;

    assert!(
        result.is_err(),
        "rejected async export unexpectedly succeeded"
    );
}

#[tokio::test]
async fn test_async_result_no_error_payload() {
    let mut instance = component().await;

    let result = instance
        .call1_async("validate", &[Val::U32(50)])
        .await
        .unwrap();
    assert_eq!(result, Val::Result(Ok(Some(Box::new(Val::U32(100))))));

    let result = instance
        .call1_async("validate", &[Val::U32(200)])
        .await
        .unwrap();
    assert_eq!(result, Val::Result(Err(None)));
}

#[tokio::test]
async fn test_async_variant_mixed_payloads() {
    let mut instance = component().await;

    let result = instance
        .call1_async("process", &[Val::U32(0)])
        .await
        .unwrap();

    match &result {
        Val::Variant(name, val) => {
            assert_eq!(name, "empty");
            assert!(val.is_none());
        }
        other => panic!("expected Variant, got {:?}", other),
    }

    // String payload case
    let result = instance
        .call1_async("process", &[Val::U32(1)])
        .await
        .unwrap();
    match &result {
        Val::Variant(name, val) => {
            assert_eq!(name, "message");
            assert_eq!(**val.as_ref().unwrap(), Val::String("hello".into()));
        }
        other => panic!("expected Variant, got {:?}", other),
    }

    // U32 payload case
    let result = instance
        .call1_async("process", &[Val::U32(2)])
        .await
        .unwrap();
    match &result {
        Val::Variant(name, val) => {
            assert_eq!(name, "code");
            assert_eq!(**val.as_ref().unwrap(), Val::U32(42));
        }
        other => panic!("expected Variant, got {:?}", other),
    }
}

/// A StreamProducer that yields nothing and closes immediately.
/// Useful for tests that need a closed input stream of any element type.
struct EmptyProducer<T>(std::marker::PhantomData<T>);

impl<T> EmptyProducer<T> {
    fn new() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<T: Send + Sync + 'static> StreamProducer<WasiCtxState> for EmptyProducer<T> {
    type Item = T;
    type Buffer = VecBuffer<T>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _store: StoreContextMut<'a, WasiCtxState>,
        _destination: Destination<'a, Self::Item, Self::Buffer>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

/// Collect typed stream items in host memory until the expected count is reached.
struct StreamCollector<T> {
    values: Arc<Mutex<Vec<T>>>,
    expected: usize,
}

impl<T: Lift + Send + 'static> StreamConsumer<WasiCtxState> for StreamCollector<T> {
    type Item = T;

    /// Lift available values and close the consumer once its target count is met.
    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        mut store: StoreContextMut<'_, WasiCtxState>,
        mut source: Source<'_, Self::Item>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut values = Vec::with_capacity(source.remaining(&mut store)?);
        source.read(&mut store, &mut values)?;
        self.values.lock().unwrap().extend(values);

        let result = if self.values.lock().unwrap().len() >= self.expected {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        };
        Poll::Ready(Ok(result))
    }
}

struct StringFutureConsumer {
    value: Arc<Mutex<Option<String>>>,
}

impl FutureConsumer<WasiCtxState> for StringFutureConsumer {
    type Item = String;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        mut store: StoreContextMut<'_, WasiCtxState>,
        mut source: Source<'_, Self::Item>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut values = Vec::with_capacity(1);
        source.read(&mut store, &mut values)?;
        *self.value.lock().unwrap() = values.pop();
        Poll::Ready(Ok(()))
    }
}

struct StringProducer {
    values: Option<Vec<String>>,
}

impl StringProducer {
    fn new<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            values: Some(values.into_iter().map(Into::into).collect()),
        }
    }
}

struct StalledStringProducer;

impl StreamProducer<WasiCtxState> for StalledStringProducer {
    type Item = String;
    type Buffer = VecBuffer<String>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _store: StoreContextMut<'a, WasiCtxState>,
        _destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if finish {
            Poll::Ready(Ok(StreamResult::Dropped))
        } else {
            Poll::Pending
        }
    }
}

impl StreamProducer<WasiCtxState> for StringProducer {
    type Item = String;
    type Buffer = VecBuffer<String>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _store: StoreContextMut<'a, WasiCtxState>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if let Some(values) = self.values.take() {
            destination.set_buffer(VecBuffer::from(values));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

/// A StreamProducer that yields a fixed set of bytes.
struct ByteProducer {
    data: Vec<u8>,
    offset: usize,
}

impl ByteProducer {
    fn new(data: Vec<u8>) -> Self {
        Self { data, offset: 0 }
    }
}

impl StreamProducer<WasiCtxState> for ByteProducer {
    type Item = u8;
    type Buffer = VecBuffer<u8>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _store: StoreContextMut<'a, WasiCtxState>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if self.offset >= self.data.len() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        let remaining = &self.data[self.offset..];
        let buf = VecBuffer::from(remaining.to_vec());
        self.offset = self.data.len();
        destination.set_buffer(buf);
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

/// Byte aliases retain typed reads and multi-byte iterator chunks.
#[tokio::test]
async fn test_aliased_stream_byte_reads() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:byte-stream;
            world byte-stream {
                type octet = u8;
                export consume: async func(input: stream<octet>) -> list<u8>;
            }
            "#,
        )
        .script(
            r#"
            export async function consume(input) {
                const first = await input.read(1);
                const chunk = await input.next();
                input.drop();

                if (!(first instanceof Uint8Array)) throw new Error("expected a byte read");
                if (chunk.done || !(chunk.value instanceof Uint8Array)) {
                    throw new Error("expected a byte chunk");
                }
                return [...first, ...chunk.value];
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let input = StreamReader::new(&mut *store, ByteProducer::new(vec![1, 0, 255])).unwrap();
    let consume = inst
        .get_typed_func::<(StreamReader<u8>,), (Vec<u8>,)>(&mut *store, "consume")
        .unwrap();
    let (bytes,) = consume.call_async(store, (input,)).await.unwrap();

    assert_eq!(bytes, vec![1, 0, 255]);
}

#[tokio::test]
async fn test_host_stream_to_guest() {
    // Host provides stream<u8>, JS guest reads it and returns the count
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:host-stream;
            world host-stream {
                export count-bytes: async func(input: stream<u8>) -> u32;
            }
            "#,
        )
        .script(
            r#"
            export async function countBytes(input) {
                let total = 0;
                const data = await input.read(1024);
                total += data.length;
                input.drop();
                return total;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    // Create a host-side stream producing 5 bytes
    let (inst, store) = instance.parts();
    let reader = StreamReader::new(&mut *store, ByteProducer::new(vec![1, 2, 3, 4, 5])).unwrap();

    // Get the typed function and call it with the stream
    let func = inst
        .get_typed_func::<(StreamReader<u8>,), (u32,)>(&mut *store, "count-bytes")
        .unwrap();

    let (count,) = func.call_async(&mut *store, (reader,)).await.unwrap();

    assert_eq!(count, 5);
}

/// A root export can hand an unread stream back through an interface export.
#[tokio::test]
async fn test_stream_forwarding_across_exports() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:relay;

            interface pipe {
                emit: func() -> stream<u8>;
            }

            world relay {
                export take: func(data: stream<u8>);
                export pipe;
            }
            "#,
        )
        .script(
            r#"
            let held;
            export function take(data) { held = data; }
            export const pipe = { emit() { return held; } };
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let take = inst
        .get_typed_func::<(StreamReader<u8>,), ()>(&mut *store, "take")
        .unwrap();
    let pipe = inst
        .get_export_index(&mut *store, None, "test:relay/pipe")
        .unwrap();
    let emit = inst
        .get_export_index(&mut *store, Some(&pipe), "emit")
        .unwrap();
    let emit = inst
        .get_typed_func::<(), (StreamReader<u8>,)>(&mut *store, emit)
        .unwrap();

    let input = StreamReader::new(&mut *store, ByteProducer::new(vec![1, 2, 3, 4, 5])).unwrap();
    take.call_async(&mut *store, (input,)).await.unwrap();
    let (output,) = emit.call_async(&mut *store, ()).await.unwrap();

    let bytes = Arc::new(Mutex::new(Vec::new()));
    output
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&bytes),
                expected: 5,
            },
        )
        .unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.run_concurrent(async |_| {
            while bytes.lock().unwrap().len() < 5 {
                tokio::task::yield_now().await;
            }
        }),
    )
    .await
    .expect("forwarded stream stalled")
    .unwrap();

    assert_eq!(*bytes.lock().unwrap(), [1, 2, 3, 4, 5]);
}

/// A nested element alias does not change a stream's payload type.
#[tokio::test]
async fn test_stream_forwarding_with_nested_alias() {
    let mut instance = TestCase::new()
        .wit(
            r#"
            package test:aliases;
            world aliases {
                type octet = u8;
                export forward: func(data: stream<list<octet>>) -> stream<list<u8>>;
            }
            "#,
        )
        .script("export function forward(data) { return data; }")
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let forward = inst
        .get_typed_func::<(StreamReader<Vec<u8>>,), (StreamReader<Vec<u8>>,)>(
            &mut *store,
            "forward",
        )
        .unwrap();
    let input = StreamReader::new(&mut *store, EmptyProducer::<Vec<u8>>::new()).unwrap();
    let (mut output,) = forward.call_async(&mut *store, (input,)).await.unwrap();

    output.close(store).unwrap();
}

/// Payloads with identical ABI layouts are not necessarily the same WIT type.
#[tokio::test]
async fn test_stream_forwarding_rejects_different_payloads() {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:mismatch;
            world mismatch { export forward: func(data: stream<u8>) -> stream<s8>; }"#,
        )
        .script("export function forward(data) { return data; }")
        .build_async()
        .await
        .unwrap();

    let (inst, store) = instance.parts();
    let forward = inst
        .get_typed_func::<(StreamReader<u8>,), (StreamReader<i8>,)>(&mut *store, "forward")
        .unwrap();
    let input = StreamReader::new(&mut *store, ByteProducer::new(vec![255])).unwrap();

    assert!(forward.call_async(store, (input,)).await.is_err());
}

#[tokio::test]
async fn test_pending_export_is_settled_by_a_sibling_export() {
    let component = TestCase::new()
        .wit(
            r#"package test:export-ownership;
            world test {
                export wait: async func(input: stream<string>, background: bool, fail: bool) -> result<u32, string>;
                export settle: async func(value: u32) -> u32;
            }"#,
        )
        .script(
            r#"
            let settlePending;
            export function wait(input, background, fail) {
                if (background) input.next();
                else input.drop();
                return new Promise((resolve, reject) => {
                    settlePending = value => fail ? reject("expected failure") : resolve(value);
                });
            }
            export async function settle(value) {
                settlePending(value);
                await Promise.resolve();
                return value + 1;
            }
        "#,
        )
        .compile_async()
        .await
        .unwrap();
    for background in [false, true] {
        for fail in [false, true] {
            let mut instance = AsyncComponentInstance::from_component(&component)
                .await
                .unwrap();
            let (instance, store) = instance.parts();
            let input = StreamReader::new(&mut *store, StalledStringProducer).unwrap();
            let wait = instance
                .get_typed_func::<(StreamReader<String>, bool, bool), (Result<u32, String>,)>(
                    &mut *store,
                    "wait",
                )
                .unwrap();
            let settle = instance
                .get_typed_func::<(u32,), (u32,)>(&mut *store, "settle")
                .unwrap();
            // Queue wait first; its promise settles while the sibling drains JS jobs.
            // A stalled background read must not prevent task.return for wait.
            let pending = wait
                .start_call_concurrent(&mut *store, (input, background, fail))
                .unwrap();
            let results = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                store.as_context_mut().run_concurrent(async |accessor| {
                    let (waiting, settling) = tokio::join!(
                        wait.finish_call_concurrent(accessor, pending),
                        settle.call_concurrent(accessor, (42,)),
                    );
                    (waiting.unwrap(), settling.unwrap())
                }),
            )
            .await
            .expect("sibling settlement must wake the owning export")
            .unwrap();
            let expected = if fail {
                Err("expected failure".to_owned())
            } else {
                Ok(42)
            };
            assert_eq!(results, ((expected,), (43,)));
        }
    }
}

/// Suspending a second call must not overwrite the first call's task state.
#[tokio::test]
async fn test_concurrent_exports_resume_their_own_tasks() {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:task-context;
            world test {
                export wait: async func(value: u32) -> u32;
                export release: async func() -> u32;
            }"#,
        )
        .script(
            r#"
            const pending = [];
            export function wait(value) {
                return new Promise(resolve => pending.push(() => resolve(value)));
            }
            export function release() {
                const count = pending.length;
                while (pending.length) pending.pop()();
                return count;
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();
    let (instance, store) = instance.parts();
    let wait = instance
        .get_typed_func::<(u32,), (u32,)>(&mut *store, "wait")
        .unwrap();
    let release = instance
        .get_typed_func::<(), (u32,)>(&mut *store, "release")
        .unwrap();
    let first = wait.start_call_concurrent(&mut *store, (11,)).unwrap();
    let second = wait.start_call_concurrent(&mut *store, (22,)).unwrap();

    let results = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.run_concurrent(async |accessor| {
            tokio::try_join!(
                wait.finish_call_concurrent(accessor, first),
                wait.finish_call_concurrent(accessor, second),
                release.call_concurrent(accessor, ()),
            )
        }),
    )
    .await
    .expect("both suspended calls should resume")
    .unwrap()
    .unwrap();

    assert_eq!(results, ((11,), (22,), (2,)));
}

/// Stream adapters created while lowering a return value must start before exit.
#[tokio::test]
async fn test_jobs_queued_by_export_result_lowering_are_drained() {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:lowering-jobs;
            world test { export values: async func() -> stream<u32>; }"#,
        )
        .script("export async function values() { return [1, 2, 3]; }")
        .build_async()
        .await
        .unwrap();
    let (instance, store) = instance.parts();
    let values = instance
        .get_typed_func::<(), (StreamReader<u32>,)>(&mut *store, "values")
        .unwrap();
    let (reader,) = values.call_async(&mut *store, ()).await.unwrap();
    let output = Arc::new(Mutex::new(Vec::new()));
    reader
        .pipe(
            &mut *store,
            StreamCollector {
                values: Arc::clone(&output),
                expected: 3,
            },
        )
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.as_context_mut().run_concurrent(async |_| {
            while output.lock().unwrap().len() < 3 {
                tokio::task::yield_now().await;
            }
        }),
    )
    .await
    .expect("returned iterable must produce without another export call")
    .unwrap();
    assert_eq!(*output.lock().unwrap(), [1, 2, 3]);
}

/// A JS-only wait must sleep until another export settles it, without polling.
#[tokio::test]
async fn test_pending_export_sleeps_without_consuming_fuel() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wasmtime::component::ResourceTable;
    use wasmtime::{Config, Engine, Store};
    use wasmtime_wasi::WasiCtxBuilder;

    let wasm = TestCase::new()
        .wit(
            r#"package test:idle-export;
            world test {
                import ready: func();
                export wait: async func() -> u32;
                export settle: async func() -> u32;
            }"#,
        )
        .script(
            r#"
            let resolvePending;
            export function wait() {
                const promise = new Promise(resolve => { resolvePending = resolve; });
                ready();
                return promise;
            }
            export async function settle() { resolvePending(42); return 43; }
        "#,
        )
        .componentize()
        .await
        .unwrap();
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.wasm_component_model_async_stackful(true);
    config.wasm_component_model_map(true);
    config.consume_fuel(true);
    let engine = Engine::new(&config).unwrap();
    let component = Component::new(&engine, wasm).unwrap();
    let mut store = Store::new(
        &engine,
        WasiCtxState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    store.set_fuel(1_000_000_000).unwrap();
    let started = Arc::new(AtomicBool::new(false));
    let notified = Arc::clone(&started);
    let mut linker = wasi_linker(&engine).unwrap();
    linker
        .root()
        .func_wrap("ready", move |_, (): ()| {
            notified.store(true, Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let wait = instance
        .get_typed_func::<(), (u32,)>(&mut store, "wait")
        .unwrap();
    let settle = instance
        .get_typed_func::<(), (u32,)>(&mut store, "settle")
        .unwrap();
    let pending = wait.start_call_concurrent(&mut store, ()).unwrap();
    let results = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.as_context_mut().run_concurrent(async |accessor| {
            let settling = async {
                while !started.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
                let before = accessor
                    .with(|mut store| store.as_context_mut().get_fuel())
                    .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let after = accessor
                    .with(|mut store| store.as_context_mut().get_fuel())
                    .unwrap();
                assert_eq!(after, before, "an idle export must not busy-poll");
                settle.call_concurrent(accessor, ()).await.unwrap()
            };
            let (waiting, settling) =
                tokio::join!(wait.finish_call_concurrent(accessor, pending), settling,);
            (waiting.unwrap(), settling)
        }),
    )
    .await
    .expect("sibling settlement must wake a sleeping export")
    .unwrap();
    assert_eq!(results, ((42,), (43,)));
}

// The guest and the runtime import the same WASI 0.3 clock interface.
const CANCELLATION_WIT: &str = concat!(
    include_str!("../examples/wasi-stdio/deps/wasi-clocks-0.3.0/package.wit"),
    r#"
    world cancellation {
        import monotonic-clock;
        export run: async func() -> bool;
    }
    "#,
);

/// Cancelling an import rejects its promise while leaving its caller able to await cleanup.
#[tokio::test]
async fn test_import_cancellation_preserves_export_and_stale_handles() {
    let mut instance = TestCase::new()
        .wit(CANCELLATION_WIT)
        .script(
            r#"
            import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";

            let previousCancel;
            export async function run() {
                const pending = waitFor(60_000_000_000n);
                const rejected = pending.catch(error => error.message);
                const survivor = waitFor(1_000_000n);
                pending.cancel();
                pending.cancel();
                if (await rejected !== "async import cancelled") {
                    throw new Error("cancellation did not reject the original promise");
                }
                await survivor;

                // Completed promises cannot cancel a later operation that reuses its handle.
                const cleanup = waitFor(1_000_000n);
                pending.cancel();
                survivor.cancel?.();
                previousCancel?.();
                await cleanup;
                const immediate = waitFor(0n);
                await immediate;
                immediate.cancel?.();
                previousCancel = pending.cancel;
                return true;
            }
            "#,
        )
        .build_async()
        .await
        .expect("clock import should initialize and link");

    // Reusing the instance also checks that a token from an earlier export is inert.
    for _ in 0..2 {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            instance.call1_async("run", &[]),
        )
        .await
        .expect("cancelled import must not leave the export suspended")
        .expect("the export must remain active for asynchronous cleanup");
        assert_eq!(result, Val::Bool(true));
    }
}

/// Installing cancellation must define an own property without invoking user setters.
#[tokio::test]
async fn test_import_cancellation_ignores_prototype_setters() {
    let mut instance = TestCase::new()
        .wit(CANCELLATION_WIT)
        .script(
            r#"
            import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";
            export async function run() {
                Object.defineProperty(Promise.prototype, "cancel", {
                    set() { throw new Error("cancel setter invoked"); },
                    configurable: true,
                });
                try {
                    const pending = waitFor(60_000_000_000n);
                    const rejected = pending.catch(error => error.message);
                    pending.cancel();
                    return Object.hasOwn(pending, "cancel") &&
                        await rejected === "async import cancelled";
                } finally {
                    delete Promise.prototype.cancel;
                }
            }
            "#,
        )
        .build_async()
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        instance.call1_async("run", &[]),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, Val::Bool(true));
}

/// `consume` gets a stream that never produces a value, and the synchronous `stop` ends it.
const SYNC_EXPORT_WIT: &str = concat!(
    include_str!("../examples/wasi-stdio/deps/wasi-clocks-0.3.0/package.wit"),
    r#"
    world sync-export {
        import monotonic-clock;
        export consume: async func(input: stream<u32>) -> string;
        export stop: func() -> string;
    }
    "#,
);

/// A stream that stays open without producing a value. The sender is dropped with the guest's end.
struct StalledProducer {
    _open: oneshot::Sender<()>,
    /// Keeps a cancelled read waiting until `stop` has returned.
    stopped: oneshot::Receiver<()>,
}

impl StreamProducer<WasiCtxState> for StalledProducer {
    type Item = u32;
    type Buffer = VecBuffer<u32>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _store: StoreContextMut<'a, WasiCtxState>,
        _destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if finish && Pin::new(&mut self.stopped).poll(cx).is_ready() {
            Poll::Ready(Ok(StreamResult::Cancelled))
        } else {
            Poll::Pending
        }
    }
}

/// Call `consume`, then `stop`, and return both results. The guest must also have dropped its
/// stream and left no task running.
async fn consume_then_stop(script: &str) -> (String, String) {
    let mut instance = TestCase::new()
        .wit(SYNC_EXPORT_WIT)
        .script(script)
        .build_async()
        .await
        .unwrap();

    let (instance, store) = instance.parts();
    let consume = instance
        .get_typed_func::<(StreamReader<u32>,), (String,)>(&mut *store, "consume")
        .unwrap();
    let stop = instance
        .get_typed_func::<(), (String,)>(&mut *store, "stop")
        .unwrap();

    let (open, closed) = oneshot::channel();
    let (finish, stopped) = oneshot::channel();
    let input = StreamReader::new(
        &mut *store,
        StalledProducer {
            _open: open,
            stopped,
        },
    )
    .unwrap();
    let pending = consume
        .start_call_concurrent(&mut *store, (input,))
        .unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.run_concurrent(async |accessor| {
            let (stopped,) = stop.call_concurrent(accessor, ()).await.unwrap();
            drop(finish);

            let (consumed,) = consume
                .finish_call_concurrent(accessor, pending)
                .await
                .unwrap();

            closed.await.expect_err("only the guest closes the stream");
            std::future::poll_fn(|cx| accessor.poll_no_interesting_tasks(cx)).await;

            (consumed, stopped)
        }),
    )
    .await
    .expect("the synchronous export must end the pending one")
    .unwrap()
}

/// The resumed export can await further imports before it returns.
#[tokio::test]
async fn test_sync_export_resumes_a_pending_export() {
    let results = consume_then_stop(
        r#"
        import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";

        let deliver;
        export async function consume(input) {
            input.drop();
            const message = await new Promise(resolve => { deliver = resolve; });
            await waitFor(1_000_000n);
            await waitFor(1_000_000n);
            return message;
        }
        export function stop() {
            deliver("delivered");
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(results, ("delivered".to_owned(), "stopped".to_owned()));
}

/// Promise callbacks run before the next call, but too late to change the result.
#[tokio::test]
async fn test_sync_export_lowers_its_result_before_running_jobs() {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:job-order;
            world test {
                record report { items: list<string>, count: u32 }
                export create: func() -> report;
                export steps: func() -> list<string>;
            }"#,
        )
        .script(
            r#"
            const log = [];
            export function create() {
                const items = ["original"];
                Promise.resolve().then(() => {
                    items[0] = "changed";
                    log.push("job");
                });
                return { items, get count() { log.push("lowered"); return 1; } };
            }
            export function steps() { return log; }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let report = instance.call1_async("create", &[]).await.unwrap();
    let steps = instance.call1_async("steps", &[]).await.unwrap();

    assert_eq!(
        report,
        Val::Record(vec![
            (
                "items".into(),
                Val::List(vec![Val::String("original".into())])
            ),
            ("count".into(), Val::U32(1)),
        ])
    );
    assert_eq!(
        steps,
        Val::List(vec![
            Val::String("lowered".into()),
            Val::String("job".into())
        ])
    );
}

#[tokio::test]
async fn test_sync_export_runs_jobs_after_throwing_an_error() {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:job-after-error;
            world test {
                export fail: func() -> result<_, string>;
                export jobs: func() -> u32;
            }"#,
        )
        .script(
            r#"
            let count = 0;
            export function fail() {
                Promise.resolve().then(() => { count++; });
                throw "expected failure";
            }
            export function jobs() { return count; }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    assert_eq!(
        instance.call1_async("fail", &[]).await.unwrap(),
        Val::Result(Err(Some(Box::new(Val::String("expected failure".into())))))
    );
    assert_eq!(
        instance.call1_async("jobs", &[]).await.unwrap(),
        Val::U32(1)
    );
}

/// Imports started by a promise callback while no async export is pending belong to the next one.
#[tokio::test]
async fn test_sync_export_job_continues_in_the_next_export() {
    let mut instance = TestCase::new()
        .wit(concat!(
            include_str!("../examples/wasi-stdio/deps/wasi-clocks-0.3.0/package.wit"),
            r#"
            world background-job {
                import monotonic-clock;
                export start: func();
                export stop: func();
                export finish: async func() -> string;
            }
            "#,
        ))
        .script(
            r#"
            import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";

            let endless, outcomes;
            export function start() {
                outcomes = Promise.resolve().then(() => {
                    endless = waitFor(60_000_000_000n);
                    return Promise.all([
                        waitFor(1_000_000n).then(() => "finished"),
                        endless.catch(error => error.message),
                    ]);
                });
            }
            export function stop() { endless.cancel(); }
            export async function finish() { return (await outcomes).join(", "); }
            "#,
        )
        .build_async()
        .await
        .unwrap();

    let (instance, store) = instance.parts();
    let start = instance
        .get_typed_func::<(), ()>(&mut *store, "start")
        .unwrap();
    let stop = instance
        .get_typed_func::<(), ()>(&mut *store, "stop")
        .unwrap();
    let finish = instance
        .get_typed_func::<(), (String,)>(&mut *store, "finish")
        .unwrap();

    let (outcomes,) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.run_concurrent(async |accessor| {
            start.call_concurrent(accessor, ()).await?;
            stop.call_concurrent(accessor, ()).await?;
            finish.call_concurrent(accessor, ()).await
        }),
    )
    .await
    .expect("the async export must complete both imports")
    .unwrap()
    .unwrap();

    assert_eq!(outcomes, "finished, async import cancelled");
}

/// A cancellation can block its export. A call made in the meantime leaves its jobs to that export.
#[tokio::test]
async fn test_sync_export_runs_while_a_cancellation_blocks() {
    let results = consume_then_stop(
        r#"
        const steps = [];
        export async function consume(input) {
            const read = input.read(1);
            input.cancelRead();
            steps.push("cancelled");
            await read;
            input.drop();
            return steps.join(", ");
        }
        export function stop() {
            steps.push("called");
            Promise.resolve().then(() => steps.push("job"));
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("called, cancelled, job".to_owned(), "stopped".to_owned())
    );
}

/// A synchronous export cannot wait for the host, so it leaves its request to the waiting export.
#[tokio::test]
async fn test_sync_export_cancels_an_import_while_another_cancellation_blocks() {
    let results = consume_then_stop(
        r#"
        import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";

        let endless;
        export async function consume(input) {
            endless = waitFor(60_000_000_000n);
            const outcome = endless.catch(error => error.message);
            const read = input.read(1);
            input.cancelRead();
            await read;
            input.drop();
            return await outcome;
        }
        export function stop() {
            endless.cancel();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("async import cancelled".to_owned(), "stopped".to_owned())
    );
}

/// The read cannot be cancelled twice, but the stream can already be closed.
#[tokio::test]
async fn test_sync_export_closes_a_stream_while_its_cancellation_blocks() {
    let results = consume_then_stop(
        r#"
        let stream;
        export async function consume(input) {
            stream = input;
            const read = input.read(1);
            input.cancelRead();
            return `${(await read).length} items`;
        }
        export function stop() {
            let error;
            try { stream.cancelRead(); } catch (reason) { error = reason; }
            stream.return();
            return error.name;
        }
        "#,
    )
    .await;

    assert_eq!(results, ("0 items".to_owned(), "TypeError".to_owned()));
}

#[tokio::test]
async fn test_sync_export_cancels_an_import_of_a_pending_export() {
    let results = consume_then_stop(
        r#"
        import { waitFor } from "wasi:clocks/monotonic-clock@0.3.0";

        let endless;
        export async function consume(input) {
            input.drop();
            endless = waitFor(60_000_000_000n);
            return await endless.then(() => "finished", error => error.message);
        }
        export function stop() {
            endless.cancel();
            endless.cancel();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("async import cancelled".to_owned(), "stopped".to_owned())
    );
}

/// The synchronous export cannot wait for the host, so the read settles in the export that owns it.
#[tokio::test]
async fn test_sync_export_cancels_a_read_of_a_pending_export() {
    let results = consume_then_stop(
        r#"
        let stream;
        export async function consume(input) {
            stream = input;
            const items = await input.read(1);
            input.drop();
            return `${items.length} items`;
        }
        export function stop() { return `${stream.cancelRead()}`; }
        "#,
    )
    .await;

    assert_eq!(results, ("0 items".to_owned(), "undefined".to_owned()));
}

/// An export that has returned keeps running for its last read and exits once that is cancelled.
#[tokio::test]
async fn test_sync_export_cancels_a_read_of_a_returned_export() {
    let results = consume_then_stop(
        r#"
        let stream;
        export async function consume(input) {
            stream = input;
            input.read(1).then(() => input.drop());
            return "returned";
        }
        export function stop() { return `${stream.cancelRead()}`; }
        "#,
    )
    .await;

    assert_eq!(results, ("returned".to_owned(), "undefined".to_owned()));
}

#[tokio::test]
async fn test_stream_is_dropped_right_after_cancelling_its_read() {
    let results = consume_then_stop(
        r#"
        let resume;
        export async function consume(input) {
            const read = input.read(1);
            await new Promise(resolve => { resume = resolve; });
            input.cancelRead();
            input.drop();
            return `${(await read).length} items`;
        }
        export function stop() {
            resume();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(results, ("0 items".to_owned(), "stopped".to_owned()));
}

#[tokio::test]
async fn test_stream_is_dropped_right_after_cancelling_its_write() {
    let results = consume_then_stop(
        r#"
        let resume;
        export async function consume(input) {
            input.drop();
            const { readable, writable } = wit.Stream();
            const write = writable.write([1, 2, 3]);
            await new Promise(resolve => { resume = resolve; });
            writable.cancelWrite();
            writable.drop();
            const written = await write;
            const items = await readable.read(3);
            readable.drop();
            return `${written} written, ${items.length} read`;
        }
        export function stop() {
            resume();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("0 written, 0 read".to_owned(), "stopped".to_owned())
    );
}

/// Returning from the iterator cancels its pending `next()` and closes the stream.
#[tokio::test]
async fn test_stream_iterator_returns_while_next_is_pending() {
    let results = consume_then_stop(
        r#"
        let resume;
        export async function consume(input) {
            const next = input.next();
            await new Promise(resolve => { resume = resolve; });
            const returned = await input.return();
            return `${returned.done} ${(await next).done}`;
        }
        export function stop() {
            resume();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(results, ("true true".to_owned(), "stopped".to_owned()));
}

#[tokio::test]
async fn test_stream_iterator_returns_after_cancelling_next() {
    let results = consume_then_stop(
        r#"
        let resume;
        export async function consume(input) {
            const next = input.next();
            await new Promise(resolve => { resume = resolve; });
            input.cancelRead();
            const returned = await input.return();
            const { done, value } = await next;
            return `${returned.done}, ${done} ${value}`;
        }
        export function stop() {
            resume();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("true, true undefined".to_owned(), "stopped".to_owned())
    );
}

/// The writer has been told that its value was read, so `next()` must deliver it.
#[tokio::test]
async fn test_stream_iterator_delivers_a_value_written_while_it_returns() {
    let results = consume_then_stop(
        r#"
        let resume;
        export async function consume(input) {
            input.drop();
            const { readable, writable } = wit.Stream();
            const next = readable.next();
            await new Promise(resolve => { resume = resolve; });
            const returned = readable.return();
            const written = await writable.write([7]);
            writable.drop();
            const { done, value } = await next;
            return `${written} written, ${done} ${value}, ${(await returned).done}`;
        }
        export function stop() {
            resume();
            return "stopped";
        }
        "#,
    )
    .await;

    assert_eq!(
        results,
        ("1 written, false 7, true".to_owned(), "stopped".to_owned())
    );
}

/// Call `consume` with a future that never resolves, then `stop`. The guest must also have dropped
/// the future and left no task running.
async fn consume_future_then_stop(script: &str) -> String {
    let mut instance = TestCase::new()
        .wit(
            r#"package test:cancelled-futures;
            world test {
                export consume: async func(unresolved: future<u32>) -> string;
                export stop: func();
            }"#,
        )
        .script(script)
        .build_async()
        .await
        .unwrap();

    let (instance, store) = instance.parts();
    let consume = instance
        .get_typed_func::<(FutureReader<u32>,), (String,)>(&mut *store, "consume")
        .unwrap();
    let stop = instance
        .get_typed_func::<(), ()>(&mut *store, "stop")
        .unwrap();

    let (open, closed) = oneshot::channel::<()>();
    let unresolved = FutureReader::new(&mut *store, async move {
        let _open = open;
        std::future::pending::<wasmtime::Result<u32>>().await
    })
    .unwrap();
    let pending = consume
        .start_call_concurrent(&mut *store, (unresolved,))
        .unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        store.run_concurrent(async |accessor| {
            stop.call_concurrent(accessor, ()).await.unwrap();

            let (consumed,) = consume
                .finish_call_concurrent(accessor, pending)
                .await
                .unwrap();

            closed.await.expect_err("only the guest closes the future");
            std::future::poll_fn(|cx| accessor.poll_no_interesting_tasks(cx)).await;

            consumed
        }),
    )
    .await
    .expect("the synchronous export must end the pending one")
    .unwrap()
}

#[tokio::test]
async fn test_future_is_dropped_right_after_cancelling_its_read() {
    let result = consume_future_then_stop(
        r#"
        let resume;
        export async function consume(unresolved) {
            const read = unresolved.read().catch(reason => reason);
            await new Promise(resolve => { resume = resolve; });
            unresolved.cancelRead();
            unresolved.drop();
            return await read;
        }
        export function stop() { resume(); }
        "#,
    )
    .await;

    assert_eq!(result, "future read cancelled");
}

/// The future still needs a value after a cancelled write, so its writer cannot be dropped yet.
#[tokio::test]
async fn test_future_write_is_repeated_after_cancelling_it() {
    let result = consume_future_then_stop(
        r#"
        let resume;
        export async function consume(unresolved) {
            unresolved.drop();
            const { readable, writable } = wit.Future();
            const cancelled = writable.write(1);
            await new Promise(resolve => { resume = resolve; });
            writable.cancelWrite();

            let error;
            try { writable.drop(); } catch (reason) { error = reason; }

            const results = [error.name, await cancelled];
            const write = writable.write(2);
            results.push(await readable.read(), await write);
            readable.drop();
            writable.drop();
            return results.join(", ");
        }
        export function stop() { resume(); }
        "#,
    )
    .await;

    assert_eq!(result, "TypeError, false, 2, true");
}

#[tokio::test]
async fn test_future_value_is_read_while_its_write_is_cancelled() {
    let result = consume_future_then_stop(
        r#"
        let resume;
        export async function consume(unresolved) {
            unresolved.drop();
            const { readable, writable } = wit.Future();
            const write = writable.write(1);
            await new Promise(resolve => { resume = resolve; });
            writable.cancelWrite();
            const results = [await readable.read(), await write];
            readable.drop();
            writable.drop();
            return results.join(", ");
        }
        export function stop() { resume(); }
        "#,
    )
    .await;

    assert_eq!(result, "1, true");
}
