use rustgraphile_introspect::{Introspection, connect, introspect};

/// Introspects the given schemas of the fixture database named by `DATABASE_URL`.
pub async fn introspect_schemas(schemas: &[&str]) -> Introspection {
    let url =
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set; see docker-compose.yml");
    let mut client = connect(&url).await.expect("connect");
    let schemas: Vec<String> = schemas.iter().map(|s| (*s).to_owned()).collect();
    introspect(&mut client, &schemas).await.expect("introspect")
}
