use std::collections::{BTreeMap, HashMap};

use tokio_postgres::{Client, IsolationLevel, Transaction};

use crate::IntrospectError;
use crate::model::{
    Attribute, ColumnGrants, Constraint, Function, FunctionArg, Index, Introspection, Oid, PgType,
    Policy, PolicyCommand, Resource, ResourceKind, TableGrants, TypeKind, Volatility, Writable,
};
use crate::tags::parse_comment;

/// Reads the catalog for `schemas` inside one repeatable-read, read-only
/// transaction so that all parts of the snapshot are mutually consistent.
pub async fn introspect(
    client: &mut Client,
    schemas: &[String],
) -> Result<Introspection, IntrospectError> {
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;

    let types = load_types(&tx).await?;
    let mut resources = load_resources(&tx, schemas).await?;
    let oids: Vec<Oid> = resources.iter().map(|r| r.oid).collect();

    let mut attributes = load_attributes(&tx, &oids).await?;
    let mut constraints = load_constraints(&tx, &oids).await?;
    let mut policies = load_policies(&tx, &oids).await?;
    let mut indexes = load_indexes(&tx, &oids).await?;

    for resource in &mut resources {
        resource.attributes = attributes.remove(&resource.oid).unwrap_or_default();
        resource.constraints = constraints.remove(&resource.oid).unwrap_or_default();
        resource.indexes = indexes.remove(&resource.oid).unwrap_or_default();
        resource.policies = policies.remove(&resource.oid).unwrap_or_default();
    }

    let functions = load_functions(&tx, schemas).await?;
    let grants = load_grants(&tx, schemas).await?;
    tx.commit().await?;

    Ok(Introspection {
        resources,
        functions,
        types,
        grants,
    })
}

/// The privileges of every role the connection can become, per table and per column. `pg_has_role`
/// with `USAGE` picks the roles whose privileges the session inherits, as PgRBAC does.
async fn load_grants(
    tx: &Transaction<'_>,
    schemas: &[String],
) -> Result<BTreeMap<Oid, TableGrants>, IntrospectError> {
    let mut grants: BTreeMap<Oid, TableGrants> = BTreeMap::new();
    for row in tx
        .query(
            "SELECT c.oid, \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_table_privilege(r.oid, c.oid, 'SELECT')), \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_table_privilege(r.oid, c.oid, 'INSERT')), \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_table_privilege(r.oid, c.oid, 'UPDATE')), \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_table_privilege(r.oid, c.oid, 'DELETE')) \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = ANY($1)",
            &[&schemas],
        )
        .await?
    {
        grants.insert(
            row.get(0),
            TableGrants {
                select: row.get(1),
                insert: row.get(2),
                update: row.get(3),
                delete: row.get(4),
                columns: BTreeMap::new(),
            },
        );
    }

    for row in tx
        .query(
            "SELECT a.attrelid, a.attname::text, \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_column_privilege(r.oid, a.attrelid, a.attnum, 'SELECT')), \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_column_privilege(r.oid, a.attrelid, a.attnum, 'INSERT')), \
                EXISTS (SELECT 1 FROM pg_roles r WHERE pg_has_role(current_user, r.oid, 'USAGE') \
                    AND has_column_privilege(r.oid, a.attrelid, a.attnum, 'UPDATE')) \
             FROM pg_attribute a \
                JOIN pg_class c ON c.oid = a.attrelid \
                JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped",
            &[&schemas],
        )
        .await?
    {
        let oid: Oid = row.get(0);
        let Some(table) = grants.get_mut(&oid) else {
            continue;
        };
        let column = ColumnGrants {
            select: row.get(2),
            insert: row.get(3),
            update: row.get(4),
        };
        table.select |= column.select;
        table.insert |= column.insert;
        table.update |= column.update;
        table.columns.insert(row.get(1), column);
    }
    Ok(grants)
}

