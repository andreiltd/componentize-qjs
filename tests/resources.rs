//! Resources a host lends to an export: the canonical ABI requires the export
//! to release every borrow it was lent before it returns.

mod common;

use common::{TestCase, WasiCtxState, engine};
use componentize_qjs::Runtime;
use wasmtime::Store;
use wasmtime::component::{
    ComponentType, Instance, Lift, Linker, Resource, ResourceTable, ResourceType,
};
use wasmtime_wasi::WasiCtxBuilder;

struct Token;

const WIT: &str = r#"
    package test:borrows;

    interface host {
        resource token;
        peek: func(token: borrow<token>) -> u32;
    }

    world borrows {
        use host.{token};
        import host;
        export run: func(token: borrow<token>) -> u32;
        export run-kept: func() -> string;
    }

    world result-getter {
        use host.{token};
        import host;
        record reading { value: u32 }
        export read: func(token: borrow<token>) -> reading;
    }
"#;

/// Distinct built-in runtimes in this feature configuration.
const RUNTIMES: &[Runtime<'static>] = &[
    #[cfg(feature = "component-model-async")]
    Runtime::Default,
    #[cfg(feature = "component-model-async")]
    Runtime::OptSize,
    Runtime::DefaultSync,
    Runtime::OptSizeSync,
];

/// The component of `script` on `runtime`, instantiated with a host serving
/// `token` and a `peek` that answers 7 for any token it is lent.
fn instantiate(
    runtime: Runtime<'static>,
    world: &str,
    script: &str,
) -> (Store<WasiCtxState>, Instance) {
    let component = TestCase::new()
        .wit(WIT)
        .world(world)
        .script(script)
        .runtime(runtime)
        .compile()
        .expect("should build the borrows component");

    let mut linker = Linker::new(engine());
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker).unwrap();
    let mut host = linker.instance("test:borrows/host").unwrap();
    host.resource("token", ResourceType::host::<Token>(), |_, _| Ok(()))
        .unwrap();
    host.func_wrap("peek", |_, (_token,): (Resource<Token>,)| Ok((7u32,)))
        .unwrap();
    let mut store = Store::new(
        engine(),
        WasiCtxState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    let instance = linker.instantiate(&mut store, &component).unwrap();
    (store, instance)
}

/// Lend a fresh token to `run`.
fn run(store: &mut Store<WasiCtxState>, instance: &Instance) -> wasmtime::Result<u32> {
    let run = instance
        .get_typed_func::<(Resource<Token>,), (u32,)>(&mut *store, "run")
        .unwrap();
    Ok(run.call(&mut *store, (Resource::new_own(0),))?.0)
}

#[test]
fn test_sync_export_releases_imported_borrow() {
    for &runtime in RUNTIMES {
        let (mut store, instance) = instantiate(
            runtime,
            "borrows",
            r#"
            export function run(token) {
                return 7;
            }

            export function runKept() {
                return "";
            }
            "#,
        );

        let answer = run(&mut store, &instance).unwrap_or_else(|e| {
            panic!("{runtime:?}: the export should release the borrow before it returns: {e:#}")
        });
        assert_eq!(answer, 7, "{runtime:?}");
    }
}

#[test]
fn test_borrow_kept_past_its_export_expires() {
    for &runtime in RUNTIMES {
        let (mut store, instance) = instantiate(
            runtime,
            "borrows",
            r#"
            import { peek } from "test:borrows/host";

            let kept;

            export function run(token) {
                kept = token;
                return peek(token);
            }

            export function runKept() {
                try {
                    peek(kept);
                    return "used";
                } catch (e) {
                    return e.message;
                }
            }
            "#,
        );

        let answer = run(&mut store, &instance)
            .unwrap_or_else(|e| panic!("{runtime:?}: the export should pass the borrow on: {e:#}"));
        assert_eq!(answer, 7, "{runtime:?}");

        let run_kept = instance
            .get_typed_func::<(), (String,)>(&mut store, "run-kept")
            .unwrap();
        let (outcome,) = run_kept.call(&mut store, ()).unwrap();
        assert_eq!(outcome, "borrowed resource has expired", "{runtime:?}");
    }
}

