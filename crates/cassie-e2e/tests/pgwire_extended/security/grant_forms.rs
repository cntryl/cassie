//! The usual short forms of `GRANT` and `REVOKE` on tables (#2116).

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, WireFixture, WireSession};

const SETUP: [&str; 8] = [
    "CREATE SCHEMA app",
    "CREATE SCHEMA apart",
    "CREATE TABLE app.plain (id INT)",
    "CREATE TABLE app.other (id INT)",
    "CREATE TABLE apart.kept (id INT)",
    "CREATE TABLE \"Loose, name\" (id INT)",
    "GRANT USAGE ON SCHEMA app TO g1",
    "GRANT USAGE ON SCHEMA apart TO g1",
];

const TABLES: [&str; 4] = ["app.plain", "app.other", "apart.kept", "\"Loose, name\""];

async fn prepare(fixture: &WireFixture) -> WireSession {
    let mut admin = fixture.connect().await;
    let role = format!("CREATE ROLE g1 LOGIN PASSWORD '{}'", test_root_password());
    admin.rows(&role).await;
    for sql in SETUP {
        admin.rows(sql).await;
    }
    admin
}

/// The privileges of `g1` on each table, as `SIUD` with `-` for a missing one.
async fn privileges(admin: &mut WireSession) -> Vec<String> {
    let mut held = Vec::new();
    for table in TABLES {
        let mut letters = String::new();
        for (letter, privilege) in [
            ('S', "SELECT"),
            ('I', "INSERT"),
            ('U', "UPDATE"),
            ('D', "DELETE"),
        ] {
            let rows = admin
                .rows(&format!(
                    "SELECT has_table_privilege('g1', '{table}', '{privilege}')"
                ))
                .await;
            let granted = rows[0][0].as_deref() == Some("t");
            letters.push(if granted { letter } else { '-' });
        }
        held.push(letters);
    }
    held
}

/// Runs `before`, then `statement`, and returns its `SQLSTATE` with the
/// privileges that `g1` holds afterwards.
fn outcome(
    before: &'static [&'static str],
    statement: &'static str,
) -> (Option<String>, Vec<String>) {
    with_wire_fixture(|fixture| async move {
        let mut admin = prepare(&fixture).await;
        for sql in before {
            admin.rows(sql).await;
        }
        let code = wire::error_code(&admin.frames(statement).await);
        (code, privileges(&mut admin).await)
    })
}

fn done(held: [&str; 4]) -> (Option<String>, Vec<String>) {
    (None, held.map(str::to_owned).to_vec())
}

const EVERYTHING: [&str; 2] = [
    "GRANT ALL ON ALL TABLES IN SCHEMA app, apart TO g1",
    "GRANT ALL ON \"Loose, name\" TO g1",
];

#[test]
fn should_grant_on_a_table_named_without_the_word_table() {
    // Arrange
    let grant = "GRANT SELECT ON app.plain TO g1";

    // Act
    let held = outcome(&[], grant);

    // Assert
    assert_eq!(held, done(["S---", "----", "----", "----"]));
}

#[test]
fn should_grant_on_several_tables() {
    // Arrange
    let grant = "GRANT SELECT, INSERT ON app.plain, app.other, \"Loose, name\" TO g1";

    // Act
    let held = outcome(&[], grant);

    // Assert
    assert_eq!(held, done(["SI--", "SI--", "----", "SI--"]));
}

#[test]
fn should_grant_all_privileges() {
    // Arrange
    let grants = [
        "GRANT ALL ON app.plain TO g1",
        "GRANT ALL PRIVILEGES ON TABLE app.plain TO g1",
    ];

    // Act
    let held = grants.map(|grant| outcome(&[], grant));

    // Assert
    let expected = done(["SIUD", "----", "----", "----"]);
    assert_eq!(held, [expected.clone(), expected]);
}

#[test]
fn should_grant_on_all_tables_in_a_schema() {
    // Arrange
    let grant = "GRANT SELECT ON ALL TABLES IN SCHEMA app TO g1";

    // Act
    let held = outcome(&[], grant);

    // Assert
    assert_eq!(held, done(["S---", "S---", "----", "----"]));
}

#[test]
fn should_revoke_with_the_short_forms() {
    // Arrange
    let revokes = [
        (
            "REVOKE SELECT ON app.plain FROM g1",
            ["-IUD", "SIUD", "SIUD", "SIUD"],
        ),
        (
            "REVOKE SELECT, DELETE ON app.plain, app.other FROM g1",
            ["-IU-", "-IU-", "SIUD", "SIUD"],
        ),
        (
            "REVOKE ALL PRIVILEGES ON app.plain FROM g1",
            ["----", "SIUD", "SIUD", "SIUD"],
        ),
        (
            "REVOKE ALL ON ALL TABLES IN SCHEMA app FROM g1",
            ["----", "----", "SIUD", "SIUD"],
        ),
    ];

    // Act
    let held = revokes.map(|(revoke, _)| outcome(&EVERYTHING, revoke));

    // Assert
    assert_eq!(held, revokes.map(|(_, expected)| done(expected)));
}

#[test]
fn should_change_nothing_when_one_named_table_is_missing() {
    // Arrange
    let grant = "GRANT SELECT ON app.plain, app.missing, app.other TO g1";
    let revoke = "REVOKE SELECT ON app.plain, app.missing, app.other FROM g1";

    // Act
    let (granted_code, granted) = outcome(&[], grant);
    let (revoked_code, revoked) = outcome(&EVERYTHING, revoke);

    // Assert
    assert_eq!(
        (granted_code.as_deref(), revoked_code.as_deref()),
        (Some("42P01"), Some("42P01"))
    );
    assert_eq!(granted, done(["----"; 4]).1);
    assert_eq!(revoked, done(["SIUD"; 4]).1);
}

#[test]
fn should_change_nothing_when_one_named_schema_is_missing() {
    // Arrange
    let grant = "GRANT SELECT ON ALL TABLES IN SCHEMA app, missing TO g1";

    // Act
    let (code, held) = outcome(&[], grant);

    // Assert
    assert_eq!(code.as_deref(), Some("3F000"));
    assert_eq!(held, done(["----"; 4]).1);
}

#[test]
fn should_refuse_the_forms_outside_the_contract() {
    // Arrange
    let statements = [
        "GRANT SELECT ON app.plain TO PUBLIC",
        "GRANT SELECT ON app.plain TO g1, root",
        "GRANT SELECT ON app.plain TO g1 WITH GRANT OPTION",
        "GRANT TRUNCATE ON app.plain TO g1",
        "GRANT USAGE ON app.plain TO g1",
        "GRANT SELECT ON ALL SEQUENCES IN SCHEMA app TO g1",
        "GRANT ALL ON SEQUENCE app.plain TO g1",
        "GRANT ALL ON ALL TABLES IN SCHEMA pg_catalog TO g1",
    ];

    // Act
    let accepted: Vec<_> = statements
        .into_iter()
        .filter(|statement| outcome(&[], statement).0.is_none())
        .collect();

    // Assert
    assert_eq!(accepted, Vec::<&str>::new());
}
