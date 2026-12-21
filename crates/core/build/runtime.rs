//! Portable runtime-artifact preparation shared by xtask and the Cargo fallback.

use std::io::Read;
use std::path::{Path, PathBuf, absolute};
use std::process::Command;
use std::{env, fs};

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;

const WASI_SDK_VERSION: &str = "35";
const WASI_SDK_DL_URL: &str = "https://github.com/WebAssembly/wasi-sdk/releases/download";

const BINARYEN_VERSION: &str = "130";
const BINARYEN_DL_URL: &str = "https://github.com/WebAssembly/binaryen/releases/download";
/// Compatibility switch for dependency-auditable source builds.
pub const RUNTIME_AUDITABLE_ENV: &str = "COMPONENTIZE_QJS_RUNTIME_AUDITABLE";
const MAX_ARCHIVE_BYTES: u64 = 1_000_000_000;

/// Description of one runtime artifact.
///
/// `fallback_const` is used for async constants when the async Cargo feature is
/// disabled; in that configuration they alias the corresponding sync runtime.
#[derive(Clone, Copy)]
pub struct RuntimeBuild {
    /// Human-readable variant name.
    pub name: &'static str,
    /// Stable artifact filename, independent of Cargo's OUT_DIR layout.
    pub filename: &'static str,
    /// Constant emitted by Cargo, or `None` for a standalone artifact.
    pub const_name: Option<&'static str>,
    /// Whether this artifact is optimized for size rather than speed.
    pub optimize_size: bool,
    /// Whether this artifact requires component-model async support.
    pub async_support: bool,
    /// Whether to link the WASIp3 runtime with cooperative pthreads.
    pub coop_threads: bool,
    /// Sync constant used when async embedding is disabled.
    pub fallback_const: Option<&'static str>,
}

/// All runtime artifacts, with sync constants preceding their async aliases.
pub const RUNTIME_BUILDS: [RuntimeBuild; 5] = [
    RuntimeBuild {
        name: "default-sync",
        filename: "runtime-sync.wasm",
        const_name: Some("DEFAULT_SYNC_RUNTIME_WASM"),
        optimize_size: false,
        async_support: false,
        coop_threads: false,
        fallback_const: None,
    },
    RuntimeBuild {
        name: "opt-size-sync",
        filename: "runtime-opt-size-sync.wasm",
        const_name: Some("OPT_SIZE_SYNC_RUNTIME_WASM"),
        optimize_size: true,
        async_support: false,
        coop_threads: false,
        fallback_const: None,
    },
    RuntimeBuild {
        name: "default",
        filename: "runtime.wasm",
        const_name: Some("DEFAULT_RUNTIME_WASM"),
        optimize_size: false,
        async_support: true,
        coop_threads: false,
        fallback_const: Some("DEFAULT_SYNC_RUNTIME_WASM"),
    },
    RuntimeBuild {
        name: "opt-size",
        filename: "runtime-opt-size.wasm",
        const_name: Some("OPT_SIZE_RUNTIME_WASM"),
        optimize_size: true,
        async_support: true,
        coop_threads: false,
        fallback_const: Some("OPT_SIZE_SYNC_RUNTIME_WASM"),
    },
    RuntimeBuild {
        name: "coop-threads",
        filename: "runtime-coop-threads.wasm",
        const_name: None,
        optimize_size: false,
        async_support: true,
        coop_threads: true,
        fallback_const: None,
    },
];

/// Select the artifacts needed to embed the enabled built-in runtimes.
pub fn builtin_builds(async_support: bool) -> Vec<RuntimeBuild> {
    RUNTIME_BUILDS
        .into_iter()
        .filter(|build| build.const_name.is_some() && (async_support || !build.async_support))
        .collect()
}

/// Options common to explicit preparation and automatic source builds.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeOptions {
    /// Optimize the Rust/C runtime and run wasm-opt.
    pub release: bool,
    /// Build through cargo-auditable to retain dependency metadata.
    pub auditable: bool,
}

/// Compiler settings for one Cargo profile.
struct CargoProfile {
    name: &'static str,
    release: bool,
}

impl CargoProfile {
    /// Select the nested Cargo profile independently of the caller's profile.
    fn new(release: bool) -> Self {
        let name = if release { "release" } else { "debug" };
        Self { name, release }
    }

    /// Link a relocatable runtime with the requested optimization objective.
    fn runtime_rustflags(&self, optimize_size: bool) -> Vec<String> {
        let mut flags = vec![
            "-Clink-arg=-shared".into(),
            "-Clink-arg=-Wl,--no-entry".into(),
            "-Clink-arg=-Wl,--allow-undefined".into(),
        ];

        if self.release {
            let level = if optimize_size { "z" } else { "3" };
            flags.push("-Clto=fat".into());
            flags.push(format!("-Copt-level={level}"));
        }

        flags
    }

