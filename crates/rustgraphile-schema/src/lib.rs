//! Dynamic GraphQL schema generated from the model. Root fields run one SQL
//! statement each; object fields project the returned JSON.
//!
//! The database connection is supplied per request through [`Database`], so
//! the server can scope each request to a transaction (for RLS).

mod aggregates;
mod batch;
mod decode;
mod descriptions;
mod fast;
pub mod filter;
mod functions;
mod mutations;
mod node;
mod order;
mod plugin;
pub mod rate_limits;
mod resolve;
mod root;
mod rows;
mod sdl;
mod selection;
mod spatial;
mod subscriptions;
mod types;
mod uploads;

pub use batch::QueryBatch;
pub use rate_limits::{ClientInfo, Limit, RateLimitsOptions, ensure_table};
pub use uploads::{StoreFuture, UploadStore, UploadedFile};

pub use order::{CustomOrderBy, OrderByPlugin, OrderValue};
pub use plugin::{RequestAuth, execute_json, json_result, query_json, required_row};
pub use rows::{GeneratedRows, row_resource};
pub use sdl::{
    field_from_sdl, subscription_field_from_sdl, types_from_sdl, types_from_sdl_with_rows,
};
pub use subscriptions::{RowChange, change_is_visible, deletion_is_visible};

/// The crates a plugin is written against, re-exported so that a plugin crate uses the same versions.
pub use async_graphql;
pub use rustgraphile_model as model;
pub use rustgraphile_sql as sql;

use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_graphql::dynamic::{
    Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Interface,
    InterfaceField, Object, ResolverContext, Schema, SchemaError, Subscription, SubscriptionField,
    Type, TypeRef,
};
use async_graphql::{Error, Name, Value};
use base64::Engine;
use rustgraphile_model::{
    Codec, Model, ModelFunction, ModelResource, PolymorphicMode, UniqueKey, Volatility,
};
use rustgraphile_sql::{
    CallArg, FunctionCall, Page, Param, plan_by_key, plan_connection_with, plan_function,
    plan_function_connection,
};
use selection::{ConnectionInput, Shape, selection_of};

pub use types::CUSTOM_SCALARS;

use functions::*;
use node::*;
use resolve::*;
use root::*;

/// The connection a request reads through. Implementations hold the connection
/// (and transaction) for the duration of one request.
pub trait Database: Send + Sync + 'static {
    fn client(&self) -> &tokio_postgres::Client;

    /// Prepares `sql` on this connection. Pooled connections override this to keep statements for
    /// later requests; the default prepares a new one each time.
    fn prepare<'a>(
        &'a self,
        sql: &'a str,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<tokio_postgres::Statement, tokio_postgres::Error>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(self.client().prepare(sql))
    }

    /// False when the connection has no open transaction. Batched reads then skip the savepoint that
    /// protects a transaction from a failing statement, which PostgreSQL would refuse and log as an
    /// error. The default assumes there may be one, which is always correct.
    fn in_transaction(&self) -> bool {
        true
    }
}

/// A schema extension. Plugins run after the generated schema is assembled.
pub trait Plugin: Send + Sync + std::fmt::Debug {
    /// Identifies the plugin in debug output.
    fn name(&self) -> &'static str;

    /// Sets options before the schema is generated. [`SchemaOptions::apply`] runs it.
    fn configure(&self, _options: &mut SchemaOptions) {}

    /// Extra root `Query` fields. They are added after the generated ones and must not
    /// reuse their names.
    fn query_fields(&self, _model: &Model) -> Vec<Field> {
        Vec::new()
    }

    /// Extra root `Mutation` fields, with the same rules as [`query_fields`](Plugin::query_fields).
    /// The server runs each mutation request in one transaction, which an error rolls back.
    fn mutation_fields(&self, _model: &Model) -> Vec<Field> {
        Vec::new()
    }

    /// Extra fields for a table's object type, keyed by field name. A name the type already
    /// has fails the schema build, so plugins run in order and the first claim wins.
    fn object_fields(&self, _model: &Model, _resource: &ModelResource) -> Vec<(String, Field)> {
        Vec::new()
    }

    /// The columns (SQL names) of `resource` that the resolver of `field`, one of this plugin's
    /// [`object_fields`](Plugin::object_fields), reads. The row's query fetches them, and the
    /// resolver gets them with [`required_row`].
    fn required_columns(
        &self,
        _model: &Model,
        _resource: &ModelResource,
        _field: &str,
    ) -> Vec<String> {
        Vec::new()
    }

