//! Descriptions of generated types and fields, worded as PostGraphile v5 words them, so that the
//! schema documents itself in GraphiQL. Each function takes the table's type name.

pub(crate) fn connection_type(type_name: &str) -> String {
    format!("A connection to a list of `{type_name}` values.")
}

pub(crate) fn connection_nodes(type_name: &str) -> String {
    format!("A list of `{type_name}` objects.")
}

pub(crate) fn connection_edges(type_name: &str) -> String {
    format!("A list of edges which contains the `{type_name}` and cursor to aid in pagination.")
}

pub(crate) const CONNECTION_PAGE_INFO: &str = "Information to aid in pagination.";

pub(crate) fn connection_total_count(type_name: &str) -> String {
    format!("The count of *all* `{type_name}` you could get from the connection.")
}

pub(crate) fn edge_type(type_name: &str) -> String {
    format!("A `{type_name}` edge in the connection.")
}

pub(crate) const EDGE_CURSOR: &str = "A cursor for use in pagination.";
pub(crate) fn edge_node(type_name: &str) -> String {
    format!("The `{type_name}` at the end of the edge.")
}

pub(crate) const CURSOR_SCALAR: &str =
    "A location in a connection that can be used for resuming pagination.";
pub(crate) const FILTER_ARG: &str =
    "A filter to be used in determining which values should be returned by the collection.";
pub(crate) const GEOJSON_SCALAR: &str = "The `GeoJSON` scalar type represents GeoJSON values as specified by [RFC 7946](https://tools.ietf.org/html/rfc7946).";
pub(crate) const TSVECTOR_SCALAR: &str = "A PostgreSQL full-text search document (`tsvector`). See https://www.postgresql.org/docs/current/datatype-textsearch.html";
pub(crate) const PAGE_INFO_TYPE: &str = "Information about pagination in a connection.";
pub(crate) const PAGE_INFO_HAS_NEXT: &str = "When paginating forwards, are there more items?";
pub(crate) const PAGE_INFO_HAS_PREVIOUS: &str = "When paginating backwards, are there more items?";
pub(crate) const PAGE_INFO_START_CURSOR: &str =
    "When paginating backwards, the cursor to continue.";
pub(crate) const PAGE_INFO_END_CURSOR: &str = "When paginating forwards, the cursor to continue.";

pub(crate) const CONDITION_ARG: &str =
    "A condition to be used in determining which values should be returned by the collection.";

pub(crate) const ARG_FIRST: &str = "Only read the first `n` values of the set.";
pub(crate) const ARG_LAST: &str = "Only read the last `n` values of the set.";
pub(crate) const ARG_OFFSET: &str = "Skip the first `n` values from our `after` cursor, an alternative to cursor based pagination. May not be used with `last`.";
pub(crate) const ARG_BEFORE: &str = "Read all values in the set before (above) this cursor.";
pub(crate) const ARG_AFTER: &str = "Read all values in the set after (below) this cursor.";

pub(crate) fn order_by_arg(type_name: &str) -> String {
    format!("The method to use when ordering `{type_name}`.")
}

pub(crate) fn order_enum(type_name: &str) -> String {
    format!("Methods to use when ordering `{type_name}`.")
}

pub(crate) const MUTATION_INPUT_ARG: &str = "The exclusive input argument for this mutation. An object type, make sure to see documentation for this object’s fields.";
pub(crate) const CLIENT_MUTATION_ID_INPUT: &str = "An arbitrary string value with no semantic meaning. Will be included in the payload verbatim. May be used to track mutations by the client.";
pub(crate) const CLIENT_MUTATION_ID_PAYLOAD: &str = "The exact same `clientMutationId` that was provided in the mutation input, unchanged and unused. May be used by a client to track mutations.";
pub(crate) const PAYLOAD_QUERY: &str =
    "Our root query field type. Allows us to run any query from our mutation payload.";

pub(crate) const NODE_ID: &str = "A globally unique identifier. Can be used in various places throughout the system to identify this single value.";

pub(crate) fn payload_edge(type_name: &str) -> String {
    format!("An edge for our `{type_name}`. May be used by Relay 1.")
}
