//! A parent row that is deleted or gets a new key finds its children by their
//! key, or in one pass over a child table that has no index on it.

use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture, SqlFixture};

const PARENTS: i64 = 60;
const CHILDREN: i64 = 300;

fn fixture(label: &str, action: &str, indexed: bool) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TABLE parents (id BIGINT PRIMARY KEY, grp BIGINT)",
            &format!(
                "CREATE TABLE children (id BIGINT PRIMARY KEY, parent BIGINT DEFAULT 1, note TEXT, \
                 FOREIGN KEY (parent) REFERENCES parents(id) {action})"
            ),
            &format!("INSERT INTO parents SELECT i, i % 4 FROM generate_series(1, {PARENTS}) AS g(i)"),
            &format!(
                "INSERT INTO children SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 30 + 1 END, \
                 'c' || i FROM generate_series(1, {CHILDREN}) AS g(i)"
            ),
        ],
    );
    if indexed {
        fixture
            .execute("CREATE INDEX children_parent ON children (parent)")
            .expect("index");
    }
    fixture
}

/// The stored rows that `sql` reads.
fn entries_read(fixture: &SqlFixture, sql: &str) -> u64 {
    let before = fixture.cassie.midge.query_scan_entries_for_diagnostics();
    fixture.execute(sql).expect(sql);
    fixture.cassie.midge.query_scan_entries_for_diagnostics() - before
}

type Rows = Vec<Vec<Value>>;

fn contents(fixture: &SqlFixture) -> [Rows; 2] {
    [
        fixture.rows("SELECT id, grp FROM parents ORDER BY id"),
        fixture.rows("SELECT id, parent, note FROM children ORDER BY id"),
    ]
}

#[test]
fn should_read_only_the_referencing_rows_of_an_indexed_child_table() {
    // Arrange
    let restricted = fixture("fk-lookup-restrict", "", true);
    let cascading = fixture("fk-lookup-cascade", "ON DELETE CASCADE", true);
    let updating = fixture("fk-lookup-update", "ON UPDATE CASCADE", true);

    // Act
    let without_children = entries_read(&restricted, "DELETE FROM parents WHERE id = 50");
    let with_children = entries_read(&cascading, "DELETE FROM parents WHERE id = 7");
    let with_a_new_key = entries_read(&updating, "UPDATE parents SET id = 700 WHERE id = 7");

    // Assert
    let bound = 100;
    assert!(without_children < bound, "{without_children} entries");
    // A write to a table this small also reads it once to renew its hashes.
    let bound = bound + u64::try_from(CHILDREN).expect("children");
    assert!(with_children < bound, "{with_children} entries");
    assert!(with_a_new_key < bound, "{with_a_new_key} entries");
}

#[test]
fn should_read_a_child_table_without_an_index_once_for_many_parents() {
    // Arrange
    let actions = [
        "",
        "ON DELETE CASCADE",
        "ON DELETE SET NULL",
        "ON DELETE SET DEFAULT",
    ];
    let fixtures = actions.map(|action| fixture("fk-lookup-unindexed", action, false));

    // Act
    let read = fixtures.each_ref().map(|fixture| {
        // No child names one of the last thirty parents.
        entries_read(fixture, "DELETE FROM parents WHERE id > 30")
    });
    let read_with_children = fixtures[1..]
        .iter()
        .map(|fixture| entries_read(fixture, "DELETE FROM parents WHERE id BETWEEN 11 AND 30"));

    // Assert
    let bound = 5 * u64::try_from(CHILDREN).expect("children");
    for (action, read) in actions.iter().zip(read) {
        assert!(read < bound, "{read} entries for '{action}'");
    }
    for (action, read) in actions[1..].iter().zip(read_with_children) {
        assert!(
            read < 2 * bound,
            "{read} entries for '{action}' with children"
        );
    }
}

