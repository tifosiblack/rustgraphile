//! Plugins add root fields to the generated schema.

#[allow(dead_code)]
mod common;

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::{Field, FieldFuture, FieldValue, TypeRef};
use common::introspect_schemas;
use rustgraphile_model::{Model, V5Inflector, build};
use rustgraphile_schema::{Plugin, SchemaOptions, build_schema};
use serde_json::json;

#[derive(Debug)]
struct ServerInfo;

impl Plugin for ServerInfo {
    fn name(&self) -> &'static str {
        "server-info"
    }

    fn query_fields(&self, _model: &Model) -> Vec<Field> {
        vec![Field::new(
            "serverInfo",
            TypeRef::named_nn(TypeRef::STRING),
            |_| FieldFuture::new(async { Ok(Some(FieldValue::value("rustgraphile"))) }),
        )]
    }
}

#[tokio::test]
async fn plugin_query_fields_are_exposed_and_resolve() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));

    let plain = build_schema(model.clone(), &SchemaOptions::default()).expect("schema");
    assert!(!plain.sdl().contains("serverInfo"));

    let options = SchemaOptions {
        plugins: vec![Arc::new(ServerInfo) as Arc<dyn Plugin>],
        ..SchemaOptions::default()
    };
    let extended = build_schema(model.clone(), &options);
    assert!(extended.is_ok());
    let twice = SchemaOptions {
        plugins: vec![
            Arc::new(ServerInfo) as Arc<dyn Plugin>,
            Arc::new(ServerInfo) as Arc<dyn Plugin>,
        ],
        ..SchemaOptions::default()
    };
    assert!(build_schema(model.clone(), &twice).is_err());
    let extended = extended.expect("schema");
    assert!(extended.sdl().contains("serverInfo: String!"));
    let response = extended.execute(Request::new("{ serverInfo }")).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        serde_json::to_value(&response.data).expect("json"),
        json!({ "serverInfo": "rustgraphile" })
    );
}

#[derive(Debug)]
struct ClashingFields;

impl Plugin for ClashingFields {
    fn name(&self) -> &'static str {
        "clashing-fields"
    }

    fn object_fields(
        &self,
        _model: &Model,
        resource: &rustgraphile_model::ModelResource,
    ) -> Vec<(String, Field)> {
        let clash = if resource.table == "users" {
            "username"
        } else {
            "headline"
        };
        let field = Field::new(clash, TypeRef::named(TypeRef::STRING), |_| {
            FieldFuture::new(async { Ok(None::<FieldValue>) })
        });
        vec![(clash.to_owned(), field)]
    }
}

#[tokio::test]
async fn plugin_fields_may_not_reuse_an_existing_field_name() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        plugins: vec![Arc::new(ClashingFields) as Arc<dyn Plugin>],
        ..SchemaOptions::default()
    };
    let err = build_schema(model, &options).expect_err("clash is rejected");
    assert!(err.0.contains("clashing-fields"), "{}", err.0);
}

#[tokio::test]
async fn pg_omit_archived_hides_archived_rows_unless_asked() {
    use common::{TestDb, client};
    use rustgraphile_model::{IndexPolicy, ModelPlugin, build_with_plugins};
    use rustgraphile_plugins::PgOmitArchived;
    use rustgraphile_schema::Database;

    let intro = introspect_schemas(&["public"]).await;
    let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(PgOmitArchived)];
    let model = Arc::new(
        build_with_plugins(&intro, &V5Inflector, IndexPolicy::Off, &plugins).expect("model"),
    );
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));

    let titles = |query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let response = schema.execute(Request::new(query).data(db)).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            serde_json::to_value(&response.data).expect("json")
        }
    };

    let default = titles("{ allArticles { totalCount nodes { title } } }").await;
    assert_eq!(default["allArticles"]["totalCount"], 1);
    assert_eq!(
        default["allArticles"]["nodes"],
        json!([{ "title": "Live" }])
    );

    let all = titles("{ allArticles(includeArchived: YES) { totalCount } }").await;
    assert_eq!(all["allArticles"]["totalCount"], 2);

    let archived =
        titles("{ allArticles(includeArchived: EXCLUSIVELY) { nodes { title } } }").await;
    assert_eq!(
        archived["allArticles"]["nodes"],
        json!([{ "title": "Old" }])
    );
}

