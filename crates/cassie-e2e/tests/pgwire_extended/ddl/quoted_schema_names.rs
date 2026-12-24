//! A quoted schema name may hold a space (#2138).

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows};

#[test]
fn should_use_a_schema_whose_name_holds_a_space() {
    // Arrange
    let role = format!(
        "CREATE ROLE schema_reader LOGIN PASSWORD '{}'",
        test_root_password()
    );
    let setup = [
        role.clone(),
        "CREATE SCHEMA \"My Schema\"".to_owned(),
        "CREATE SCHEMA IF NOT EXISTS \"My Schema\"".to_owned(),
        "CREATE TABLE \"My Schema\".t (id INT PRIMARY KEY)".to_owned(),
        "INSERT INTO \"My Schema\".t VALUES (1)".to_owned(),
        "GRANT USAGE ON SCHEMA \"My Schema\" TO schema_reader".to_owned(),
        "GRANT SELECT ON ALL TABLES IN SCHEMA \"My Schema\" TO schema_reader".to_owned(),
    ];

    // Act
    let (read, renamed, left) = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in &setup {
            admin.rows(sql).await;
        }
        let mut reader = fixture
            .connect_as("schema_reader", test_root_password())
            .await;
        let read = reader.rows("SELECT id FROM \"My Schema\".t").await;
        admin
            .rows("ALTER SCHEMA \"My Schema\" RENAME TO \"Your Own Schema\"")
            .await;
        let renamed = reader.rows("SELECT id FROM \"Your Own Schema\".t").await;
        admin.rows("DROP TABLE \"Your Own Schema\".t").await;
        admin.rows("DROP SCHEMA \"Your Own Schema\"").await;
        let left = admin
            .rows(
                "SELECT schema_name FROM information_schema.schemata \
                 WHERE schema_name = 'Your Own Schema' OR schema_name = 'My Schema'",
            )
            .await;
        (read, renamed, left)
    });

    // Assert
    let one = vec![vec![Some("1".to_owned())]];
    assert_eq!((read, renamed, left), (one.clone(), one, Rows::new()));
}

#[test]
fn should_refuse_an_unquoted_schema_name_with_a_space() {
    // Arrange
    let statements = [
        "CREATE SCHEMA My Schema",
        "CREATE SCHEMA \"My\" Schema",
        "DROP SCHEMA My Schema",
        "ALTER SCHEMA My Schema RENAME TO other",
        "ALTER SCHEMA kept RENAME TO My Schema",
    ];

    // Act
    let accepted = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows("CREATE SCHEMA kept").await;
        let mut accepted = Vec::new();
        for sql in statements {
            if wire::error_code(&admin.frames(sql).await).is_none() {
                accepted.push(sql);
            }
        }
        accepted
    });

    // Assert
    assert_eq!(accepted, Vec::<&str>::new());
}
