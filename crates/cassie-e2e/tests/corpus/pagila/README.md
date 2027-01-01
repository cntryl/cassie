# Pagila

The [Pagila](https://github.com/devrimgunduz/pagila) sample database (PostgreSQL License), adapted to
what Cassie supports:

- No PL/pgSQL functions, triggers, partitions, `tsvector`, vector or generated columns.
- `uuidv7()` defaults became `gen_random_uuid()`, `group_concat` became `string_agg`, and keys are
  written inside `CREATE TABLE`.
- `rental` and `payment` hold the rows of customers 1 to 100.

Files: `schema.sql`, `*.csv.zst` and `film.sql.zst` with the rows, and `answers.txt`, where each
`-- ` line is a query and the lines below are what PostgreSQL 19 answers, written by
`psql -A -t -P null=NULL`. The last five queries read the catalogs, as ORMs and migration tools do.
