//! Role names keep the spelling that quotes give them (#2134). Roles that an
//! older version stored with the quotes in their name stay usable.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture, WireSession};

const TABLE: &str = "CREATE TABLE src (id INT PRIMARY KEY)";

/// A second password, for tests that tell two roles apart.
fn other_password() -> String {
    format!("{}-other", test_root_password())
}

fn create_role(name: &str, password: &str) -> String {
    format!("CREATE ROLE {name} LOGIN PASSWORD '{password}'")
}

/// The name of the role that `user` logs in as with `password`.
fn logs_in_as(fixture: &WireFixture, user: &str, password: &str) -> Option<String> {
    fixture
        .cassie
        .authenticate_role(user, Some(password), None)
        .ok()
        .map(|session| session.user)
}

/// Creates a role as an older version did for a quoted name: in lower case,
/// with the quotes.
fn create_stored_quoted_role(fixture: &WireFixture, stored: &str, password: &str) {
    fixture
        .cassie
        .create_role(stored, true, Some(password.to_owned()), false)
        .expect("role stored with quotes");
}

/// Runs each statement and returns the refused ones with their `SQLSTATE`.
async fn refused(admin: &mut WireSession, statements: &[&str]) -> Vec<(String, String)> {
    let mut refused = Vec::new();
    for sql in statements {
        if let Some(code) = wire::error_code(&admin.frames(sql).await) {
            refused.push(((*sql).to_owned(), code));
        }
    }
    refused
}

async fn role_names(admin: &mut WireSession) -> Vec<String> {
    let mut names: Vec<String> = admin
        .rows("SELECT rolname FROM pg_roles")
        .await
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect();
    names.sort();
    names
}

fn flags(values: &[&str]) -> Rows {
    vec![values
        .iter()
        .map(|value| Some((*value).to_owned()))
        .collect()]
}

fn name(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[test]
fn should_store_a_quoted_role_name_without_its_quotes() {
    // Arrange
    let statements = [
        create_role("\"lower\"", test_root_password()),
        create_role("\"MixedRole\"", test_root_password()),
        create_role("\"we\"\"ird role\"", test_root_password()),
        create_role("Folded", test_root_password()),
    ];

    // Act
    let names = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in &statements {
            admin.rows(sql).await;
        }
        role_names(&mut admin).await
    });

    // Assert
    assert_eq!(
        names,
        ["MixedRole", "folded", "lower", "root", "we\"ird role"]
    );
}

#[test]
fn should_log_in_a_quoted_role_under_its_name() {
    // Arrange
    let create = create_role("\"MixedRole\"", test_root_password());

    // Act
    let user = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(&create).await;
        let mut role = fixture.connect_as("MixedRole", test_root_password()).await;
        role.rows("SELECT current_user").await
    });

    // Assert
    assert_eq!(user, vec![vec![name("MixedRole")]]);
}

#[test]
fn should_find_a_quoted_role_in_grant_alter_drop() {
    // Arrange
    let create = create_role("\"MixedRole\"", test_root_password());
    let alter = format!("ALTER ROLE \"MixedRole\" PASSWORD '{}'", other_password());
    let privilege = "SELECT has_table_privilege('MixedRole', 'src', 'SELECT')";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(&create).await;
        admin.rows(TABLE).await;
        let mut failures = refused(
            &mut admin,
            &[
                "REVOKE CONNECT ON DATABASE postgres FROM \"MixedRole\"",
                "GRANT CONNECT ON DATABASE postgres TO \"MixedRole\"",
                "GRANT USAGE ON SCHEMA public TO \"MixedRole\"",
                "GRANT SELECT ON TABLE src TO \"MixedRole\"",
            ],
        )
        .await;
        let granted = admin.rows(privilege).await;
        failures.extend(
            refused(
                &mut admin,
                &["REVOKE SELECT ON TABLE src FROM \"MixedRole\"", &alter],
            )
            .await,
        );
        let revoked = admin.rows(privilege).await;
        let altered = logs_in_as(&fixture, "MixedRole", &other_password());
        failures.extend(refused(&mut admin, &["DROP ROLE \"MixedRole\""]).await);
        (
            failures,
            granted,
            revoked,
            altered,
            role_names(&mut admin).await,
        )
    });

    // Assert
    assert_eq!(
        outcome,
        (
            Vec::new(),
            flags(&["t"]),
            flags(&["f"]),
            name("MixedRole"),
            vec!["root".to_owned()],
        )
    );
}

#[test]
fn should_keep_roles_that_differ_in_case_apart() {
    // Arrange
    let quoted = create_role("\"Reader\"", &other_password());
    let folded = create_role("reader", test_root_password());

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(&folded).await;
        admin.rows(&quoted).await;
        admin.rows(TABLE).await;
        admin.rows("GRANT SELECT ON TABLE src TO \"Reader\"").await;
        let privileges = admin
            .rows(
                "SELECT has_table_privilege('Reader', 'src', 'SELECT'), \
                 has_table_privilege('reader', 'src', 'SELECT')",
            )
            .await;
        (
            privileges,
            logs_in_as(&fixture, "Reader", &other_password()),
            logs_in_as(&fixture, "reader", test_root_password()),
            logs_in_as(&fixture, "reader", &other_password()),
        )
    });

    // Assert
    assert_eq!(
        outcome,
        (flags(&["t", "f"]), name("Reader"), name("reader"), None)
    );
}

