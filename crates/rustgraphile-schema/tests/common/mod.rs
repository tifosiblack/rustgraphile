use rustgraphile_introspect::{Introspection, connect, introspect};
use rustgraphile_schema::Database;

/// Introspects the given schemas of the fixture database named by `DATABASE_URL`.
pub async fn introspect_schemas(schemas: &[&str]) -> Introspection {
    let url =
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set; see docker-compose.yml");
    let mut client = connect(&url).await.expect("connect");
    let schemas: Vec<String> = schemas.iter().map(|s| (*s).to_owned()).collect();
    introspect(&mut client, &schemas).await.expect("introspect")
}

/// A fresh client to the fixture database named by `DATABASE_URL`.
pub async fn client() -> tokio_postgres::Client {
    let url =
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set; see docker-compose.yml");
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

pub struct TestDb(pub tokio_postgres::Client);

impl Database for TestDb {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }
}

/// The SDL with its descriptions removed and whitespace collapsed, so a signature can be matched
/// on one line whether or not its arguments carry descriptions.
#[allow(dead_code)]
pub fn compact(sdl: &str) -> String {
    let mut bare = String::new();
    let mut rest = sdl;
    while let Some(start) = rest.find("\"\"\"") {
        bare.push_str(&rest[..start]);
        let after = &rest[start + 3..];
        rest = match after.find("\"\"\"") {
            Some(end) => &after[end + 3..],
            None => "",
        };
    }
    bare.push_str(rest);
    bare.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")")
}