#[tokio::test]
async fn simplify_inflection_names_follow_the_postgraphile_plugin() {
    use common::{TestDb, client};
    use rustgraphile_model::{IndexPolicy, ModelPlugin, build_with_plugins};
    use rustgraphile_plugins::SimplifyInflection;
    use rustgraphile_schema::Database;

    let intro = introspect_schemas(&["public"]).await;
    let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(SimplifyInflection)];
    let model = Arc::new(
        build_with_plugins(&intro, &V5Inflector, IndexPolicy::Off, &plugins).expect("model"),
    );
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));
    let run = |query: String| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let response = schema.execute(Request::new(query).data(db)).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            serde_json::to_value(&response.data).expect("json")
        }
    };

    let data = run("{ user(rowId: 1) { id username profile { userId } \
                    authoredPosts(first: 1) { totalCount nodes { authorId author { username } } } } }"
        .to_owned())
    .await;
    let user = &data["user"];
    assert_eq!(user["authoredPosts"]["totalCount"], 2);
    assert_eq!(user["authoredPosts"]["nodes"][0]["authorId"], 1);
    assert_eq!(
        user["authoredPosts"]["nodes"][0]["author"]["username"],
        "ada"
    );

    let id = user["id"].as_str().expect("node id");
    let by_id = run(format!(r#"{{ userById(id: "{id}") {{ username }} }}"#)).await;
    assert_eq!(by_id["userById"]["username"], "ada");

    let updated = run(format!(
        r#"mutation {{
            a: updateUser(input: {{ rowId: 1, patch: {{ username: "ada2" }} }}) {{ user {{ username }} }}
            b: updateUserById(input: {{ id: "{id}", patch: {{ username: "ada3" }} }}) {{ user {{ username }} }}
        }}"#
    ))
    .await;
    assert_eq!(updated["a"]["user"]["username"], "ada2");
    assert_eq!(updated["b"]["user"]["username"], "ada3");
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn schema_switches_are_plugins_that_configure_the_options() {
    use rustgraphile_plugins::{ConnectionFilter, PgAggregates, Uploads};
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));

    let off = SchemaOptions {
        aggregates: false,
        bulk_mutations: false,
        reasonable_limits: false,
        rate_limits: None,
        filter: rustgraphile_schema::filter::FilterConfig {
            enabled: false,
            ..Default::default()
        },
        ..SchemaOptions::default()
    };
    let without = build_schema(model.clone(), &off).expect("schema");
    assert!(!without.sdl().contains("aggregates"));
    assert!(!without.sdl().contains("filter: "));
    assert!(!without.sdl().contains("scalar Upload"));

    let mut on = off.clone();
    on.apply(Arc::new(PgAggregates));
    on.apply(Arc::new(ConnectionFilter::default()));
    on.apply(Arc::new(Uploads));
    assert!(on.plugins.len() == 3);
    let with = build_schema(model, &on).expect("schema");
    assert!(with.sdl().contains("aggregates"));
    assert!(with.sdl().contains("filter: "));
    assert!(with.sdl().contains("scalar Upload"));
}

