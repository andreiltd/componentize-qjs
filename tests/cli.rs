//! CLI integration tests for componentize-qjs
mod common;

use std::fs;
use std::path::Path;

use predicates::prelude::*;
use tempfile::TempDir;
use wasmtime::Store;
use wasmtime::component::{Component, ResourceTable, Val};
use wasmtime_wasi::WasiCtxBuilder;

use common::{
    ComponentInstance, WasiCtxState, componentize_qjs, engine, run_cli_build, wasi_linker,
};

const DEFAULT_WASI: &str = if cfg!(feature = "component-model-async") {
    "@0.3."
} else {
    "@0.2."
};

/// With no guest imports, only the chosen runtime's WASI version should be needed.
fn runtime_component(output: &Path, wasi: &str) -> Component {
    let component = Component::new(engine(), fs::read(output).unwrap()).unwrap();
    let ty = component.component_type();
    let imports: Vec<_> = ty.imports(engine()).map(|(name, _)| name).collect();

    assert!(
        imports
            .iter()
            .any(|name| name.starts_with("wasi:cli/stdout@"))
    );
    assert!(
        imports
            .iter()
            .all(|name| name.starts_with("wasi:") && name.contains(wasi)),
        "expected only WASI {wasi} imports, got {imports:?}"
    );

    component
}

#[test]
fn test_cli_help() {
    componentize_qjs()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage: componentize-qjs"))
        .stdout(predicate::str::contains("--opt-size"))
        .stdout(predicate::str::contains("--sync"))
        .stdout(predicate::str::contains("--module-root <PATH>"))
        .stdout(predicate::str::contains("--runtime <PATH>"));
}

