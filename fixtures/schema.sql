-- Fixture schema for Rustgraphile integration tests.
-- Covers: PK, composite PK, FK (1:1, 1:N, N:M), enums, domains, arrays,
-- jsonb, views, comments (smart tags), functions, and RLS policies.

CREATE ROLE rustgraphile_anon NOLOGIN;
CREATE ROLE rustgraphile_user NOLOGIN;
GRANT USAGE ON SCHEMA public TO rustgraphile_anon, rustgraphile_user;

CREATE TYPE post_status AS ENUM ('DRAFT', 'PUBLISHED', 'ARCHIVED');
CREATE DOMAIN email_address AS text CHECK (VALUE LIKE '%@%');

CREATE TABLE users (
    id          serial PRIMARY KEY,
    username    text NOT NULL UNIQUE,
    email       email_address NOT NULL,
    tags        text[] NOT NULL DEFAULT '{}',
    created_at  timestamptz NOT NULL DEFAULT now()
);
COMMENT ON TABLE users IS 'Application users.';
COMMENT ON COLUMN users.email IS '@behavior -update';

CREATE TABLE profiles (
    user_id     int PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    bio         text,
    settings    jsonb NOT NULL DEFAULT '{}'
);

CREATE TABLE posts (
    id          serial PRIMARY KEY,
    author_id   int NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    title       text NOT NULL,
    body        text,
    status      post_status NOT NULL DEFAULT 'DRAFT'
);
COMMENT ON COLUMN posts.title IS '@name headline';

CREATE TABLE tags (
    id          serial PRIMARY KEY,
    name        text NOT NULL UNIQUE
);

CREATE TABLE post_tags (
    post_id     int NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
    tag_id      int NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (post_id, tag_id)
);

CREATE VIEW published_posts AS
    SELECT id, author_id, title FROM posts WHERE status = 'PUBLISHED';

-- Computed column on users, named with the plural table name.
CREATE FUNCTION users_display_name(u users) RETURNS text
    LANGUAGE sql STABLE AS
    $$ SELECT '@' || u.username $$;

-- Query returning one row: the newest post by an author.
CREATE FUNCTION latest_post(author integer) RETURNS posts
    LANGUAGE sql STABLE AS
    $$ SELECT * FROM posts WHERE author_id = author ORDER BY id DESC LIMIT 1 $$;

-- Mutation returning a row. Idempotent for a post that is already published.
CREATE FUNCTION publish_post(pid integer) RETURNS posts
    LANGUAGE sql VOLATILE AS
    $$ UPDATE posts SET status = 'PUBLISHED' WHERE id = pid RETURNING * $$;

CREATE VIEW user_summaries AS
    SELECT u.id, u.username,
           (SELECT count(*) FROM posts p WHERE p.author_id = u.id) AS post_total
    FROM users u;

CREATE FUNCTION user_post_count(u users) RETURNS bigint
    LANGUAGE sql STABLE AS
    $$ SELECT count(*) FROM posts p WHERE p.author_id = u.id $$;

CREATE FUNCTION search_posts(term text) RETURNS SETOF posts
    LANGUAGE sql STABLE AS
    $$ SELECT * FROM posts WHERE title ILIKE '%' || term || '%' $$;

-- RLS: a user may only see and modify their own posts.
ALTER TABLE posts ENABLE ROW LEVEL SECURITY;
CREATE POLICY posts_own ON posts
    FOR ALL
    TO rustgraphile_user
    USING (author_id = current_setting('jwt.claims.user_id', true)::int)
    WITH CHECK (author_id = current_setting('jwt.claims.user_id', true)::int);

GRANT SELECT ON ALL TABLES IN SCHEMA public TO rustgraphile_anon, rustgraphile_user;
-- Tables created below inherit the same read access.
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO rustgraphile_anon, rustgraphile_user;
GRANT INSERT, UPDATE, DELETE ON posts, users TO rustgraphile_user;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO rustgraphile_user;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO rustgraphile_anon, rustgraphile_user;

INSERT INTO users (username, email, tags) VALUES
    ('ada', 'ada@example.com', '{admin}'),
    ('linus', 'linus@example.com', '{}'),
    ('grace', 'grace@example.com', '{navy}');

INSERT INTO profiles (user_id, bio, settings) VALUES
    (1, 'First programmer', '{"theme": "dark"}'),
    (2, 'Kernel hacker', '{}');