#[tokio::test]
async fn fulltext_filter_searches_tsvector_columns_and_compare_helpers_add_operators() {
    use common::{TestDb, client};
    use rustgraphile_model::Scalar;
    use rustgraphile_plugins::FullTextFilter;
    use rustgraphile_schema::Database;
    use rustgraphile_schema::filter::CompareFilterPlugin;
    use rustgraphile_schema::sql::Op;

    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let mut options = SchemaOptions::default();
    options.apply(Arc::new(FullTextFilter));
    options
        .filter
        .plugins
        .push(Arc::new(CompareFilterPlugin::new(
            "different-from",
            &[Scalar::String],
            &[("differentFrom", Op::NotEqual)],
        )));
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let run = |query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let response = schema.execute(Request::new(query).data(db)).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            response.data.into_json().expect("json")
        }
    };
    let titles = |data: &serde_json::Value, field: &str| -> Vec<String> {
        let mut titles: Vec<String> = data[field]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| n["title"].as_str().expect("title").to_owned())
            .collect();
        titles.sort();
        titles
    };

    let rust =
        run(r#"{ allDocuments(filter: { search: { matches: "rust" } }) { nodes { title } } }"#)
            .await;
    assert_eq!(titles(&rust, "allDocuments"), ["Rust book", "Systems"]);
    let without_systems = run(
        r#"{ allDocuments(filter: { search: { matches: "rust -systems" } }) { nodes { title } } }"#,
    )
    .await;
    assert_eq!(titles(&without_systems, "allDocuments"), ["Rust book"]);
    // websearch syntax never raises on user input, even with an unclosed quote.
    run(r#"{ allDocuments(filter: { search: { matches: "\"unclosed" } }) { nodes { title } } }"#)
        .await;

    let total = run("{ allUsers { totalCount } }").await["allUsers"]["totalCount"]
        .as_i64()
        .expect("total");
    let different = run(r#"{ allUsers(filter: { username: { differentFrom: "ada" } }) { totalCount nodes { username } } }"#).await;
    assert_eq!(
        different["allUsers"]["totalCount"].as_i64().expect("count"),
        total - 1
    );
    assert!(
        different["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .all(|n| n["username"] != "ada")
    );
}

#[tokio::test]
async fn filter_plugins_added_before_the_filter_switch_are_kept() {
    use rustgraphile_plugins::{ConnectionFilter, FullTextFilter};
    let mut options = SchemaOptions::default();
    options.apply(Arc::new(FullTextFilter));
    options.apply(Arc::new(ConnectionFilter::default()));
    assert!(
        options
            .filter
            .plugins
            .iter()
            .any(|p| p.name() == "fulltext")
    );
    assert!(options.filter.enabled);
}

#[tokio::test]
async fn aggregates_filter_to_many_relations_and_many_to_many_connections() {
    use common::{TestDb, client};
    use rustgraphile_model::{IndexPolicy, ManyToMany, ModelPlugin, build_with_plugins};
    use rustgraphile_schema::Database;

    let intro = introspect_schemas(&["public"]).await;
    let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(ManyToMany)];
    let model = Arc::new(
        build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &plugins).expect("model"),
    );
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let sdl = schema.sdl();
    assert!(sdl.contains("aggregates: PostAggregatesFilter"), "{sdl}");
    assert!(sdl.contains("input PostAverageAggregateFilter"));
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let run = |query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let response = schema.execute(Request::new(query).data(db)).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            serde_json::to_value(&response.data).expect("json")
        }
    };
    let ids = |data: &serde_json::Value| data["allUsers"]["nodes"].clone();

    // Ada wrote posts 1 and 2, Linus post 3, Grace post 4.
    let sum = run(
        r#"{ allUsers(orderBy: ROW_ID_ASC, filter: { postsByAuthorId: { aggregates: { sum: { rowId: { greaterThan: "3" } } } } }) { nodes { rowId } } }"#,
    )
    .await;
    assert_eq!(ids(&sum), json!([{ "rowId": 3 }]));

    // `filter` narrows the aggregated rows; over none, `sum` is 0 and `min` is null.
    let empty = run(
        r#"{ allUsers(orderBy: ROW_ID_ASC, filter: { postsByAuthorId: { aggregates: { filter: { rowId: { greaterThan: 10 } }, sum: { rowId: { equalTo: "0" } }, min: { rowId: { isNull: true } } } } }) { nodes { rowId } } }"#,
    )
    .await;
    assert_eq!(
        ids(&empty),
        json!([{ "rowId": 1 }, { "rowId": 2 }, { "rowId": 3 }])
    );

    let negated = run(
        "{ allUsers(orderBy: ROW_ID_ASC, filter: { not: { postsByAuthorId: { aggregates: { min: { rowId: { equalTo: 1 } } } } } }) { nodes { rowId } } }",
    )
    .await;
    assert_eq!(ids(&negated), json!([{ "rowId": 2 }, { "rowId": 3 }]));

    // `tooling` tags posts 1 (Ada) and 3 (Linus).
    let tags = run(
        r#"{ allTags(orderBy: ROW_ID_ASC) { nodes { postsByPostTagTagIdAndPostId(filter: { rowId: { greaterThan: 1 } }) { aggregates { sum { rowId } } groupedAggregates(groupBy: [AUTHOR_ID], having: { sum: { rowId: { greaterThan: 2 } } }) { keys } } } } }"#,
    )
    .await;
    assert_eq!(
        tags["allTags"]["nodes"],
        json!([
            { "postsByPostTagTagIdAndPostId": { "aggregates": { "sum": { "rowId": "0" } }, "groupedAggregates": [] } },
            { "postsByPostTagTagIdAndPostId": { "aggregates": { "sum": { "rowId": "3" } }, "groupedAggregates": [{ "keys": ["2"] }] } },
        ])
    );
}

