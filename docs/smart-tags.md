# Smart tags

Smart tags are comments on database objects that change the generated schema. They use the same
syntax as PostGraphile v5: a comment such as `'@name headline'` on a column, table, function or type.
A tag starts a line, and each one takes its arguments after its name.

```sql
COMMENT ON COLUMN posts.title IS '@name headline';
COMMENT ON COLUMN users.email IS '@behavior -update';
COMMENT ON FUNCTION to_slug(text) IS '@name toSlug';
```

Tags are read from the database when the server starts, and again when `--watch` rebuilds the schema.

## Names

`@name <identifier>` gives an object a different GraphQL name. It works on tables, columns, functions
and types. The name is used as written, so write it in the form you want exposed (for example
`headline`, or `toSlug` for a function).

## Behaviour

`@behavior` turns operations on or off for a table or a column. It takes a list of operations, each
prefixed with `+` to enable or `-` to disable:

| operation | covers |
|---|---|
| `select` | reading the object |
| `insert`, `update`, `delete` | the mutations for a table |
| `all` | every operation |
| `filterBy` | filtering on a column, computed column or table (by default, indexed columns) |
| `orderBy` | sorting and grouping by a column (by default, indexed columns) |
| `manyToMany` | many-to-many relations through a table |

```sql
COMMENT ON TABLE audit_log IS '@behavior -all';          -- the table is not exposed at all
COMMENT ON COLUMN users.email IS '@behavior -update';    -- the column cannot be changed
COMMENT ON TABLE events IS '@behavior -insert -delete +insert';   -- later entries win
```

A table with `-select` is not exposed. A column with `-update` is left out of the `patch` input, and
the field stays readable. `@behavior` replaces the v4 `@omit` tag, which Rustgraphile does not read.

Plugins read scoped behaviors, such as `sum:resource:aggregates` for the `sum` field of a table's
`aggregates` (see [plugins](plugins.md#aggregates)). They match as in PostGraphile: an entry applies when its
scope ends the behavior's, so `-aggregates` and `-resource:aggregates` turn off
`sum:resource:aggregates`, but `-attribute:orderBy` does not turn off `orderBy`. `*` stands for any part,
and the last matching entry wins.

## Polymorphism

These tags describe a polymorphic table. See the fixture (`fixtures/schema.sql`) for complete
examples.

**Single-table interface.** One table holds several types, and a discriminator column says which:

```sql
COMMENT ON TABLE polymorphic_items IS E'@interface mode:single type:type
@type TOPIC name:PolymorphicTopic attributes:title
@type POST name:PolymorphicPost attributes:body';
```

- `mode:single` marks the table as a single-table interface. `type:` names the discriminator column.
- Each `@type <value>` maps a discriminator value to an object type. `name:` sets the type name,
  and `attributes:` lists the columns that type adds to the interface.

**Relational interface.** Each type is its own table, linked by an ID:

```sql
COMMENT ON TABLE relational_items IS E'@interface mode:relational type:type
@type TOPIC name:RelationalTopicItem references:relational_topics';
```

`references:` names the table that holds the type's columns. Note that the generated member type
name is the interface name followed by the type, which differs from PostGraphile (see
[deviations](deviations.md)).

**Union.** A composite type whose members are tables, exposed as a GraphQL union:

```sql
COMMENT ON TYPE application_base IS E'@interface mode:union
@name Application
@implements Application';
```

- `@unionMember <Union>` on a table adds that table to a union.
- `@implements <Interface>` on a composite type makes it a member of an interface.
- `@ref <field> to:<Union> singular` on a table adds a field that returns a union, and
  `@refVia <field> via:<table>` says which table holds the link.

## Computed fields and functions

A function whose first argument is a table row becomes a computed field on that table. When the
function name starts with the table name, the prefix is dropped: `users_recent_posts(users)` is the
`recentPosts` field of `User`. `@name` overrides the name. The function's other arguments become the
field's arguments (`item_scaled(item, factor int)` is `scaled(factor: Int): Int`). A function that returns
a set of rows is paged like a connection. A function that takes no table row is a root field.

Arguments are nullable, except for a `STRICT` function's arguments that have no default, which are
required (`Int!`), as in PostGraphile. This holds for root fields, mutations and computed fields alike.
An argument left out is not passed, so the function uses its default.

## Where tags can go

| object | tags |
|---|---|
| table or view | `@name`, `@behavior`, `@interface`, `@type`, `@unionMember`, `@ref`, `@refVia`, `@aggregates` |
| column | `@name`, `@behavior` |
| function | `@name`, `@behavior` |
| foreign key constraint | `@behavior`, `@forwardBehavior`, `@backwardBehavior` (read by `aggregates`) |
| composite type | `@name`, `@interface`, `@implements` |

## Writing tags

Put each tag at the start of a line. A tag written inside a sentence is not read, so a line such as
`'Users table. @name people'` has no effect. Multi-line comments use `E'...'` quoting, with one tag per
line.
