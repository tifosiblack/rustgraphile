//! Rate limits on root fields, connections, mutations and columns. Each rule counts a request
//! against a fixed window in a Postgres table, keyed by client IP or by user ID.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextResolve, ResolveInfo,
};
use async_graphql::{ErrorExtensionValues, ServerError, ServerResult, Value};
use rustgraphile_model::Model;

use crate::Database;

/// The budget of `max` requests per `duration_s` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub max: u32,
    pub duration_s: u32,
}

/// The default limits and the counter table. Tags add limits to tables and columns.
#[derive(Debug, Clone)]
pub struct RateLimitsOptions {
    /// The counter table. [`ensure_table`] creates it.
    pub table_name: String,
    /// Applied to every root field of an unauthenticated request, counted per client IP.
    pub unauthenticated: Option<Limit>,
    /// Applied to every root field of an authenticated request, counted per user ID.
    pub authenticated: Option<Limit>,
}

impl Default for RateLimitsOptions {
    fn default() -> Self {
        Self {
            table_name: "rate_limits".to_owned(),
            unauthenticated: Some(Limit {
                max: 60,
                duration_s: 60,
            }),
            authenticated: None,
        }
    }
}

/// Who sends a request. Attach one to every request with `Request::data`, since limits are keyed by
/// it. Each rule counts at most once per `ClientInfo`, so one request is one count per rule.
#[derive(Debug, Default)]
pub struct ClientInfo {
    pub ip: Option<String>,
    pub user_id: Option<String>,
    counted: Mutex<Vec<String>>,
}

impl ClientInfo {
    pub fn new(ip: Option<String>, user_id: Option<String>) -> Self {
        Self {
            ip,
            user_id,
            counted: Mutex::new(Vec::new()),
        }
    }

    /// Records `rule` as counted for this request. Returns false if it already was.
    fn first_time(&self, rule: &str) -> bool {
        match self.counted.lock() {
            Ok(mut counted) => {
                if counted.iter().any(|r| r == rule) {
                    false
                } else {
                    counted.push(rule.to_owned());
                    true
                }
            }
            Err(_) => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Authenticated,
    Unauthenticated,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Scope::Authenticated => "authenticated",
            Scope::Unauthenticated => "unauthenticated",
        }
    }
}

#[derive(Debug, Clone)]
struct Rule {
    /// Unique per rule and field, so one request counts it once.
    id: String,
    /// The field the limit applies to, e.g. `Query.allBooks`.
    label: String,
    scope: Scope,
    limit: Limit,
}

/// The rules of a schema, by the `(parent type, field)` they apply to.
#[derive(Debug)]
pub(crate) struct RuleSet {
    table: String,
    unauthenticated: Option<Limit>,
    authenticated: Option<Limit>,
    by_field: HashMap<(String, String), Vec<Rule>>,
}

/// Checks a table name, which is quoted into SQL.
pub fn check_table_name(name: &str) -> Result<(), String> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(format!(
            "rate limits table name `{name}` may only contain letters, digits and `_`"
        ))
    }
}

/// Creates the counter table if it is missing. Run it once before serving rate limited requests.
pub async fn ensure_table(client: &tokio_postgres::Client, table: &str) -> Result<(), String> {
    check_table_name(table)?;
    client
        .batch_execute(&format!(
            "CREATE UNLOGGED TABLE IF NOT EXISTS \"{table}\" (\
             key text NOT NULL, \
             rule text NOT NULL, \
             points integer NOT NULL, \
             expires_at timestamptz NOT NULL, \
             PRIMARY KEY (key, rule))"
        ))
        .await
        .map_err(|err| format!("could not create the rate limits table: {err}"))
}