#[test]
fn test_cli_errors() {
    componentize_qjs()
        .arg("--wit")
        .arg("nonexistent.wit")
        .arg("--js")
        .arg("test.js")
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found"));

    let dir = TempDir::new().unwrap();
    let wit_path = dir.path().join("test.wit");
    fs::write(&wit_path, "package test:test; world test {}").unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg("nonexistent.js")
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found"));

    let js_path = dir.path().join("test.js");
    fs::write(&js_path, "export {};").unwrap();
    let runtime_path = dir.path().join("runtime.wasm");
    fs::write(&runtime_path, componentize_qjs::default_runtime_wasm()).unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--opt-size")
        .arg("--runtime")
        .arg(&runtime_path)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_cli_output() {
    let (output, _dir) = run_cli_build(
        "package test:hello;\nworld hello { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &[],
    );

    let component = runtime_component(&output, DEFAULT_WASI);
    assert!(
        component.get_export(None, "init").is_none(),
        "snapshot initialization must not be exposed at runtime"
    );
    let mut inst =
        ComponentInstance::from_component(&component).expect("should instantiate component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_default_runtime_preserves_javascript_builtins() {
    let (output, _dir) = run_cli_build(
        "package test:builtins; world builtins { export check: func(value: u64) -> u64; }",
        r#"
            const saved = new Uint8Array([1, 2, 3]);

            export function check(value) {
                const object = JSON.parse('{"value": 42}');
                const proxy = new Proxy(object, { get: (target, key) => target[key] });
                const values = new Map([["answer", proxy.value]]);
                const weak = new WeakRef(object);

                if (
                    eval("21 * 2") !== 42 ||
                    new Function("return 42")() !== 42 ||
                    !/answer/i.test("ANSWER") ||
                    values.get("answer") !== 42 ||
                    new Set([1, 1, 2]).size !== 2 ||
                    new Date(0).toISOString() !== "1970-01-01T00:00:00.000Z" ||
                    Math.sqrt(144) !== 12 ||
                    weak.deref() !== object
                ) {
                    throw new Error("runtime feature check failed");
                }
                return value + BigInt(saved.reduce((sum, byte) => sum + byte, 0) - 5);
            }
        "#,
        &[],
    );

    let mut instance = ComponentInstance::from_wasm(fs::read(output).unwrap(), vec![], vec![])
        .expect("should instantiate the full default runtime");

    assert_eq!(
        instance.call1("check", &[Val::U64(u64::MAX - 1)]),
        Val::U64(u64::MAX)
    );
}

#[test]
fn test_cli_empty_world() {
    let (output, _dir) = run_cli_build("package test:empty; world empty {}", "export {};", &[]);
    ComponentInstance::from_wasm(fs::read(output).unwrap(), vec![], vec![])
        .expect("should instantiate a snapshot without WIT initialization");
}

#[test]
fn test_cli_preserves_exports_with_initializer_like_names() {
    let (output, _dir) = run_cli_build(
        r#"package test:exports;
           world exports {
               export componentize-qjs-init: func() -> u32;
               export componentize-qjs-init-x: func() -> u32;
               export wizer-initialize: func() -> u32;
           }"#,
        r#"
            export function componentizeQjsInit() { return 41; }
            export function componentizeQjsInitX() { return 42; }
            export function wizerInitialize() { return 43; }
        "#,
        &[],
    );
    let mut instance = ComponentInstance::from_wasm(fs::read(output).unwrap(), vec![], vec![])
        .expect("should instantiate component with initializer-like export names");
    for (name, expected) in [
        ("componentize-qjs-init", 41),
        ("componentize-qjs-init-x", 42),
        ("wizer-initialize", 43),
    ] {
        assert_eq!(instance.call1(name, &[]), Val::U32(expected));
    }
}

#[tokio::test]
async fn test_cli_defers_host_imports_until_runtime() {
    let (output, _dir) = run_cli_build(
        r#"
            package local:test;

            interface math {
                add: func(a: s32, b: s32) -> s32;
                multiply: func(a: s32, b: s32) -> s32;
            }

            world imports {
                import math;
                export double-add: func(a: s32, b: s32) -> s32;
            }
        "#,
        r#"
            import math from "local:test/math";

            export function doubleAdd(a, b) {
                const sum = math.add(a, b);
                return math.multiply(sum, 2);
            }
        "#,
        &[],
    );

    let engine = engine();
    let component = Component::new(engine, fs::read(&output).unwrap()).unwrap();
    let mut store = Store::new(
        engine,
        WasiCtxState {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );

    let mut linker = wasi_linker(engine).unwrap();
    let mut math = linker.instance("local:test/math").unwrap();
    math.func_wrap("add", |_, (a, b): (i32, i32)| Ok((a + b,)))
        .unwrap();
    math.func_wrap("multiply", |_, (a, b): (i32, i32)| Ok((a * b,)))
        .unwrap();

    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let func = instance.get_func(&mut store, "double-add").unwrap();
    let mut results = [Val::S32(0)];
    func.call_async(&mut store, &[Val::S32(4), Val::S32(5)], &mut results)
        .await
        .unwrap();

    assert_eq!(results[0], Val::S32(18));
}

#[test]
fn test_cli_resolves_relative_import() {
    let dir = TempDir::new().unwrap();
    let wit_path = dir.path().join("test.wit");
    let js_path = dir.path().join("main.js");
    let dep_path = dir.path().join("dep.js");
    let output = dir.path().join("output.wasm");

    fs::write(
        &wit_path,
        "package test:modules;\nworld modules { export answer: func() -> u32; }",
    )
    .unwrap();
    fs::write(
        &js_path,
        r#"import { value } from "./dep.js"; export function answer() { return value + 1; }"#,
    )
    .unwrap();
    fs::write(&dep_path, "export const value = 41;").unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let wasm = fs::read(&output).unwrap();
    let mut inst =
        ComponentInstance::from_wasm(wasm, vec![], vec![]).expect("should instantiate component");

    assert_eq!(inst.call1("answer", &[]), Val::U32(42));
}

#[test]
fn test_cli_resolves_package_import_from_module_root() {
    let dir = TempDir::new().unwrap();
    let src_dir = dir.path().join("src");
    let pkg_dir = dir.path().join("node_modules").join("pkg");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&pkg_dir).unwrap();

    let wit_path = dir.path().join("test.wit");
    let js_path = src_dir.join("main.js");
    let output = dir.path().join("output.wasm");

    fs::write(
        &wit_path,
        "package test:modules;\nworld modules { export answer: func() -> u32; }",
    )
    .unwrap();
    fs::write(
        &js_path,
        r#"import { value } from "pkg"; export function answer() { return value + 1; }"#,
    )
    .unwrap();
    fs::write(pkg_dir.join("package.json"), r#"{"main":"index.js"}"#).unwrap();
    fs::write(pkg_dir.join("index.js"), "export const value = 41;").unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--module-root")
        .arg(dir.path())
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let wasm = fs::read(&output).unwrap();
    let mut inst =
        ComponentInstance::from_wasm(wasm, vec![], vec![]).expect("should instantiate component");

    assert_eq!(inst.call1("answer", &[]), Val::U32(42));
}

#[test]
fn test_cli_resolves_nested_imports_and_caches_modules() {
    let dir = TempDir::new().unwrap();
    let nested_dir = dir.path().join("nested");
    let index_dir = dir.path().join("dir");
    fs::create_dir_all(&nested_dir).unwrap();
    fs::create_dir_all(&index_dir).unwrap();

    let wit_path = dir.path().join("test.wit");
    let js_path = dir.path().join("main.js");
    let output = dir.path().join("output.wasm");

    fs::write(
        &wit_path,
        "package test:modules;\nworld modules { export answer: func() -> u32; }",
    )
    .unwrap();
    fs::write(
        &js_path,
        r#"
            import { nested } from "./nested/entry";
            import { fromIndex } from "./dir";
            import { count as countA } from "./a.js";
            import { count as countB } from "./b.js";

            export function answer() {
                return nested + fromIndex + countA + countB + globalThis.__counter;
            }
        "#,
    )
    .unwrap();
    fs::write(
        nested_dir.join("entry.js"),
        r#"import { base } from "./base"; export const nested = base * 2;"#,
    )
    .unwrap();
    fs::write(nested_dir.join("base.js"), "export const base = 10;").unwrap();
    fs::write(index_dir.join("index.js"), "export const fromIndex = 5;").unwrap();
    fs::write(
        dir.path().join("counter.js"),
        r#"
            globalThis.__counter = (globalThis.__counter ?? 0) + 1;
            export const count = globalThis.__counter;
        "#,
    )
    .unwrap();
    fs::write(
        dir.path().join("a.js"),
        r#"import { count } from "./counter.js"; export { count };"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("b.js"),
        r#"import { count } from "./counter.js"; export { count };"#,
    )
    .unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let wasm = fs::read(&output).unwrap();
    let mut inst =
        ComponentInstance::from_wasm(wasm, vec![], vec![]).expect("should instantiate component");

    assert_eq!(inst.call1("answer", &[]), Val::U32(28));
}

#[test]
fn test_cli_reports_missing_import() {
    let dir = TempDir::new().unwrap();
    let wit_path = dir.path().join("test.wit");
    let js_path = dir.path().join("main.js");
    let output = dir.path().join("output.wasm");

    fs::write(
        &wit_path,
        "package test:modules;\nworld modules { export answer: func() -> u32; }",
    )
    .unwrap();
    fs::write(
        &js_path,
        r#"import { value } from "./missing.js"; export function answer() { return value; }"#,
    )
    .unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--output")
        .arg(&output)
        .assert()
        .failure()
        .stderr(predicate::str::contains("filesystem module not found"));
}

#[test]
fn test_cli_stub_wasi() {
    let (output, _dir) = run_cli_build(
        "package test:hello;\nworld hello { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &["--stub-wasi"],
    );

    let component = Component::new(engine(), fs::read(output).unwrap()).unwrap();
    assert_eq!(component.component_type().imports(engine()).len(), 0);
    let mut inst = ComponentInstance::from_component(&component)
        .expect("should instantiate stubbed component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_opt_size_runtime() {
    let (output, _dir) = run_cli_build(
        "package test:runtime;\nworld runtime { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &["--opt-size"],
    );

    let component = runtime_component(&output, DEFAULT_WASI);
    let mut inst = ComponentInstance::from_component(&component)
        .expect("should instantiate opt-size runtime component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_sync_runtime() {
    let (output, _dir) = run_cli_build(
        "package test:runtime;\nworld runtime { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &["--sync"],
    );

    let component = runtime_component(&output, "@0.2.");
    let mut inst = ComponentInstance::from_component(&component)
        .expect("should instantiate non-async runtime component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_sync_opt_size_runtime() {
    let (output, _dir) = run_cli_build(
        "package test:runtime;\nworld runtime { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &["--sync", "--opt-size"],
    );

    let component = runtime_component(&output, "@0.2.");
    let mut inst = ComponentInstance::from_component(&component)
        .expect("should instantiate non-async opt-size runtime component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_custom_runtime_file() {
    let dir = TempDir::new().unwrap();
    let runtime_path = dir.path().join("runtime.wasm");
    fs::write(&runtime_path, componentize_qjs::default_runtime_wasm()).unwrap();

    let (output, _dir) = run_cli_build(
        "package test:runtime;\nworld runtime { export add: func(a: u32, b: u32) -> u32; }",
        "export function add(a, b) { return a + b; }",
        &["--runtime", runtime_path.to_str().unwrap()],
    );

    let component = runtime_component(&output, DEFAULT_WASI);
    let mut inst = ComponentInstance::from_component(&component)
        .expect("should instantiate custom runtime component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
}

#[test]
fn test_cli_minify() {
    let wit = r#"
        package test:minify;
        world minify-test {
            export add: func(a: u32, b: u32) -> u32;
            export greet: func(name: string) -> string;
        }
    "#;
    let js = r#"
        // This comment and whitespace should be stripped by minification
        // but the logic should remain identical

        /**
         * Foo bar baz.
         */
        export function add(a, b) {
            const result = a + b;
            return result;
        }

        /**
         * Foo bar baz.
         */
        export function greet(name) {
            const greeting = "Hello, " + name + "!";
            return greeting;
        }
    "#;

    let (output, _dir) = run_cli_build(wit, js, &["--minify"]);

    let wasm = fs::read(&output).unwrap();
    let mut inst = ComponentInstance::from_wasm(wasm, vec![], vec![])
        .expect("should instantiate minified component");

    assert_eq!(inst.call1("add", &[Val::U32(3), Val::U32(4)]), Val::U32(7));
    assert_eq!(
        inst.call1("greet", &[Val::String("World".into())]),
        Val::String("Hello, World!".into()),
    );
}

#[test]
fn test_cli_minify_reports_parse_errors() {
    let dir = TempDir::new().unwrap();
    let wit_path = dir.path().join("test.wit");
    let js_path = dir.path().join("test.js");

    fs::write(
        &wit_path,
        "package test:minify-error;\nworld minify-error { export run: func(); }",
    )
    .unwrap();
    fs::write(&js_path, "export function run( {").unwrap();

    componentize_qjs()
        .arg("--wit")
        .arg(&wit_path)
        .arg("--js")
        .arg(&js_path)
        .arg("--minify")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "failed to parse JavaScript before minification",
        ));
}