    /// Compile QuickJS C sources as position-independent code.
    fn runtime_cflags(&self, optimize_size: bool) -> String {
        let flags = "-fPIC";

        match (self.release, optimize_size) {
            (true, true) => format!("{flags} -Oz"),
            (true, false) => format!("{flags} -O3"),
            (false, _) => flags.to_string(),
        }
    }

    /// Apply runtime-only profile defaults while respecting caller overrides.
    fn configure_nested_build(&self, cargo: &mut Command) {
        if self.release {
            // A single codegen unit reduces runtime size even with fat LTO.
            set_env_if_unset(cargo, "CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "1");
        } else {
            set_env_if_unset(cargo, "CARGO_PROFILE_DEV_DEBUG", "0");
        }
        // Runtime target directories are disposable, so incremental state
        // cannot be reused after this build script finishes.
        set_env_if_unset(cargo, "CARGO_INCREMENTAL", "0");
    }
}

/// Shared nested Cargo targets for speed- and size-optimized variants.
///
/// The P2 and P3 builds share host dependencies within each directory.
/// Both directories remain alive until every variant has finished.
struct RuntimeTargetDirs {
    default: PathBuf,
    opt_size: PathBuf,
}

impl RuntimeTargetDirs {
    /// Allocate separate target paths for incompatible optimization flags.
    fn new(out_dir: &Path) -> Self {
        Self {
            default: out_dir.join("runtime-default"),
            opt_size: out_dir.join("runtime-opt-size"),
        }
    }

