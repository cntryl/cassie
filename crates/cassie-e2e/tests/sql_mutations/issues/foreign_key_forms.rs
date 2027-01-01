//! Foreign key forms: deferred checks, `NOT VALID` and keys
//! over several columns. Expected results are those of `PostgreSQL`.

use crate::support_sql_fixture::sql_fixture;
use crate::support_sql_script::{sql, Database};

/// Refs #2519.
#[test]
fn should_check_a_deferred_foreign_key_at_commit() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "CREATE TABLE b (id INT PRIMARY KEY, a_id INT)",
    ]);
    let script = [
        sql("ALTER TABLE b ADD CONSTRAINT fk FOREIGN KEY (a_id) REFERENCES a(id) DEFERRABLE INITIALLY DEFERRED").completes("ALTER TABLE"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO b VALUES (1, 7)").completes("INSERT 0 1"),
        sql("INSERT INTO a VALUES (7)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO b VALUES (2, 8)").completes("INSERT 0 1"),
        sql("COMMIT").fails("23503"),
        sql("INSERT INTO b VALUES (2, 8)").fails("23503"),
        sql("SELECT id, a_id FROM b").returns(&["1|7"]),
        sql("SELECT condeferrable, condeferred FROM pg_constraint WHERE conname = 'fk'").returns(&["t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2783.
#[test]
fn should_check_a_deferred_foreign_key_of_the_same_transaction_at_commit() {
    // Arrange
    const DEFERRED: &str = "REFERENCES a (id) DEFERRABLE INITIALLY DEFERRED";
    let new_table = format!("CREATE TABLE b (a_id INT {DEFERRED})");
    let new_key = format!("ALTER TABLE old ADD FOREIGN KEY (a_id) {DEFERRED}");
    let transactions: [(&[&str], bool); 7] = [
        (&[&new_table, "INSERT INTO b VALUES (8)"], false),
        (&[&new_table, "INSERT INTO b VALUES (7)"], true),
        (
            &[
                &new_table,
                "INSERT INTO b VALUES (8)",
                "INSERT INTO a VALUES (8)",
            ],
            true,
        ),
        (
            &[&new_table, "INSERT INTO b VALUES (7)", "DELETE FROM a"],
            false,
        ),
        (&[&new_key, "INSERT INTO old VALUES (8)"], false),
        (&[&new_key, "INSERT INTO old VALUES (7)"], true),
        (
            &[
                "CREATE TABLE b (a_id INT REFERENCES a (id) DEFERRABLE)",
                "SET CONSTRAINTS ALL DEFERRED",
                "INSERT INTO b VALUES (8)",
            ],
            false,
        ),
    ];
    let mut differences = String::new();

    // Act
    for (statements, commits) in transactions {
        let mut database = Database::with(&[
            "CREATE TABLE a (id INT PRIMARY KEY)",
            "CREATE TABLE old (a_id INT)",
            "INSERT INTO a VALUES (7)",
        ]);
        let mut script = vec![sql("BEGIN").completes("BEGIN")];
        script.extend(statements.iter().map(|text| sql(text).succeeds()));
        script.push(if commits {
            sql("COMMIT").completes("COMMIT")
        } else {
            sql("COMMIT").fails("23503")
        });
        differences += &database.differences(&script);
    }

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2519.
#[test]
fn should_check_a_deferred_foreign_key_at_once_after_set_constraints() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "CREATE TABLE b (id INT PRIMARY KEY, a_id INT)",
    ]);
    let script = [
        sql("ALTER TABLE b ADD CONSTRAINT fk FOREIGN KEY (a_id) REFERENCES a(id) DEFERRABLE INITIALLY DEFERRED").completes("ALTER TABLE"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS fk IMMEDIATE").completes("SET CONSTRAINTS"),
        sql("INSERT INTO b VALUES (2, 8)").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS ALL IMMEDIATE").completes("SET CONSTRAINTS"),
        sql("INSERT INTO b VALUES (2, 8)").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO b VALUES (2, 8)").completes("INSERT 0 1"),
        sql("SET CONSTRAINTS fk IMMEDIATE").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2519.
#[test]
fn should_run_the_actions_of_a_deferred_foreign_key_at_once() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "INSERT INTO a VALUES (7)",
    ]);
    let script = [
        sql("CREATE TABLE cd (id INT, a_id INT REFERENCES a(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED)").completes("CREATE TABLE"),
        sql("INSERT INTO cd VALUES (1, 7)").completes("INSERT 0 1"),
        sql("BEGIN").completes("BEGIN"),
        sql("DELETE FROM a WHERE id = 7").completes("DELETE 1"),
        sql("SELECT count(*) FROM cd").returns(&["0"]),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2595.
#[test]
fn should_add_a_foreign_key_as_not_valid_as_well_as_validate_it_later() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE TABLE f (id INT PRIMARY KEY, t_id INT)",
        "INSERT INTO f VALUES (1, 99)",
    ]);
    let script = [
        sql("ALTER TABLE f ADD CONSTRAINT fk1 FOREIGN KEY (t_id) REFERENCES t (id) NOT VALID")
            .completes("ALTER TABLE"),
        sql("INSERT INTO f VALUES (2, 98)").fails("23503"),
        sql("SELECT id, t_id FROM f").returns(&["1|99"]),
        sql("SELECT convalidated FROM pg_constraint WHERE conname = 'fk1'").returns(&["f"]),
        sql("ALTER TABLE f VALIDATE CONSTRAINT fk1").fails("23503"),
        sql("UPDATE f SET t_id = NULL").completes("UPDATE 1"),
        sql("ALTER TABLE f VALIDATE CONSTRAINT fk1").completes("ALTER TABLE"),
        sql("SELECT convalidated FROM pg_constraint WHERE conname = 'fk1'").returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2595.
#[test]
fn should_accept_validate_of_a_foreign_key_that_is_already_checked() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE TABLE f (id INT PRIMARY KEY, t_id INT)",
        "ALTER TABLE f ADD CONSTRAINT fk2 FOREIGN KEY (t_id) REFERENCES t (id)",
    ]);
    let script = [
        sql("ALTER TABLE f VALIDATE CONSTRAINT fk2").completes("ALTER TABLE"),
        sql("ALTER TABLE f VALIDATE CONSTRAINT nothere").fails("42704"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_enforce_a_foreign_key_over_two_columns_with_its_actions() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE hd (tenant TEXT, oid INT, PRIMARY KEY (tenant, oid))",
        "INSERT INTO hd VALUES ('a', 1), ('a', 2), ('b', 1)",
    ]);
    let script = [
        sql("CREATE TABLE ln (id INT PRIMARY KEY, tenant TEXT, oid INT, FOREIGN KEY (tenant, oid) REFERENCES hd (tenant, oid) ON DELETE CASCADE ON UPDATE CASCADE)").completes("CREATE TABLE"),
        sql("INSERT INTO ln VALUES (1, 'a', 1), (2, 'a', 2), (3, 'b', 1), (4, NULL, 9), (5, 'z', NULL)").completes("INSERT 0 5"),
        sql("INSERT INTO ln VALUES (6, 'b', 2)").fails("23503"),
        sql("UPDATE ln SET oid = 2 WHERE id = 3").fails("23503"),
        sql("COPY ln FROM STDIN").copy_input("7\tb\t2\n").fails("23503"),
        sql("DELETE FROM hd WHERE tenant = 'a' AND oid = 1").completes("DELETE 1"),
        sql("UPDATE hd SET oid = 5 WHERE tenant = 'a' AND oid = 2").completes("UPDATE 1"),
        sql("SELECT id, tenant, oid FROM ln ORDER BY id").returns(&["2|a|5", "3|b|1", "4|NULL|9", "5|z|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_add_a_foreign_key_over_two_columns_to_a_table_with_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE hd (tenant TEXT, oid INT, PRIMARY KEY (tenant, oid))",
        "INSERT INTO hd VALUES ('b', 1)",
        "CREATE TABLE al (tenant TEXT, oid INT)",
        "INSERT INTO al VALUES ('b', 7)",
    ]);
    let script = [
        sql("ALTER TABLE al ADD CONSTRAINT al_fk FOREIGN KEY (tenant, oid) REFERENCES hd")
            .fails("23503"),
        sql("DELETE FROM al").completes("DELETE 1"),
        sql("ALTER TABLE al ADD CONSTRAINT al_fk FOREIGN KEY (tenant, oid) REFERENCES hd")
            .completes("ALTER TABLE"),
        sql("INSERT INTO al VALUES ('b', 7)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Parent key type, child key type, a value both hold and another value.
fn key_pairs() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    let families: [(&[&str], &str, &str); 3] = [
        (
            &[
                "SMALLINT",
                "INT",
                "BIGINT",
                "NUMERIC",
                "NUMERIC(6,2)",
                "REAL",
                "DOUBLE PRECISION",
            ],
            "1",
            "2",
        ),
        (&["TEXT", "VARCHAR(10)", "CHAR(4)"], "ab", "cd"),
        (
            &["DATE", "TIMESTAMP", "TIMESTAMPTZ"],
            "2026-01-02",
            "2026-01-03",
        ),
    ];
    let mut pairs = Vec::new();
    for (types, value, other) in families {
        for parent in types {
            for child in types {
                pairs.push((*parent, *child, value, other));
            }
        }
    }
    pairs
}

/// What goes wrong for one accepted pair of key types, with `action` on the
/// reference. `None` if `CREATE TABLE` refuses the pair.
fn protection_of(
    (parent, child, value, other): (&str, &str, &str, &str),
    indexed: bool,
    cascade: bool,
) -> Option<Vec<String>> {
    let fixture = sql_fixture(
        "foreign-key-types",
        &[&format!("CREATE TABLE p (id {parent} PRIMARY KEY)")],
    );
    let action = if cascade { " ON DELETE CASCADE" } else { "" };
    fixture
        .execute(&format!(
            "CREATE TABLE c (x {child} REFERENCES p (id){action})"
        ))
        .ok()?;
    if indexed {
        let _ = fixture.rows("CREATE INDEX c_x ON c (x)");
    }
    let _ = fixture.rows(&format!("INSERT INTO p VALUES ('{value}')"));
    let state = |sql: &str| {
        fixture
            .execute(sql)
            .map_or_else(|error| error.sql_state().to_owned(), |_| "ok".to_owned())
    };
    let mut wrong = Vec::new();
    let mut expect = |sql: String, expected: &str| {
        let got = state(&sql);
        if got != expected {
            wrong.push(format!("{parent} <- {child}: {sql}: {got}, not {expected}"));
        }
    };
    expect(format!("INSERT INTO c VALUES ('{value}')"), "ok");
    if cascade {
        expect("DELETE FROM p".to_owned(), "ok");
        let left = fixture.rows("SELECT x FROM c").len();
        if left != 0 {
            wrong.push(format!("{parent} <- {child}: the cascade left {left} rows"));
        }
    } else {
        expect("DELETE FROM p".to_owned(), "23503");
        expect(format!("UPDATE p SET id = '{other}'"), "23503");
    }
    Some(wrong)
}

/// Refs #2432.
#[test]
fn should_protect_parents_for_every_pair_of_key_types_a_foreign_key_accepts() {
    // Arrange
    let pairs = key_pairs();
    let reported = [
        ("NUMERIC(6,2)", "INT"),
        ("NUMERIC", "INT"),
        ("TIMESTAMP", "DATE"),
    ];

    // Act
    let mut wrong = Vec::new();
    let mut refused = Vec::new();
    for pair in pairs {
        for (indexed, cascade) in [(false, false), (true, false), (false, true), (true, true)] {
            match protection_of(pair, indexed, cascade) {
                Some(found) => wrong.extend(found),
                None => refused.push((pair.0, pair.1)),
            }
        }
    }

    // Assert
    assert!(
        reported.iter().all(|pair| !refused.contains(pair)),
        "{refused:?}"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Refs #2432.
#[test]
fn should_match_a_time_stamp_to_a_date_key_only_at_midnight() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (d DATE PRIMARY KEY)",
        "INSERT INTO p VALUES ('infinity'), ('0044-03-15 BC'), ('2026-01-01')",
        "CREATE TABLE c (t TIMESTAMP REFERENCES p(d) ON UPDATE CASCADE)",
    ]);
    let script = [
        sql("INSERT INTO c VALUES ('2026-01-01 05:00')").fails("23503"),
        sql("INSERT INTO c VALUES ('2026-01-01 00:00'), ('infinity'), ('0044-03-15 00:00 BC')")
            .completes("INSERT 0 3"),
        sql("DELETE FROM p WHERE d = 'infinity'").fails("23503"),
        sql("UPDATE p SET d = '0045-03-15 BC' WHERE d = '0044-03-15 BC'").completes("UPDATE 1"),
        sql("SELECT t FROM c ORDER BY t").returns(&[
            "0045-03-15 00:00:00 BC",
            "2026-01-01 00:00:00",
            "infinity",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_match_a_key_over_reordered_columns_of_other_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (a NUMERIC, b TIMESTAMP, \"C\" TEXT, UNIQUE (\"C\", a, b))",
        "INSERT INTO p VALUES (1.0, '2024-01-01', 'x'), (2, '2024-01-02', 'y')",
        "CREATE TABLE c (id INT, a INT, b DATE, c TEXT, FOREIGN KEY (a, b, c) REFERENCES p (a, b, \"C\") ON UPDATE CASCADE)",
        "CREATE INDEX c_c ON c (c)",
    ]);
    let script = [
        sql("INSERT INTO c VALUES (1, 1, '2024-01-01', 'x'), (2, 2, '2024-01-02', 'y')").completes("INSERT 0 2"),
        sql("INSERT INTO c VALUES (3, 1, '2024-01-02', 'x')").fails("23503"),
        sql("UPDATE p SET a = 7.00, \"C\" = 'z' WHERE \"C\" = 'x'").completes("UPDATE 1"),
        sql("SELECT id, a, b, c FROM c ORDER BY id").returns(&["1|7|2024-01-01|z", "2|2|2024-01-02|y"]),
        sql("DELETE FROM p WHERE \"C\" = 'z'").fails("23503"),
        sql("SELECT column_name, position_in_unique_constraint FROM information_schema.key_column_usage WHERE table_name = 'c' ORDER BY ordinal_position").returns(&["a|2", "b|3", "c|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_keep_a_key_over_two_columns_through_changes_of_both_tables() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE hd (tenant TEXT, oid INT, PRIMARY KEY (tenant, oid))",
        "INSERT INTO hd VALUES ('b', 2)",
        "CREATE TABLE ln (tenant TEXT, oid INT, CONSTRAINT nk FOREIGN KEY (tenant, oid) REFERENCES hd)",
        "INSERT INTO ln VALUES ('b', 2)",
    ]);
    let script = [
        sql("ALTER TABLE hd DROP CONSTRAINT hd_pkey").fails("2BP01"),
        sql("ALTER TABLE hd DROP COLUMN oid").fails("2BP01"),
        sql("DROP TABLE hd").fails("2BP01"),
        sql("ALTER TABLE hd RENAME COLUMN oid TO \"Order\"").completes("ALTER TABLE"),
        sql("ALTER TABLE ln RENAME COLUMN tenant TO firm").completes("ALTER TABLE"),
        sql("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'nk'")
            .returns(&["FOREIGN KEY (firm, oid) REFERENCES hd(tenant, \"Order\")"]),
        sql("INSERT INTO ln VALUES ('b', 3)").fails("23503"),
        sql("DELETE FROM hd").fails("23503"),
        sql("ALTER TABLE ln DROP COLUMN oid").completes("ALTER TABLE"),
        sql("SELECT count(*) FROM pg_constraint WHERE conname = 'nk'").returns(&["0"]),
        sql("DELETE FROM hd").completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_set_every_column_of_a_key_with_set_null_as_well_as_set_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE hd (tenant TEXT, oid INT, PRIMARY KEY (tenant, oid))",
        "INSERT INTO hd VALUES ('a', 5), ('b', 1), ('b', 2)",
        "CREATE TABLE sn (id INT, tenant TEXT DEFAULT 'b', oid INT DEFAULT 2, FOREIGN KEY (oid, tenant) REFERENCES hd (oid, tenant) ON DELETE SET NULL ON UPDATE SET DEFAULT)",
        "INSERT INTO sn VALUES (1, 'b', 1), (2, 'a', 5)",
    ]);
    let script = [
        sql("UPDATE hd SET oid = 6 WHERE tenant = 'a'").completes("UPDATE 1"),
        sql("DELETE FROM hd WHERE tenant = 'b' AND oid = 1").completes("DELETE 1"),
        sql("SELECT id, tenant, oid FROM sn ORDER BY id").returns(&["1|NULL|NULL", "2|b|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2603.
#[test]
fn should_refuse_a_key_over_columns_that_are_no_key_of_the_other_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE hd (tenant TEXT, oid INT, note TEXT, PRIMARY KEY (tenant, oid))",
    ]);
    let script = [
        sql("CREATE TABLE e (a TEXT, b INT, FOREIGN KEY (a, b) REFERENCES hd (tenant))")
            .fails("42830"),
        sql("CREATE TABLE e (a TEXT, b TEXT, FOREIGN KEY (a, b) REFERENCES hd (tenant, note))")
            .fails("42830"),
        sql("CREATE TABLE e (a TEXT, b TEXT, FOREIGN KEY (a, b) REFERENCES hd (tenant, tenant))")
            .fails("42830"),
        sql("CREATE TABLE e (a TEXT, b TEXT, FOREIGN KEY (a, b) REFERENCES hd)").fails("42804"),
        sql("CREATE TABLE e (a TEXT, FOREIGN KEY (a, x) REFERENCES hd)").fails("42703"),
        sql("CREATE TABLE e (a TEXT, FOREIGN KEY (a) REFERENCES hd)").fails("42830"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2519.
#[test]
fn should_defer_the_refusal_of_a_removed_parent() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "CREATE TABLE b (id INT, a_id INT CONSTRAINT bk REFERENCES a DEFERRABLE)",
        "INSERT INTO a VALUES (7)",
        "INSERT INTO b VALUES (1, 7)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DELETE FROM a").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS bk DEFERRED").completes("SET CONSTRAINTS"),
        sql("DELETE FROM a").completes("DELETE 1"),
        sql("INSERT INTO a VALUES (7)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS ALL DEFERRED").completes("SET CONSTRAINTS"),
        sql("DELETE FROM a").completes("DELETE 1"),
        sql("COMMIT").fails("23503"),
        sql("SELECT count(*) FROM a").returns(&["1"]),
        sql("BEGIN").completes("BEGIN"),
        sql("DELETE FROM a").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2519.
#[test]
fn should_restore_the_constraint_timing_with_a_savepoint() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "CREATE TABLE b (id INT, a_id INT CONSTRAINT bk REFERENCES a DEFERRABLE INITIALLY DEFERRED, x INT CONSTRAINT nk REFERENCES a)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("SET CONSTRAINTS ALL IMMEDIATE").completes("SET CONSTRAINTS"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("INSERT INTO b VALUES (4, 44)").completes("INSERT 0 1"),
        sql("DELETE FROM b").completes("DELETE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS nothere DEFERRED").fails("42704"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("BEGIN").completes("BEGIN"),
        sql("SET CONSTRAINTS nk DEFERRED").fails("42809"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2595.
#[test]
fn should_change_other_columns_of_a_row_that_a_not_valid_key_skipped() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE TABLE f (id INT, t_id INT, note TEXT)",
        "INSERT INTO f VALUES (1, 99, 'old')",
        "ALTER TABLE f ADD CONSTRAINT fk FOREIGN KEY (t_id) REFERENCES t NOT VALID",
    ]);
    let script = [
        sql("UPDATE f SET note = 'new'").completes("UPDATE 1"),
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE f SET note = 'newer'").completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("UPDATE f SET t_id = 98").fails("23503"),
        sql("ALTER TABLE f ALTER COLUMN t_id TYPE BIGINT").completes("ALTER TABLE"),
        sql("SELECT t_id, note FROM f").returns(&["99|newer"]),
        sql("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'fk'")
            .returns(&["FOREIGN KEY (t_id) REFERENCES t(id) NOT VALID"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
