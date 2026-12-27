//! Starts a server from its command-line options. The `rustgraphile` binary and the Node module both
//! use it, so they take the same options with the same defaults and environment variables.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use async_graphql::dynamic::Schema;
use clap::Args;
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
pub use rustgraphile_server::WATCH_SQL;
use rustgraphile_server::{
    AppState, JwksSource, JwtConfig, OidcPublic, OidcSettings, PersistedQueries, create_pool,
    discover, listen_row_changes, row_trigger_sql, serve_on, shared_schema, watch_schema,
};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::JoinSet;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The options of the server.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// PostgreSQL connection string.
    #[arg(long, env = "DATABASE_URL")]
    pub database_url: String,

    /// Schemas to expose, comma-separated.
    #[arg(long, value_delimiter = ',', default_value = "public")]
    pub schema: Vec<String>,

    #[arg(long, env = "HOST", default_value = "127.0.0.1")]
    pub host: String,

    #[arg(long, env = "PORT", default_value_t = 5678)]
    pub port: u16,

    /// Secret for verifying HS256, HS384 and HS512 bearer tokens.
    #[arg(long, env = "JWT_SECRET")]
    pub jwt_secret: Option<String>,

    /// URL of a JWKS whose keys verify asymmetric bearer tokens (RS, PS, ES and EdDSA). Refetched when
    /// a token names an unknown key.
    #[arg(long, env = "JWKS_URL")]
    pub jwks_url: Option<String>,

    /// Path of a JWKS file, as an alternative to `--jwks-url`.
    #[arg(long, env = "JWKS_FILE", conflicts_with = "jwks_url")]
    pub jwks_file: Option<String>,

    /// Algorithms that bearer tokens may use, comma-separated (e.g. `RS256,ES256`). Defaults to HS256
    /// with a secret, and every asymmetric algorithm with a JWKS.
    #[arg(long, env = "JWT_ALGORITHMS", value_delimiter = ',')]
    pub jwt_algorithms: Vec<String>,

    /// Required `iss` claim of bearer tokens. Defaults to `--oidc-issuer` when that is set.
    #[arg(long, env = "JWT_ISSUER")]
    pub jwt_issuer: Option<String>,

    /// Accepted `aud` claims of bearer tokens, comma-separated. Unset, any audience is accepted.
    #[arg(long, env = "JWT_AUDIENCE", value_delimiter = ',')]
    pub jwt_audience: Vec<String>,

    /// OpenID Connect issuer. The Explorer logs in through it (with `--explorer`), and its
    /// discovered JWKS verifies tokens unless `--jwks-url` or `--jwks-file` is given.
    #[arg(long, env = "OIDC_ISSUER")]
    pub oidc_issuer: Option<String>,

    /// Client ID the GraphiQL page logs in with. It must be a public client that allows PKCE, and
    /// must list the GraphiQL page URL as a redirect URI.
    #[arg(long, env = "OIDC_CLIENT_ID")]
    pub oidc_client_id: Option<String>,

    /// Scopes requested at login.
    #[arg(long, env = "OIDC_SCOPE", default_value = "openid profile email")]
    pub oidc_scope: String,

    /// Which token GraphiQL sends: `access` or `id`.
    #[arg(long, env = "OIDC_TOKEN", default_value = "access")]
    pub oidc_token: String,

    /// Role for requests without a `role` claim.
    #[arg(long, env = "DEFAULT_ROLE")]
    pub default_role: Option<String>,

    /// Serve the Explorer at /.
    #[arg(long, alias = "graphiql")]
    pub explorer: bool,

    /// Reject queries nested deeper than this.
    #[arg(long, env = "MAX_DEPTH")]
    pub max_depth: Option<usize>,

    /// Reject queries whose estimated cost exceeds this.
    #[arg(long, env = "MAX_COMPLEXITY")]
    pub max_complexity: Option<usize>,

    /// Reject introspection queries.
    #[arg(long)]
    pub disable_introspection: bool,

    /// Filter operators to expose, comma-separated (e.g. `equalTo,in,isNull`). Default: all.
    #[arg(long, value_delimiter = ',')]
    pub filter_allowed_operators: Option<Vec<String>>,

    /// Do not expose `and`, `or` and `not` in filters.
    #[arg(long)]
    pub filter_no_logical_operators: bool,

    /// Turn off filtering through relations (`some`/`every`/`none`, nested filters and
    /// `…Exists`), which is on by default as in the connection-filter plugin v5.
    #[arg(long)]
    pub filter_no_relations: bool,

    /// Accepted for compatibility; relation filters are on by default.
    #[arg(long, hide = true)]
    #[allow(dead_code)]
    pub filter_relations: bool,

    /// Accept and ignore `null` inside filter inputs. It never means SQL `NULL`.
    #[arg(long)]
    pub filter_allow_null_input: bool,

    /// Accept and ignore `{}` inside filter inputs.
    #[arg(long)]
    pub filter_allow_empty_object_input: bool,

    /// Foreign keys and filter columns without an index: `strict` omits the relation or
    /// filter, `warn` exposes it and prints a warning, `off` skips the check.
    #[arg(long, env = "INDEX_POLICY", value_enum, default_value_t = IndexPolicyArg::Strict)]
    pub index_policy: IndexPolicyArg,

    /// Model plugins to apply in order, comma-separated (e.g. `simplify-inflection`). An empty list
    /// (`--plugins ''`) applies none.
    #[arg(
        long,
        env = "PLUGINS",
        value_delimiter = ',',
        default_value = "filter,many-to-many"
    )]
    pub plugins: Vec<String>,
    /// With `order-by-related`, also offer `MIN`/`MAX` of each column over to-many relations.
    #[arg(long)]
    pub order_by_related_column_aggregates: bool,

    /// With `order-by-related`, how many relations to follow from a table when sorting by related
    /// rows. Each level adds sort values, so keep it small.
    #[arg(long, env = "ORDER_BY_RELATED_DEPTH", default_value_t = 1)]
    pub order_by_related_depth: usize,

    /// Where files for `@upload` columns are stored: `file:///dir`, `s3://bucket/prefix` or
    /// `az://container/prefix`. Credentials come from the environment. Turns the `uploads` plugin on.
    /// Without it, `@upload` columns take text only.
    #[arg(long, env = "UPLOAD_URL")]
    pub upload_url: Option<String>,

    /// Roles a request may run as, comma-separated. Requests whose role is not listed get 403.
    #[arg(long, env = "ALLOWED_ROLES", value_delimiter = ',')]
    pub allowed_roles: Option<Vec<String>>,

    /// JSON object mapping SHA-256 digests to query text. When set, only these queries run.
    #[arg(long, env = "PERSISTED_QUERIES")]
    pub persisted_queries: Option<std::path::PathBuf>,

    /// Abort SQL statements that run longer than this, in milliseconds.
    #[arg(long, env = "STATEMENT_TIMEOUT_MS")]
    pub statement_timeout_ms: Option<u64>,

    /// Abort a whole request (planning and execution) that runs longer than this, in milliseconds.
    /// The response is 504 and the running statement is cancelled.
    #[arg(long, env = "REQUEST_TIMEOUT_MS")]
    pub request_timeout_ms: Option<u64>,

    /// Rebuild the schema after DDL. Installs the notification trigger at startup, which needs
    /// a role allowed to create event triggers.
    #[arg(long)]
    pub watch: bool,

    /// Install row-change triggers and the change channel that plugins read, served over WebSocket
    /// at /graphql/ws. Nothing is subscribable without a plugin (see `docs/plugins.md`). Events
    /// carry primary keys only, and are not filtered by row-level security.
    #[arg(long)]
    pub subscriptions: bool,

    #[arg(long, env = "POOL_SIZE", default_value_t = 10)]
    pub pool_size: usize,

    /// The largest file a mutation accepts in a multipart request, in bytes.
    #[arg(long, env = "MAX_UPLOAD_BYTES", default_value_t = rustgraphile_schema::DEFAULT_MAX_UPLOAD_BYTES)]
    pub max_upload_bytes: usize,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum IndexPolicyArg {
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

/// Plugins that are not built in, listed by name in [`ServeArgs::plugins`] with the built-in ones.
#[derive(Clone, Default)]
pub struct CustomPlugins {
    pub model: HashMap<String, Arc<dyn ModelPlugin>>,
    pub schema: HashMap<String, Arc<dyn Plugin>>,
    /// Runs on each model built, before the schema is. An error fails the build.
    pub check: Option<ModelCheck>,
}

pub type ModelCheck = Arc<dyn Fn(&Model) -> Result<(), String> + Send + Sync>;

/// Everything a schema build needs, so the watcher can repeat it.
#[derive(Clone)]
struct SchemaSource {
    url: String,
    schemas: Vec<String>,
    policy: IndexPolicy,
    options: SchemaOptions,
    plugins: Vec<Arc<dyn ModelPlugin>>,
    check: Option<ModelCheck>,
}

impl SchemaSource {
    fn new(
        args: &ServeArgs,
        custom: &CustomPlugins,
        events: Option<broadcast::Sender<RowChange>>,
    ) -> Result<Self, BoxError> {
        let mut options = SchemaOptions {
            max_depth: args.max_depth,
            max_complexity: args.max_complexity,
            disable_introspection: args.disable_introspection,
            filter: FilterConfig {
                enabled: false,
                ..FilterConfig::default()
            },
            subscriptions: events,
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
            let plugin = custom
                .schema
                .get(name)
                .cloned()
                .or_else(|| schema_plugin(name, args));
            if let Some(plugin) = plugin {
                options.apply(plugin);
            }
        }
        if let Some(url) = &args.upload_url {
            let store = ObjectStoreUploads::from_url(url).map_err(|err| err.to_string())?;
            options.apply(Arc::new(UploadStorage(Arc::new(store))));
        }
        Ok(Self {
            url: args.database_url.clone(),
            schemas: args.schema.clone(),
            policy: args.index_policy.into(),
            options,
            plugins: resolve_plugins(&args.plugins, custom)?,
            check: custom.check.clone(),
        })
    }

    /// Introspects the schemas and runs `build` on the model, with the plugins' hooks applied. It
    /// runs on a blocking thread, because a hook may wait for another thread (the Node module's do).
    async fn with_model<T: Send + 'static>(
        &self,
        build: impl FnOnce(Model, &SchemaOptions) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let mut client = connect(&self.url).await.map_err(|err| err.to_string())?;
        let mut intro = introspect(&mut client, &self.schemas)
            .await
            .map_err(|err| err.to_string())?;
        let source = self.clone();
        tokio::task::spawn_blocking(move || {
            prepare_introspection(&mut intro, &source.plugins);
            let model = build_with_plugins(&intro, &V5Inflector, source.policy, &source.plugins)
                .map_err(|err| err.to_string());
            if let (Some(check), Ok(model)) = (&source.check, &model) {
                check(model)?;
            }
            build(model?, &source.options)
        })
        .await
        .unwrap_or_else(|err| Err(panic_message(err)))
    }

    async fn schema(&self) -> Result<Schema, String> {
        self.with_model(|model, options| {
            for warning in &model.warnings {
                tracing::warn!("{warning}");
            }
            build_schema(Arc::new(model), options).map_err(|err| err.to_string())
        })
        .await
    }
}