    /// Extra GraphQL types to register, such as objects that a plugin's fields return.
    fn types(&self, _model: &Model) -> Vec<Type> {
        Vec::new()
    }

    /// Extra `Subscription` fields. They are used only when `SchemaOptions::subscriptions` is set,
    /// and the `Subscription` root exists only if some plugin adds one.
    fn subscription_fields(&self, _model: &Model) -> Vec<SubscriptionField> {
        Vec::new()
    }
}

#[derive(Debug, Clone, Default)]
pub struct SchemaOptions {
    pub max_depth: Option<usize>,
    pub max_complexity: Option<usize>,
    pub disable_introspection: bool,
    pub filter: filter::FilterConfig,
    /// The change channel that row-change plugins read from. Setting it installs the subscription
    /// machinery; the `Subscription` root comes from the plugins' `subscription_fields`.
    pub subscriptions: Option<tokio::sync::broadcast::Sender<RowChange>>,
    /// Applied in order after the generated schema is built.
    pub plugins: Vec<Arc<dyn Plugin>>,
    /// Accept files from multipart requests in writable `bytea` columns, and declare the `Upload`
    /// scalar (the `uploads` plugin). An upload store turns it on too.
    pub uploads: bool,
    /// The largest uploaded file a mutation accepts, in bytes. `None` means [`DEFAULT_MAX_UPLOAD_BYTES`].
    pub max_upload_bytes: Option<usize>,
    /// Where files for `@upload` columns are stored. `None` leaves those columns as text.
    pub upload_store: Option<Arc<dyn UploadStore>>,
    /// Expose `aggregates` on every connection (the `aggregates` plugin).
    pub aggregates: bool,
    /// Add bulk create, update and delete mutations (the `fancy-mutations` plugin).
    pub bulk_mutations: bool,
    /// Accept related sort values in `orderBy` (the `order-by-related` plugin).
    pub order_by_related: bool,
    /// Add `MIN`/`MAX` column sort values over to-many relations (`order-by-related`).
    pub order_by_related_column_aggregates: bool,
    /// How many relations `order-by-related` follows from the sorted table. 0 or 1 sorts by
    /// direct relations only.
    pub order_by_related_depth: usize,
    /// Plugins adding `orderBy` values, such as [`CustomOrderBy`], applied in order after the
    /// generated values.
    pub order_by: Vec<Arc<dyn OrderByPlugin>>,
    /// Caps `first` on root connections and sets their default page size, from the
    /// `@maxRecordsPerPage` and `@defaultRecordsPerPage` tags.
    pub reasonable_limits: bool,
    /// Rate limits on root fields (per client IP for unauthenticated requests, per user for
    /// authenticated ones), and the tagged limits on tables and columns. `None` disables them.
    pub rate_limits: Option<rate_limits::RateLimitsOptions>,
}

impl SchemaOptions {
    /// Configures the schema with `plugin` and keeps it for its field hooks. Plugins apply in order.
    pub fn apply(&mut self, plugin: Arc<dyn Plugin>) {
        plugin.configure(self);
        self.plugins.push(plugin);
    }
}

/// The default limit for an uploaded file: 10 MiB.
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// The largest file a request may upload, as schema data. Set by [`build_schema`] when uploads are
/// on; without it, mutations read no files.
#[derive(Debug, Clone, Copy)]
pub struct UploadLimit(pub usize);

/// How many files the current request uploaded. Request data, set by the server, so that an
/// upload placeholder can be checked against the files that actually arrived.
#[derive(Debug, Clone, Copy)]
pub struct UploadCount(pub usize);