    /// Share one target directory between sync/async variants with matching flags.
    fn get(&self, optimize_size: bool) -> &Path {
        if optimize_size {
            &self.opt_size
        } else {
            &self.default
        }
    }
}

impl Drop for RuntimeTargetDirs {
    fn drop(&mut self) {
        cleanup_runtime_target_dir(&self.default);
        cleanup_runtime_target_dir(&self.opt_size);
    }
}

/// Prepare all selected runtime variants at their stable artifact paths.
///
/// Validate source/output locations, share nested dependency builds between
/// compatible variants, then copy and optionally optimize each resulting Wasm.
pub fn prepare(
    runtime_dir: &Path,
    out_dir: &Path,
    build_dir: &Path,
    builds: &[RuntimeBuild],
    options: RuntimeOptions,
) -> Result<()> {
    if !runtime_dir.join("src").is_dir() {
        bail!(
            "Runtime source not found at {}. If installing from crates.io, \
             missing pre-built runtimes are a packaging bug.",
            runtime_dir.display(),
        );
    }

    fs::create_dir_all(out_dir).context("Failed to create runtime artifact directory")?;
    fs::create_dir_all(build_dir).context("Failed to create runtime build directory")?;

    // Canonicalization introduces Windows verbatim paths that break nested
    // dependencies using include!(concat!(env!("OUT_DIR"), "/bindings.rs")).
    let out_dir = absolute(out_dir).context("Failed to resolve runtime artifact directory")?;
    let build_dir = absolute(build_dir).context("Failed to resolve runtime build directory")?;
    let runtime_dir =
        absolute(runtime_dir).context("Failed to resolve runtime source directory")?;
    let profile = CargoProfile::new(options.release);
    let target_dirs = RuntimeTargetDirs::new(&build_dir);

    for &build in builds {
        build_runtime(
            &runtime_dir,
            &out_dir,
            &build_dir,
            &target_dirs,
            build,
            &profile,
            options.auditable,
        )?;
    }

    Ok(())
}

/// Supply a nested-build default only when the caller did not set it.
fn set_env_if_unset(cargo: &mut Command, key: &str, value: &str) {
    if env::var_os(key).is_none() {
        cargo.env(key, value);
    }
}

/// Build, stage, and optionally optimize one runtime artifact.
fn build_runtime(
    runtime_dir: &Path,
    out_dir: &Path,
    build_dir: &Path,
    target_dirs: &RuntimeTargetDirs,
    build: RuntimeBuild,
    profile: &CargoProfile,
    auditable: bool,
) -> Result<()> {
    let target = if build.async_support {
        "wasm32-wasip3"
    } else {
        "wasm32-wasip2"
    };
    let upcase = target.to_uppercase().replace('-', "_");

    // Get wasi-sdk - from env, cached, or download
    let wasi_sdk = get_wasi_sdk(build_dir)?;
    eprintln!("Using wasi-sdk at: {}", wasi_sdk.display());

    let optimize_size = build.optimize_size;
    let mut rustflags = profile.runtime_rustflags(optimize_size);
    let cflags = profile.runtime_cflags(optimize_size);

    if build.async_support {
        // wit-component uses this export to allocate the library's TLS slot.
        rustflags.push("-Clink-arg=-Wl,--export=__wasm_library_tls_info".into());
    }

    let clang = executable(&wasi_sdk, "bin/clang");
    let target_dir = target_dirs.get(optimize_size);
    let mut cargo = Command::new("cargo");

    if auditable {
        cargo.arg("auditable");
    }

    cargo
        .current_dir(runtime_dir)
        .arg("build")
        .arg("--target")
        .arg(target)
        .arg("--package=componentize-qjs-runtime")
        .arg("--no-default-features")
        .env("CARGO_TARGET_DIR", target_dir)
        .env(format!("CARGO_TARGET_{upcase}_LINKER"), &clang)
        .env(format!("CFLAGS_{}", target.replace('-', "_")), cflags)
        .env(format!("CC_{}", target.replace('-', "_")), &clang)
        .env("WASI_SDK_PATH", &wasi_sdk)
        .env("WASI_SDK", &wasi_sdk);

    profile.configure_nested_build(&mut cargo);

    if profile.release {
        cargo.arg("--release");
    }

    if build.coop_threads {
        // SDK 35 enables cooperative pthreads in its default WASIp3 sysroot.
        // Isolate the archive so rustc's -lc can't pick libc.so for our shared runtime.
        let libc = wasi_sdk.join("share/wasi-sysroot/lib/wasm32-wasip3/libc.a");
        fs::create_dir_all(target_dir)?;
        fs::copy(&libc, target_dir.join("libc.a"))
            .with_context(|| format!("Failed to stage {}", libc.display()))?;

        rustflags.extend([
            "-Clink-self-contained=no".into(),
            "-Clink-arg=-Wl,--export=__wasm_task_hook".into(),
            format!("-Lnative={}", target_dir.display()),
        ]);

        cargo.arg("--features").arg("coop-threads");
    } else if build.async_support {
        cargo.arg("--features").arg("component-model-async");
    }

    // Cargo's unit separator keeps paths containing spaces in a single argument.
    cargo.env("CARGO_ENCODED_RUSTFLAGS", rustflags.join("\x1f"));

    eprintln!("Building {} runtime: {cargo:?}", build.name);
    let status = cargo.status().context("Failed to run cargo build")?;
    if !status.success() {
        bail!("Failed to build {} runtime", build.name);
    }

    let runtime_src = target_dir
        .join(target)
        .join(profile.name)
        .join("componentize_qjs_runtime.wasm");

    let runtime_dst = out_dir.join(build.filename);

    fs::copy(&runtime_src, &runtime_dst)
        .with_context(|| format!("Failed to copy {}", runtime_src.display()))?;

    if profile.release {
        let wasm_opt = get_wasm_opt(build_dir)?;
        let opt_level = if optimize_size { "-Oz" } else { "-O3" };

        let status = Command::new(&wasm_opt)
            .arg(opt_level)
            .arg("--all-features")
            .arg("--disable-gc")
            .arg("--disable-reference-types")
            .arg("--strip-debug")
            .arg("--strip-producers")
            .arg(&runtime_dst)
            .arg("-o")
            .arg(&runtime_dst)
            .status()
            .context("Failed to run wasm-opt")?;

        if !status.success() {
            bail!("wasm-opt failed");
        }
    }

    Ok(())
}

/// Remove only the nested target directory owned by this preparation run.
fn cleanup_runtime_target_dir(target_dir: &Path) {
    match fs::remove_dir_all(target_dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            eprintln!(
                "warning: failed to clean nested runtime target dir {}: {err}",
                target_dir.display()
            );
        }
    }
}

/// Resolve the WASI SDK from an override, the output cache, or its pinned release.
fn get_wasi_sdk(out_dir: &Path) -> Result<PathBuf> {
    // Check environment first
    if let Ok(path) = env::var("WASI_SDK_PATH") {
        let p = PathBuf::from(path);
        if executable(&p, "bin/clang").exists() {
            return absolute(p).context("Failed to resolve WASI_SDK_PATH");
        }
    }

    let release = format!("wasi-sdk-{WASI_SDK_VERSION}");
    let stable = out_dir.join(&release);

    if executable(&stable, "bin/clang").exists() {
        return Ok(stable);
    }

    let (arch, os) = system()?;
    let name = format!("{release}.0-{arch}-{os}");
    let url = format!("{WASI_SDK_DL_URL}/{release}/{name}.tar.gz");

    http_archive(&url, out_dir)?;

    let extracted = out_dir.join(name);

    if !executable(&extracted, "bin/clang").exists() {
        bail!("Could not find clang in {}", extracted.display());
    }

    install_tool_dir(&extracted, &stable).context("Failed to install wasi-sdk")?;

    Ok(stable)
}

