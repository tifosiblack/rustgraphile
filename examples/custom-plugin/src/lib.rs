//! Plugins written against rustgraphile's public API only. The crate depends on the library crates
//! the way an external user would, so it compiles only if the API it uses is exported.
//!
//! It shows the extension points:
//! - [`HideTable`], a model plugin that changes the model before the schema is built;
//! - [`ServerVersion`], a schema plugin that adds a root query field;
//! - [`Heartbeat`], a schema plugin that adds a new object type and a subscription;
//! - [`RowChanges`], a schema plugin that streams a table's row changes to subscribers;
//! - [`DifferentFrom`], a filter plugin that adds an operator to the filter inputs;
//! - [`regex_filter`] and [`divisible_by_filter`], filter operators written as SQL templates with the
//!   `SqlFilterPlugin` helper;
//! - [`custom_sorts`], `orderBy` values declared with the `CustomOrderBy` helper, and
//!   [`UnindexedColumnsOrder`], an `OrderByPlugin` written by hand;
//! - [`ListInflection`], a model plugin with its own naming scheme;
//! - [`ImageStore`] and [`ImageUploads`], an upload store that accepts images only, and the schema
//!   plugin that installs it.

mod filter;
mod inflection;
mod order_by;
mod uploads;

pub use filter::{divisible_by_filter, regex_filter};
pub use inflection::ListInflection;
pub use order_by::{UnindexedColumnsOrder, custom_sorts};
pub use uploads::{ImageStore, ImageUploads};

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_graphql::dynamic::{
    Field, FieldFuture, FieldValue, InputValue, Object, SubscriptionField, SubscriptionFieldFuture,
    Type, TypeRef,
};
use async_graphql::futures_util::stream;
use async_graphql::{Error, Value};
use rustgraphile_introspect::Resource;
use rustgraphile_model::{Behavior, Model, ModelPlugin, Scalar};
use rustgraphile_schema::filter::{FilterPlugin, Lowering, Operator, ValueType};
use rustgraphile_schema::sql::Op;
use rustgraphile_schema::{Database, Plugin, RowChange, change_is_visible};
use tokio::sync::broadcast;

/// Hides one table from the API by turning off its `select` behavior.
#[derive(Debug)]
pub struct HideTable(pub &'static str);

impl ModelPlugin for HideTable {
    fn name(&self) -> &'static str {
        "hide-table"
    }

    fn resource_behavior(&self, resource: &Resource, behavior: &mut Behavior) {
        if resource.name == self.0 {
            behavior.select = false;
        }
    }
}

/// Adds a `serverVersion` root field that returns a fixed string.
#[derive(Debug)]
pub struct ServerVersion(pub &'static str);

impl Plugin for ServerVersion {
    fn name(&self) -> &'static str {
        "server-version"
    }

    fn query_fields(&self, _model: &Model) -> Vec<Field> {
        let version = self.0;
        vec![Field::new(
            "serverVersion",
            TypeRef::named_nn(TypeRef::STRING),
            move |_| FieldFuture::new(async move { Ok(Some(FieldValue::value(version))) }),
        )]
    }
}

/// Adds a `Heartbeat` object type and a `heartbeat(intervalSeconds)` subscription that sends a
/// numbered tick every interval. The subscription needs `SchemaOptions::subscriptions`.
#[derive(Debug)]
pub struct Heartbeat;

impl Plugin for Heartbeat {
    fn name(&self) -> &'static str {
        "heartbeat"
    }

    fn types(&self, _model: &Model) -> Vec<Type> {
        let object = Object::new("Heartbeat")
            .field(parent_field("sequence", TypeRef::named_nn(TypeRef::INT)))
            .field(parent_field("atMillis", TypeRef::named_nn(TypeRef::INT)));
        vec![Type::Object(object)]
    }

    fn subscription_fields(&self, _model: &Model) -> Vec<SubscriptionField> {
        let heartbeat =
            SubscriptionField::new("heartbeat", TypeRef::named_nn("Heartbeat"), |ctx| {
                SubscriptionFieldFuture::new(async move {
                    let seconds = ctx.args.try_get("intervalSeconds")?.i64()?.max(1) as u64;
                    let ticks = stream::unfold(
                        (tokio::time::interval(Duration::from_secs(seconds)), 0_i64),
                        |(mut interval, sequence)| async move {
                            interval.tick().await;
                            let sequence = sequence + 1;
                            let item = Value::from_json(serde_json::json!({
                                "sequence": sequence,
                                "atMillis": now_millis(),
                            }))
                            .map(FieldValue::value)
                            .map_err(|err| Error::new(err.to_string()));
                            Some((item, (interval, sequence)))
                        },
                    );
                    Ok(ticks)
                })
            });
        vec![heartbeat.argument(
            InputValue::new("intervalSeconds", TypeRef::named(TypeRef::INT)).default_value(5),
        )]
    }
}