/// Runs `script` and returns every answer with what the tables then hold.
fn outcome(fixture: &SqlFixture, script: &[String]) -> (Vec<Result<(), String>>, [Rows; 2]) {
    let answers = script
        .iter()
        .map(|sql| {
            fixture
                .execute(sql)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
        .collect();
    (answers, contents(fixture))
}

#[test]
fn should_change_the_same_children_with_or_without_an_index() {
    // Arrange
    let scripts: [(&str, &[&str]); 9] = [
        ("", &["DELETE FROM parents WHERE id > 25"]),
        (
            "",
            &[
                "DELETE FROM parents WHERE id > 30",
                "UPDATE parents SET id = id + 100",
            ],
        ),
        (
            "ON DELETE CASCADE",
            &["DELETE FROM parents WHERE id BETWEEN 5 AND 45"],
        ),
        (
            "ON DELETE SET NULL",
            &["DELETE FROM parents WHERE id % 3 = 0"],
        ),
        (
            "ON DELETE SET DEFAULT",
            &["DELETE FROM parents WHERE id BETWEEN 5 AND 45"],
        ),
        // The default itself goes, so the children it was given to have no parent.
        (
            "ON DELETE SET DEFAULT",
            &["DELETE FROM parents WHERE id <= 6"],
        ),
        (
            "ON UPDATE CASCADE",
            &["UPDATE parents SET id = 1000 - id WHERE id < 20"],
        ),
        (
            "ON UPDATE SET NULL",
            &["UPDATE parents SET id = id + 100 WHERE grp = 2"],
        ),
        (
            "ON DELETE CASCADE ON UPDATE CASCADE",
            &[
                "BEGIN",
                "INSERT INTO parents VALUES (500, 1), (501, 1)",
                "INSERT INTO children VALUES (900, 500, 'new'), (901, 501, 'new')",
                "UPDATE children SET parent = 501 WHERE id IN (1, 2, 3)",
                "UPDATE parents SET id = id + 1000 WHERE id IN (7, 8, 500)",
                "DELETE FROM parents WHERE id IN (3, 4, 501, 1007)",
                "COMMIT",
            ],
        ),
    ];

    // Act
    let outcomes = scripts.map(|(action, script)| {
        let script = script.iter().map(ToString::to_string).collect::<Vec<_>>();
        let scanned = outcome(&fixture("fk-same-scanned", action, false), &script);
        let indexed = outcome(&fixture("fk-same-indexed", action, true), &script);
        (action, script, scanned, indexed)
    });

    // Assert
    for (action, script, scanned, indexed) in outcomes {
        assert_eq!(scanned, indexed, "{action}: {script:?}");
    }
}

#[test]
fn should_find_children_whose_key_is_written_differently() {
    // Arrange
    let keys = [
        ("INTERVAL", "INTERVAL '1 day'", "INTERVAL '24 hours'"),
        ("NUMERIC", "1.00", "1"),
    ];

    // Act
    let mut remaining = Vec::new();
    for (data_type, parent, child) in keys {
        for index in [false, true] {
            let fixture = sql_fixture(
                "fk-lookup-equal-keys",
                &[
                    &format!("CREATE TABLE spans (k {data_type} PRIMARY KEY)"),
                    &format!(
                        "CREATE TABLE uses (id BIGINT PRIMARY KEY, k {data_type}, \
                         FOREIGN KEY (k) REFERENCES spans(k) ON DELETE CASCADE)"
                    ),
                    &format!("INSERT INTO spans VALUES ({parent})"),
                    &format!("INSERT INTO uses VALUES (1, {child}), (2, {parent}), (3, NULL)"),
                ],
            );
            if index {
                fixture
                    .execute("CREATE INDEX uses_k ON uses (k)")
                    .expect("index");
            }
            fixture.execute("DELETE FROM spans").expect("delete");
            let rows = fixture.rows("SELECT id FROM uses ORDER BY id");
            remaining.push((data_type, index, rows));
        }
    }

    // Assert
    for (data_type, index, rows) in remaining {
        assert_eq!(rows, [[Value::Int64(3)]], "{data_type}, index: {index}");
    }
}

#[test]
fn should_change_the_same_children_for_many_parents_as_for_each_of_them() {
    // Arrange
    let parents = [2, 3, 5, 8, 13, 21, 34, 55];
    let statements = [
        ("ON DELETE CASCADE", "DELETE FROM parents WHERE id IN"),
        ("ON DELETE SET NULL", "DELETE FROM parents WHERE id IN"),
        ("ON DELETE SET DEFAULT", "DELETE FROM parents WHERE id IN"),
        (
            "ON UPDATE CASCADE",
            "UPDATE parents SET id = id + 200 WHERE id IN",
        ),
    ];
    let list = parents.map(|id| id.to_string()).join(", ");

    // Act
    let outcomes = statements.map(|(action, sql)| {
        let together = outcome(
            &fixture("fk-together", action, false),
            &[format!("{sql} ({list})")],
        );
        let apart = outcome(
            &fixture("fk-apart", action, false),
            &parents.map(|id| format!("{sql} ({id})")),
        );
        (action, together, apart)
    });

    // Assert
    for (action, (together, rows), (apart, expected)) in outcomes {
        assert!(together.iter().chain(&apart).all(Result::is_ok), "{action}");
        assert_eq!(rows, expected, "{action}");
    }
}

#[test]
fn should_delete_a_tree_that_references_itself() {
    // Arrange
    let trees = [false, true].map(|indexed| {
        let fixture = sql_fixture(
            "fk-lookup-tree",
            &[
                "CREATE TABLE nodes (id BIGINT PRIMARY KEY, parent BIGINT, \
                 FOREIGN KEY (parent) REFERENCES nodes(id) ON DELETE CASCADE)",
                "INSERT INTO nodes VALUES (1, NULL)",
                "INSERT INTO nodes SELECT i, i / 2 FROM generate_series(2, 63) AS g(i)",
            ],
        );
        if indexed {
            fixture
                .execute("CREATE INDEX nodes_parent ON nodes (parent)")
                .expect("index");
        }
        fixture
    });

    // Act
    let left = trees.map(|fixture| {
        fixture
            .execute("DELETE FROM nodes WHERE id IN (2, 6, 14, 30)")
            .expect("delete");
        fixture.rows("SELECT id FROM nodes ORDER BY id")
    });

    // Assert
    let kept = (1..=63_i64)
        .filter(|id| {
            let mut ancestors = std::iter::successors(Some(*id), |id| (*id > 1).then_some(id / 2));
            !ancestors.any(|id| [2, 6, 14, 30].contains(&id))
        })
        .map(|id| vec![Value::Int64(id)])
        .collect::<Vec<_>>();
    assert_eq!(left, [kept.clone(), kept]);
}

#[test]
fn should_delete_children_that_the_same_merge_wrote() {
    // Arrange
    let merges = [
        // 20 moves under 30 before 30 is deleted.
        "MERGE INTO nodes n USING (SELECT i FROM generate_series(1, 50) AS g(i)) s ON n.id = s.i \
         WHEN MATCHED AND n.id IN (10, 11, 12, 30) THEN DELETE \
         WHEN MATCHED AND n.id = 20 THEN UPDATE SET parent = 30",
        // 100 is inserted under 30 before 30 is deleted.
        "MERGE INTO nodes n USING (VALUES (10), (11), (12), (100), (30)) AS s(i) ON n.id = s.i \
         WHEN MATCHED THEN DELETE \
         WHEN NOT MATCHED THEN INSERT (id, parent) VALUES (s.i, 30)",
    ];

    // Act
    let left = merges.map(|merge| {
        [false, true].map(|indexed| {
            let fixture = sql_fixture(
                "fk-lookup-merge",
                &[
                    "CREATE TABLE nodes (id BIGINT PRIMARY KEY, parent BIGINT, \
                     FOREIGN KEY (parent) REFERENCES nodes(id) ON DELETE CASCADE)",
                    "INSERT INTO nodes SELECT i, NULL FROM generate_series(1, 50) AS g(i)",
                ],
            );
            if indexed {
                fixture
                    .execute("CREATE INDEX nodes_parent ON nodes (parent)")
                    .expect("index");
            }
            fixture.execute(merge).expect(merge);
            fixture.rows("SELECT id FROM nodes ORDER BY id")
        })
    });

    // Assert
    let rows_without = |deleted: &[i64]| {
        (1..=50_i64)
            .filter(|id| !deleted.contains(id))
            .map(|id| vec![Value::Int64(id)])
            .collect::<Vec<_>>()
    };
    let updated = rows_without(&[10, 11, 12, 20, 30]);
    let inserted = rows_without(&[10, 11, 12, 30]);
    assert_eq!(
        left,
        [[updated.clone(), updated], [inserted.clone(), inserted]]
    );
}
