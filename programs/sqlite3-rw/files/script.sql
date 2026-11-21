-- Creates a database file, writes it in transactions (rollback journal),
-- reads it back, and checks it. Sample data is made up.
CREATE TABLE notes(id INTEGER PRIMARY KEY, title TEXT, body TEXT, score REAL);
BEGIN;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
INSERT INTO notes(title, body, score) SELECT 'note ' || i, printf('%.*c', 50 + i % 200, 'x'), (i * 37 % 101) / 10.0 FROM n;
COMMIT;
CREATE INDEX notes_score ON notes(score);
UPDATE notes SET title = upper(title) WHERE id % 500 = 0;
DELETE FROM notes WHERE score < 1.0;
SELECT count(*), sum(length(body)), printf('%.1f', avg(score)) FROM notes;
SELECT id, title FROM notes WHERE id % 500 = 0 ORDER BY id;
SELECT score, count(*) FROM notes WHERE score >= 9.5 GROUP BY score ORDER BY score;
PRAGMA integrity_check;
PRAGMA page_count;