/// Why a build stopped. async-graphql panics on a repeated field name, for example.
fn panic_message(err: tokio::task::JoinError) -> String {
    match err.try_into_panic() {
        Ok(panic) => match panic.downcast::<String>() {
            Ok(message) => *message,
            Err(_) => "the schema build panicked".to_owned(),
        },
        Err(err) => err.to_string(),
    }
}

/// The generated GraphQL schema in SDL.
pub async fn schema_sdl(args: &ServeArgs, custom: &CustomPlugins) -> Result<String, BoxError> {
    let events = args.subscriptions.then(|| broadcast::channel(1).0);
    Ok(SchemaSource::new(args, custom, events)?
        .schema()
        .await?
        .sdl())
}

/// A server that is bound to its address and ready to [`run`](Server::run).
pub struct Server {
    state: AppState,
    listener: TcpListener,
    /// The schema and row-change listeners. They stop when the server is dropped.
    background: JoinSet<()>,
    /// What else is on, for the operator.
    pub notices: Vec<String>,
}

impl Server {
    /// Builds the schema, connects and binds the address of `args`.
    pub async fn bind(args: &ServeArgs, custom: &CustomPlugins) -> Result<Self, BoxError> {
        let events = args
            .subscriptions
            .then(|| broadcast::channel::<RowChange>(256).0);
        let source = SchemaSource::new(args, custom, events.clone())?;
        let schema = source.schema().await?;
        if args.default_role.is_none() {
            tracing::warn!(
                "no --default-role: requests without a role claim run as the database user, which may bypass RLS"
            );
        }
        let mut background = JoinSet::new();
        let mut notices = Vec::new();
        let shared = shared_schema(schema);
        if let Some(events) = events {
            let install = source
                .with_model(|model, _| Ok(row_trigger_sql(&model)))
                .await?;
            let url = args.database_url.clone();
            background.spawn(async move {
                if let Err(err) = listen_row_changes(&url, events, &install).await {
                    tracing::error!("could not listen for row changes: {err}");
                }
            });
            notices.push("row-change channel on for plugins; WebSocket at /graphql/ws (subscription fields come from plugins)".to_owned());
        }
        if args.watch {
            let watched = shared.clone();
            let url = args.database_url.clone();
            let source = source.clone();
            background.spawn(async move {
                let rebuild = move || {
                    let source = source.clone();
                    async move { source.schema().await }
                };
                if let Err(err) = watch_schema(&url, watched, rebuild).await {
                    tracing::error!("could not watch the schema: {err}");
                }
            });
            notices.push("schema watch on".to_owned());
        }
        let persisted = match &args.persisted_queries {
            Some(path) => {
                let json = std::fs::read_to_string(path)?;
                let store = PersistedQueries::from_json(&json).map_err(|err| err.to_string())?;
                notices.push(format!("persisted queries: {} allow-listed", store.len()));
                Some(store)
            }
            None => None,
        };
        let (jwt, oidc) = build_jwt(args).await?;
        let state = AppState {
            schema: shared,
            pool: create_pool(&args.database_url, args.pool_size).map_err(|err| err.to_string())?,
            jwt: Arc::new(jwt),
            oidc,
            default_role: args.default_role.clone(),
            allowed_roles: args.allowed_roles.clone(),
            statement_timeout_ms: args.statement_timeout_ms,
            request_timeout_ms: args.request_timeout_ms,
            graphiql: args.explorer,
            persisted,
            max_upload_bytes: args.max_upload_bytes,
            uploads: source.options.uploads,
        };
        if args.plugins.iter().any(|name| name == "rate-limits") {
            let table = RateLimitsOptions::default().table_name;
            let connection = state.pool.get().await?;
            ensure_table(&connection, &table).await?;
        }
        let addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
        Ok(Self {
            state,
            listener: TcpListener::bind(addr).await?,
            background,
            notices,
        })
    }

