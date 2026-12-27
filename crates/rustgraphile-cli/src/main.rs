use std::net::SocketAddr;
use std::sync::Arc;

use async_graphql::dynamic::Schema;
use clap::{Args, Parser, Subcommand};
use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{
    IndexPolicy, Model, ModelPlugin, V5Inflector, build_with_plugins, prepare_introspection,
};
use rustgraphile_plugins::{
    ConnectionFilter, FancyMutations, FullTextFilter, ObjectStoreUploads, PgAggregates,
    PgOrderByRelated, RateLimits, ReasonableLimits, UploadStorage, Uploads, builtin_model_plugin,
};
use rustgraphile_schema::filter::FilterConfig;
use rustgraphile_schema::{
    Plugin, RateLimitsOptions, RowChange, SchemaOptions, build_schema, ensure_table,
};
use rustgraphile_server::{
    AppState, JwksSource, JwtConfig, OidcPublic, OidcSettings, PersistedQueries, WATCH_SQL,
    create_pool, discover, listen_row_changes, row_trigger_sql, serve, shared_schema, watch_schema,
};
use tokio::sync::broadcast;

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

#[derive(Debug, Args)]
struct ServeArgs {
    /// PostgreSQL connection string.
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,

    /// Schemas to expose, comma-separated.
    #[arg(long, value_delimiter = ',', default_value = "public")]
    schema: Vec<String>,

    #[arg(long, env = "HOST", default_value = "127.0.0.1")]
    host: String,

    #[arg(long, env = "PORT", default_value_t = 5678)]
    port: u16,

    /// Secret for verifying HS256, HS384 and HS512 bearer tokens.
    #[arg(long, env = "JWT_SECRET")]
    jwt_secret: Option<String>,

    /// URL of a JWKS whose keys verify asymmetric bearer tokens (RS, PS, ES and EdDSA). Refetched when
    /// a token names an unknown key.
    #[arg(long, env = "JWKS_URL")]
    jwks_url: Option<String>,

    /// Path of a JWKS file, as an alternative to `--jwks-url`.
    #[arg(long, env = "JWKS_FILE", conflicts_with = "jwks_url")]
    jwks_file: Option<String>,

    /// Algorithms that bearer tokens may use, comma-separated (e.g. `RS256,ES256`). Defaults to HS256
    /// with a secret, and every asymmetric algorithm with a JWKS.
    #[arg(long, env = "JWT_ALGORITHMS", value_delimiter = ',')]
    jwt_algorithms: Vec<String>,

    /// Required `iss` claim of bearer tokens. Defaults to `--oidc-issuer` when that is set.
    #[arg(long, env = "JWT_ISSUER")]
    jwt_issuer: Option<String>,

    /// Accepted `aud` claims of bearer tokens, comma-separated. Unset, any audience is accepted.
    #[arg(long, env = "JWT_AUDIENCE", value_delimiter = ',')]
    jwt_audience: Vec<String>,

    /// OpenID Connect issuer. The Explorer logs in through it (with `--explorer`), and its
    /// discovered JWKS verifies tokens unless `--jwks-url` or `--jwks-file` is given.
    #[arg(long, env = "OIDC_ISSUER")]
    oidc_issuer: Option<String>,

    /// Client ID the GraphiQL page logs in with. It must be a public client that allows PKCE, and
    /// must list the GraphiQL page URL as a redirect URI.
    #[arg(long, env = "OIDC_CLIENT_ID")]
    oidc_client_id: Option<String>,

    /// Scopes requested at login.
    #[arg(long, env = "OIDC_SCOPE", default_value = "openid profile email")]
    oidc_scope: String,

    /// Which token GraphiQL sends: `access` or `id`.
    #[arg(long, env = "OIDC_TOKEN", default_value = "access")]
    oidc_token: String,

    /// Role for requests without a `role` claim.
    #[arg(long, env = "DEFAULT_ROLE")]
    default_role: Option<String>,

    /// Serve the Explorer at /.
    #[arg(long, alias = "graphiql")]
    explorer: bool,

    /// Reject queries nested deeper than this.
    #[arg(long, env = "MAX_DEPTH")]
    max_depth: Option<usize>,

    /// Reject queries whose estimated cost exceeds this.
    #[arg(long, env = "MAX_COMPLEXITY")]
    max_complexity: Option<usize>,

    /// Reject introspection queries.
    #[arg(long)]
    disable_introspection: bool,

    /// Filter operators to expose, comma-separated (e.g. `equalTo,in,isNull`). Default: all.
    #[arg(long, value_delimiter = ',')]
    filter_allowed_operators: Option<Vec<String>>,

