//! PostGIS columns, typed and read by the `postgis` model plugin. They need the PostGIS fixture,
//! `fixtures/postgis.sql`. Set POSTGIS_DATABASE_URL to a database loaded with it (see
//! docker-compose.yml, port 55433); the tests are skipped when it is unset.

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::Schema;
use rustgraphile_introspect::{Introspection, connect, introspect};
use rustgraphile_model::{
    IndexPolicy, ModelPlugin, V5Inflector, build_with_plugins, prepare_introspection,
};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::{Value, json};

fn postgis_url() -> Option<String> {
    std::env::var("POSTGIS_DATABASE_URL").ok()
}

async fn introspect_public(url: &str) -> Introspection {
    let mut client = connect(url).await.expect("connect");
    introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect")
}

/// A client to the PostGIS fixture. Its connection runs in the background.
async fn client(url: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

struct TestDb(tokio_postgres::Client);

impl Database for TestDb {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }
}

/// Enables spatial typing, as the `postgis` built-in does.
#[derive(Debug)]
struct SpatialTypes;

impl ModelPlugin for SpatialTypes {
    fn name(&self) -> &'static str {
        "spatial-types"
    }

    fn spatial_types(&self) -> bool {
        true
    }
}

fn plugins(enabled: bool) -> Vec<Arc<dyn ModelPlugin>> {
    if enabled {
        vec![Arc::new(SpatialTypes)]
    } else {
        Vec::new()
    }
}

async fn schema(url: &str, enabled: bool) -> Schema {
    let mut intro = introspect_public(url).await;
    let plugins = plugins(enabled);
    prepare_introspection(&mut intro, &plugins);
    let model =
        build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &plugins).expect("model");
    build_schema(Arc::new(model), &SchemaOptions::default()).expect("schema")
}

async fn run(schema: &Schema, query: &str, db: Option<Arc<dyn Database>>) -> Value {
    let mut request = Request::new(query);
    if let Some(db) = db {
        request = request.data(db);
    }
    let response = schema.execute(request).await;
    assert!(response.errors.is_empty(), "errors: {:?}", response.errors);
    serde_json::to_value(&response.data).expect("json")
}

#[tokio::test]
async fn without_the_plugin_spatial_columns_are_text() {
    let Some(url) = postgis_url() else { return };
    let sdl = schema(&url, false).await.sdl();
    assert!(!sdl.contains("GeoJSON"));
    assert!(!sdl.contains("GeometryPoint"));
}

#[tokio::test]
async fn spatial_columns_are_typed_by_subtype_and_read_as_geojson() {
    let Some(url) = postgis_url() else { return };
    let sdl = schema(&url, true).await.sdl();
    assert!(sdl.contains("location: GeometryPoint"), "{sdl}");
    assert!(sdl.contains("elevated: GeometryPointZ"), "{sdl}");
    assert!(sdl.contains("spot: GeographyPoint"), "{sdl}");
    assert!(sdl.contains("shape: GeometryInterface"), "{sdl}");
    assert!(sdl.contains("scalar GeoJSON"), "{sdl}");
    assert!(sdl.contains("location: GeometryFilter"), "{sdl}");
    assert!(sdl.contains("spot: GeographyFilter"), "{sdl}");

    let schema = schema(&url, true).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client(&url).await));
    let data = run(
        &schema,
        r#"{ allPlaces(filter: { rowId: { equalTo: 1 } }) { nodes {
            location { srid geojson x y }
            elevated { geojson ... on GeometryPointZ { x y z } }
            spot { srid geojson ... on GeographyPoint { longitude latitude } }
            route { geojson ... on GeometryLineString { points { x y } } }
            area { ... on GeometryPolygon { exterior { points { x y } } interiors { points { x } } } }
            scene { ... on GeometryGeometryCollection { geometries { __typename } } }
        } } }"#,
        Some(db.clone()),
    )
    .await;
    let node = &data["allPlaces"]["nodes"][0];
    assert_eq!(node["location"]["srid"], json!(4326));
    assert_eq!(
        node["location"]["geojson"],
        json!({ "type": "Point", "coordinates": [8.5, 47.5] })
    );
    assert_eq!(node["location"]["x"], json!(8.5));
    assert_eq!(node["location"]["y"], json!(47.5));
    assert_eq!(node["elevated"]["z"], json!(3.0));
    assert_eq!(node["spot"]["longitude"], json!(-0.12));
    assert_eq!(node["spot"]["latitude"], json!(51.5));
    assert_eq!(
        node["route"]["points"],
        json!([{ "x": 0.0, "y": 0.0 }, { "x": 1.0, "y": 1.0 }, { "x": 2.0, "y": 0.0 }])
    );
    assert_eq!(
        node["area"]["exterior"]["points"].as_array().map(Vec::len),
        Some(5)
    );
    assert_eq!(node["area"]["interiors"][0]["points"][0]["x"], json!(1.0));
    assert_eq!(
        node["scene"]["geometries"],
        json!([{ "__typename": "GeometryPoint" }, { "__typename": "GeometryLineString" }])
    );

    let null_row = run(
        &schema,
        r#"{ allPlaces(filter: { rowId: { equalTo: 2 } }) { nodes { location { srid } shape { geojson } } } }"#,
        Some(db),
    )
    .await;
    assert_eq!(null_row["allPlaces"]["nodes"][0]["location"], Value::Null);
}