    /// The bound address, with the port the system chose when port 0 was asked for.
    pub fn addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `shutdown` completes, then finishes in-flight requests.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let Self {
            state,
            listener,
            background: _background,
            ..
        } = self;
        serve_on(state, listener, shutdown).await
    }
}

/// How bearer tokens are verified, from the JWT and OIDC flags. With `--oidc-issuer`, the discovered
/// JWKS is used unless a JWKS is given, and the GraphiQL login settings are returned too.
async fn build_jwt(args: &ServeArgs) -> Result<(JwtConfig, Option<OidcPublic>), BoxError> {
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

/// The schema plugin for a `--plugins` name, configured from its flags. `None` for model plugins.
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

/// The names in [`ServeArgs::plugins`] that switch schema options on.
const SCHEMA_PLUGINS: &[&str] = &[
    "filter",
    "aggregates",
    "order-by-related",
    "fulltext-filter",
    "fancy-mutations",
    "uploads",
    "reasonable-limits",
    "rate-limits",
];

/// Whether `name` is a built-in plugin.
pub fn is_builtin_plugin(name: &str) -> bool {
    SCHEMA_PLUGINS.contains(&name) || builtin_model_plugin(name).is_some()
}

/// Resolves the plugin names that are not built-in schema plugins to model plugins, in the order
/// given.
fn resolve_plugins(
    names: &[String],
    custom: &CustomPlugins,
) -> Result<Vec<Arc<dyn ModelPlugin>>, String> {
    let mut plugins = Vec::new();
    for name in names {
        if let Some(plugin) = custom.model.get(name) {
            plugins.push(plugin.clone());
        } else if !name.is_empty()
            && !SCHEMA_PLUGINS.contains(&name.as_str())
            && !custom.schema.contains_key(name)
        {
            let plugin =
                builtin_model_plugin(name).ok_or_else(|| format!("unknown plugin `{name}`"))?;
            plugins.push(plugin);
        }
    }
    Ok(plugins)
}
