//! Completes lists of rows without async-graphql's field-by-field execution.
//!
//! A query's rows arrive as one JSON value already shaped like the response: each object is keyed
//! by the response keys of its selection. async-graphql still resolves every field of every row,
//! with a future, a context and a hashed insert each, which dominates large pages. For a list
//! field whose selection only reads fields that [`project`](crate::types::project) resolves, the
//! value is completed here in one pass instead.
//!
//! The [`FastPath`] extension marks such a field before it is resolved. Its resolver then
//! completes the list and returns an empty one, which async-graphql resolves at no cost, and the
//! extension swaps the completed list in. Anything the pass does not handle (directives, type
//! conditions on other types, fields of interfaces, unions or plugins, a null in a non-null
//! position) leaves the field to async-graphql, so errors and their paths are unchanged.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_graphql::dynamic::{FieldValue, ResolverContext, TypeRef};
use async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextPrepareRequest, NextResolve, ResolveInfo,
};
use async_graphql::indexmap::IndexMap;
use async_graphql::parser::types::{FragmentDefinition, Selection, SelectionSet};
use async_graphql::{Name, Positioned, Request, ServerResult, Value};

/// The fields resolved by reading their response key from the parent row, by object type.
#[derive(Debug, Default)]
pub(crate) struct Projections {
    objects: HashMap<String, HashMap<String, TypeRef>>,
}

impl Projections {
    /// Forgets `object`, for a type a plugin registers in place of the generated one.
    pub(crate) fn remove(&mut self, object: &str) {
        self.objects.remove(object);
    }

    fn field(&self, object: &str, field: &str) -> Option<&TypeRef> {
        self.objects.get(object)?.get(field)
    }
}

thread_local! {
    static RECORDING: RefCell<Option<Projections>> = const { RefCell::new(None) };
}

/// Collects the projected fields that the schema build declares on this thread.
pub(crate) struct Recording;

impl Recording {
    pub(crate) fn start() -> Self {
        RECORDING.with(|r| *r.borrow_mut() = Some(Projections::default()));
        Recording
    }

    pub(crate) fn finish(self) -> Projections {
        RECORDING
            .with(|r| r.borrow_mut().take())
            .unwrap_or_default()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        RECORDING.with(|r| r.borrow_mut().take());
    }
}

/// Records that `field` of `object` is a projection of type `ty`.
pub(crate) fn record(object: &str, field: &str, ty: &TypeRef) {
    RECORDING.with(|r| {
        if let Some(projections) = r.borrow_mut().as_mut() {
            projections
                .objects
                .entry(object.to_owned())
                .or_default()
                .insert(field.to_owned(), ty.clone());
        }
    });
}

pub(crate) struct FastPathFactory {
    pub(crate) projections: Arc<Projections>,
}

impl ExtensionFactory for FastPathFactory {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(FastPath {
            state: Arc::new(State {
                projections: self.projections.clone(),
                slots: Mutex::new(Vec::new()),
            }),
        })
    }
}

/// A request's fields being completed, keyed by the address of their path node, which the
/// extension and the resolver of one field share.
pub(crate) struct State {
    projections: Arc<Projections>,
    slots: Mutex<Vec<(usize, Slot)>>,
}

enum Slot {
    /// The field may be completed here. Its declared type.
    Marked(TypeRef),
    /// The completed value.
    Done(Value),
}

impl State {
    fn take(&self, key: usize) -> Option<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let index = slots.iter().position(|(k, _)| *k == key)?;
        Some(slots.swap_remove(index).1)
    }

    fn put(&self, key: usize, slot: Slot) {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((key, slot));
    }
}

struct FastPath {
    state: Arc<State>,
}

#[async_graphql::async_trait::async_trait]
impl Extension for FastPath {
    async fn prepare_request(
        &self,
        ctx: &ExtensionContext<'_>,
        request: Request,
        next: NextPrepareRequest<'_>,
    ) -> ServerResult<Request> {
        next.run(ctx, request.data(self.state.clone())).await
    }

    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        // List items report their list as the parent type, `[Post]`, and are left alone.
        let ty = match info.field.selection_set.node.items.is_empty()
            || info.parent_type.starts_with('[')
        {
            true => None,
            false => self.state.projections.field(info.parent_type, info.name),
        };
        let Some(ty) = ty.filter(|ty| is_list(ty)) else {
            return next.run(ctx, info).await;
        };
        let key = std::ptr::from_ref(info.path_node) as usize;
        self.state.put(key, Slot::Marked(ty.clone()));
        let result = next.run(ctx, info).await;
        match (result, self.state.take(key)) {
            (Ok(_), Some(Slot::Done(value))) => Ok(Some(value)),
            (result, _) => result,
        }
    }
}

