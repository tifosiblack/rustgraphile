-- Bulk data for performance runs. Apply to a database created from fixtures/schema.sql, e.g.
--   createdb rustgraphile_bench && psql rustgraphile_bench -f fixtures/schema.sql
--   psql rustgraphile_bench -v ON_ERROR_STOP=1 -f conformance/seed-bench.sql
-- Sizes: 200,000 users, 1,000,000 posts, 2,000,000 post_tags, 1,000 tags.

\timing on

-- The fixture schema inserts a few sample rows; start from empty tables so ids are dense.
TRUNCATE users, profiles, tags, posts, post_tags RESTART IDENTITY CASCADE;

INSERT INTO users (username, email)
SELECT 'user' || i, 'user' || i || '@example.com'
FROM generate_series(1, 200000) AS i;

INSERT INTO profiles (user_id, bio, settings)
SELECT id, 'Bio of user ' || id, jsonb_build_object('theme', CASE WHEN id % 2 = 0 THEN 'dark' ELSE 'light' END)
FROM users
WHERE id % 2 = 0;

INSERT INTO tags (name)
SELECT 'tag' || i FROM generate_series(1, 1000) AS i;

INSERT INTO posts (author_id, title, body, status)
SELECT
    1 + (i % 200000),
    'Post ' || i,
    'Body of post ' || i,
    (CASE i % 3 WHEN 0 THEN 'DRAFT' WHEN 1 THEN 'PUBLISHED' ELSE 'ARCHIVED' END)::post_status
FROM generate_series(1, 1000000) AS i;

INSERT INTO post_tags (post_id, tag_id)
SELECT i, 1 + (i % 1000) FROM generate_series(1, 1000000) AS i
UNION ALL
SELECT i, 1 + ((i + 500) % 1000) FROM generate_series(1, 1000000) AS i;

ANALYZE users;
ANALYZE profiles;
ANALYZE tags;
ANALYZE posts;
ANALYZE post_tags;
