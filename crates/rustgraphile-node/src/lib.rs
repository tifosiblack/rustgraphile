//! The native half of the `rustgraphile` npm package: it starts the server inside Node.js or Bun, and
//! calls plugins written in TypeScript. `packages/rustgraphile/src/index.mjs` is the other half, and the
//! only caller. Plugin data crosses as JSON text.

mod hooks;
mod plugin;
mod resolve;
mod subscribe;

use std::sync::Mutex;
use std::time::Duration;

use clap::Parser;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use rustgraphile::{CustomPlugins, ServeArgs, Server, schema_sdl};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use hooks::HookFunction;
use resolve::ResolveFunction;

/// How long `close` waits for requests in flight.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// The same options as the binary, without its subcommands.
#[derive(Parser)]
#[command(name = "rustgraphile", disable_help_flag = true)]
struct Options {
    #[command(flatten)]
    serve: ServeArgs,
}

fn failed(err: impl std::fmt::Display) -> Error {
    Error::from_reason(err.to_string())
}

fn prepare(
    args: Vec<String>,
    plugins: &str,
    hook: HookFunction,
    resolve: ResolveFunction,
) -> Result<(ServeArgs, CustomPlugins)> {
    // Fails when the process has a subscriber already, which then keeps receiving the events.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let options = Options::try_parse_from(args).map_err(failed)?;
    let plugins = plugin::load(plugins, &options.serve, hook, resolve).map_err(failed)?;
    Ok((options.serve, plugins))
}

/// Builds the schema and starts serving it. `args` are command-line options after the program name,
/// and `plugins` the descriptions of the TypeScript plugins (see [`plugin::Description`]).
#[napi]
pub async fn start(
    args: Vec<String>,
    plugins: String,
    hook: HookFunction,
    resolve: ResolveFunction,
) -> Result<NativeServer> {
    let (args, plugins) = prepare(args, &plugins, hook, resolve)?;
    let server = Server::bind(&args, &plugins).await.map_err(failed)?;
    let address = server.addr().map_err(failed)?.to_string();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let shutdown = async {
            let _ = stopped.await;
        };
        // The listener is bound, and accept errors are retried, so nothing is left to report.
        let _ = server.run(shutdown).await;
    });
    Ok(NativeServer {
        address,
        running: Mutex::new(Some((stop, task))),
    })
}

/// The generated schema in SDL.
#[napi]
pub async fn print_schema(
    args: Vec<String>,
    plugins: String,
    hook: HookFunction,
    resolve: ResolveFunction,
) -> Result<String> {
    let (args, plugins) = prepare(args, &plugins, hook, resolve)?;
    schema_sdl(&args, &plugins).await.map_err(failed)
}

#[napi]
pub struct NativeServer {
    address: String,
    running: Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>,
}

#[napi]
impl NativeServer {
    /// The bound `host:port`.
    #[napi(getter)]
    pub fn address(&self) -> String {
        self.address.clone()
    }

    /// Stops accepting requests and waits for those in flight, up to a limit: a connection that
    /// streams, such as the Explorer's, never ends by itself.
    #[napi]
    pub async fn close(&self) {
        let running = self
            .running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        if let Some((stop, mut task)) = running {
            let _ = stop.send(());
            if tokio::time::timeout(CLOSE_TIMEOUT, &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
    }
}