#[tokio::test]
async fn geojson_writes_are_stored_as_geometry() {
    let Some(url) = postgis_url() else { return };
    let schema = schema(&url, true).await;
    let client = client(&url).await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let created = run(
        &schema,
        r#"mutation { createPlace(input: { place: {
            rowId: 3, name: "Lab",
            location: { type: "Point", coordinates: [8.5, 47.5] },
            shape: { type: "LineString", coordinates: [[0, 0], [1, 1]] }
        } }) { place { location { srid x } shape { ... on GeometryLineString { points { y } } } } } }"#,
        Some(db.clone()),
    )
    .await;
    let place = &created["createPlace"]["place"];
    assert_eq!(place["location"]["srid"], json!(4326));
    assert_eq!(place["location"]["x"], json!(8.5));
    assert_eq!(place["shape"]["points"][1]["y"], json!(1.0));

    // `multi` is SRID 3857, so the GeoJSON (WGS 84) value is transformed into that SRID on write.
    let multi = run(
        &schema,
        r#"mutation { createPlace(input: { place: {
            rowId: 4, name: "Map",
            multi: { type: "MultiPolygon", coordinates: [[[[0, 0], [1, 0], [1, 1], [0, 0]]]] }
        } }) { place { multi { srid } } } }"#,
        Some(db.clone()),
    )
    .await;
    assert_eq!(multi["createPlace"]["place"]["multi"]["srid"], json!(3857));

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn spatial_columns_filter_by_geojson_relations() {
    let Some(url) = postgis_url() else { return };
    let schema = schema(&url, true).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client(&url).await));
    let square =
        r#"{ type: "Polygon", coordinates: [[[0, 0], [10, 0], [10, 50], [0, 50], [0, 0]]] }"#;

    let intersects = run(
        &schema,
        &format!(
            r#"{{ allPlaces(filter: {{ location: {{ intersects: {square} }} }}) {{ nodes {{ name }} }} }}"#
        ),
        Some(db.clone()),
    )
    .await;
    assert_eq!(
        intersects["allPlaces"]["nodes"],
        json!([{ "name": "Cafe" }])
    );

    let outside = run(
        &schema,
        r#"{ allPlaces(filter: { location: { within: { type: "Polygon", coordinates: [[[20, 20], [30, 20], [30, 30], [20, 20]]] } } }) { nodes { name } } }"#,
        Some(db.clone()),
    )
    .await;
    assert_eq!(outside["allPlaces"]["nodes"], json!([]));

    // `geography` takes the same GeoJSON; the Cafe's spot (-0.12, 51.5) is outside the square.
    let geography = run(
        &schema,
        &format!(
            r#"{{ allPlaces(filter: {{ spot: {{ intersects: {square} }} }}) {{ nodes {{ name }} }} }}"#
        ),
        Some(db.clone()),
    )
    .await;
    assert_eq!(geography["allPlaces"]["nodes"], json!([]));

    // `multi` is SRID 3857, whose triangle spans x 0..1000 metres. A GeoJSON point at (0.5, 0.2) degrees
    // is about (55660, 22260) metres, outside it, so it is only found when the value is transformed.
    let transformed = run(
        &schema,
        r#"{ allPlaces(filter: { multi: { intersects: { type: "Point", coordinates: [0.5, 0.2] } } }) { nodes { name } } }"#,
        Some(db),
    )
    .await;
    assert_eq!(transformed["allPlaces"]["nodes"], json!([]));
}

#[tokio::test]
async fn spatial_operators_and_geography_matches_find_rows() {
    let Some(url) = postgis_url() else { return };
    let schema = schema(&url, true).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client(&url).await));

    // `&&` and `=` are operators, qualified with the schema the column's type is written with.
    let bbox = run(
        &schema,
        r#"{ allPlaces(filter: { location: { bboxIntersects2D: { type: "Polygon", coordinates: [[[0, 0], [10, 0], [10, 50], [0, 50], [0, 0]]] } } }) { nodes { name } } }"#,
        Some(db.clone()),
    )
    .await;
    assert_eq!(bbox["allPlaces"]["nodes"], json!([{ "name": "Cafe" }]));

    let equal = run(
        &schema,
        r#"{ allPlaces(filter: { location: { exactlyEquals: { type: "Point", coordinates: [8.5, 47.5] } } }) { nodes { name } } }"#,
        Some(db.clone()),
    )
    .await;
    assert_eq!(equal["allPlaces"]["nodes"], json!([{ "name": "Cafe" }]));

    // The Cafe's `spot` is (-0.12, 51.5), inside this square, so a geography relation matches it.
    let geography = run(
        &schema,
        r#"{ allPlaces(filter: { spot: { coveredBy: { type: "Polygon", coordinates: [[[-1, 50], [0, 50], [0, 52], [-1, 52], [-1, 50]]] } } }) { nodes { name } } }"#,
        Some(db),
    )
    .await;
    assert_eq!(geography["allPlaces"]["nodes"], json!([{ "name": "Cafe" }]));
}
