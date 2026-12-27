//! Runs the read root fields of one request in one statement.
//!
//! Each batchable root resolver queues its planned query, yields once so that its sibling resolvers
//! can queue theirs, and then the first resolver to get there runs everything queued. One statement
//! gives every field the same snapshot. If that statement fails, each query runs on its own, so an
//! error stays on the field that caused it.

use std::sync::Mutex;

use async_graphql::Value;
use rustgraphile_sql::{DbError, ExecError, Query, combine_reads, execute_columns};
use tokio::sync::oneshot;

use crate::decode::Decoded;
use crate::{Database, run_read};

type Reply = oneshot::Sender<Result<Option<Value>, ExecError>>;

struct Pending {
    query: Query,
    reply: Reply,
}

/// The read root fields of one request that run together. Attach one to each request with
/// `Request::data`. Without one, every field runs its own statement.
#[derive(Default)]
pub struct QueryBatch {
    pending: Mutex<Vec<Pending>>,
}

impl QueryBatch {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Pending>> {
        self.pending.lock().unwrap_or_else(|err| err.into_inner())
    }
}

/// Runs `query` as part of `batch`, if there is one, and returns its result.
pub(crate) async fn run(
    batch: Option<&QueryBatch>,
    db: &dyn Database,
    query: Query,
) -> Result<Option<Value>, ExecError> {
    let Some(batch) = batch else {
        return run_read(db, &query).await;
    };
    let (reply, received) = oneshot::channel();
    batch.lock().push(Pending { query, reply });
    tokio::task::yield_now().await;
    let taken = std::mem::take(&mut *batch.lock());
    if !taken.is_empty() {
        execute_group(db, taken).await;
    }
    match received.await {
        Ok(result) => result,
        Err(_) => Err(ExecError::Db(DbError {
            message: "the batched statement did not complete".to_owned(),
            code: None,
            hint: None,
            constraint: None,
        })),
    }
}

async fn execute_group(db: &dyn Database, mut group: Vec<Pending>) {
    if group.len() == 1 {
        let Pending { query, reply } = group.remove(0);
        let _ = reply.send(run_read(db, &query).await);
        return;
    }
    // Identical queries have identical results in one snapshot, so each distinct query runs once.
    // A batch holds a few root fields, so a linear search beats hashing whole SQL strings.
    let mut distinct: Vec<Query> = Vec::new();
    let mut replies: Vec<Vec<Reply>> = Vec::new();
    for Pending { query, reply } in group {
        match distinct.iter().position(|q| q == &query) {
            Some(slot) => replies[slot].push(reply),
            None => {
                distinct.push(query);
                replies.push(vec![reply]);
            }
        }
    }
    let combined = combine_reads(&distinct);
    let outcome = guarded(db, BATCH_SAVEPOINT, async {
        let statement = db
            .prepare(&combined.sql)
            .await
            .map_err(|err| ExecError::Db(rustgraphile_sql::describe(&err)))?;
        execute_columns::<Decoded>(db.client(), &statement, &combined, distinct.len()).await
    })
    .await;
    match outcome {
        Ok(results) => {
            for (result, mut replies) in results.into_iter().zip(replies) {
                let result = result.map(|decoded| decoded.0);
                let last = replies.pop();
                for reply in replies {
                    let _ = reply.send(Ok(result.clone()));
                }
                if let Some(reply) = last {
                    let _ = reply.send(Ok(result));
                }
            }
        }
        // The combined statement failed, so each field runs alone to report its own error.
        Err(_) => {
            for (query, replies) in distinct.iter().zip(replies) {
                for reply in replies {
                    let result = guarded(db, FIELD_SAVEPOINT, run_read(db, query)).await;
                    let _ = reply.send(result);
                }
            }
        }
    }
}

const BATCH_SAVEPOINT: &str = "rustgraphile_batch";
const FIELD_SAVEPOINT: &str = "rustgraphile_field";

