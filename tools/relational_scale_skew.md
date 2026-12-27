# Relational scale and skew fixture

`tools.relational_scale_skew` defines the frozen 21 cases at each of 10,000,
100,000 and 250,000 rows. It supplies streaming input, matched statements and
exact ordered answers for local qualification. The registered Tier 5 controls
and the fixed dashboard keep their existing fixtures. [#1751 fixture scope](https://github.com/cntryl/cassie/issues/1751#issuecomment-8131336634) · [#1389 dashboard](https://github.com/cntryl/cassie/issues/1389)

| Cases per scale | Input and query | Comparison |
| --- | --- | --- |
| 9 indexed pages | 1%, 10% and 50% selectivity crossed with page limits 20, 100 and 500. Both engines declare the `(score, id)` index and order the result by `score`, then `id`. | Pinned PostgreSQL 19.0 |
| 9 grouped reports | The same selectivities crossed with label domains of 4, 64 and 512. Both engines return the count and sum of `amount` for each observed label in label order. Cassie declares the table as columnar. | DuckDB |
| 3 one-to-many joins | A hot owner matches 1, 16 or 64 orders. Each table has the same row count at a given scale for all three fanouts. Both engines return up to 50 order IDs, owner names and amounts in order-ID order. | DuckDB |

Use the pinned PostgreSQL image for new indexed comparisons. The earlier issue
receipts retain PostgreSQL 18.6 and DuckDB 2.0.1 as their recorded versions.
[PostgreSQL image and version pin](parity/docker.py)

Ordinals start at zero. IDs use six decimal digits, score is `ordinal % 1000`,
and amount is the ordinal. A strict score upper bound of 10, 100 or 500 selects
the documented percentage at each scale. Group labels use three decimal digits
from `(ordinal * 73 + ordinal // 1000) % group_count`. The hot owner's key is
zero. The first `fanout` order ordinals reference that key and each remaining
order references its own successive owner key, starting at one. Owner names
are `owner-` followed by the six-digit owner key.

From the repository root, import the fixture for a local driver or loader.

```python
from tools.relational_scale_skew import CASES, SCALES

fixture = CASES[0].fixture(SCALES[0])
for table in fixture.tables:
    cassie_ddl = table.ddl("cassie")
    comparison_ddl = table.ddl(fixture.comparison)
    cassie_rows = table.rows()
    comparison_rows = table.rows()
```

Create and load the tables in a fresh namespace or clear the fixture tables
between differing inputs. Each `rows()` call starts a fresh iterator in column
declaration order. Execute `fixture.query(engine)` with the same
`fixture.parameters` and materialize the full result in each arm. The statement
uses psycopg parameter markers for Cassie and PostgreSQL and DuckDB markers for
DuckDB. Compare both ordered results to `fixture.expected`. The page oracle
visits the qualifying score strides directly. The group oracle visits those
strides and accumulates only observed labels. The join oracle derives the
capped hot page directly. Report the rows checked in each arm and the actual
returned row or group count. Record whether any failure occurred during setup
or during query execution.

The fixture supplies inputs and expectations. Matched load, query admission,
actual access paths and counters, and timings are separate qualification work.
The fixture regression command is `python -m unittest tools.test_relational_scale_skew`.