fn is_list(ty: &TypeRef) -> bool {
    match ty {
        TypeRef::NonNull(inner) => is_list(inner),
        TypeRef::List(_) => true,
        TypeRef::Named(_) => false,
    }
}

/// Completes the list `value` of the field `ctx` resolves, if the extension marked the field and
/// the pass handles its selection and data. The completed list waits for the extension, and the
/// field resolves to an empty list meanwhile.
pub(crate) fn complete_list<'a>(
    ctx: &ResolverContext<'a>,
    value: &Value,
) -> Option<FieldValue<'a>> {
    if !matches!(value, Value::List(_)) {
        return None;
    }
    let key = std::ptr::from_ref(ctx.ctx.path_node.as_ref()?) as usize;
    let state = ctx.ctx.data_opt::<Arc<State>>()?;
    let Slot::Marked(ty) = state.take(key)? else {
        return None;
    };
    let env = Env {
        projections: &state.projections,
        fragments: &ctx.ctx.query_env.fragments,
    };
    let plan = plan(&env, &ty, &ctx.ctx.item.node.selection_set.node);
    let completed = complete(plan.ty, &plan.shape, value)?;
    state.put(key, Slot::Done(completed));
    Some(FieldValue::list(Vec::<FieldValue>::new()))
}

struct Env<'a> {
    projections: &'a Projections,
    fragments: &'a HashMap<Name, Positioned<FragmentDefinition>>,
}

/// How to complete the values of a field: its type, and the fields its selection reads. The
/// selection is resolved once per list rather than once per row.
struct Plan<'a> {
    ty: &'a TypeRef,
    shape: Shape<'a>,
}

enum Shape<'a> {
    /// A scalar, an enum or a JSON value, which serializes as it is.
    Leaf,
    Object {
        fields: Vec<PlannedField<'a>>,
        /// Two fields share a response key, so their values merge.
        repeated: bool,
    },
    /// A selection the pass does not handle. A null still completes.
    Unhandled,
}

struct PlannedField<'a> {
    key: Name,
    source: Source<'a>,
}

enum Source<'a> {
    TypeName(&'a str),
    Row(Plan<'a>),
}

fn plan<'a>(env: &Env<'a>, ty: &'a TypeRef, selection: &'a SelectionSet) -> Plan<'a> {
    let shape = if selection.items.is_empty() {
        Shape::Leaf
    } else {
        plan_object(env, named(ty), selection).unwrap_or(Shape::Unhandled)
    };
    Plan { ty, shape }
}

fn named(ty: &TypeRef) -> &str {
    match ty {
        TypeRef::NonNull(inner) | TypeRef::List(inner) => named(inner),
        TypeRef::Named(name) => name,
    }
}

fn plan_object<'a>(
    env: &Env<'a>,
    type_name: &'a str,
    selection: &'a SelectionSet,
) -> Option<Shape<'a>> {
    let types = env.projections.objects.get(type_name)?;
    let mut fields = Vec::with_capacity(selection.items.len());
    collect(env, type_name, types, selection, &mut fields)?;
    let mut keys = HashSet::with_capacity(fields.len());
    let repeated = !fields.iter().all(|field| keys.insert(field.key.as_str()));
    Some(Shape::Object { fields, repeated })
}

/// Adds the fields of `selection` to `out`, or returns `None` when the pass does not handle one.
fn collect<'a>(
    env: &Env<'a>,
    type_name: &'a str,
    types: &'a HashMap<String, TypeRef>,
    selection: &'a SelectionSet,
    out: &mut Vec<PlannedField<'a>>,
) -> Option<()> {
    for item in &selection.items {
        match &item.node {
            Selection::Field(field) => {
                let field = &field.node;
                if !field.directives.is_empty() {
                    return None;
                }
                let source = if field.name.node == "__typename" {
                    Source::TypeName(type_name)
                } else {
                    let ty = types.get(field.name.node.as_str())?;
                    Source::Row(plan(env, ty, &field.selection_set.node))
                };
                out.push(PlannedField {
                    key: field.response_key().node.clone(),
                    source,
                });
            }
            Selection::InlineFragment(fragment) => {
                let fragment = &fragment.node;
                let applies = fragment
                    .type_condition
                    .as_ref()
                    .is_none_or(|condition| condition.node.on.node == type_name);
                if !fragment.directives.is_empty() || !applies {
                    return None;
                }
                collect(env, type_name, types, &fragment.selection_set.node, out)?;
            }
            Selection::FragmentSpread(spread) => {
                if !spread.node.directives.is_empty() {
                    return None;
                }
                let fragment = &env.fragments.get(&spread.node.fragment_name.node)?.node;
                if fragment.type_condition.node.on.node != type_name {
                    return None;
                }
                collect(env, type_name, types, &fragment.selection_set.node, out)?;
            }
        }
    }
    Some(())
}