INSERT INTO posts (author_id, title, body, status) VALUES
    (1, 'Analytical engines', 'Notes on the engine.', 'PUBLISHED'),
    (1, 'Draft thoughts', NULL, 'DRAFT'),
    (2, 'Hello Git', 'Version control.', 'PUBLISHED'),
    (3, 'Compilers', 'A-0 system.', 'ARCHIVED');

INSERT INTO tags (name) VALUES ('history'), ('tooling');

INSERT INTO post_tags (post_id, tag_id) VALUES (1, 1), (3, 2), (1, 2);

-- Coverage objects for introspection tests.

CREATE SCHEMA other;
CREATE TABLE other.audit (id int PRIMARY KEY);
CREATE TABLE audit_links (
    id          serial PRIMARY KEY,
    audit_id    int NOT NULL REFERENCES other.audit (id)
);

CREATE TYPE address AS (street text, zip text);

CREATE TABLE schedules (
    id          int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    base        int NOT NULL,
    doubled     int GENERATED ALWAYS AS (base * 2) STORED,
    slot        int4range,
    home        address
);
INSERT INTO schedules (base, slot) VALUES (1, '[1,5)'), (2, '(3,)');

CREATE MATERIALIZED VIEW post_counts AS
    SELECT author_id, count(*) AS total FROM posts GROUP BY author_id;

CREATE TABLE events (
    id          int NOT NULL,
    happened_at timestamptz NOT NULL,
    PRIMARY KEY (id, happened_at)
) PARTITION BY RANGE (happened_at);

CREATE EXTENSION IF NOT EXISTS file_fdw;
CREATE SERVER csv_server FOREIGN DATA WRAPPER file_fdw;
CREATE FOREIGN TABLE csv_import (line text) SERVER csv_server OPTIONS (filename '/dev/null');

CREATE FUNCTION slugify(title text) RETURNS text
    LANGUAGE sql IMMUTABLE AS
    $$ SELECT lower(replace(title, ' ', '-')) $$;
COMMENT ON FUNCTION slugify(text) IS '@name toSlug
Makes a URL slug.';

CREATE FUNCTION add_one(integer) RETURNS integer
    LANGUAGE sql IMMUTABLE AS
    $$ SELECT $1 + 1 $$;

CREATE FUNCTION bump_user(uid integer) RETURNS void
    LANGUAGE sql VOLATILE AS
    $$ UPDATE users SET tags = tags WHERE id = uid $$;

-- A function with an OUT parameter returns that parameter; trigger functions are not exposed.
CREATE FUNCTION user_stats(OUT total_users bigint) RETURNS bigint
    LANGUAGE sql STABLE AS
    $$ SELECT count(*) FROM users $$;

CREATE FUNCTION posts_touch() RETURNS trigger
    LANGUAGE plpgsql AS
    $$ BEGIN RETURN NEW; END $$;

CREATE POLICY posts_public_read ON posts FOR SELECT TO rustgraphile_anon
    USING (status = 'PUBLISHED');
CREATE POLICY posts_not_archived ON posts AS RESTRICTIVE FOR UPDATE TO rustgraphile_user
    USING (status <> 'ARCHIVED');

CREATE INDEX posts_author_id_idx ON posts (author_id);
CREATE INDEX post_tags_tag_id_idx ON post_tags (tag_id);

CREATE TYPE item_type AS ENUM ('TOPIC', 'POST', 'DIVIDER');
CREATE TABLE polymorphic_items (
    id          serial PRIMARY KEY,
    type        item_type NOT NULL DEFAULT 'POST',
    position    int NOT NULL DEFAULT 0,
    title       text,
    description text,
    color       text
);
COMMENT ON TABLE polymorphic_items IS $$
  @interface mode:single type:type
  @type TOPIC name:PolymorphicTopic attributes:title
  @type POST name:PolymorphicPost attributes:title,description
  @type DIVIDER name:PolymorphicDivider attributes:color
  $$;
INSERT INTO polymorphic_items (type, position, title, description, color) VALUES
    ('TOPIC', 1, 'Intro', NULL, NULL),
    ('POST', 2, 'Hello', 'body', NULL),
    ('DIVIDER', 3, NULL, NULL, 'red');

