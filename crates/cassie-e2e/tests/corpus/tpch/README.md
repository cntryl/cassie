# TPC-H at scale factor 0.01

- `*.csv.zst`: the tables, from DuckDB 1.4.5 with `CALL dbgen(sf = 0.01)`, as CSV with `|`.
- `q01.sql` to `q22.sql`: the queries with the standard parameters, from DuckDB's `tpch_queries()`.
- `q01.txt` to `q22.txt`: what PostgreSQL 19 answers, written by `psql -A -t -P null=NULL`.
- `schema.sql`: the tables with their primary keys.

`crates/cassie-e2e/tests/tpch/` loads the tables with `COPY` and compares the text of every
answer. This is a check of correctness. It is not a TPC-H result.
