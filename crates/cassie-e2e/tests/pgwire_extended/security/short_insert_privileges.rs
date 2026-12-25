//! A role without administrative rights cannot use a sequence default through
//! an insert that gives fewer values than the table has columns.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::with_wire_fixture;

const GRANTS: [&str; 3] = [
    "GRANT CONNECT ON DATABASE postgres TO short_writer",
    "GRANT USAGE ON SCHEMA public TO short_writer",
    "GRANT SELECT, INSERT ON TABLE numbered TO short_writer",
];

#[test]
fn should_refuse_a_short_insert_that_needs_a_sequence_default() {
    // Arrange
    // The values of the last statement cannot be counted before it runs.
    let writes = [
        ("INSERT INTO numbered VALUES (1)", "42501"),
        ("INSERT INTO numbered SELECT 2", "42501"),
        ("INSERT INTO numbered SELECT * FROM (SELECT 3) s", "22000"),
        (
            "MERGE INTO numbered USING (VALUES (5)) s(k) ON numbered.v = s.k \
             WHEN NOT MATCHED THEN INSERT VALUES (s.k)",
            "42501",
        ),
    ];

    with_wire_fixture(|fixture| async move {
        let mut root = fixture.connect().await;
        root.rows("CREATE TABLE numbered (v INT, id SERIAL)").await;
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
        let stored = root.rows("SELECT v, id FROM numbered").await;

        // Assert
        assert_eq!(
            refused,
            writes
                .map(|(write, code)| (write, Some(code.to_owned())))
                .to_vec()
        );
        assert_eq!(
            stored,
            vec![vec![Some("4".to_owned()), Some("40".to_owned())]]
        );
    });
}
