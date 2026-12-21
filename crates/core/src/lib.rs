//! Link JavaScript, WIT bindings, and a QuickJS runtime into a WebAssembly component.
//!
//! Componentization builds a temporary component, evaluates the generated shim
//! and user module under Wizer, then snapshots the initialized runtime.

pub mod codegen;
mod postprocess;
mod resolver;
pub mod stubwasi;
mod wizer_wasi;

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use resolver::Resolver;
use stubwasi::{stub_internal_imports, stub_wasi_imports};
use wasmparser::{Parser, Payload};
use wasmtime::component::{Component as WasmtimeComponent, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wizer::{WasmtimeWizerComponent, Wizer};
use wit_parser::Resolve;

include!(concat!(env!("OUT_DIR"), "/output.rs"));

wasmtime::component::bindgen!({
    path: "wit/init.wit",
    world: "init",
    exports: { default: async },
});

struct Ctx {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for Ctx {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Options for componentizing a JavaScript source file.
pub struct ComponentizeOpts<'a> {
    /// Path to the WIT file or directory
    pub wit_path: &'a Path,
    /// JavaScript source code
    pub js_source: &'a str,
    /// Path to the JavaScript entry file, used as the base for resolving imports
    pub js_path: Option<&'a Path>,
    /// Host directory exposed read-only during Wizer for resolving imported modules
    pub module_root: Option<&'a Path>,
    /// World name to use from the WIT (None = default world)
    pub world_name: Option<&'a str>,
    /// Stub all WASI imports with traps and make console methods no-ops
    pub stub_wasi: bool,
    /// Disable automatic garbage collection in the QuickJS runtime
    pub disable_gc: bool,
    /// Runtime to embed before Wizer initialization
    pub runtime: Runtime<'a>,
}

/// Componentization inputs shared by binding generation, linking, and Wizer.
struct ResolvedOpts<'a> {
    runtime: &'a [u8],
    opts: &'a ComponentizeOpts<'a>,
    abi: RuntimeAbi,
    resolver: Option<Resolver>,
}

impl ComponentizeOpts<'_> {
    /// Set up module resolution and infer the ABI from the runtime we will link.
    fn resolve(&self) -> Result<ResolvedOpts<'_>> {
        let resolver = match (self.js_path, self.module_root) {
            (Some(path), root) => Some(Resolver::new(path, root)?),
            (None, Some(_)) => return Err(anyhow!("module_root requires js_path")),
            (None, None) => None,
        };

        let runtime = runtime_wasm(self.runtime);

        Ok(ResolvedOpts {
            opts: self,
            resolver,
            runtime,
            abi: runtime_abi(runtime)?,
        })
    }
}

/// QuickJS runtime variant to embed in the generated component.
#[derive(Clone, Copy, Debug)]
pub enum Runtime<'a> {
    /// Standard runtime optimized for speed.
    ///
    /// Uses WASI 0.3 with `component-model-async` (the default), otherwise WASI 0.2.
    Default,
    /// Runtime optimized for smaller generated components.
    ///
    /// Uses WASI 0.3 with `component-model-async` (the default), otherwise WASI 0.2.
    OptSize,
    /// Non-async WASI 0.2 runtime optimized for speed.
    ///
    /// Produces components that do not use the component-model async ABI, so they
    /// run on hosts without async support. Always available regardless of Cargo
    /// features.
    DefaultSync,
    /// Non-async WASI 0.2 runtime optimized for smaller generated components.
    ///
    /// Produces components that do not use the component-model async ABI, so they
    /// run on hosts without async support. Always available regardless of Cargo
    /// features.
    OptSizeSync,
    /// Caller-provided runtime Wasm bytes.
    Custom(&'a [u8]),
}

impl Runtime<'static> {
    /// Select a built-in runtime from the CLI-style sync and size options.
    pub fn builtin(sync: bool, opt_size: bool) -> Self {
        match (sync, opt_size) {
            (true, true) => Self::OptSizeSync,
            (true, false) => Self::DefaultSync,
            (false, true) => Self::OptSize,
            (false, false) => default_builtin_runtime(),
        }
    }
}