async fn load_types(tx: &Transaction<'_>) -> Result<BTreeMap<Oid, PgType>, IntrospectError> {
    let mut enum_labels: HashMap<Oid, Vec<String>> = HashMap::new();
    for row in tx
        .query(
            "SELECT enumtypid, enumlabel::text FROM pg_enum ORDER BY enumtypid, enumsortorder",
            &[],
        )
        .await?
    {
        enum_labels.entry(row.get(0)).or_default().push(row.get(1));
    }

    let mut composite_attributes: HashMap<Oid, Vec<(String, Oid)>> = HashMap::new();
    for row in tx
        .query(
            "SELECT t.oid, a.attname::text, a.atttypid \
             FROM pg_type t \
             JOIN pg_class c ON c.oid = t.typrelid \
             JOIN pg_attribute a ON a.attrelid = c.oid \
             WHERE t.typtype = 'c' AND c.relkind = 'c' AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY t.oid, a.attnum",
            &[],
        )
        .await?
    {
        composite_attributes
            .entry(row.get(0))
            .or_default()
            .push((row.get(1), row.get(2)));
    }

    let rows = tx
        .query(
            "SELECT t.oid, n.nspname::text, t.typname::text, t.typtype::text, \
                    t.typcategory::text, t.typelem, t.typbasetype, \
                    COALESCE((SELECT r.rngsubtype FROM pg_range r WHERE r.rngtypid = t.oid), 0::oid) \
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace",
            &[],
        )
        .await?;

    let mut types = BTreeMap::new();
    for row in rows {
        let oid: Oid = row.get(0);
        let typtype: String = row.get(3);
        let category: String = row.get(4);
        let kind = match typtype.as_str() {
            "e" => TypeKind::Enum {
                labels: enum_labels.remove(&oid).unwrap_or_default(),
            },
            "d" => TypeKind::Domain { base: row.get(6) },
            "c" => TypeKind::Composite {
                attributes: composite_attributes.remove(&oid).unwrap_or_default(),
            },
            "r" => TypeKind::Range {
                subtype: row.get(7),
            },
            "b" if category == "A" => TypeKind::Array {
                element: row.get(5),
            },
            "b" => TypeKind::Base,
            _ => TypeKind::Other,
        };
        types.insert(
            oid,
            PgType {
                oid,
                schema: row.get(1),
                name: row.get(2),
                kind,
            },
        );
    }
    Ok(types)
}

async fn load_resources(
    tx: &Transaction<'_>,
    schemas: &[String],
) -> Result<Vec<Resource>, IntrospectError> {
    let rows = tx
        .query(
            "SELECT c.oid, n.nspname::text, c.relname::text, c.relkind::text, \
                    COALESCE(obj_description(c.oid, 'pg_class'), obj_description(c.reltype, 'pg_type')), \
                    CASE WHEN c.relkind = 'c' THEN 28 ELSE pg_relation_is_updatable(c.oid, true) END \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = ANY($1) \
               AND (c.relkind IN ('r', 'v', 'm', 'f', 'p') \
                    OR (c.relkind = 'c' AND obj_description(c.reltype, 'pg_type') LIKE '%@interface%')) \
             ORDER BY n.nspname, c.relname",
            &[&schemas],
        )
        .await?;

    Ok(rows
        .iter()
        .map(|row| {
            let kind = match row.get::<_, String>(3).as_str() {
                "v" => ResourceKind::View,
                "m" => ResourceKind::MaterializedView,
                "f" => ResourceKind::ForeignTable,
                "p" => ResourceKind::PartitionedTable,
                "c" => ResourceKind::CompositeType,
                _ => ResourceKind::Table,
            };
            let parsed = parse_comment(row.get::<_, Option<&str>>(4));
            let mask: i32 = row.get(5);
            Resource {
                oid: row.get(0),
                schema: row.get(1),
                name: row.get(2),
                kind,
                description: parsed.description,
                tags: parsed.tags,
                attributes: Vec::new(),
                constraints: Vec::new(),
                indexes: Vec::new(),
                policies: Vec::new(),
                writable: Writable {
                    insert: mask & 8 != 0,
                    update: mask & 4 != 0,
                    delete: mask & 16 != 0,
                },
            }
        })
        .collect())
}

