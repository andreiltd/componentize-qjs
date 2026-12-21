//! WASI bindings for the temporary Wizer instance.

use wasmparser::names::split_canonical_version;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable, types::ComponentItem};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView};
use wasmtime_wasi::filesystem::{WasiFilesystem, WasiFilesystemView};
use wasmtime_wasi::p2::bindings as p2;
use wasmtime_wasi::p3::bindings as p3;
use wasmtime_wasi::random::{WasiRandom, WasiRandomView};
use wasmtime_wasi::sockets::{WasiSockets, WasiSocketsView};

use crate::Ctx;

/// Replace traps for supported WASI interfaces under their exact import names.
/// Wasmtime prefers an exact trap over a semver-compatible implementation.
pub(crate) fn add_to_linker(
    linker: &mut Linker<Ctx>,
    component: &Component,
) -> wasmtime::Result<()> {
    for (name, import) in component.component_type().imports(component.engine()) {
        if !matches!(import.ty, ComponentItem::ComponentInstance(_)) {
            continue;
        }

        let Some((interface, version)) = name.split_once('@') else {
            continue;
        };

        let track = split_canonical_version(version).map_or(version, |(track, _)| track);

        // Interfaces shared by P2 and P3 still need the correct version's types.
        macro_rules! bind {
            ($package:ident::$item:ident, $view:ty) => {
                match track {
                    "0.2" => bind!(p2::$package::$item, $view),
                    "0.3" => bind!(p3::$package::$item, $view),
                    _ => continue,
                }
            };
            ($api:ident::$package:ident::$item:ident, $view:ty) => {
                $api::$package::$item::add_to_linker_instance::<_, $view>(
                    &mut linker.instance(name)?,
                    Ctx::$package,
                )
            };
            (p2::io::$item:ident) => {
                p2::io::$item::add_to_linker_instance::<_, HasSelf<ResourceTable>>(
                    &mut linker.instance(name)?,
                    |ctx| &mut ctx.table,
                )
            };
        }

        match (track, interface) {
            (_, "wasi:cli/environment") => bind!(cli::environment, WasiCli),
            (_, "wasi:cli/exit") => bind!(cli::exit, WasiCli),
            (_, "wasi:cli/stdin") => bind!(cli::stdin, WasiCli),
            (_, "wasi:cli/stdout") => bind!(cli::stdout, WasiCli),
            (_, "wasi:cli/stderr") => bind!(cli::stderr, WasiCli),
            (_, "wasi:cli/terminal-input") => bind!(cli::terminal_input, WasiCli),
            (_, "wasi:cli/terminal-output") => bind!(cli::terminal_output, WasiCli),
            (_, "wasi:cli/terminal-stdin") => bind!(cli::terminal_stdin, WasiCli),
            (_, "wasi:cli/terminal-stdout") => bind!(cli::terminal_stdout, WasiCli),
            (_, "wasi:cli/terminal-stderr") => bind!(cli::terminal_stderr, WasiCli),
            (_, "wasi:clocks/monotonic-clock") => bind!(clocks::monotonic_clock, WasiClocks),
            (_, "wasi:filesystem/preopens") => bind!(filesystem::preopens, WasiFilesystem),
            (_, "wasi:filesystem/types") => bind!(filesystem::types, WasiFilesystem),
            (_, "wasi:random/random") => bind!(random::random, WasiRandom),
            (_, "wasi:random/insecure") => bind!(random::insecure, WasiRandom),
            (_, "wasi:random/insecure-seed") => bind!(random::insecure_seed, WasiRandom),
            (_, "wasi:sockets/ip-name-lookup") => bind!(sockets::ip_name_lookup, WasiSockets),

            ("0.2", "wasi:clocks/wall-clock") => bind!(p2::clocks::wall_clock, WasiClocks),
            ("0.2", "wasi:io/error") => bind!(p2::io::error),
            ("0.2", "wasi:io/poll") => bind!(p2::io::poll),
            ("0.2", "wasi:io/streams") => bind!(p2::io::streams),
            ("0.2", "wasi:sockets/instance-network") => {
                bind!(p2::sockets::instance_network, WasiSockets)
            }
            ("0.2", "wasi:sockets/network") => {
                p2::sockets::network::add_to_linker_instance::<_, WasiSockets>(
                    &mut linker.instance(name)?,
                    &Default::default(),
                    Ctx::sockets,
                )
            }
            ("0.2", "wasi:sockets/tcp") => bind!(p2::sockets::tcp, WasiSockets),
            ("0.2", "wasi:sockets/tcp-create-socket") => {
                bind!(p2::sockets::tcp_create_socket, WasiSockets)
            }
            ("0.2", "wasi:sockets/udp") => bind!(p2::sockets::udp, WasiSockets),
            ("0.2", "wasi:sockets/udp-create-socket") => {
                bind!(p2::sockets::udp_create_socket, WasiSockets)
            }

            ("0.3", "wasi:clocks/system-clock") => bind!(p3::clocks::system_clock, WasiClocks),
            ("0.3", "wasi:clocks/types") => bind!(p3::clocks::types, WasiClocks),
            ("0.3", "wasi:sockets/types") => bind!(p3::sockets::types, WasiSockets),
            _ => continue,
        }?;
    }

    Ok(())
}
