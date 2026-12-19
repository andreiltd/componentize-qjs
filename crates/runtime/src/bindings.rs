//! WIT to/from JS binding registration.
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use rquickjs::function::{Constructor, Rest, This};
use rquickjs::{Ctx, Function, Object, Persistent, Value};
use smallvec::SmallVec;
use wit_dylib_ffi::{Resource, Wit};

use crate::futures::{make_future, register_future_classes};
use crate::imports::ImportCall;
use crate::resources::{drain_resource_drops, imported_resource_prototype};
use crate::streams::{make_stream, register_stream_classes};
use crate::wit_imports::{FuncKind, WitInterface, classify, find_resource};
use crate::{CtxExt, DetHashSet, DetIndexMap};

/// Register all wit bindings on the js global scope.
pub(crate) fn register(ctx: &Ctx<'_>, wit_def: Wit) -> rquickjs::Result<()> {
    register_stream_classes(ctx)?;
    register_future_classes(ctx)?;
    register_resource_classes(ctx, wit_def)?;
    register_root_imports(ctx)?;
    register_cqjs_namespace(ctx)
}

/// Build a JS "class" (constructor + prototype) for every imported resource.
fn register_resource_classes<'js>(ctx: &Ctx<'js>, wit: Wit) -> rquickjs::Result<()> {
    struct Group {
        resource: Resource,
        ctor: Option<usize>,
        methods: Vec<(&'static str, usize)>,
        statics: Vec<(&'static str, usize)>,
    }

    let mut groups: DetIndexMap<usize, Group> = DetIndexMap::default();

    for func in wit.iter_import_funcs() {
        let kind = classify(func.name());
        let resource_name = match kind {
            FuncKind::Freestanding => continue,
            FuncKind::Constructor { resource }
            | FuncKind::Method { resource, .. }
            | FuncKind::Static { resource, .. } => resource,
        };

        let Some(resource) = find_resource(wit, func.interface(), resource_name) else {
            continue;
        };

        // Only imported resources get host-backed classes; exported (JS-backed)
        // resources have a `rep` and are handled on the export side.
        if resource.rep().is_some() {
            continue;
        }

        let group = groups.entry(resource.index()).or_insert_with(|| Group {
            resource,
            ctor: None,
            methods: Vec::new(),
            statics: Vec::new(),
        });

        match kind {
            FuncKind::Constructor { .. } => group.ctor = Some(func.index()),
            FuncKind::Method { method, .. } => group.methods.push((method, func.index())),
            FuncKind::Static { method, .. } => group.statics.push((method, func.index())),
            FuncKind::Freestanding => unreachable!(),
        }
    }

    let mut built: Vec<(
        usize,
        Persistent<Constructor<'static>>,
        Persistent<Object<'static>>,
    )> = Vec::new();

    let native_proto = imported_resource_prototype(ctx)?;
    for (index, group) in groups {
        let proto = Object::new(ctx.clone())?;
        proto.set_prototype(Some(&native_proto))?;

        for (method, func_index) in group.methods {
            let js_func = Function::new(
                ctx.clone(),
                move |this: This<Value<'js>>, ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                    let mut call_args: SmallVec<[Value<'js>; 8]> =
                        SmallVec::with_capacity(args.0.len() + 1);
                    call_args.push(this.0);
                    call_args.extend(args.0);
                    call_import(ctx, func_index, call_args)
                },
            )?;
            proto.set(method.to_lower_camel_case(), js_func)?;
        }

        let class: Constructor = match group.ctor {
            Some(func_index) => Constructor::new_prototype(
                ctx,
                proto.clone(),
                move |ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                    call_import(ctx, func_index, SmallVec::from_vec(args.0))
                },
            )?,
            None => {
                let resource_name = group.resource.name();
                Constructor::new_prototype(
                    ctx,
                    proto.clone(),
                    move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                        Err(rquickjs::Exception::throw_type(
                            &ctx,
                            &format!("{resource_name} has no constructor"),
                        ))
                    },
                )?
            }
        };

        for (method, func_index) in group.statics {
            let js_func =
                Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                    call_import(ctx, func_index, SmallVec::from_vec(args.0))
                })?;
            class.set(method.to_lower_camel_case(), js_func)?;
        }

        built.push((
            index,
            Persistent::save(ctx, class),
            Persistent::save(ctx, proto),
        ));
    }

    let registry = ctx.resource_classes();
    for (index, class, prototype) in built {
        registry.insert(index, class, prototype);
    }

    Ok(())
}