    /// Do not expose `and`, `or` and `not` in filters.
    #[arg(long)]
    filter_no_logical_operators: bool,

    /// Turn off filtering through relations (`some`/`every`/`none`, nested filters and
    /// `…Exists`), which is on by default as in the connection-filter plugin v5.
    #[arg(long)]
    filter_no_relations: bool,

    /// Accepted for compatibility; relation filters are on by default.
    #[arg(long, hide = true)]
    #[allow(dead_code)]
    filter_relations: bool,

    /// Accept and ignore `null` inside filter inputs. It never means SQL `NULL`.
    #[arg(long)]
    filter_allow_null_input: bool,

    /// Accept and ignore `{}` inside filter inputs.
    #[arg(long)]
    filter_allow_empty_object_input: bool,

    /// Foreign keys and filter columns without an index: `strict` omits the relation or
    /// filter, `warn` exposes it and prints a warning, `off` skips the check.
    #[arg(long, env = "INDEX_POLICY", value_enum, default_value_t = IndexPolicyArg::Strict)]
    index_policy: IndexPolicyArg,

    /// Model plugins to apply in order, comma-separated (e.g. `simplify-inflection`). An empty list
    /// (`--plugins ''`) applies none.
    #[arg(
        long,
        env = "PLUGINS",
        value_delimiter = ',',
        default_value = "filter,many-to-many"
    )]
    plugins: Vec<String>,
    /// With `order-by-related`, also offer `MIN`/`MAX` of each column over to-many relations.
    #[arg(long)]
    order_by_related_column_aggregates: bool,

    /// With `order-by-related`, how many relations to follow from a table when sorting by related
    /// rows. Each level adds sort values, so keep it small.
    #[arg(long, env = "ORDER_BY_RELATED_DEPTH", default_value_t = 1)]
    order_by_related_depth: usize,

    /// Where files for `@upload` columns are stored: `file:///dir`, `s3://bucket/prefix` or
    /// `az://container/prefix`. Credentials come from the environment. Turns the `uploads` plugin on.
    /// Without it, `@upload` columns take text only.
    #[arg(long, env = "UPLOAD_URL")]
    upload_url: Option<String>,

    /// Roles a request may run as, comma-separated. Requests whose role is not listed get 403.
    #[arg(long, env = "ALLOWED_ROLES", value_delimiter = ',')]
    allowed_roles: Option<Vec<String>>,

    /// JSON object mapping SHA-256 digests to query text. When set, only these queries run.
    #[arg(long, env = "PERSISTED_QUERIES")]
    persisted_queries: Option<std::path::PathBuf>,

    /// Abort SQL statements that run longer than this, in milliseconds.
    #[arg(long, env = "STATEMENT_TIMEOUT_MS")]
    statement_timeout_ms: Option<u64>,

    /// Abort a whole request (planning and execution) that runs longer than this, in milliseconds.
    /// The response is 504 and the running statement is cancelled.
    #[arg(long, env = "REQUEST_TIMEOUT_MS")]
    request_timeout_ms: Option<u64>,

    /// Rebuild the schema after DDL. Installs the notification trigger at startup, which needs
    /// a role allowed to create event triggers.
    #[arg(long)]
    watch: bool,

    /// Install row-change triggers and the change channel that plugins read, served over WebSocket
    /// at /graphql/ws. Nothing is subscribable without a plugin (see `docs/plugins.md`). Events
    /// carry primary keys only, and are not filtered by row-level security.
    #[arg(long)]
    subscriptions: bool,

    #[arg(long, env = "POOL_SIZE", default_value_t = 10)]
    pool_size: usize,

    /// The largest file a mutation accepts in a multipart request, in bytes.
    #[arg(long, env = "MAX_UPLOAD_BYTES", default_value_t = rustgraphile_schema::DEFAULT_MAX_UPLOAD_BYTES)]
    max_upload_bytes: usize,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum IndexPolicyArg {
    Strict,
    Warn,
    Off,
}