#[test]
fn should_let_the_owner_of_a_role_stored_with_quotes_log_in() {
    // Arrange
    let stored = "\"mixedrole\"";

    // Act
    let logins = with_wire_fixture(|fixture| async move {
        create_stored_quoted_role(&fixture, stored, test_root_password());
        [stored, "mixedrole", "MixedRole"]
            .map(|user| logs_in_as(&fixture, user, test_root_password()))
    });

    // Assert
    assert_eq!(logins, [name(stored), name(stored), name(stored)]);
}

#[test]
fn should_find_a_role_stored_with_quotes_by_its_name() {
    // Arrange
    let stored = "\"mixedrole\"";
    let privilege = "SELECT has_table_privilege('MixedRole', 'src', 'SELECT'), \
                     has_table_privilege('\"mixedrole\"', 'src', 'SELECT')";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        create_stored_quoted_role(&fixture, stored, test_root_password());
        let mut admin = fixture.connect().await;
        admin.rows(TABLE).await;
        let mut failures = refused(
            &mut admin,
            &[
                "GRANT CONNECT ON DATABASE postgres TO mixedrole",
                "GRANT USAGE ON SCHEMA public TO \"MixedRole\"",
                "GRANT SELECT ON TABLE src TO \"MixedRole\"",
            ],
        )
        .await;
        let granted = admin.rows(privilege).await;
        failures.extend(
            refused(
                &mut admin,
                &[
                    "REVOKE SELECT ON TABLE src FROM mixedrole",
                    "ALTER ROLE \"MixedRole\" NOLOGIN",
                    "DROP ROLE \"MixedRole\"",
                ],
            )
            .await,
        );
        (failures, granted, role_names(&mut admin).await)
    });

    // Assert
    assert_eq!(
        outcome,
        (Vec::new(), flags(&["t", "t"]), vec!["root".to_owned()])
    );
}

#[test]
fn should_keep_a_role_stored_with_quotes_apart_from_its_namesake() {
    // Arrange
    let stored = "\"lower\"";
    let privilege = "SELECT has_table_privilege('lower', 'src', 'SELECT'), \
                     has_table_privilege('\"lower\"', 'src', 'SELECT')";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(&create_role("lower", &other_password())).await;
        create_stored_quoted_role(&fixture, stored, test_root_password());
        admin.rows(TABLE).await;
        admin.rows("GRANT USAGE ON SCHEMA public TO lower").await;
        admin.rows("GRANT SELECT ON TABLE src TO \"lower\"").await;
        let granted = admin.rows(privilege).await;
        (
            granted,
            logs_in_as(&fixture, "lower", &other_password()),
            logs_in_as(&fixture, "lower", test_root_password()),
            logs_in_as(&fixture, stored, test_root_password()),
            logs_in_as(&fixture, stored, &other_password()),
        )
    });

    // Assert
    assert_eq!(
        outcome,
        (flags(&["t", "f"]), name("lower"), None, name(stored), None)
    );
}

#[test]
fn should_refuse_a_new_role_under_the_name_of_a_stored_quoted_one() {
    // Arrange
    let stored = "\"lower\"";
    let creates = [
        create_role("lower", &other_password()),
        create_role("\"Lower\"", &other_password()),
    ];

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        create_stored_quoted_role(&fixture, stored, test_root_password());
        let mut admin = fixture.connect().await;
        let mut accepted = Vec::new();
        for sql in &creates {
            if wire::error_code(&admin.frames(sql).await).is_none() {
                accepted.push(sql.clone());
            }
        }
        (accepted, role_names(&mut admin).await)
    });

    // Assert
    assert_eq!(
        outcome,
        (Vec::new(), vec![stored.to_owned(), "root".to_owned()])
    );
}

#[test]
fn should_give_no_rights_to_a_role_named_like_the_administrator() {
    // Arrange
    let create = create_role("\"Root\"", &other_password());

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(TABLE).await;
        admin.rows(&create).await;
        let mut role = fixture.connect_as("Root", &other_password()).await;
        let before = wire::error_code(&role.frames("CREATE TABLE made (id INT)").await);
        let read = wire::error_code(&role.frames("SELECT id FROM src").await);
        admin.rows("DROP ROLE \"Root\"").await;
        let dropped = wire::error_code(&role.frames("SELECT id FROM src").await);
        (
            before,
            read,
            dropped,
            logs_in_as(&fixture, "root", test_root_password()),
        )
    });

    // Assert
    let denied = name("42501");
    assert_eq!(
        outcome,
        (denied.clone(), denied.clone(), denied, name("root"))
    );
}