impl Default for Runtime<'_> {
    fn default() -> Self {
        default_builtin_runtime()
    }
}

/// Return the built-in runtime selected by Cargo features.
pub fn default_builtin_runtime() -> Runtime<'static> {
    if cfg!(feature = "opt-size") {
        Runtime::OptSize
    } else {
        Runtime::Default
    }
}

/// Convert JavaScript source code into a WebAssembly component.
pub async fn componentize(opts: &ComponentizeOpts<'_>) -> Result<Vec<u8>> {
    let mut resolve = Resolve::default();
    let (pkg_id, _) = resolve.push_path(opts.wit_path)?;
    let world_id = resolve.select_world(&[pkg_id], opts.world_name)?;

    let resolved = opts.resolve()?;

    let mut bindings = wit_dylib::DylibOpts {
        stack_pointer: resolved.abi.stack_pointer.clone(),
        ..Default::default()
    };

    let (mut wit_dylib, wit_metadata) =
        wit_dylib::create_with_metadata(&resolve, world_id, Some(&mut bindings))
            .context("failed to generate wit-dylib library")?;

    let shim = codegen::generate_shim(&resolve, &wit_metadata);

    // Keep exact versioned names; the linker doesn't emit canonical names either.
    wit_component::embed_component_metadata(
        &mut wit_dylib,
        &resolve,
        world_id,
        wit_component::StringEncoding::UTF8,
        false,
    )?;

    let mut linker = wit_component::Linker::default();
    linker.encoder().validate(true);
    linker.library("componentize_qjs_runtime.wasm", resolved.runtime, false)?;
    linker.library("wit-dylib.wasm", &wit_dylib, false)?;

    let pre_wizer_component = linker
        .encode()
        .context("failed to link and encode component")?;

    let mut component = wizer_init(&pre_wizer_component, &shim, &resolved).await?;

    component = stub_internal_imports(&component)
        .context("failed to stub internal module-loader import")?;

    if opts.stub_wasi {
        component = stub_wasi_imports(&component).context("failed to stub WASI imports")?;
    }

    postprocess::cleanup(&component).context("failed to clean up snapshotted component")
}

/// Canonical ABI requirements of the selected runtime library.
struct RuntimeAbi {
    stack_pointer: wit_dylib::StackPointer,
    threading: bool,
}

/// Infer the ABI from imports so custom runtimes need no out-of-band flags.
fn runtime_abi(wasm: &[u8]) -> Result<RuntimeAbi> {
    let mut abi = RuntimeAbi {
        stack_pointer: wit_dylib::StackPointer::Global,
        threading: false,
    };

    for payload in Parser::new(0).parse_all(wasm) {
        let Payload::ImportSection(imports) = payload? else {
            continue;
        };

        for import in imports.into_imports() {
            let import = import?;

            match (import.module, import.name) {
                ("env", "__wasm_get_stack_pointer" | "__wasm_set_stack_pointer") => {
                    abi.stack_pointer = wit_dylib::StackPointer::TaskContext;
                }
                ("$root", "[thread-new-indirect-v0]") => abi.threading = true,
                _ => {}
            }
        }

        break;
    }

    Ok(abi)
}

/// Return the built-in default runtime Wasm bytes.
pub fn default_runtime_wasm() -> &'static [u8] {
    DEFAULT_RUNTIME_WASM
}

/// Return the built-in opt-size runtime Wasm bytes.
pub fn opt_size_runtime_wasm() -> &'static [u8] {
    OPT_SIZE_RUNTIME_WASM
}

/// Return the built-in non-async runtime Wasm bytes.
pub fn default_sync_runtime_wasm() -> &'static [u8] {
    DEFAULT_SYNC_RUNTIME_WASM
}

/// Return the built-in non-async opt-size runtime Wasm bytes.
pub fn opt_size_sync_runtime_wasm() -> &'static [u8] {
    OPT_SIZE_SYNC_RUNTIME_WASM
}