/// Builds the schema for every exposed resource in `model`.
///
/// Requests must attach an `Arc<dyn Database>` via `Request::data`.
pub fn build_schema(model: Arc<Model>, options: &SchemaOptions) -> Result<Schema, SchemaError> {
    let (model, mut plugin_fields) = plugin::with_object_fields(model, options)?;
    let recording = fast::Recording::start();
    let mut query = Object::new("Query")
        .implement("Node")
        .field(node_root_field())
        .field(Field::new("id", TypeRef::named_nn(TypeRef::ID), |_| {
            FieldFuture::new(async {
                // The Query root's own node ID, base64 of `["query"]`, as PostGraphile encodes it.
                let id = base64::engine::general_purpose::STANDARD.encode(r#"["query"]"#);
                Ok(Some(FieldValue::value(id)))
            })
        }))
        .field(Field::new("query", TypeRef::named_nn("Query"), |_| {
            FieldFuture::new(async {
                Ok(Some(FieldValue::value(Value::Object(Default::default()))))
            })
        }));
    for field in node_lookup_fields(&model) {
        query = query.field(field);
    }
    let mut objects = Vec::new();
    let mut plugin_extensions = false;
    let mut interfaces = Vec::new();
    let mut enums = Vec::new();
    let filters =
        Arc::new(
            filter::FilterSchema::new(&options.filter)
                .with_related_order(options.order_by_related.then_some(
                    order::RelatedOrderOptions {
                        column_aggregates: options.order_by_related_column_aggregates,
                        depth: options.order_by_related_depth.max(1),
                    },
                ))
                .with_aggregates(options.aggregates)
                .with_order_plugins(options.order_by.clone()),
        );

    for resource in model.resources.iter().filter(|r| r.behavior.select) {
        match &resource.polymorphic {
            Some(polymorphic) if polymorphic.mode == PolymorphicMode::Union => {
                enums.push(types::union_type_enum(resource, polymorphic));
                interfaces.push(types::interface_type(
                    &model,
                    resource,
                    polymorphic,
                    &filters,
                ));
            }
            Some(polymorphic) => {
                interfaces.push(types::interface_type(
                    &model,
                    resource,
                    polymorphic,
                    &filters,
                ));
                // A relational interface's types are the object types of the tables they reference.
                if polymorphic.mode == PolymorphicMode::Single {
                    objects.extend(types::polymorphic_objects(
                        &model,
                        resource,
                        polymorphic,
                        &filters,
                    ));
                }
            }
            None => {
                let mut object = types::object_type(&model, resource, &filters);
                for field in plugin_fields
                    .remove(&resource.type_name)
                    .unwrap_or_default()
                {
                    plugin_extensions = true;
                    object = object.field(field);
                }
                objects.push(object);
            }
        }
        objects.push(types::connection_type(resource, options.aggregates));
        if options.aggregates {
            objects.extend(types::aggregate_objects(&model, resource));
        }
        objects.push(types::edge_type(resource));
        objects.extend(types::many_to_many_types(&model, resource, &filters));
        let limits = if options.reasonable_limits {
            Some(selection::PageLimits::of(resource).map_err(SchemaError)?)
        } else {
            None
        };
        query = query.field(all_rows_field(resource, filters.clone(), &model, limits));
        // As in PostGraphile, a polymorphic table is looked up by node ID only.
        if resource.polymorphic.is_none() {
            for field in lookup_fields(&model, resource) {
                query = query.field(field);
            }
        }
    }

    for function in model.functions.iter().filter(|f| {
        f.computed_on.is_none() && f.volatility != Volatility::Volatile && f.behavior.select
    }) {
        let limits = match &function.return_codec {
            Codec::Composite(table) if options.reasonable_limits && function.returns_set => model
                .resource(&function.schema, table)
                .map(|r| selection::PageLimits::of(r).map_err(SchemaError))
                .transpose()?,
            _ => None,
        };
        query = query.field(function_field(&model, function, limits, &filters));
    }

    let mut plugin_names = std::collections::HashSet::new();
    for plugin in &options.plugins {
        if !plugin_names.insert(plugin.name()) {
            return Err(SchemaError(format!(
                "plugin `{}` is registered more than once",
                plugin.name()
            )));
        }
    }
    for plugin in &options.plugins {
        for field in plugin.query_fields(&model) {
            plugin_extensions = true;
            query = query.field(field);
        }
    }

    let mut mutation_fields = Vec::new();
    let mut mutation_inputs = Vec::new();
    let mut mutation_payloads = Vec::new();
    for function in model.functions.iter().filter(|f| {
        f.computed_on.is_none() && f.volatility == Volatility::Volatile && f.behavior.select
    }) {
        let (field, input, payload) = function_mutation(&model, function);
        mutation_fields.push(field);
        mutation_inputs.push(input);
        mutation_payloads.push(payload);
    }
    let uploads = options.uploads || options.upload_store.is_some();
    let stored_uploads = options.upload_store.is_some();
    let bulk_mutations = options.bulk_mutations;
    for resource in model
        .resources
        .iter()
        .filter(|r| r.behavior.select && r.polymorphic.is_none())
    {
        let mutation_options = mutations::MutationOptions {
            uploads: stored_uploads,
            bulk: bulk_mutations,
            conditions: filters.resource_input(&model, resource).is_some(),
        };
        let parts = mutations::resource_mutations(&model, resource, mutation_options);
        mutation_fields.extend(parts.fields);
        mutation_inputs.extend(parts.inputs);
        mutation_payloads.extend(parts.payloads);
    }
    for plugin in &options.plugins {
        let fields = plugin.mutation_fields(&model);
        plugin_extensions |= !fields.is_empty();
        mutation_fields.extend(fields);
    }
    let mutation_name: Option<&str> = (!mutation_fields.is_empty()).then_some("Mutation");
    let mut mutation = Object::new("Mutation");
    for field in mutation_fields {
        mutation = mutation.field(field);
    }

    let mut extra_types = Vec::new();
    for plugin in &options.plugins {
        extra_types.extend(plugin.types(&model));
    }
    // A plugin type registered under a generated object's name replaces it, with its own resolvers.
    let replaced_types: Vec<String> = extra_types
        .iter()
        .filter_map(|ty| match ty {
            Type::Object(object) => Some(object.type_name().to_owned()),
            Type::Interface(interface) => Some(interface.type_name().to_owned()),
            Type::Union(union) => Some(union.type_name().to_owned()),
            _ => None,
        })
        .collect();

    let subscription_fields: Vec<SubscriptionField> = if options.subscriptions.is_some() {
        options
            .plugins
            .iter()
            .flat_map(|plugin| plugin.subscription_fields(&model))
            .collect()
    } else {
        Vec::new()
    };
    let subscription_name = (!subscription_fields.is_empty()).then_some("Subscription");
    // Plugin types and fields may name any scalar, so a schema with them keeps every scalar.
    plugin_extensions |= !extra_types.is_empty() || subscription_name.is_some();
    let mut builder = Schema::build("Query", mutation_name, subscription_name)
        .data(model.clone())
        .data(filters.clone())
        .register(query)
        .register(types::page_info_type())
        .register(node_interface());
    let filtered_ranges = if options.filter.enabled {
        filters.range_scalars(&model)
    } else {
        Vec::new()
    };
    for input in types::range_input_objects(&model, &filtered_ranges) {
        builder = builder.register(input);
    }
    for resource in model.resources.iter().filter(|r| r.behavior.select) {
        if let Some(input) = filter::condition_input(&model, resource) {
            builder = builder.register(input);
        }
    }
    for ty in extra_types {
        builder = builder.register(ty);
    }
    if uploads {
        builder = builder.data(UploadLimit(
            options.max_upload_bytes.unwrap_or(DEFAULT_MAX_UPLOAD_BYTES),
        ));
    }
    if let Some(store) = &options.upload_store {
        builder = builder.data(uploads::UploadStoreData(store.clone()));
    }
    if let Some(events) = &options.subscriptions {
        builder = builder.data(events.clone());
        // Subscription resolvers read the model to check each change with `change_is_visible`.
        builder = builder.data(model.clone());
    }
    if subscription_name.is_some() {
        let mut subscription = Subscription::new("Subscription");
        for field in subscription_fields {
            subscription = subscription.field(field);
        }
        builder = builder.register(subscription);
    }
    if mutation_name.is_some() {
        builder = builder.register(mutation);
    }
    for input in mutation_inputs {
        builder = builder.register(input);
    }
    for payload in mutation_payloads {
        builder = builder.register(payload);
    }
    for input in filters.scalar_inputs(&model) {
        builder = builder.register(input);
    }
    if options.bulk_mutations {
        builder = builder.register(mutations::conflict_behavior_enum());
    }
    let mut having_filters = std::collections::BTreeSet::new();
    for resource in model.resources.iter().filter(|r| r.behavior.select) {
        if let Some(input) = filters.resource_input(&model, resource) {
            builder = builder.register(input);
        }
        for input in filters.relation_inputs(&model, resource) {
            builder = builder.register(input);
        }
        for input in filters.aggregate_inputs(&model, resource) {
            builder = builder.register(input);
        }
        order::check_plugin_values(&model, resource, &filters).map_err(SchemaError)?;
        if let Some(en) = order::order_enum(&model, resource, &filters) {
            builder = builder.register(en);
        }
        if options.aggregates
            && let Some(en) = aggregates::group_enum(resource)
        {
            builder = builder.register(en);
            for input in aggregates::having_inputs(&model, resource, &mut having_filters) {
                builder = builder.register(input);
            }
        }
    }
    for input in aggregates::having_filter_inputs(&having_filters) {
        builder = builder.register(input);
    }
    objects.extend(types::range_objects(&model));
    objects.extend(spatial::objects(&model));
    interfaces.extend(spatial::interfaces(&model));
    let (composite_objects, composite_inputs) = types::composite_types(&model);
    objects.extend(composite_objects);
    for input in composite_inputs {
        builder = builder.register(input);
    }
    for object in objects {
        builder = builder.register(object);
    }
    for interface in interfaces {
        builder = builder.register(interface);
    }
    for en in enums {
        builder = builder.register(en);
    }
    for union in &model.unions {
        if let Some(union) = types::union_type(&model, union) {
            builder = builder.register(union);
        }
    }
    if model.resources.iter().any(|r| r.archive.is_some()) {
        builder = builder.register(include_archived_enum());
    }
    let scalars = types::ScalarUse {
        all: plugin_extensions,
        filters: filters.value_scalars(&model),
        aggregates: options.aggregates,
        // A multipart request fills a `bytea` input from an `Upload` variable, with or without a store.
        uploads: uploads
            && (stored_uploads
                || model.resources.iter().any(|r| {
                    r.behavior.select
                        && r.polymorphic.is_none()
                        && (r.behavior.insert || r.behavior.update)
                        && r.fields.iter().any(|f| f.pg_type == "bytea")
                })),
    };
    for scalar in types::custom_scalars(&model, scalars) {
        builder = builder.register(scalar);
    }
    for en in types::enum_types(&model) {
        builder = builder.register(en);
    }
    if let Some(depth) = options.max_depth {
        builder = builder.limit_depth(depth);
    }
    if let Some(complexity) = options.max_complexity {
        builder = builder.limit_complexity(complexity);
    }
    let mut projections = recording.finish();
    for name in &replaced_types {
        projections.remove(name);
    }
    if let Some(rate_limits) = &options.rate_limits {
        let rules = rate_limits::rule_set(&model, rate_limits).map_err(SchemaError)?;
        builder = builder.extension(rate_limits::RateLimitsFactory {
            rules: Arc::new(rules),
        });
    } else {
        // Rate limits apply per field, so the fast path, which skips fields, is off with them.
        builder = builder.extension(fast::FastPathFactory {
            projections: Arc::new(projections),
        });
    }
    if options.disable_introspection {
        builder = builder.disable_introspection();
    }
    builder.finish()
}

/// The `IncludeArchivedOption` enum behind `includeArchived` on tables with an archive column, as
/// `@graphile-contrib/pg-omit-archived` declares it.
fn include_archived_enum() -> Enum {
    Enum::new("IncludeArchivedOption")
        .description("Indicates whether archived items should be included in the results or not.")
        .item(EnumItem::new("NO").description("Exclude archived items."))
        .item(EnumItem::new("YES").description("Include archived items."))
        .item(
            EnumItem::new("EXCLUSIVELY")
                .description("Only include archived items (i.e. exclude non-archived items)."),
        )
        // Only root connections take the argument, and they have no parent, so this is `NO`.
        .item(EnumItem::new("INHERIT").description(
            "If there is a parent GraphQL record and it is archived then this is equivalent to YES, in all other cases this is equivalent to NO.",
        ))
}

/// Names of the fields a table's object type declares, so plugin fields can be checked for clashes.
fn type_field_names(resource: &ModelResource) -> std::collections::HashSet<String> {
    std::iter::once("id".to_owned())
        .chain(resource.fields.iter().map(|f| f.name.clone()))
        .chain(resource.relations.iter().map(|r| r.field_name.clone()))
        .chain(resource.union_refs.iter().map(|u| u.field_name.clone()))
        .chain(resource.computed.iter().map(|f| f.field_name.clone()))
        .collect()
}