/// Resolve wasm-opt from an override, the output cache, or its pinned release.
fn get_wasm_opt(out_dir: &Path) -> Result<PathBuf> {
    // Check WASM_OPT environment variable first
    if let Ok(path) = env::var("WASM_OPT") {
        let p = PathBuf::from(path);
        if p.exists() {
            return absolute(p).context("Failed to resolve WASM_OPT");
        }
    }

    // Check cached location
    let stable = out_dir.join("binaryen");
    let wasm_opt = executable(&stable, "bin/wasm-opt");
    if wasm_opt.exists() {
        return Ok(wasm_opt);
    }

    // Download binaryen
    let (arch, os) = system()?;
    let tag = format!("version_{BINARYEN_VERSION}");
    let filename = format!("binaryen-{tag}-{arch}-{os}.tar.gz");
    let url = format!("{BINARYEN_DL_URL}/{tag}/{filename}");

    http_archive(&url, out_dir)?;

    // Rename extracted directory to stable location
    let extracted = find_binaryen(out_dir).context("Could not find extracted binaryen")?;
    install_tool_dir(&extracted, &stable).context("Failed to install binaryen")?;

    Ok(executable(&stable, "bin/wasm-opt"))
}

/// Locate the extracted Binaryen directory.
fn find_binaryen(target_dir: &Path) -> Option<PathBuf> {
    let pattern = target_dir.join("binaryen*");
    glob::glob(pattern.to_str()?)
        .ok()?
        .filter_map(Result::ok)
        .find(|entry| entry.is_dir() && executable(entry, "bin/wasm-opt").exists())
}

/// Move a validated tool download into its stable cache location.
///
/// Cargo caches can retain directory trees while pruning tool executables.
/// Remove any incomplete cached tree before promoting the validated download.
fn install_tool_dir(extracted: &Path, stable: &Path) -> Result<()> {
    if extracted == stable {
        return Ok(());
    }

    match fs::remove_dir_all(stable) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| "Failed to remove tool cache"),
    }

    fs::rename(extracted, stable).with_context(|| "Failed to rename tool directory")
}

/// Apply the host executable suffix to a tool path.
fn executable(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.join(relative);
    if !env::consts::EXE_SUFFIX.is_empty() {
        path.set_extension(&env::consts::EXE_SUFFIX[1..]);
    }
    path
}

/// Select the pinned tool archives for the build host, not the Wasm target.
fn system() -> Result<(&'static str, &'static str)> {
    let (arch, os) = match (env::consts::ARCH, env::consts::OS) {
        ("x86_64", "linux") => ("x86_64", "linux"),
        ("aarch64", "linux") => ("arm64", "linux"),
        ("x86_64", "macos") => ("x86_64", "macos"),
        ("aarch64", "macos") => ("arm64", "macos"),
        ("x86_64", "windows") => ("x86_64", "windows"),
        ("aarch64", "windows") => ("arm64", "windows"),
        (arch, os) => bail!("Unsupported platform: {arch}-{os}"),
    };

    Ok((arch, os))
}

