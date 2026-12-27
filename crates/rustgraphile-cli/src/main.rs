use clap::{Parser, Subcommand};
use rustgraphile::{CustomPlugins, ServeArgs, Server, WATCH_SQL, schema_sdl};

/// Decoding and completing rows allocates many small values. mimalloc serves them with less CPU than the
/// system allocator, and keeps more memory resident.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// A GraphQL API generated from a PostgreSQL schema.
#[derive(Debug, Parser)]
#[command(name = "rustgraphile", version)]
struct Cli {
    #[command(flatten)]
    serve: ServeArgs,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Prints the generated GraphQL schema and exits.
    Schema,
    /// Prints the SQL the server runs at startup with `--watch`, for review or manual install.
    WatchSql,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cli = Cli::parse();
    // Diagnostics go to stderr; `RUST_LOG` sets the level (e.g. `rustgraphile_sql=debug` logs the SQL).
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = &cli.serve;
    let custom = CustomPlugins::default();
    match cli.command {
        Some(Command::WatchSql) => println!("{WATCH_SQL}"),
        Some(Command::Schema) => println!("{}", schema_sdl(args, &custom).await?),
        None => {
            let server = Server::bind(args, &custom).await?;
            for notice in &server.notices {
                println!("{notice}");
            }
            let addr = server.addr()?;
            // Loopback addresses are printed as `localhost`; the server still binds the configured address.
            let shown = if addr.ip().is_loopback() {
                format!("localhost:{}", addr.port())
            } else {
                addr.to_string()
            };
            println!("rustgraphile listening on http://{shown}/graphql");
            if args.explorer {
                println!("GraphQL Explorer on http://{shown}/");
            }
            server
                .run(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
    }
    Ok(())
}