fn runtime_wasm(runtime: Runtime<'_>) -> &[u8] {
    match runtime {
        Runtime::Default => DEFAULT_RUNTIME_WASM,
        Runtime::OptSize => OPT_SIZE_RUNTIME_WASM,
        Runtime::DefaultSync => DEFAULT_SYNC_RUNTIME_WASM,
        Runtime::OptSizeSync => OPT_SIZE_SYNC_RUNTIME_WASM,
        Runtime::Custom(wasm) => wasm,
    }
}

/// Evaluate the shim and user module, then snapshot the initialized runtime.
async fn wizer_init(component: &[u8], shim: &str, resolved: &ResolvedOpts<'_>) -> Result<Vec<u8>> {
    let ResolvedOpts {
        opts,
        resolver,
        abi,
        ..
    } = resolved;

    let stdout = MemoryOutputPipe::new(10000);
    let stderr = MemoryOutputPipe::new(10000);

    let wasi = WasiCtxBuilder::new()
        .stdin(MemoryInputPipe::new(Bytes::new()))
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .build();

    let table = ResourceTable::new();
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.wasm_component_model_async(true);
    config.wasm_component_model_threading(abi.threading);
    config.wasm_component_model_map(true);

    let engine = Engine::new(&config)?;
    let mut store = Store::new(&engine, Ctx { wasi, table });
    // Large module graphs can exceed the default 128 MiB host-call copy budget
    // while creating a snapshot. Increase it only for the build initializer.
    store.set_hostcall_fuel(1024 << 20);

    let (component, init_name) = postprocess::prepare_snapshot(component)?;

    let mut wizer = Wizer::new();
    wizer.init_func(&init_name);
    let (cx, instrumented) = wizer.instrument_component(&component)?;
    let comp = WasmtimeComponent::new(&engine, &instrumented)?;

    let mut linker = Linker::new(&engine);
    linker.allow_shadowing(true);
    linker.define_unknown_imports_as_traps(&comp)?;
    wizer_wasi::add_to_linker(&mut linker, &comp)?;
    register_module_loader(&mut linker, resolver.clone())?;

    type InitParams<'a> = (&'a str, &'a str, Option<&'a str>, bool, bool);
    type InitResults = (std::result::Result<(), String>,);

    let instance = linker.instantiate_async(&mut store, &comp).await?;
    let init = instance.get_typed_func::<InitParams<'_>, InitResults>(&mut store, &init_name)?;

    let entry_path = resolver.as_ref().map(Resolver::entry_path);
    let params = (
        shim,
        opts.js_source,
        entry_path,
        opts.disable_gc,
        opts.stub_wasi,
    );
    let (result,) = init.call_async(&mut store, params).await?;

    result.map_err(|e| anyhow!("{e}")).with_context(move || {
        format!(
            "{}{}",
            String::from_utf8_lossy(&stdout.contents()),
            String::from_utf8_lossy(&stderr.contents())
        )
    })?;

    let component = wizer
        .snapshot_component(
            &cx,
            &mut WasmtimeWizerComponent {
                store: &mut store,
                instance,
            },
        )
        .await?;

    Ok(component)
}

fn register_module_loader(linker: &mut Linker<Ctx>, resolver: Option<Resolver>) -> Result<()> {
    let resolve = resolver.clone();
    let load = resolver;

    let mut instance = linker.instance("local:init/module-loader")?;
    instance.func_wrap(
        "resolve",
        move |_, (referrer, specifier): (String, String)| -> wasmtime::Result<_> {
            let result = resolve.as_ref().map_or_else(
                || {
                    Err(
                        "filesystem module not found: module resolution requires js_path"
                            .to_string(),
                    )
                },
                |resolver| {
                    resolver
                        .resolve(&referrer, &specifier)
                        .map_err(|err| err.to_string())
                },
            );
            Ok((result,))
        },
    )?;
    instance.func_wrap(
        "load",
        move |_, (path,): (String,)| -> wasmtime::Result<_> {
            let result = load.as_ref().map_or_else(
                || Err("filesystem module not found: module loading requires js_path".to_string()),
                |resolver| resolver.load(&path).map_err(|err| err.to_string()),
            );
            Ok((result,))
        },
    )?;

    Ok(())
}