CREATE TABLE relational_items (
    id       serial PRIMARY KEY,
    type     item_type NOT NULL DEFAULT 'POST',
    position int NOT NULL DEFAULT 0
);
CREATE TABLE relational_topics (
    id    int PRIMARY KEY REFERENCES relational_items,
    title text NOT NULL
);
CREATE TABLE relational_posts (
    id          int PRIMARY KEY REFERENCES relational_items,
    title       text NOT NULL,
    description text
);
COMMENT ON TABLE relational_items IS $$
  @interface mode:relational type:type
  @type TOPIC name:RelationalTopicItem references:relational_topics
  @type POST name:RelationalPostItem references:relational_posts
  $$;
INSERT INTO relational_items (id, type, position) VALUES (1, 'TOPIC', 1), (2, 'POST', 2);
INSERT INTO relational_topics (id, title) VALUES (1, 'Intro');
INSERT INTO relational_posts (id, title, description) VALUES (2, 'Hello', 'body');

CREATE TABLE union_people (
    person_id serial PRIMARY KEY,
    username  text NOT NULL
);
CREATE TABLE union_organizations (
    organization_id serial PRIMARY KEY,
    name            text NOT NULL
);
COMMENT ON TABLE union_people IS $$
  @unionMember PersonOrOrganization
  $$;
COMMENT ON TABLE union_organizations IS $$
  @unionMember PersonOrOrganization
  $$;
CREATE TABLE union_log_entries (
    id              serial PRIMARY KEY,
    person_id       int REFERENCES union_people ON DELETE CASCADE,
    organization_id int REFERENCES union_organizations ON DELETE CASCADE,
    text            text NOT NULL,
    CONSTRAINT owned_by_person_or_organization
        CHECK ((person_id IS NULL) <> (organization_id IS NULL))
);
COMMENT ON TABLE union_log_entries IS $$
  @ref author to:PersonOrOrganization singular
  @refVia author via:union_people
  @refVia author via:union_organizations
  $$;
INSERT INTO union_people (username) VALUES ('ada');
INSERT INTO union_organizations (name) VALUES ('Analytical');
INSERT INTO union_log_entries (person_id, organization_id, text) VALUES
    (1, NULL, 'hello'),
    (NULL, 1, 'org note');
CREATE INDEX union_log_entries_person_id_idx ON union_log_entries (person_id);
CREATE INDEX union_log_entries_organization_id_idx ON union_log_entries (organization_id);

CREATE TYPE application_base AS (id int, name text, last_deployed timestamptz);
COMMENT ON TYPE application_base IS $$
  @interface mode:union
  @name Application
  $$;
CREATE TABLE aws_applications (
    id            int PRIMARY KEY,
    name          text NOT NULL,
    last_deployed timestamptz,
    aws_id        text
);
CREATE TABLE gcp_applications (
    id            int PRIMARY KEY,
    name          text NOT NULL,
    last_deployed timestamptz,
    gcp_id        text
);
COMMENT ON TABLE aws_applications IS $$
  @implements Application
  $$;
COMMENT ON TABLE gcp_applications IS $$
  @implements Application
  $$;
INSERT INTO aws_applications (id, name, aws_id) VALUES (1, 'Billing', 'aws-1');
INSERT INTO gcp_applications (id, name, gcp_id) VALUES (2, 'Search', 'gcp-2');

CREATE FUNCTION greeting(name text DEFAULT 'world') RETURNS text
    LANGUAGE sql STABLE AS
    $$ SELECT 'hello ' || name $$;

CREATE FUNCTION users_recent_posts(u users) RETURNS SETOF posts
    LANGUAGE sql STABLE AS
    $$ SELECT * FROM posts WHERE author_id = u.id ORDER BY id DESC $$;

CREATE TABLE attachments (
    id          serial PRIMARY KEY,
    name        text NOT NULL,
    content     bytea
);
GRANT SELECT ON attachments TO rustgraphile_anon, rustgraphile_user;

CREATE TABLE articles (
    id          int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title       text NOT NULL,
    archived_at timestamptz
);
INSERT INTO articles (title, archived_at) VALUES ('Live', NULL), ('Old', now());