pub(crate) fn rule_set(model: &Model, options: &RateLimitsOptions) -> Result<RuleSet, String> {
    check_table_name(&options.table_name)?;
    let mut by_field: HashMap<(String, String), Vec<Rule>> = HashMap::new();
    let mut add = |parent: &str, field: &str, token: &str, scope: Scope, limit: Limit| {
        let operation = token.split(':').next().unwrap_or_default();
        by_field
            .entry((parent.to_owned(), field.to_owned()))
            .or_default()
            .push(Rule {
                id: format!("{operation} {parent}.{field} {}", scope.name()),
                label: format!("{parent}.{field}"),
                scope,
                limit,
            });
    };
    for resource in &model.resources {
        for token in &resource.rate_limits {
            let (operation, scope, limit) = parse_token(token)?;
            let (parent, field) = match operation {
                "connection" => ("Query", resource.all_field_name.as_str()),
                "create" => ("Mutation", resource.mutations.create_field.as_str()),
                "update" => ("Mutation", resource.mutations.update_field.as_str()),
                "delete" => ("Mutation", resource.mutations.delete_field.as_str()),
                _ => {
                    return Err(format!(
                        "`{token}` on table `{}`: `field` limits belong on columns",
                        resource.table
                    ));
                }
            };
            add(parent, field, token, scope, limit);
        }
        for field in &resource.fields {
            for token in &field.rate_limits {
                let (operation, scope, limit) = parse_token(token)?;
                if operation != "field" {
                    return Err(format!(
                        "`{token}` on column `{}.{}`: only `field` limits belong on columns",
                        resource.table, field.column
                    ));
                }
                add(&resource.type_name, &field.name, token, scope, limit);
            }
        }
    }
    Ok(RuleSet {
        table: options.table_name.clone(),
        unauthenticated: options.unauthenticated,
        authenticated: options.authenticated,
        by_field,
    })
}

/// Parses `<operation>:<scope>:<max>/<duration>s`, e.g. `connection:authenticated:10/60s`.
fn parse_token(token: &str) -> Result<(&str, Scope, Limit), String> {
    let invalid = || format!("`{token}` must look like `<operation>:<scope>:<max>/<seconds>s`");
    let mut parts = token.split(':');
    let (Some(operation), Some(scope), Some(budget), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid());
    };
    if !matches!(
        operation,
        "connection" | "field" | "create" | "update" | "delete"
    ) {
        return Err(format!("`{token}`: unknown operation `{operation}`"));
    }
    let scope = match scope {
        "authenticated" => Scope::Authenticated,
        "unauthenticated" => Scope::Unauthenticated,
        other => return Err(format!("`{token}`: unknown scope `{other}`")),
    };
    let (max, duration) = budget.split_once('/').ok_or_else(invalid)?;
    let max: u32 = max.parse().map_err(|_| invalid())?;
    let duration_s: u32 = duration
        .strip_suffix('s')
        .unwrap_or(duration)
        .parse()
        .map_err(|_| invalid())?;
    if max == 0 || duration_s == 0 {
        return Err(invalid());
    }
    Ok((operation, scope, Limit { max, duration_s }))
}

impl RuleSet {
    /// The rules that apply to `parent.name` for a request. Root fields get the default limits.
    fn applicable(&self, parent: &str, name: &str, authenticated: bool) -> Vec<Rule> {
        let mut rules = Vec::new();
        if parent == "Query" || parent == "Mutation" {
            let (scope, limit) = if authenticated {
                (Scope::Authenticated, self.authenticated)
            } else {
                (Scope::Unauthenticated, self.unauthenticated)
            };
            if let Some(limit) = limit {
                rules.push(Rule {
                    id: format!("default {parent}.{name} {}", scope.name()),
                    label: format!("{parent}.{name}"),
                    scope,
                    limit,
                });
            }
        }
        if let Some(list) = self.by_field.get(&(parent.to_owned(), name.to_owned())) {
            rules.extend(
                list.iter()
                    .filter(|r| (r.scope == Scope::Authenticated) == authenticated)
                    .cloned(),
            );
        }
        rules
    }
}