/// Download a size-bounded tool archive and extract it into the artifact cache.
fn http_archive(url: &str, out_dir: &Path) -> Result<()> {
    eprintln!("Downloading archive from {url}...");

    let response = ureq::get(url)
        .call()
        .context("Failed to download wasi-sdk")?;

    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_ARCHIVE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("Failed to download archive")?;

    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        bail!("Archive exceeds maximum download size of {MAX_ARCHIVE_BYTES} bytes");
    }

    let decoder = GzDecoder::new(bytes.as_slice());

    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(out_dir)
        .context("Failed to extract archive")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Tool downloads replace the nonempty directory trees left by Cargo caches.
    #[test]
    fn tool_installation_replaces_incomplete_caches() {
        let dir = tempfile::tempdir().unwrap();

        for (name, tool) in [("wasi-sdk", "bin/clang"), ("binaryen", "bin/wasm-opt")] {
            let stable = dir.path().join(name);
            let extracted = dir.path().join(format!("{name}-download"));
            let downloaded_tool = executable(&extracted, tool);
            fs::create_dir_all(stable.join("lib/nested")).unwrap();
            fs::create_dir_all(downloaded_tool.parent().unwrap()).unwrap();
            fs::write(&downloaded_tool, b"downloaded tool").unwrap();

            assert!(!executable(&stable, tool).exists());
            install_tool_dir(&extracted, &stable).unwrap();

            assert_eq!(
                fs::read(executable(&stable, tool)).unwrap(),
                b"downloaded tool",
            );
            assert!(!stable.join("lib/nested").exists());
            assert!(!extracted.exists());
        }
    }

    /// A first installation needs no pre-existing stable directory.
    #[test]
    fn tool_installation_creates_a_fresh_cache() {
        let dir = tempfile::tempdir().unwrap();
        let extracted = dir.path().join("download");
        let stable = dir.path().join("cache");
        fs::create_dir(&extracted).unwrap();
        fs::write(extracted.join("tool"), b"downloaded tool").unwrap();

        install_tool_dir(&extracted, &stable).unwrap();

        assert_eq!(fs::read(stable.join("tool")).unwrap(), b"downloaded tool");
        assert!(!extracted.exists());
    }

    /// Archives already extracted at the stable location are not removed.
    #[test]
    fn tool_installation_preserves_an_already_stable_download() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("cache");
        fs::create_dir(&stable).unwrap();
        fs::write(stable.join("tool"), b"downloaded tool").unwrap();

        install_tool_dir(&stable, &stable).unwrap();

        assert_eq!(fs::read(stable.join("tool")).unwrap(), b"downloaded tool");
    }

    /// Cleanup failures remain visible and leave the downloaded tool untouched.
    #[test]
    fn tool_installation_reports_cache_removal_errors() {
        let dir = tempfile::tempdir().unwrap();
        let extracted = dir.path().join("download");
        let stable = dir.path().join("cache");
        fs::create_dir(&extracted).unwrap();
        fs::write(&stable, b"not a directory").unwrap();

        let err = install_tool_dir(&extracted, &stable).unwrap_err();

        assert!(err.to_string().contains("Failed to remove tool cache"));
        assert!(err.downcast_ref::<std::io::Error>().is_some());
        assert!(extracted.is_dir());
        assert_eq!(fs::read(stable).unwrap(), b"not a directory");
    }

    /// Each embedding constant and artifact has one definition and a valid fallback.
    #[test]
    fn artifact_manifest_is_consistent() {
        let mut filenames = HashSet::new();
        let mut constants = HashSet::new();
        let mut variants = HashSet::new();

        for build in RUNTIME_BUILDS {
            assert!(filenames.insert(build.filename));

            let Some(const_name) = build.const_name else {
                assert!(build.fallback_const.is_none());
                continue;
            };

            assert!(variants.insert((build.async_support, build.optimize_size)));

            if let Some(fallback) = build.fallback_const {
                assert!(build.async_support);
                assert!(
                    constants.contains(fallback),
                    "fallback must precede its alias"
                );
            } else {
                assert!(!build.async_support);
            }

            assert!(constants.insert(const_name));
        }

        assert_eq!(variants.len(), 4);
    }

    /// Explicit preparation and the Cargo fallback use identical profile flags.
    #[test]
    fn profile_flags_preserve_runtime_variants() {
        let debug = CargoProfile::new(false);
        assert_eq!(debug.name, "debug");
        assert_eq!(
            debug.runtime_rustflags(false),
            debug.runtime_rustflags(true)
        );
        assert_eq!(debug.runtime_cflags(true), "-fPIC");

        let release = CargoProfile::new(true);
        assert_eq!(release.name, "release");
        assert!(
            release
                .runtime_rustflags(false)
                .ends_with(&["-Clto=fat".into(), "-Copt-level=3".into()])
        );
        assert!(
            release
                .runtime_rustflags(true)
                .ends_with(&["-Clto=fat".into(), "-Copt-level=z".into()])
        );
        assert_eq!(release.runtime_cflags(false), "-fPIC -O3");
        assert_eq!(release.runtime_cflags(true), "-fPIC -Oz");
    }

    #[test]
    fn release_codegen_units_default_is_scoped_to_nested_builds() {
        let key = "CARGO_PROFILE_RELEASE_CODEGEN_UNITS";

        for release in [false, true] {
            let mut cargo = Command::new("cargo");
            CargoProfile::new(release).configure_nested_build(&mut cargo);

            let configured = cargo
                .get_envs()
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value);
            let expected =
                (release && env::var_os(key).is_none()).then_some(std::ffi::OsStr::new("1"));

            assert_eq!(configured, expected);
        }
    }
}