/// Create a js object containing all functions, flags, enums, and variants
/// for a single wit interface.
pub(crate) fn interface_to_js<'js>(
    ctx: &Ctx<'js>,
    iface: &WitInterface,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let mut seen_resources: DetHashSet<usize> = DetHashSet::default();
    for func in &iface.funcs {
        match classify(func.name()) {
            FuncKind::Freestanding => {
                let func_name = func.name().to_lower_camel_case();
                let func_index = func.index();
                let js_func =
                    Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                        call_import(ctx, func_index, SmallVec::from_vec(args.0))
                    })?;
                obj.set(func_name, js_func)?;
            }
            FuncKind::Constructor { resource }
            | FuncKind::Method { resource, .. }
            | FuncKind::Static { resource, .. } => {
                let Some(res) = find_resource(ctx.wit(), func.interface(), resource) else {
                    continue;
                };
                if !seen_resources.insert(res.index()) {
                    continue;
                }
                if let Some(class) = ctx.resource_classes().class(res.index()) {
                    obj.set(resource.to_upper_camel_case(), class.restore(ctx)?)?;
                }
            }
        }
    }

    Ok(obj)
}

fn register_root_imports(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let imports = ctx.wit_import_registry();
    let obj = interface_to_js(ctx, imports.root())?;

    for key in obj.keys::<String>() {
        let key = key?;
        let val: Value = obj.get(&key)?;
        globals.set(key, val)?;
    }

    Ok(())
}

/// Adapt a JS binding invocation to its validated canonical import call.
fn call_import<'js>(
    ctx: Ctx<'js>,
    func_index: usize,
    args: SmallVec<[Value<'js>; 8]>,
) -> rquickjs::Result<Value<'js>> {
    ImportCall::new(&ctx, ctx.wit().import_func(func_index), args)?.invoke(&ctx)
}

/// Install the frozen `__cqjs` namespace on globalThis.
fn register_cqjs_namespace(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let ns = Object::new(ctx.clone())?;

    ns.set("makeStream", Function::new(ctx.clone(), make_stream)?)?;
    ns.set("makeFuture", Function::new(ctx.clone(), make_future)?)?;
    ns.set(
        "getMemoryUsage",
        Function::new(ctx.clone(), get_memory_usage)?,
    )?;
    ns.set("runGc", Function::new(ctx.clone(), run_gc)?)?;

    let globals = ctx.globals();
    let object: Object = globals.get("Object")?;
    let freeze: Function = object.get("freeze")?;
    freeze.call::<_, ()>((ns.clone(),))?;

    globals.set("__cqjs", ns)
}

/// Snapshot QuickJS memory usage before allocating the result object.
fn get_memory_usage<'js>(ctx: Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    // SAFETY: The context keeps the runtime alive and QuickJS initializes the entire output.
    let usage = unsafe {
        let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        let mut usage = std::mem::MaybeUninit::uninit();
        rquickjs::qjs::JS_ComputeMemoryUsage(rt, usage.as_mut_ptr());
        usage.assume_init()
    };

    let obj = Object::new(ctx)?;
    obj.set("mallocSize", usage.malloc_size)?;
    obj.set("mallocCount", usage.malloc_count)?;
    obj.set("memoryUsedSize", usage.memory_used_size)?;
    obj.set("objCount", usage.obj_count)?;
    obj.set("strCount", usage.str_count)?;
    obj.set("atomCount", usage.atom_count)?;
    obj.set("atomSize", usage.atom_size)?;
    obj.set("propCount", usage.prop_count)?;
    obj.set("shapeCount", usage.shape_count)?;
    obj.set("arrayCount", usage.array_count)?;
    Ok(obj)
}

/// Collect cycles, then drain resource drops queued by finalizers.
fn run_gc(ctx: Ctx<'_>) {
    ctx.run_gc();
    drain_resource_drops(&ctx);
}