async fn load_attributes(
    tx: &Transaction<'_>,
    oids: &[Oid],
) -> Result<HashMap<Oid, Vec<Attribute>>, IntrospectError> {
    let rows = tx
        .query(
            "SELECT a.attrelid, a.attname::text, a.atttypid, \
                    format_type(a.atttypid, a.atttypmod), a.attnotnull, a.atthasdef, \
                    a.attgenerated::text, a.attidentity::text, col_description(a.attrelid, a.attnum) \
             FROM pg_attribute a \
             WHERE a.attrelid = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attrelid, a.attnum",
            &[&oids],
        )
        .await?;

    let mut by_resource: HashMap<Oid, Vec<Attribute>> = HashMap::new();
    for row in rows {
        let parsed = parse_comment(row.get::<_, Option<&str>>(8));
        by_resource.entry(row.get(0)).or_default().push(Attribute {
            name: row.get(1),
            type_oid: row.get(2),
            type_name: row.get(3),
            not_null: row.get(4),
            has_default: row.get(5),
            // Not writable: an identity column that is GENERATED ALWAYS. Stored generated columns
            // stay in mutation inputs, as in PostGraphile; they have a default and are optional.
            is_generated: row.get::<_, String>(7) == "a",
            is_identity: !row.get::<_, String>(7).is_empty(),
            description: parsed.description,
            tags: parsed.tags,
        });
    }
    Ok(by_resource)
}

async fn load_constraints(
    tx: &Transaction<'_>,
    oids: &[Oid],
) -> Result<HashMap<Oid, Vec<Constraint>>, IntrospectError> {
    // Column names are resolved in SQL so referenced tables outside the
    // introspected schemas still produce complete foreign keys.
    let rows = tx
        .query(
            "SELECT con.conrelid, con.conname::text, con.contype::text, \
                ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY AS k(num, ord) \
                      JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.num \
                      ORDER BY k.ord), \
                (SELECT n.nspname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.oid = con.confrelid), \
                (SELECT c.relname::text FROM pg_class c WHERE c.oid = con.confrelid), \
                ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY AS k(num, ord) \
                      JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.num \
                      ORDER BY k.ord), \
                obj_description(con.oid, 'pg_constraint') \
             FROM pg_constraint con \
             WHERE con.conrelid = ANY($1) AND con.contype IN ('p', 'u', 'f') \
             ORDER BY con.conrelid, con.conname",
            &[&oids],
        )
        .await?;

    let mut by_resource: HashMap<Oid, Vec<Constraint>> = HashMap::new();
    for row in rows {
        let name: String = row.get(1);
        let columns: Vec<String> = row.get(3);
        let constraint = match row.get::<_, String>(2).as_str() {
            "p" => Constraint::PrimaryKey { name, columns },
            "u" => Constraint::Unique { name, columns },
            _ => Constraint::ForeignKey {
                name,
                columns,
                ref_schema: row.get::<_, Option<String>>(4).unwrap_or_default(),
                ref_table: row.get::<_, Option<String>>(5).unwrap_or_default(),
                ref_columns: row.get(6),
                tags: parse_comment(row.get::<_, Option<&str>>(7)).tags,
            },
        };
        by_resource.entry(row.get(0)).or_default().push(constraint);
    }
    Ok(by_resource)
}

/// Indexes on plain key columns. Expression key columns appear as `0` in `indkey`,
/// so such indexes are dropped in SQL and every returned column list matches the
/// index's real key order. `INCLUDE` columns are not part of the key and are ignored.
async fn load_indexes(
    tx: &Transaction<'_>,
    oids: &[Oid],
) -> Result<HashMap<Oid, Vec<Index>>, IntrospectError> {
    let rows = tx
        .query(
            "SELECT i.indrelid, ic.relname::text, i.indisunique, i.indpred IS NOT NULL, \
                ARRAY(SELECT a.attname::text FROM unnest(i.indkey::int2[]) \
                      WITH ORDINALITY AS k(num, ord) \
                      JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.num \
                      WHERE k.ord <= i.indnkeyatts \
                      ORDER BY k.ord) \
             FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
             WHERE i.indrelid = ANY($1) \
               AND NOT (0 = ANY(i.indkey::int2[])) \
             ORDER BY i.indrelid, ic.relname",
            &[&oids],
        )
        .await?;

    let mut by_resource: HashMap<Oid, Vec<Index>> = HashMap::new();
    for row in rows {
        by_resource.entry(row.get(0)).or_default().push(Index {
            name: row.get(1),
            unique: row.get(2),
            partial: row.get(3),
            columns: row.get(4),
        });
    }
    Ok(by_resource)
}