impl From<IndexPolicyArg> for IndexPolicy {
    fn from(arg: IndexPolicyArg) -> Self {
        match arg {
            IndexPolicyArg::Strict => IndexPolicy::Strict,
            IndexPolicyArg::Warn => IndexPolicy::Warn,
            IndexPolicyArg::Off => IndexPolicy::Off,
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    // Diagnostics go to stderr; `RUST_LOG` sets the level (e.g. `rustgraphile_sql=debug` logs the SQL).
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    if let Some(Command::WatchSql) = cli.command {
        println!("{WATCH_SQL}");
        return Ok(());
    }
    let args = &cli.serve;
    let events = args
        .subscriptions
        .then(|| broadcast::channel::<RowChange>(256).0);

    let mut options = SchemaOptions {
        max_depth: args.max_depth,
        max_complexity: args.max_complexity,
        disable_introspection: args.disable_introspection,
        filter: FilterConfig {
            enabled: false,
            ..FilterConfig::default()
        },
        subscriptions: events.clone(),
        plugins: Vec::new(),
        uploads: false,
        max_upload_bytes: Some(args.max_upload_bytes),
        upload_store: None,
        aggregates: false,
        bulk_mutations: false,
        order_by_related: false,
        order_by_related_column_aggregates: false,
        order_by_related_depth: 1,
        order_by: Vec::new(),
        reasonable_limits: false,
        rate_limits: None,
    };
    for name in &args.plugins {
        if let Some(plugin) = schema_plugin(name, args) {
            options.apply(plugin);
        }
    }
    if let Some(url) = &args.upload_url {
        let store = ObjectStoreUploads::from_url(url)?;
        options.apply(Arc::new(UploadStorage(Arc::new(store))));
    }
    let plugins = resolve_plugins(&args.plugins)?;
    let schema = build_schema_from_db(
        &args.database_url,
        &args.schema,
        &options,
        args.index_policy.into(),
        &plugins,
    )
    .await?;

    match cli.command {
        Some(Command::Schema) => println!("{}", schema.sdl()),
        Some(Command::WatchSql) => {}
        None => {
            if args.default_role.is_none() {
                tracing::warn!(
                    "no --default-role: requests without a role claim run as the database user, which may bypass RLS"
                );
            }
            let shared = shared_schema(schema);
            if let Some(events) = &events {
                let model = load_model(
                    &args.database_url,
                    &args.schema,
                    args.index_policy.into(),
                    &plugins,
                )
                .await?;
                let install = row_trigger_sql(&model);
                let (url, events) = (args.database_url.clone(), events.clone());
                tokio::spawn(async move {
                    if let Err(err) = listen_row_changes(&url, events, &install).await {
                        tracing::error!("could not listen for row changes: {err}");
                    }
                });
                println!(
                    "row-change channel on for plugins; WebSocket at /graphql/ws (subscription fields come from plugins)"
                );
            }
            if args.watch {
                let watched = shared.clone();
                let watch_url = args.database_url.clone();
                let (schemas, rebuild_options) = (args.schema.clone(), options.clone());
                let policy: IndexPolicy = args.index_policy.into();
                let plugins = plugins.clone();
                tokio::spawn(async move {
                    let listen_url = watch_url.clone();
                    let rebuild = move || {
                        let (url, schemas, options) =
                            (watch_url.clone(), schemas.clone(), rebuild_options.clone());
                        let plugins = plugins.clone();
                        async move {
                            build_schema_from_db(&url, &schemas, &options, policy, &plugins).await
                        }
                    };
                    if let Err(err) = watch_schema(&listen_url, watched, rebuild).await {
                        tracing::error!("could not watch the schema: {err}");
                    }
                });
                println!("schema watch on");
            }
            let persisted = match &args.persisted_queries {
                Some(path) => {
                    let json = std::fs::read_to_string(path)?;
                    let store = PersistedQueries::from_json(&json)?;
                    println!("persisted queries: {} allow-listed", store.len());
                    Some(store)
                }
                None => None,
            };
            let (jwt, oidc) = build_jwt(args).await?;
            let state = AppState {
                schema: shared,
                pool: create_pool(&args.database_url, args.pool_size)?,
                jwt: Arc::new(jwt),
                oidc,
                default_role: args.default_role.clone(),
                allowed_roles: args.allowed_roles.clone(),
                statement_timeout_ms: args.statement_timeout_ms,
                request_timeout_ms: args.request_timeout_ms,
                graphiql: args.explorer,
                persisted,
                max_upload_bytes: args.max_upload_bytes,
                uploads: options.uploads,
            };
            if args.plugins.iter().any(|name| name == "rate-limits") {
                let table = RateLimitsOptions::default().table_name;
                let connection = state.pool.get().await?;
                ensure_table(&connection, &table).await?;
            }
            let addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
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
            serve(state, addr).await?;
        }
    }
    Ok(())
}

/// The schema plugin for a `--plugins` name, configured from its flags. `None` for model plugins.
/// How bearer tokens are verified, from the JWT and OIDC flags. With `--oidc-issuer`, the discovered
/// JWKS is used unless a JWKS is given, and the GraphiQL login settings are returned too.
async fn build_jwt(
    args: &ServeArgs,
) -> Result<(JwtConfig, Option<OidcPublic>), Box<dyn std::error::Error>> {
    let discovered = match &args.oidc_issuer {
        Some(issuer) => {
            let client_id = args
                .oidc_client_id
                .clone()
                .ok_or("--oidc-issuer needs --oidc-client-id")?;
            let settings = OidcSettings {
                issuer: issuer.clone(),
                client_id,
                scope: args.oidc_scope.clone(),
                token: match args.oidc_token.as_str() {
                    "access" => "access_token".to_owned(),
                    "id" => "id_token".to_owned(),
                    other => {
                        return Err(format!(
                            "--oidc-token must be `access` or `id`, got `{other}`"
                        )
                        .into());
                    }
                },
            };
            Some(discover(&settings).await?)
        }
        None => None,
    };
    let jwks = match (&args.jwks_url, &args.jwks_file, &discovered) {
        (Some(url), _, _) => Some(JwksSource::from_url(url).await?),
        (None, Some(path), _) => Some(JwksSource::from_file(path)?),
        (None, None, Some(found)) => Some(JwksSource::from_url(&found.jwks_uri).await?),
        (None, None, None) => None,
    };
    let issuer = args
        .jwt_issuer
        .clone()
        .or_else(|| discovered.as_ref().map(|found| found.issuer.clone()));
    let jwt = JwtConfig {
        secret: args.jwt_secret.clone(),
        jwks,
        algorithms: rustgraphile_server::parse_algorithms(&args.jwt_algorithms)?,
        issuer,
        audience: args.jwt_audience.clone(),
    };
    Ok((jwt, discovered.map(|found| found.public)))
}

fn schema_plugin(name: &str, args: &ServeArgs) -> Option<Arc<dyn Plugin>> {
    match name {
        "filter" => Some(Arc::new(ConnectionFilter {
            config: FilterConfig {
                allowed_operators: args.filter_allowed_operators.clone(),
                logical_operators: !args.filter_no_logical_operators,
                relations: !args.filter_no_relations,
                allow_null_input: args.filter_allow_null_input,
                allow_empty_object_input: args.filter_allow_empty_object_input,
                ..FilterConfig::default()
            },
        })),
        "aggregates" => Some(Arc::new(PgAggregates)),
        "fulltext-filter" => Some(Arc::new(FullTextFilter)),
        "fancy-mutations" => Some(Arc::new(FancyMutations)),
        "uploads" => Some(Arc::new(Uploads)),
        "reasonable-limits" => Some(Arc::new(ReasonableLimits)),
        "rate-limits" => Some(Arc::new(RateLimits::default())),
        "order-by-related" => Some(Arc::new(PgOrderByRelated {
            column_aggregates: args.order_by_related_column_aggregates,
            depth: args.order_by_related_depth,
        })),
        _ => None,
    }
}

/// Resolves the `--plugins` names that are not schema plugins to built-in model plugins, in the
/// order given.
fn resolve_plugins(names: &[String]) -> Result<Vec<Arc<dyn ModelPlugin>>, String> {
    names
        .iter()
        .filter(|name| {
            !matches!(
                name.as_str(),
                "" | "filter"
                    | "aggregates"
                    | "order-by-related"
                    | "fulltext-filter"
                    | "fancy-mutations"
                    | "uploads"
                    | "reasonable-limits"
                    | "rate-limits"
            )
        })
        .map(|name| builtin_model_plugin(name).ok_or_else(|| format!("unknown plugin `{name}`")))
        .collect()
}

/// Introspects `schemas` into a model, with the plugins' hooks applied.
async fn load_model(
    url: &str,
    schemas: &[String],
    policy: IndexPolicy,
    plugins: &[Arc<dyn ModelPlugin>],
) -> Result<Model, String> {
    let mut client = connect(url).await.map_err(|err| err.to_string())?;
    let mut intro = introspect(&mut client, schemas)
        .await
        .map_err(|err| err.to_string())?;
    prepare_introspection(&mut intro, plugins);
    build_with_plugins(&intro, &V5Inflector, policy, plugins).map_err(|err| err.to_string())
}

/// Introspects `schemas` and builds the GraphQL schema from it. The watcher calls this again
/// after DDL.
async fn build_schema_from_db(
    url: &str,
    schemas: &[String],
    options: &SchemaOptions,
    policy: IndexPolicy,
    plugins: &[Arc<dyn ModelPlugin>],
) -> Result<Schema, String> {
    let model = Arc::new(load_model(url, schemas, policy, plugins).await?);
    for warning in &model.warnings {
        tracing::warn!("{warning}");
    }
    build_schema(model, options).map_err(|err| err.to_string())
}