/// Counts `rule` for `identity` and fails with a 429 once the window's budget is spent.
async fn consume(
    db: &dyn Database,
    table: &str,
    identity: &str,
    client: &ClientInfo,
    rule: &Rule,
) -> ServerResult<()> {
    if !client.first_time(&rule.id) {
        return Ok(());
    }
    let sql = format!(
        "INSERT INTO \"{table}\" AS r (key, rule, points, expires_at) \
         VALUES ($1, $2, 1, now() + make_interval(secs => $3)) \
         ON CONFLICT (key, rule) DO UPDATE SET \
           points = CASE WHEN r.expires_at <= now() THEN 1 ELSE r.points + 1 END, \
           expires_at = CASE WHEN r.expires_at <= now() \
             THEN now() + make_interval(secs => $3) ELSE r.expires_at END \
         RETURNING points, extract(epoch FROM (expires_at - now()))::float8 AS retry_s"
    );
    let secs = f64::from(rule.limit.duration_s);
    let row = db
        .client()
        .query_one(&sql, &[&identity, &rule.id, &secs])
        .await
        .map_err(|err| ServerError::new(format!("rate limits: {err}"), None))?;
    let points: i32 = row.get("points");
    if i64::from(points) > i64::from(rule.limit.max) {
        let retry: f64 = row.get("retry_s");
        let mut extensions = ErrorExtensionValues::default();
        extensions.set("statusCode", 429);
        extensions.set("retryAfter", retry.ceil() as i64);
        let mut error = ServerError::new(
            format!(
                "You ({identity}) have exceeded the \"{}\" rate limit for \"{}\". \
                 {points}/{} points consumed over {}s",
                rule.scope.name(),
                rule.label,
                rule.limit.max,
                rule.limit.duration_s
            ),
            None,
        );
        error.extensions = Some(extensions);
        return Err(error);
    }
    Ok(())
}

pub(crate) struct RateLimitsFactory {
    pub(crate) rules: Arc<RuleSet>,
}

impl ExtensionFactory for RateLimitsFactory {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(RateLimitsExtension {
            rules: self.rules.clone(),
        })
    }
}

struct RateLimitsExtension {
    rules: Arc<RuleSet>,
}

#[async_graphql::async_trait::async_trait]
impl Extension for RateLimitsExtension {
    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let client = ctx.data::<ClientInfo>().ok();
        let authenticated = client.is_some_and(|c| c.user_id.is_some());
        let rules = self
            .rules
            .applicable(info.parent_type, info.name, authenticated);
        if !rules.is_empty() {
            let db = ctx
                .data::<Arc<dyn Database>>()
                .map_err(|err| ServerError::new(err.message, None))?;
            let fallback = ClientInfo::default();
            let client = client.unwrap_or(&fallback);
            let identity = match &client.user_id {
                Some(user) if authenticated => user.clone(),
                _ => client.ip.clone().unwrap_or_else(|| "unknown-ip".to_owned()),
            };
            for rule in &rules {
                consume(db.as_ref(), &self.rules.table, &identity, client, rule).await?;
            }
        }
        next.run(ctx, info).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_operation_scope_and_budget() {
        let (operation, scope, limit) = parse_token("connection:authenticated:10/60s").unwrap();
        assert_eq!(operation, "connection");
        assert_eq!(scope, Scope::Authenticated);
        assert_eq!(
            limit,
            Limit {
                max: 10,
                duration_s: 60
            }
        );
    }

    #[test]
    fn rejects_unknown_scopes_and_zero_budgets() {
        assert!(parse_token("connection:everyone:10/60s").is_err());
        assert!(parse_token("connection:authenticated:0/60s").is_err());
        assert!(parse_token("connection:authenticated:10").is_err());
    }

    #[test]
    fn invalid_tokens_name_what_is_wrong() {
        for (token, message) in [
            ("read:authenticated:1/60s", "unknown operation `read`"),
            ("create:everyone:1/60s", "unknown scope `everyone`"),
            ("create:authenticated", "must look like"),
            ("create:authenticated:1/60s:x", "must look like"),
            ("create:authenticated:many/60s", "must look like"),
            ("create:authenticated:1/minute", "must look like"),
            ("create:authenticated:1/0s", "must look like"),
        ] {
            let err = parse_token(token).unwrap_err();
            assert!(err.contains(message), "{token}: {err}");
        }
    }

    #[test]
    fn table_names_that_need_quoting_are_refused() {
        assert!(check_table_name("rate_limits_2").is_ok());
        for name in ["", "a b", "x\"; DROP TABLE users; --"] {
            assert!(check_table_name(name).is_err(), "{name}");
        }
    }
}