#[tokio::test]
async fn aggregate_behaviors_switch_parts_of_the_aggregates_off() {
    use common::{TestDb, client};
    use rustgraphile_introspect::Constraint;
    use rustgraphile_introspect::tags::parse_comment;
    use rustgraphile_schema::Database;

    let mut intro = introspect_schemas(&["public"]).await;
    let tags = |comment: &str| parse_comment(Some(comment)).tags;
    let posts = intro
        .resources
        .iter_mut()
        .find(|r| r.schema == "public" && r.name == "posts")
        .expect("posts");
    posts.tags = tags("@behavior -min:resource:aggregates -having");
    for attribute in &mut posts.attributes {
        match attribute.name.as_str() {
            "title" => attribute.tags = tags("@name headline\n@behavior +orderBy"),
            "author_id" => attribute.tags = tags("@behavior -sum:attribute:aggregate:filterBy"),
            _ => {}
        }
    }
    for constraint in &mut posts.constraints {
        if let Constraint::ForeignKey { tags: fk_tags, .. } = constraint {
            *fk_tags = tags("@backwardBehavior -sum:manyRelation:aggregates:orderBy");
        }
    }
    intro
        .resources
        .iter_mut()
        .find(|r| r.schema == "public" && r.name == "tags")
        .expect("tags")
        .tags = tags("@aggregates off");

    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let sdl = schema.sdl();
    let block = |head: &str| {
        let start = sdl.find(head).unwrap_or_else(|| panic!("{head} in {sdl}"));
        let end = start + sdl[start..].find('}').expect("block end");
        sdl[start..end].to_owned()
    };

    // `-min:resource:aggregates` drops `min`; the other functions stay.
    let aggregates = block("type PostAggregates {");
    assert!(aggregates.contains("max:") && !aggregates.contains("min:"));
    assert!(!sdl.contains("type PostMinAggregates"));
    // `+orderBy` lets an unindexed column be grouped (and sorted) by; `-having` drops `having`.
    let group_by = block("enum PostGroupBy {");
    assert!(group_by.contains("HEADLINE") && group_by.contains("AUTHOR_ID"));
    assert!(block("enum PostOrderBy {").contains("HEADLINE_ASC"));
    assert!(!sdl.contains(" PostHavingInput"));
    // `-sum:attribute:aggregate:filterBy` on a column leaves it out of `sum` filters only.
    assert!(!block("input PostSumAggregateFilter {").contains("authorId"));
    assert!(block("input PostMaxAggregateFilter {").contains("authorId"));
    // The foreign key's `@backwardBehavior` drops the related `sum` sorts only.
    let user_order = block("enum UserOrderBy {");
    assert!(user_order.contains("POSTS_BY_AUTHOR_ID_COUNT_ASC"));
    assert!(user_order.contains("POSTS_BY_AUTHOR_ID_MAX_ROW_ID_ASC"));
    assert!(!user_order.contains("POSTS_BY_AUTHOR_ID_SUM_ROW_ID_ASC"));
    // PostGraphile v4's `@aggregates off` still applies.
    assert!(!sdl.contains("type TagAggregates"));

    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(
            Request::new(
                "{ allPosts { groupedAggregates(groupBy: [HEADLINE]) { keys } nodes { headline } } }",
            )
            .data(db),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(&response.data).expect("json");
    let nodes = data["allPosts"]["nodes"].as_array().expect("nodes");
    let groups = data["allPosts"]["groupedAggregates"]
        .as_array()
        .expect("groups");
    assert!(!groups.is_empty() && groups.len() <= nodes.len());
}

#[tokio::test]
async fn computed_columns_take_arguments_and_group_having() {
    use common::{TestDb, client, compact};
    use rustgraphile_schema::Database;

    let setup = client().await;
    setup
        .batch_execute(
            "DROP SCHEMA IF EXISTS computed_args CASCADE;
             CREATE SCHEMA computed_args;
             SET search_path = computed_args;
             CREATE TABLE item (id serial PRIMARY KEY, category text NOT NULL, price int NOT NULL);
             CREATE INDEX ON item (category);
             CREATE FUNCTION item_total(i item) RETURNS int LANGUAGE sql STABLE AS $$ SELECT i.price $$;
             CREATE FUNCTION item_scaled(i item, factor int) RETURNS int
                 LANGUAGE sql STABLE AS $$ SELECT i.price * factor $$;
             CREATE FUNCTION item_shifted(i item, delta int DEFAULT 1) RETURNS int
                 LANGUAGE sql STABLE AS $$ SELECT i.price + delta $$;
             CREATE FUNCTION item_strict(i item, n int) RETURNS int
                 LANGUAGE sql STABLE STRICT AS $$ SELECT i.price + n $$;
             CREATE FUNCTION item_hidden(i item, k int) RETURNS int
                 LANGUAGE sql STABLE AS $$ SELECT k $$;
             COMMENT ON FUNCTION item_hidden(item, int) IS '@behavior -havingBy';
             CREATE FUNCTION item_siblings(i item, lim int) RETURNS SETOF item
                 LANGUAGE sql STABLE AS $$ SELECT * FROM computed_args.item s WHERE s.category = i.category ORDER BY s.id LIMIT lim $$;
             INSERT INTO item (category, price) VALUES ('a', 10), ('a', 20), ('b', 5), ('c', 100);",
        )
        .await
        .expect("create computed_args");
    let intro = introspect_schemas(&["computed_args"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let sdl = compact(&schema.sdl());
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let run = |query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let response = schema.execute(Request::new(query).data(db)).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            serde_json::to_value(&response.data).expect("json")
        }
    };
    let fields = run(
        "{ allItems(orderBy: PRIMARY_KEY_ASC, first: 2) { nodes { scaled(factor: 3) shifted s5: shifted(delta: 5) strict(n: 1) siblings(lim: 1) { nodes { rowId } } } } }",
    )
    .await;
    let grouped = run(
        r#"{ allItems { aggregates { sum { scaled(factor: 2) shifted } }
            byArgs: groupedAggregates(groupBy: CATEGORY, having: { sum: { scaled: { args: { factor: 2 }, filter: { greaterThan: 30 } } } }) { keys }
            byRow: groupedAggregates(groupBy: [CATEGORY], having: { max: { shifted: { filter: { lessThan: 10 } } } }) { keys } } }"#,
    )
    .await;
    let filtered = run(
        "{ allItems(orderBy: PRIMARY_KEY_ASC, filter: { or: [{ shifted: { greaterThan: 100 } }, { rowId: { in: 2 } }] }) { nodes { rowId } } }",
    )
    .await;
    setup
        .batch_execute("DROP SCHEMA computed_args CASCADE")
        .await
        .expect("drop computed_args");

    // Computed columns with arguments are fields of the row type, not root query fields; a STRICT
    // function's arguments without defaults are required.
    assert!(sdl.contains("scaled(factor: Int): Int"), "{sdl}");
    assert!(sdl.contains("strict(n: Int!): Int"));
    assert!(!sdl.contains("itemScaled"));
    // Only computed columns taking arguments get a `having` input, unless `-havingBy` says otherwise.
    assert!(sdl.contains("input ItemHavingSumItemScaledInput { args: ItemHavingSumItemScaledArgsInput! filter: HavingIntFilter! }"));
    assert!(sdl.contains("input ItemHavingSumItemShiftedInput { args: ItemHavingSumItemShiftedArgsInput filter: HavingIntFilter! }"));
    assert!(
        !sdl.contains("ItemHavingSumItemTotalInput")
            && !sdl.contains("ItemHavingSumItemHiddenInput")
    );
    // Filters only offer computed columns callable with the row alone. A single value stands for a
    // list, as `groupBy: CATEGORY` above and `in: 2` show.
    let filter = &sdl[sdl.find("input ItemFilter {").expect("ItemFilter")..];
    let filter = &filter[..filter.find('}').expect("end")];
    assert!(
        filter.contains("shifted:") && filter.contains("total:") && !filter.contains("scaled:")
    );

    assert_eq!(
        fields["allItems"]["nodes"],
        json!([
            { "scaled": 30, "shifted": 11, "s5": 15, "strict": 11, "siblings": { "nodes": [{ "rowId": 1 }] } },
            { "scaled": 60, "shifted": 21, "s5": 25, "strict": 21, "siblings": { "nodes": [{ "rowId": 1 }] } },
        ])
    );
    assert_eq!(
        grouped["allItems"]["aggregates"],
        json!({ "sum": { "scaled": "270", "shifted": "139" } })
    );
    let keys = |groups: &serde_json::Value| {
        let mut keys: Vec<String> = groups
            .as_array()
            .expect("groups")
            .iter()
            .map(|group| group["keys"][0].as_str().expect("key").to_owned())
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&grouped["allItems"]["byArgs"]), ["a", "c"]);
    assert_eq!(keys(&grouped["allItems"]["byRow"]), ["b"]);
    assert_eq!(
        filtered["allItems"]["nodes"],
        json!([{ "rowId": 2 }, { "rowId": 4 }])
    );
}

#[tokio::test]
async fn limit_order_and_bulk_plugins_switch_their_options_on() {
    use rustgraphile_plugins::{FancyMutations, PgOrderByRelated, RateLimits, ReasonableLimits};
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let mut options = SchemaOptions::default();
    let before = build_schema(model.clone(), &options).expect("schema").sdl();
    options.apply(Arc::new(PgOrderByRelated {
        column_aggregates: true,
        depth: 1,
    }));
    options.apply(Arc::new(FancyMutations));
    options.apply(Arc::new(ReasonableLimits));
    options.apply(Arc::new(RateLimits::default()));
    assert!(options.rate_limits.is_some());
    let after = build_schema(model, &options).expect("schema").sdl();
    for part in ["POSTS_BY_AUTHOR_ID__COUNT_ASC", "onConflict", "Max: 100."] {
        assert!(!before.contains(part), "`{part}` is on by default");
        assert!(after.contains(part), "`{part}` is missing");
    }
}