/// Runs one statement inside a savepoint when the request has a transaction. A failing statement
/// aborts the whole transaction otherwise, and the fallback statements after it would fail too.
/// Outside a transaction, the statement runs alone.
async fn guarded<T>(
    db: &dyn Database,
    savepoint: &str,
    run: impl Future<Output = Result<T, ExecError>>,
) -> Result<T, ExecError> {
    if !db.in_transaction() {
        return run.await;
    }
    // The statement is sent right behind the savepoint, without waiting for the reply to it. If the
    // savepoint is refused because there is no transaction after all, the statement runs alone.
    let savepoint_sql = format!("SAVEPOINT {savepoint}");
    let (saved, outcome) = tokio::join!(biased; db.client().batch_execute(&savepoint_sql), run);
    if saved.is_ok() {
        let finish = match &outcome {
            Ok(_) => format!("RELEASE SAVEPOINT {savepoint}"),
            Err(_) => format!("ROLLBACK TO SAVEPOINT {savepoint}"),
        };
        let _ = db.client().batch_execute(&finish).await;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use rustgraphile_sql::Param;
    use tokio_postgres::NoTls;

    use super::*;

    struct Db(tokio_postgres::Client);

    impl Database for Db {
        fn client(&self) -> &tokio_postgres::Client {
            &self.0
        }
    }

    async fn db() -> Db {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let (client, connection) = tokio_postgres::connect(&url, NoTls).await.expect("connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Db(client)
    }

    fn select(expression: &str) -> Query {
        Query {
            sql: format!("SELECT json_build_object('v', {expression}) AS \"result\""),
            params: Vec::<Param>::new(),
        }
    }

    #[tokio::test]
    async fn identical_queries_in_a_batch_each_get_the_result() {
        let db = db().await;
        let batch = QueryBatch::new();
        let (first, second, other) = tokio::join!(
            run(Some(&batch), &db, select("2 + 2")),
            run(Some(&batch), &db, select("2 + 2")),
            run(Some(&batch), &db, select("3")),
        );
        let expected = Some(async_graphql::value!({ "v": 4 }));
        assert_eq!(first.expect("first"), expected);
        assert_eq!(second.expect("second"), expected);
        assert_eq!(
            other.expect("other"),
            Some(async_graphql::value!({ "v": 3 }))
        );
    }

    #[tokio::test]
    async fn a_failing_query_in_a_batch_fails_only_its_own_result() {
        let db = db().await;
        let batch = QueryBatch::new();
        let (good, bad) = tokio::join!(
            run(Some(&batch), &db, select("1")),
            run(Some(&batch), &db, select("1 / 0")),
        );
        assert_eq!(
            good.expect("the good query succeeds"),
            Some(async_graphql::value!({ "v": 1 }))
        );
        assert!(bad.is_err(), "division by zero fails its own query");
    }

    #[tokio::test]
    async fn a_failing_query_in_a_batch_leaves_its_transaction_usable() {
        let db = db().await;
        db.client().batch_execute("BEGIN").await.expect("begin");
        let batch = QueryBatch::new();
        let (good, bad) = tokio::join!(
            run(Some(&batch), &db, select("1")),
            run(Some(&batch), &db, select("1 / 0")),
        );
        assert!(bad.is_err());
        assert_eq!(
            good.expect("the sibling still runs inside the transaction"),
            Some(async_graphql::value!({ "v": 1 }))
        );
        db.client()
            .batch_execute("ROLLBACK")
            .await
            .expect("rollback");
    }

    /// A connection that reports no open transaction.
    struct Plain(Db);

    impl Database for Plain {
        fn client(&self) -> &tokio_postgres::Client {
            self.0.client()
        }

        fn in_transaction(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn without_a_transaction_no_savepoint_is_sent() {
        let db = Plain(db().await);
        let batch = QueryBatch::new();
        let (good, bad) = tokio::join!(
            run(Some(&batch), &db, select("1")),
            run(Some(&batch), &db, select("1 / 0")),
        );
        assert!(good.is_ok());
        assert!(bad.is_err());

        // A savepoint would keep this transaction usable after the failure, so an aborted one shows
        // that none was sent.
        db.client().batch_execute("BEGIN").await.expect("begin");
        let batch = QueryBatch::new();
        let (first, second) = tokio::join!(
            run(Some(&batch), &db, select("1")),
            run(Some(&batch), &db, select("1 / 0")),
        );
        assert!(first.is_err() && second.is_err());
        db.client()
            .batch_execute("ROLLBACK")
            .await
            .expect("rollback");
    }
}