/// A field read from the parent object, which the subscription emits as JSON.
fn parent_field(name: &'static str, ty: TypeRef) -> Field {
    Field::new(name, ty, move |ctx| {
        FieldFuture::new(async move {
            let parent = ctx.parent_value.try_to_value()?;
            Ok(match parent {
                Value::Object(map) => map.get(name).cloned().map(FieldValue::value),
                _ => None,
            })
        })
    })
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Adds a `RowChangeEvent` type and a `rowChanged(table: String!)` subscription. It streams the
/// changes of one table, `schema.table` as in `public.users`, from the channel that
/// `SchemaOptions::subscriptions` sets up. Events carry primary keys only, not row data. A change is
/// sent only when the subscriber's role can see the row (see `change_is_visible`), so deletes are
/// never sent: the row is gone by the time the event arrives.
#[derive(Debug)]
pub struct RowChanges;

impl Plugin for RowChanges {
    fn name(&self) -> &'static str {
        "row-changes"
    }

    fn types(&self, _model: &Model) -> Vec<Type> {
        let object = Object::new("RowChangeEvent")
            .field(parent_field("table", TypeRef::named_nn(TypeRef::STRING)))
            .field(parent_field(
                "operation",
                TypeRef::named_nn(TypeRef::STRING),
            ))
            .field(parent_field("primaryKey", TypeRef::named("JSON")));
        vec![Type::Object(object)]
    }

    fn subscription_fields(&self, _model: &Model) -> Vec<SubscriptionField> {
        let row_changed =
            SubscriptionField::new("rowChanged", TypeRef::named_nn("RowChangeEvent"), |ctx| {
                SubscriptionFieldFuture::new(async move {
                    let table = ctx.args.try_get("table")?.string()?.to_owned();
                    let sender = ctx.data::<broadcast::Sender<RowChange>>()?;
                    let db = ctx.data::<Arc<dyn Database>>()?.clone();
                    let model = ctx.data::<Arc<Model>>()?.clone();
                    let events = sender.subscribe();
                    let changes =
                        stream::unfold((events, db, model), move |(mut events, db, model)| {
                            let table = table.clone();
                            async move {
                                loop {
                                    match events.recv().await {
                                        Ok(change) if change.table == table => {
                                            // A check that fails is treated as not visible, so the change is withheld.
                                            if !change_is_visible(db.as_ref(), &model, &change)
                                                .await
                                                .unwrap_or(false)
                                            {
                                                continue;
                                            }
                                            let item = Value::from_json(serde_json::json!({
                                                "table": change.table,
                                                "operation": change.operation,
                                                "primaryKey": change.primary_key,
                                            }))
                                            .map(FieldValue::value)
                                            .map_err(|err| Error::new(err.to_string()));
                                            return Some((item, (events, db, model)));
                                        }
                                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                                        Err(broadcast::error::RecvError::Closed) => return None,
                                    }
                                }
                            }
                        });
                    Ok(changes)
                })
            });
        vec![row_changed.argument(InputValue::new("table", TypeRef::named_nn(TypeRef::STRING)))]
    }
}

/// Adds `differentFrom` to the string and integer filter inputs, as an alias of `notEqualTo`.
#[derive(Debug)]
pub struct DifferentFrom;

impl FilterPlugin for DifferentFrom {
    fn name(&self) -> &'static str {
        "different-from"
    }

    fn operators(&self, scalar: Scalar) -> Vec<Operator> {
        match scalar {
            Scalar::String | Scalar::Int => vec![Operator {
                name: "differentFrom",
                value: ValueType::Scalar,
                lowering: Lowering::Compare(Op::NotEqual),
            }],
            _ => Vec::new(),
        }
    }
}