async fn load_policies(
    tx: &Transaction<'_>,
    oids: &[Oid],
) -> Result<HashMap<Oid, Vec<Policy>>, IntrospectError> {
    let rows = tx
        .query(
            "SELECT pol.polrelid, pol.polname::text, pol.polcmd::text, pol.polpermissive, \
                    pol.polroles, pg_get_expr(pol.polqual, pol.polrelid), \
                    pg_get_expr(pol.polwithcheck, pol.polrelid) \
             FROM pg_policy pol WHERE pol.polrelid = ANY($1) ORDER BY pol.polrelid, pol.polname",
            &[&oids],
        )
        .await?;

    let mut by_resource: HashMap<Oid, Vec<Policy>> = HashMap::new();
    for row in rows {
        let command = match row.get::<_, String>(2).as_str() {
            "r" => PolicyCommand::Select,
            "a" => PolicyCommand::Insert,
            "w" => PolicyCommand::Update,
            "d" => PolicyCommand::Delete,
            _ => PolicyCommand::All,
        };
        by_resource.entry(row.get(0)).or_default().push(Policy {
            name: row.get(1),
            command,
            permissive: row.get(3),
            roles: row.get(4),
            using: row.get(5),
            with_check: row.get(6),
        });
    }
    Ok(by_resource)
}

async fn load_functions(
    tx: &Transaction<'_>,
    schemas: &[String],
) -> Result<Vec<Function>, IntrospectError> {
    // Plain functions whose arguments are IN parameters, with at most one OUT parameter, whose
    // type is then the return type. INOUT, VARIADIC, TABLE and several OUT parameters are not
    // yet supported.
    let rows = tx
        .query(
            "SELECT p.oid, n.nspname::text, p.proname::text, p.provolatile::text, p.proretset, \
                    p.prorettype, p.proargnames, p.proargtypes::oid[], \
                    obj_description(p.oid, 'pg_proc'), p.pronargdefaults::int, \
                    p.proargmodes::text[], p.proisstrict \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = ANY($1) AND p.prokind = 'f' \
               AND (p.proargmodes IS NULL \
                    OR (p.proargmodes <@ ARRAY['i', 'o']::\"char\"[] \
                        AND cardinality(array_positions(p.proargmodes, 'o'::\"char\")) = 1)) \
               AND p.prorettype NOT IN ('trigger'::regtype, 'event_trigger'::regtype) \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d \
                               WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid \
                                 AND d.deptype = 'e') \
             ORDER BY n.nspname, p.proname",
            &[&schemas],
        )
        .await?;

    Ok(rows
        .iter()
        .map(|row| {
            let volatility = match row.get::<_, String>(3).as_str() {
                "i" => Volatility::Immutable,
                "s" => Volatility::Stable,
                _ => Volatility::Volatile,
            };
            // Names cover every parameter, OUT ones included; keep the IN parameters'.
            let modes: Option<Vec<String>> = row.get(10);
            let names: Option<Vec<String>> = row.get::<_, Option<Vec<String>>>(6).map(|names| {
                names
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| {
                        modes
                            .as_ref()
                            .is_none_or(|m| m.get(*i).is_none_or(|mode| mode == "i"))
                    })
                    .map(|(_, name)| name)
                    .collect()
            });
            let type_oids: Vec<Oid> = row.get(7);
            // Defaults apply to the last `pronargdefaults` arguments.
            let defaults: i32 = row.get(9);
            let first_default = type_oids.len() as i32 - defaults;
            let args = type_oids
                .into_iter()
                .enumerate()
                .map(|(i, type_oid)| FunctionArg {
                    name: names.as_ref().and_then(|n| n.get(i).cloned()),
                    type_oid,
                    has_default: i as i32 >= first_default,
                })
                .collect();
            let parsed = parse_comment(row.get::<_, Option<&str>>(8));
            Function {
                oid: row.get(0),
                schema: row.get(1),
                name: row.get(2),
                volatility,
                returns_set: row.get(4),
                return_type: row.get(5),
                strict: row.get(11),
                args,
                description: parsed.description,
                tags: parsed.tags,
            }
        })
        .collect())
}

/// Opens a connection to `url` and spawns the driver task.
pub async fn connect(url: &str) -> Result<Client, IntrospectError> {
    let (client, connection) = tokio_postgres::connect(url, crate::tls::tls_connector()).await?;
    tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::error!(%err, "postgres connection terminated");
        }
    });
    Ok(client)
}