CREATE EXTENSION IF NOT EXISTS hstore;
CREATE TABLE catalog_items (
    id          int PRIMARY KEY,
    tags        text[] NOT NULL DEFAULT '{}',
    scores      int[] NOT NULL DEFAULT '{}',
    span        int4range,
    attributes  jsonb,
    options     hstore,
    address     inet
);
CREATE INDEX ON catalog_items USING gin (tags);
CREATE INDEX ON catalog_items USING gin (scores);
CREATE INDEX ON catalog_items USING gist (span);
CREATE INDEX ON catalog_items USING gin (attributes);
CREATE INDEX ON catalog_items USING gin (options);
CREATE INDEX ON catalog_items (address);
INSERT INTO catalog_items (id, tags, scores, span, attributes, options, address) VALUES
    (1, '{red,blue}', '{1,2}', '[1,5)', '{"color":"red","size":2}', 'k1=>v1, k2=>v2', '10.0.0.1'),
    (2, '{green}', '{3}', '[10,20)', '{"color":"green"}', 'k1=>v1', '192.168.0.1'),
    (3, '{}', '{}', NULL, NULL, NULL, '10.0.0.0/8');

CREATE TABLE stored_files (
    id           int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name         text NOT NULL,
    storage_key  text NOT NULL,
    content_type text,
    size_bytes   bigint
);

CREATE TABLE stored_documents (
    id        int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title     text NOT NULL,
    file_key  text
);
COMMENT ON COLUMN stored_documents.file_key IS E'@upload';

CREATE TABLE documents (
    id      int PRIMARY KEY,
    title   text NOT NULL,
    body    text NOT NULL,
    search  tsvector GENERATED ALWAYS AS (to_tsvector('english', title || ' ' || body)) STORED
);
CREATE INDEX documents_search_idx ON documents USING gin (search);
INSERT INTO documents (id, title, body) VALUES
    (1, 'Rust book', 'Ownership and borrowing in Rust.'),
    (2, 'Java book', 'Garbage collection in the JVM.'),
    (3, 'Systems', 'Rust and C compared.');

-- Full-text search in three shapes. `search` is one tsvector built from several columns, each with a
-- weight (title A beats summary B beats body C). `code_search` uses the 'simple' configuration, which
-- does not stem, so it matches exact tokens. Both are GIN-indexed, as the default index policy needs.
--   { allKbArticles(filter: { search: { matches: "index -legacy" } }) { nodes { title } } }
--   { allKbArticles(filter: { codeSearch: { matches: "select" } }) { nodes { title } } }
CREATE TABLE kb_articles (
    id          int PRIMARY KEY,
    title       text NOT NULL,
    summary     text,
    body        text NOT NULL,
    code        text,
    search      tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', coalesce(title, '')), 'A') ||
        setweight(to_tsvector('english', coalesce(summary, '')), 'B') ||
        setweight(to_tsvector('english', body), 'C')
    ) STORED,
    code_search tsvector GENERATED ALWAYS AS (to_tsvector('simple', coalesce(code, ''))) STORED
);
CREATE INDEX kb_articles_search_idx ON kb_articles USING gin (search);
CREATE INDEX kb_articles_code_search_idx ON kb_articles USING gin (code_search);
INSERT INTO kb_articles (id, title, summary, body, code) VALUES
    (1, 'Indexing PostgreSQL', 'GIN and GiST indexes.', 'GIN indexes suit full-text search and arrays.', 'CREATE INDEX ... USING gin'),
    (2, 'Running queries', NULL, 'Prefer prepared statements; avoid legacy drivers.', 'SELECT 1'),
    (3, 'Full-text search', 'tsvector and tsquery.', 'Stemming makes running match run.', 'to_tsvector(''english'', body)'),
    (4, 'Legacy migrations', 'Old schema notes.', 'Migrating from a legacy MySQL schema.', 'ALTER TABLE t ADD c int');

-- The request's JWT claims, as one JSON object: the server sets `jwt.claims` with all of them.
CREATE FUNCTION me() RETURNS json LANGUAGE sql STABLE AS $$
    SELECT coalesce(nullif(current_setting('jwt.claims', true), '')::json, '{}'::json);
$$;

-- Write access for the user role, for mutations on the tables above. Views are read-only.
GRANT INSERT, UPDATE, DELETE ON profiles, tags, post_tags, audit_links, schedules, events,
    polymorphic_items, relational_items, relational_topics, relational_posts, union_people,
    union_organizations, union_log_entries, aws_applications, gcp_applications, attachments,
    articles, catalog_items, stored_files, stored_documents, documents, kb_articles
    TO rustgraphile_user;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO rustgraphile_user;
