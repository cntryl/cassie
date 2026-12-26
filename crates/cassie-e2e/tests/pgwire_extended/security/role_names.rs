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

/// Runs a statement that holds a password and returns its `SQLSTATE`. The
/// statement itself is never printed.
async fn run_with_password(admin: &mut WireSession, statement: String) -> Option<String> {
    wire::error_code(&admin.frames(&statement).await)
}

async fn create_role(admin: &mut WireSession, name: &str, password: &str) -> Option<String> {
    let statement = format!("CREATE ROLE {name} LOGIN PASSWORD '{password}'");
    run_with_password(admin, statement).await
}

/// The name of the role that `user` logs in as with `password`.
fn logs_in_as(fixture: &WireFixture, user: &str, password: &str) -> Option<String> {
    fixture
        .cassie
        .authenticate_role(user, Some(password), None)
        .ok()
        .map(|session| session.user.clone())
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

async fn revoke_before_drop(admin: &mut WireSession, quoted: &str) {
    let denied = admin.frames(&format!("DROP ROLE {quoted}")).await;
    assert_eq!(wire::error_code(&denied).as_deref(), Some("2BP01"));
    admin
        .rows(&format!("REVOKE USAGE ON SCHEMA public FROM {quoted}"))
        .await;
    admin
        .rows(&format!(
            "REVOKE CONNECT ON DATABASE postgres FROM {quoted}"
        ))
        .await;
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

fn name(value: &str) -> String {
    value.to_owned()
}

#[test]
fn should_store_a_quoted_role_name_without_its_quotes() {
    // Arrange
    let created = ["\"lower\"", "\"MixedRole\"", "\"we\"\"ird role\"", "Folded"];

    // Act
    let names = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for role in created {
            admin.create_login_role(role).await;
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
fn should_keep_the_spaces_of_a_quoted_role_name() {
    // Arrange
    let created = ["\" reader \"", "\"reader \"", "reader"];

    // Act
    let (refused, names, user, left) = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        let mut refused = Vec::new();
        for role in created {
            refused.extend(create_role(&mut admin, role, test_root_password()).await);
        }
        let names = role_names(&mut admin).await;
        let user = logs_in_as(&fixture, " reader ", test_root_password());
        admin.frames("DROP ROLE \" reader \"").await;
        (refused, names, user, role_names(&mut admin).await)
    });

    // Assert
    assert_eq!(refused, Vec::<String>::new());
    assert_eq!(names, [" reader ", "reader", "reader ", "root"]);
    assert_eq!(user.as_deref(), Some(" reader "));
    assert_eq!(left, ["reader", "reader ", "root"]);
}

#[test]
fn should_find_a_role_with_spaces_that_was_stored_with_quotes() {
    // Arrange
    let stored = "\" old \"";

    // Act
    let (user, refused, left) = with_wire_fixture(|fixture| async move {
        create_stored_quoted_role(&fixture, stored, test_root_password());
        let user = logs_in_as(&fixture, " old ", test_root_password());
        let mut admin = fixture.connect().await;
        let refused = refused(&mut admin, &["DROP ROLE \" old \""]).await;
        (user, refused, role_names(&mut admin).await)
    });

    // Assert
    assert_eq!(user.as_deref(), Some(stored));
    assert_eq!(refused, Vec::new());
    assert_eq!(left, ["root"]);
}

#[test]
fn should_log_in_a_quoted_role_under_its_name() {
    // Arrange
    let created = "\"MixedRole\"";

    // Act
    let user = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.create_login_role(created).await;
        let mut role = fixture.connect_as("MixedRole", test_root_password()).await;
        role.rows("SELECT current_user").await
    });

    // Assert
    assert_eq!(user, vec![vec![Some(name("MixedRole"))]]);
}

#[test]
fn should_find_a_quoted_role_in_grant_alter_drop() {
    // Arrange
    let privilege = "SELECT has_table_privilege('MixedRole', 'src', 'SELECT')";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.create_login_role("\"MixedRole\"").await;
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
                &["REVOKE SELECT ON TABLE src FROM \"MixedRole\""],
            )
            .await,
        );
        let revoked = admin.rows(privilege).await;
        let alter = format!("ALTER ROLE \"MixedRole\" PASSWORD '{}'", other_password());
        let alter_error = run_with_password(&mut admin, alter).await;
        let altered = logs_in_as(&fixture, "MixedRole", &other_password());
        revoke_before_drop(&mut admin, "\"MixedRole\"").await;
        failures.extend(refused(&mut admin, &["DROP ROLE \"MixedRole\""]).await);
        (
            failures,
            granted,
            revoked,
            (alter_error, altered),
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
            (None, Some(name("MixedRole"))),
            vec!["root".to_owned()],
        )
    );
}

/// What each statement about a role returns, with `quoted` as its name in SQL.
async fn role_statements(admin: &mut WireSession, quoted: &str) -> Vec<(String, String)> {
    let statements = [
        format!("REVOKE CONNECT ON DATABASE postgres FROM {quoted}"),
        format!("GRANT CONNECT ON DATABASE postgres TO {quoted}"),
        format!("GRANT USAGE ON SCHEMA public TO {quoted}"),
        format!("GRANT SELECT ON TABLE src TO {quoted}"),
        format!("ALTER ROLE {quoted} NOLOGIN"),
        format!("ALTER ROLE {quoted} LOGIN"),
    ];
    refused(admin, &statements.each_ref().map(String::as_str)).await
}