#[test]
fn test_sync_export_result_getter_can_use_imported_borrow() {
    /// The WIT record whose field is read after the JS function returns.
    #[derive(ComponentType, Lift)]
    #[component(record)]
    struct Reading {
        value: u32,
    }

    let (mut store, instance) = instantiate(
        Runtime::DefaultSync,
        "result-getter",
        r#"
        import { peek } from "test:borrows/host";

        export function read(token) {
            return { get value() { return peek(token); } };
        }
        "#,
    );
    let read = instance
        .get_typed_func::<(Resource<Token>,), (Reading,)>(&mut store, "read")
        .unwrap();
    let (reading,) = read.call(&mut store, (Resource::new_own(0),)).unwrap();
    assert_eq!(reading.value, 7);
}

/// The same borrows lent to async exports, which end them when their task
/// returns.
#[cfg(feature = "component-model-async")]
mod async_exports {
    use super::*;
    use common::async_engine;

    const WIT: &str = r#"
        package test:borrows;

        interface host {
            resource token;
            peek: func(token: borrow<token>) -> u32;
        }

        world borrows {
            use host.{token};
            import host;
            export run: async func(token: borrow<token>) -> u32;
            export run-kept: async func() -> string;
        }
    "#;

    /// The runtimes with component-model async support.
    const RUNTIMES: [Runtime<'static>; 2] = [Runtime::Default, Runtime::OptSize];

    /// As [`super::instantiate`], on the async engine.
    async fn instantiate(
        runtime: Runtime<'static>,
        script: &str,
    ) -> (Store<WasiCtxState>, Instance) {
        let component = TestCase::new()
            .wit(WIT)
            .script(script)
            .runtime(runtime)
            .compile_async()
            .await
            .expect("should build the async borrows component");

        let mut linker = Linker::new(async_engine());
        wasmtime_wasi::p2::add_to_linker_async(&mut linker).unwrap();
        let mut host = linker.instance("test:borrows/host").unwrap();
        host.resource("token", ResourceType::host::<Token>(), |_, _| Ok(()))
            .unwrap();
        host.func_wrap("peek", |_, (_token,): (Resource<Token>,)| Ok((7u32,)))
            .unwrap();
        let mut store = Store::new(
            async_engine(),
            WasiCtxState {
                wasi: WasiCtxBuilder::new().build(),
                table: ResourceTable::new(),
            },
        );
        let instance = linker
            .instantiate_async(&mut store, &component)
            .await
            .unwrap();
        (store, instance)
    }

    /// Lend a fresh token to `run`.
    async fn run(store: &mut Store<WasiCtxState>, instance: &Instance) -> wasmtime::Result<u32> {
        let run = instance
            .get_typed_func::<(Resource<Token>,), (u32,)>(&mut *store, "run")
            .unwrap();
        Ok(run
            .call_async(&mut *store, (Resource::new_own(0),))
            .await?
            .0)
    }

    #[tokio::test]
    async fn test_async_export_releases_imported_borrow() {
        for runtime in RUNTIMES {
            let (mut store, instance) = instantiate(
                runtime,
                r#"
                export async function run(token) {
                    await Promise.resolve();
                    return 7;
                }

                export async function runKept() {
                    return "";
                }
                "#,
            )
            .await;

            let answer = run(&mut store, &instance).await.unwrap_or_else(|e| {
                panic!("{runtime:?}: the export should release the borrow when it returns: {e:#}")
            });
            assert_eq!(answer, 7, "{runtime:?}");
        }
    }

    #[tokio::test]
    async fn test_borrow_kept_past_its_async_export_expires() {
        for runtime in RUNTIMES {
            let (mut store, instance) = instantiate(
                runtime,
                r#"
                import { peek } from "test:borrows/host";

                let kept;

                export async function run(token) {
                    kept = token;
                    await Promise.resolve();
                    return peek(token);
                }

                export async function runKept() {
                    try {
                        peek(kept);
                        return "used";
                    } catch (e) {
                        return e.message;
                    }
                }
                "#,
            )
            .await;

            let answer = run(&mut store, &instance).await.unwrap_or_else(|e| {
                panic!("{runtime:?}: the export should pass the borrow on: {e:#}")
            });
            assert_eq!(answer, 7, "{runtime:?}");

            let run_kept = instance
                .get_typed_func::<(), (String,)>(&mut store, "run-kept")
                .unwrap();
            let (outcome,) = run_kept.call_async(&mut store, ()).await.unwrap();
            assert_eq!(outcome, "borrowed resource has expired", "{runtime:?}");
        }
    }
}
