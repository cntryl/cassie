use std::time::Instant;

use cassie_sql::ast::{
    Expr, InsertConflictAction, InsertSource, JoinKind, ParsedStatement, QuerySource,
    QueryStatement, SelectItem, SelectStatement, SetOperator, TableFunctionForm, Volatility,
};
use cassie_sql::{parameter_count, parse_statement};

use super::{case, parse_one, with_setup_time, STATEMENT_INVOCATIONS};
use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};

pub(super) const NESTED_CTE: &str = "WITH source AS (SELECT $1 AS id), \
    pair AS (SELECT id FROM source UNION ALL SELECT $3 AS id) \
    SELECT id FROM (SELECT id FROM pair WHERE id >= $2) AS ordered ORDER BY id";
pub(super) const INSERT: &str = "INSERT INTO docs (id, title) VALUES ($1, $2), ($3, $4) \
    ON CONFLICT (id) DO UPDATE SET title = excluded.title RETURNING id, title";
pub(super) const UPDATE: &str = "UPDATE docs AS d SET title = t.title FROM titles AS t \
    WHERE d.id = t.id AND d.id = $1 RETURNING d.id, d.title";
pub(super) const TABLE: &str = "CREATE TABLE docs (id INT PRIMARY KEY, \
    title TEXT NOT NULL DEFAULT 'new', score INT CHECK (score >= 0))";
pub(super) const ROLLUP: &str = "CREATE ROLLUP hourly ON events \
    USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total";

struct Grammar {
    label: &'static str,
    sql: &'static str,
    parameters: usize,
    verify: fn(&QueryStatement),
}

fn should_parse_the_declared_structure(workload: &Grammar) {
    // Arrange
    let sql = workload.sql;

    // Act
    let parsed = parse_statement(sql).expect("valid grammar fixture");

    // Assert
    assert_eq!(parsed.raw_sql, sql);
    assert_eq!(parameter_count(&parsed), workload.parameters, "{sql}");
    (workload.verify)(&parsed.statement);
}

pub(super) fn should_preserve_projection_parameters(parsed: &ParsedStatement, width: usize) {
    // Arrange
    let select = select(&parsed.statement);
    let expected = 1..=width;

    // Act
    let observed = select.projection.iter().zip(expected);

    // Assert
    assert_eq!(select.projection.len(), width);
    for (item, index) in observed {
        let SelectItem::Expr {
            expr: Expr::Param(parameter),
            alias: Some(alias),
        } = item
        else {
            panic!("parameter projection with a named output");
        };
        assert_eq!(*parameter, index - 1);
        assert_eq!(*alias, format!("column_{index}"));
    }
}