#[test]
fn should_use_a_role_whose_name_is_no_valid_path() {
    // Arrange
    let roles = [
        ("\"we\"\"ird role\"", "we\"ird role"),
        ("\"a.b.c.d\"", "a.b.c.d"),
        ("\".\"", "."),
    ];
    for (quoted, role) in roles {
        let privilege = format!("SELECT has_table_privilege('{role}', 'src', 'SELECT')");
        let revoke = format!("REVOKE SELECT ON TABLE src FROM {quoted}");
        let drop = format!("DROP ROLE {quoted}");

        // Act
        let outcome = with_wire_fixture(|fixture| async move {
            let mut admin = fixture.connect().await;
            admin.rows(TABLE).await;
            admin.create_login_role(quoted).await;
            let mut failures = role_statements(&mut admin, quoted).await;
            let granted = admin.rows(&privilege).await;
            let mut session = fixture.connect_as(role, test_root_password()).await;
            let user = session.rows("SELECT current_user").await;
            failures.extend(refused(&mut admin, &[&revoke]).await);
            let revoked = admin.rows(&privilege).await;
            revoke_before_drop(&mut admin, quoted).await;
            failures.extend(refused(&mut admin, &[&drop]).await);
            (
                failures,
                granted,
                user,
                revoked,
                role_names(&mut admin).await,
            )
        });

        // Assert
        assert_eq!(
            outcome,
            (
                Vec::new(),
                flags(&["t"]),
                flags(&[role]),
                flags(&["f"]),
                vec!["root".to_owned()],
            ),
            "{quoted}"
        );
    }
}

#[test]
fn should_keep_roles_that_differ_in_case_apart() {
    // Arrange
    let quoted = "\"Reader\"";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.create_login_role("reader").await;
        let refused = create_role(&mut admin, quoted, &other_password()).await;
        admin.rows(TABLE).await;
        admin.rows("GRANT SELECT ON TABLE src TO \"Reader\"").await;
        let privileges = admin
            .rows(
                "SELECT has_table_privilege('Reader', 'src', 'SELECT'), \
                 has_table_privilege('reader', 'src', 'SELECT')",
            )
            .await;
        (
            (refused, privileges),
            logs_in_as(&fixture, "Reader", &other_password()),
            logs_in_as(&fixture, "reader", test_root_password()),
            logs_in_as(&fixture, "reader", &other_password()),
        )
    });

    // Assert
    assert_eq!(
        outcome,
        (
            (None, flags(&["t", "f"])),
            Some(name("Reader")),
            Some(name("reader")),
            None
        )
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
    assert_eq!(
        logins,
        [Some(name(stored)), Some(name(stored)), Some(name(stored))]
    );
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
                ],
            )
            .await,
        );
        revoke_before_drop(&mut admin, "\"MixedRole\"").await;
        failures.extend(refused(&mut admin, &["DROP ROLE \"MixedRole\""]).await);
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
        let refused = create_role(&mut admin, "lower", &other_password()).await;
        create_stored_quoted_role(&fixture, stored, test_root_password());
        admin.rows(TABLE).await;
        admin.rows("GRANT USAGE ON SCHEMA public TO lower").await;
        admin.rows("GRANT SELECT ON TABLE src TO \"lower\"").await;
        let granted = admin.rows(privilege).await;
        (
            (refused, granted),
            logs_in_as(&fixture, "lower", &other_password()),
            logs_in_as(&fixture, "lower", test_root_password()),
            logs_in_as(&fixture, stored, test_root_password()),
            logs_in_as(&fixture, stored, &other_password()),
        )
    });

    // Assert
    assert_eq!(
        outcome,
        (
            (None, flags(&["t", "f"])),
            Some(name("lower")),
            None,
            Some(name(stored)),
            None
        )
    );
}

#[test]
fn should_refuse_a_new_role_under_the_name_of_a_stored_quoted_one() {
    // Arrange
    let stored = "\"lower\"";
    let attempted = ["lower", "\"Lower\""];

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        create_stored_quoted_role(&fixture, stored, test_root_password());
        let mut admin = fixture.connect().await;
        let mut accepted = Vec::new();
        for role in attempted {
            let refused = create_role(&mut admin, role, &other_password()).await;
            if refused.is_none() {
                accepted.push(role);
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
    let created = "\"Root\"";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(TABLE).await;
        let refused = create_role(&mut admin, created, &other_password()).await;
        let mut role = fixture.connect_as("Root", &other_password()).await;
        let before = wire::error_code(&role.frames("CREATE TABLE made (id INT)").await);
        let read = wire::error_code(&role.frames("SELECT id FROM src").await);
        admin.rows("DROP ROLE \"Root\"").await;
        let dropped = wire::error_code(&role.frames("SELECT id FROM src").await);
        (
            (refused, before),
            read,
            dropped,
            logs_in_as(&fixture, "root", test_root_password()),
        )
    });

    // Assert
    let denied = Some(name("42501"));
    assert_eq!(
        outcome,
        (
            (None, denied.clone()),
            denied.clone(),
            denied,
            Some(name("root"))
        )
    );
}
