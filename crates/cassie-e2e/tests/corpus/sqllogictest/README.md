# sqllogictest files

Unchanged test files of SQLite's [sqllogictest](https://www.sqlite.org/sqllogictest/doc/trunk/about.wiki),
by D. Richard Hipp, taken from <https://github.com/gregrahn/sqllogictest>. They are
offered under a choice of licenses. Cassie uses them under CC0.

`crates/cassie-e2e/tests/sqllogictest/` runs them over pgwire, and lists the checks that
only SQLite passes. `skipif` and `onlyif` compare the name `postgresql`.

Left out are the evidence files on triggers, `REINDEX`, `REPLACE` and SQLite's own
aggregate functions, and the large generated files that only repeat these queries.
