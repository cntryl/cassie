//! A role without administrative rights cannot use a sequence default through
//! an insert that gives fewer values than the table has columns.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{text_rows, with_wire_fixture};

const GRANTS: [&str; 4] = [
    "GRANT CONNECT ON DATABASE postgres TO short_writer",
    "GRANT USAGE ON SCHEMA public TO short_writer",
    "GRANT SELECT, INSERT ON TABLE numbered TO short_writer",
    "GRANT SELECT ON TABLE single TO short_writer",
];

#[test]
fn should_refuse_a_short_insert_that_needs_a_sequence_default() {
    // Arrange
    // The values of a `*` cannot be counted before the statement runs.
    let writes = [
        ("INSERT INTO numbered VALUES (1)", "42501"),
        ("INSERT INTO numbered SELECT 2", "42501"),
        ("INSERT INTO numbered SELECT * FROM (SELECT 3) s", "42501"),
        ("INSERT INTO numbered SELECT * FROM single", "42501"),
        (
            "MERGE INTO numbered USING (VALUES (5)) s(k) ON numbered.v = s.k \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k)",
            "42501",
        ),
    ];

    with_wire_fixture(|fixture| async move {
        let mut root = fixture.connect().await;
        root.rows("CREATE TABLE numbered (v INT, id SERIAL)").await;
        root.rows("CREATE TABLE single (v INT)").await;
        root.rows("INSERT INTO single VALUES (6)").await;
        root.create_login_role("short_writer").await;
        for grant in GRANTS {
            root.rows(grant).await;
        }
        let mut role = fixture
            .connect_as("short_writer", test_root_password())
            .await;

        // Act
        let mut refused = Vec::new();
        for (write, _) in writes {
            let frames = role.frames(write).await;
            refused.push((write, wire::error_code(&frames)));
        }
        role.rows("INSERT INTO numbered VALUES (4, 40)").await;
        root.rows("INSERT INTO numbered SELECT * FROM single").await;
        let stored = root.rows("SELECT v, id FROM numbered ORDER BY v").await;

        // Assert
        assert_eq!(
            refused,
            writes
                .map(|(write, code)| (write, Some(code.to_owned())))
                .to_vec()
        );
        // The sequence gives its first value to the role that may use it.
        assert_eq!(stored, text_rows("4:40 6:1"));
    });
}

#[test]
fn should_refuse_a_qualified_star_that_needs_a_sequence_default() {
    // Arrange
    let writes = [
        "INSERT INTO filled SELECT o.* FROM one_column o",
        "INSERT INTO filled SELECT * FROM one_column",
        "INSERT INTO filled SELECT id FROM one_column",
        "INSERT INTO filled SELECT s.* FROM (SELECT o.* FROM one_column o) s",
        "WITH w AS (SELECT o.* FROM one_column o) INSERT INTO filled SELECT w.* FROM w",
        "INSERT INTO filled SELECT o.* FROM one_column o CROSS JOIN one_column other",
    ];

    with_wire_fixture(|fixture| async move {
        let mut root = fixture.connect().await;
        root.rows("CREATE TABLE filled (a TEXT, id SERIAL, z INT)")
            .await;
        root.rows("CREATE TABLE one_column (id TEXT)").await;
        root.rows("INSERT INTO one_column VALUES ('o')").await;
        root.create_login_role("star_writer").await;
        for grant in [
            "GRANT CONNECT ON DATABASE postgres TO star_writer",
            "GRANT USAGE ON SCHEMA public TO star_writer",
            "GRANT SELECT, INSERT ON TABLE filled TO star_writer",
            "GRANT SELECT ON TABLE one_column TO star_writer",
        ] {
            root.rows(grant).await;
        }
        let mut role = fixture
            .connect_as("star_writer", test_root_password())
            .await;

        // Act
        let mut refused = Vec::new();
        for write in writes {
            let frames = role.frames(write).await;
            refused.push((write, wire::error_code(&frames)));
        }
        let given = "INSERT INTO filled SELECT o.*, 7 FROM one_column o RETURNING a, id";
        let given = role.rows(given).await;

        // Assert
        assert_eq!(
            refused,
            writes
                .map(|write| (write, Some("42501".to_owned())))
                .to_vec()
        );
        assert_eq!(given, text_rows("o:7"));
    });
}