/// `value` completed as a `ty` with the selection of `shape`, as async-graphql would, or `None`
/// when the pass does not handle it.
fn complete(ty: &TypeRef, shape: &Shape<'_>, value: &Value) -> Option<Value> {
    match ty {
        TypeRef::NonNull(inner) => match value {
            Value::Null => None,
            _ => complete(inner, shape, value),
        },
        TypeRef::List(inner) => match value {
            Value::Null => Some(Value::Null),
            Value::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(complete(inner, shape, item)?);
                }
                Some(Value::List(out))
            }
            _ => None,
        },
        TypeRef::Named(_) => match (value, shape) {
            (Value::Null, _) => Some(Value::Null),
            (_, Shape::Leaf) => Some(value.clone()),
            (Value::Object(row), Shape::Object { fields, repeated }) => {
                if let Some(copied) = copy_row(row, fields) {
                    return Some(Value::Object(copied));
                }
                let mut out = IndexMap::with_capacity(fields.len());
                for (index, field) in fields.iter().enumerate() {
                    let value = match &field.source {
                        Source::TypeName(name) => Value::String((*name).to_owned()),
                        Source::Row(plan) => {
                            let value = column(row, index, &field.key).unwrap_or(&Value::Null);
                            complete(plan.ty, &plan.shape, value)?
                        }
                    };
                    if *repeated {
                        insert_value(&mut out, field.key.clone(), value);
                    } else {
                        out.insert(field.key.clone(), value);
                    }
                }
                Some(Value::Object(out))
            }
            _ => None,
        },
    }
}

/// A copy of `row` when it already is the completed object: it holds exactly the selected fields, in
/// order, and all of them are leaves. Copying the map whole does not hash its keys again.
fn copy_row(
    row: &IndexMap<Name, Value>,
    fields: &[PlannedField<'_>],
) -> Option<IndexMap<Name, Value>> {
    let complete = row.len() == fields.len()
        && row.iter().zip(fields).all(|((name, value), field)| {
            *name == field.key
                && match &field.source {
                    Source::Row(plan) => matches!(plan.shape, Shape::Leaf) && fits(plan.ty, value),
                    Source::TypeName(_) => false,
                }
        });
    complete.then(|| row.clone())
}

/// Whether the leaf `value` completes as `ty` unchanged, as [`complete`] would.
fn fits(ty: &TypeRef, value: &Value) -> bool {
    match (ty, value) {
        (TypeRef::NonNull(_), Value::Null) => false,
        (TypeRef::NonNull(inner), _) => fits(inner, value),
        (_, Value::Null) | (TypeRef::Named(_), _) => true,
        (TypeRef::List(inner), Value::List(items)) => items.iter().all(|item| fits(inner, item)),
        (TypeRef::List(_), _) => false,
    }
}

/// The value under `key`. Rows hold their keys in the order of the selection, so the entry at
/// `index` is usually the one, which saves hashing the key.
fn column<'v>(row: &'v IndexMap<Name, Value>, index: usize, key: &Name) -> Option<&'v Value> {
    match row.get_index(index) {
        Some((name, value)) if name == key => Some(value),
        _ => row.get(key),
    }
}

/// Adds a field to an object as async-graphql does: a repeated key merges objects and lists of
/// objects into the first value, and keeps the first value of anything else.
fn insert_value(target: &mut IndexMap<Name, Value>, name: Name, value: Value) {
    match target.get_mut(&name) {
        Some(Value::Object(target_map)) => {
            if let Value::Object(object) = value {
                for (key, value) in object {
                    insert_value(target_map, key, value);
                }
            }
        }
        Some(Value::List(target_list)) => {
            if let Value::List(list) = value {
                for (index, value) in list.into_iter().enumerate() {
                    if let (Some(Value::Object(target_map)), Value::Object(object)) =
                        (target_list.get_mut(index), value)
                    {
                        for (key, value) in object {
                            insert_value(target_map, key, value);
                        }
                    }
                }
            }
        }
        Some(_) => {}
        None => {
            target.insert(name, value);
        }
    }
}