const GRAMMAR: [Grammar; 13] = [
    Grammar {
        label: "joins",
        sql: "/* feed /* sources */ */ SELECT d.id, t.title, p.group_id FROM docs AS d \
              JOIN titles AS t ON t.id = d.id LEFT JOIN permissions AS p ON p.id = d.id \
              WHERE d.id >= $1 ORDER BY d.id LIMIT $2",
        parameters: 2,
        verify: |statement| {
            let select = select(statement);
            let QuerySource::Join { left, kind, .. } = &select.source else {
                panic!("outer joined source");
            };
            assert_eq!(*kind, JoinKind::Left);
            assert!(matches!(
                left.as_ref(),
                QuerySource::Join {
                    kind: JoinKind::Inner,
                    ..
                }
            ));
            assert_eq!(select.projection.len(), 3);
            assert_eq!(select.order.len(), 1);
            assert!(select.filter.is_some());
            assert!(matches!(select.limit, Some(Expr::Param(1))));
        },
    },
    Grammar {
        label: "nested_cte_set",
        sql: NESTED_CTE,
        parameters: 3,
        verify: |statement| {
            let select = select(statement);
            assert_eq!(select.ctes.len(), 2);
            assert_eq!(select.ctes[0].name, "source");
            assert_eq!(select.ctes[1].name, "pair");
            let cassie_sql::ast::CteQuery::Simple(pair) = &select.ctes[1].query else {
                panic!("SELECT CTE");
            };
            let pair = self::select(&pair.statement);
            assert_eq!(
                pair.set.as_ref().expect("UNION ALL").operator,
                SetOperator::UnionAll
            );
            assert!(
                matches!(&select.source, QuerySource::Subquery { alias, .. } if alias == "ordered")
            );
        },
    },
    Grammar {
        label: "windows",
        sql: "SELECT id, sum(value) FILTER (WHERE keep) OVER \
              (PARTITION BY tenant ORDER BY id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) \
              AS running FROM measurements",
        parameters: 0,
        verify: |statement| {
            let SelectItem::WindowFunction { function, alias } = &select(statement).projection[1]
            else {
                panic!("windowed aggregate");
            };
            assert_eq!(alias.as_deref(), Some("running"));
            assert_eq!(function.args.len(), 1);
            assert_eq!(function.partition_by.len(), 1);
            assert_eq!(function.order_by.len(), 1);
            assert!(
                matches!(function.filter.as_deref(), Some(Expr::Column(name)) if name == "keep")
            );
            assert!(function.frame.is_some());
        },
    },
    Grammar {
        label: "json_table",
        sql: "SELECT j.ordinal, j.n FROM JSON_TABLE($1::jsonb, '$[*]' \
              COLUMNS (ordinal FOR ORDINALITY, n INT PATH '$.n')) AS j",
        parameters: 1,
        verify: |statement| {
            let TableFunctionForm::JsonTable(spec) = table_form(&select(statement).source, "j")
            else {
                panic!("JSON_TABLE form");
            };
            assert_eq!(spec.path, "$[*]");
            let columns = spec.output_columns();
            assert_eq!(columns[0].0, "ordinal");
            assert_eq!(columns[1].0, "n");
            assert_eq!(columns.len(), 2);
        },
    },
    Grammar {
        label: "graph_table",
        sql: "SELECT g.src, g.dst FROM GRAPH_TABLE (social MATCH (a IS person) \
              -[IS knows]-> (b IS person) COLUMNS (a.id AS src, b.id AS dst)) AS g",
        parameters: 0,
        verify: |statement| {
            let TableFunctionForm::GraphTable(table) = table_form(&select(statement).source, "g")
            else {
                panic!("GRAPH_TABLE form");
            };
            assert_eq!(table.path.steps.len(), 1);
            assert_eq!(table.columns.len(), 2);
        },
    },
    Grammar {
        label: "dml_insert",
        sql: INSERT,
        parameters: 4,
        verify: |statement| {
            let QueryStatement::Insert(insert) = statement else {
                panic!("INSERT")
            };
            assert_eq!(insert.columns, ["id", "title"]);
            assert!(
                matches!(&insert.source, InsertSource::Values(rows) if rows.len() == 2 && rows.iter().all(|row| row.len() == 2))
            );
            let conflict = insert.on_conflict.as_ref().expect("conflict action");
            assert_eq!(conflict.target_fields, ["id"]);
            assert!(
                matches!(&conflict.action, InsertConflictAction::DoUpdate { assignments, .. } if assignments.len() == 1)
            );
            assert_eq!(insert.returning.len(), 2);
        },
    },
    Grammar {
        label: "dml_update",
        sql: UPDATE,
        parameters: 1,
        verify: |statement| {
            let QueryStatement::Update(update) = statement else {
                panic!("UPDATE")
            };
            assert_eq!(update.assignments[0].0, "title");
            assert!(update.from.is_some());
            assert!(update.filter.is_some());
            assert_eq!(update.returning.len(), 2);
        },
    },
    Grammar {
        label: "dml_delete",
        sql: "DELETE FROM docs AS d USING expired AS e WHERE d.id = e.id AND e.tenant = $1 \
              RETURNING d.id",
        parameters: 1,
        verify: |statement| {
            let QueryStatement::Delete(delete) = statement else {
                panic!("DELETE")
            };
            assert_eq!(delete.alias.as_deref(), Some("d"));
            assert!(delete.using.is_some());
            assert!(delete.filter.is_some());
            assert_eq!(delete.returning.len(), 1);
        },
    },
    Grammar {
        label: "dml_merge",
        sql: "WITH incoming(id, title) AS (VALUES (1, 'updated'), (2, 'inserted')) \
              MERGE INTO docs AS d USING incoming AS s ON d.id = s.id \
              WHEN MATCHED THEN UPDATE SET title = s.title \
              WHEN NOT MATCHED THEN INSERT (id, title) VALUES (s.id, s.title) \
              RETURNING d.id, d.title",
        parameters: 0,
        verify: |statement| {
            let QueryStatement::Merge(merge) = statement else {
                panic!("MERGE")
            };
            assert_eq!(merge.ctes.len(), 1);
            assert_eq!(merge.clauses.len(), 2);
            assert_eq!(merge.returning.len(), 2);
        },
    },
    Grammar {
        label: "ddl_table",
        sql: TABLE,
        parameters: 0,
        verify: |statement| {
            let QueryStatement::CreateTable(table) = statement else {
                panic!("CREATE TABLE")
            };
            assert_eq!(table.fields.len(), 3);
            assert_eq!(table.fields[1].name, "title");
            let title = &table.fields[1].constraints[0];
            assert!(title.not_null);
            assert_eq!(
                title
                    .default_value
                    .as_ref()
                    .and_then(serde_json::Value::as_str),
                Some("new")
            );
            assert!(table.fields[2].constraints[0].check.is_some());
        },
    },
    Grammar {
        label: "ddl_index",
        sql: "CREATE INDEX published_docs ON docs (tenant, created DESC, id DESC) \
              INCLUDE (title) WHERE status = 'published'",
        parameters: 0,
        verify: |statement| {
            let QueryStatement::CreateIndex(index) = statement else {
                panic!("CREATE INDEX")
            };
            assert_eq!(index.fields, ["tenant", "created", "id"]);
            assert_eq!(index.include_fields, ["title"]);
            assert!(index.predicate.is_some());
        },
    },
    Grammar {
        label: "ddl_routine",
        sql: "CREATE FUNCTION next_score(score INT) RETURNS INT IMMUTABLE \
              AS $body$ SELECT score + 1 $body$ LANGUAGE sql",
        parameters: 0,
        verify: |statement| {
            let QueryStatement::CreateFunction(function) = statement else {
                panic!("CREATE FUNCTION")
            };
            assert_eq!(function.name, "next_score");
            assert_eq!(function.args.len(), 1);
            assert_eq!(function.args[0].name, "score");
            assert!(matches!(function.volatility, Volatility::Immutable));
            assert_eq!(function.body, "score + 1");
        },
    },
    Grammar {
        label: "ddl_maintenance",
        sql: ROLLUP,
        parameters: 0,
        verify: |statement| {
            let QueryStatement::CreateRollup(rollup) = statement else {
                panic!("CREATE ROLLUP")
            };
            assert_eq!(rollup.source, "events");
            assert_eq!(rollup.bucket.name, "time_bucket");
            assert_eq!(rollup.group_by.len(), 1);
            assert_eq!(rollup.aggregates.len(), 1);
            assert_eq!(rollup.aggregates[0].output_name(), "total");
        },
    },
];

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for workload in &GRAMMAR {
        let case = case("grammar", workload.label, 1, OperationUnit::Statement)
            .parameter("statement_bytes", workload.sql.len().to_string());
        if runner.is_enabled(&case) {
            let setup_started = Instant::now();
            should_parse_the_declared_structure(workload);
            runner.measure_counted_batch(
                with_setup_time(case, setup_started.elapsed()),
                STATEMENT_INVOCATIONS,
                || parse_one(workload.sql),
            );
        }
    }
}

fn select(statement: &QueryStatement) -> &SelectStatement {
    let QueryStatement::Select(select) = statement else {
        panic!("SELECT");
    };
    select
}

fn table_form<'a>(source: &'a QuerySource, expected_alias: &str) -> &'a TableFunctionForm {
    let QuerySource::Aliased { source, alias, .. } = source else {
        panic!("aliased table function");
    };
    assert_eq!(alias, expected_alias);
    let QuerySource::TableFunction {
        form: Some(form), ..
    } = source.as_ref()
    else {
        panic!("table function with a declared form");
    };
    form
}
