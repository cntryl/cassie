//! Every selected #826/#839 DDL form publishes and rolls back through Parse/Bind/Execute.

use crate::support_pgwire as wire;
use crate::support_pgwire_cancel_session::{command_tag, ready_status, scalar, CancelSession};

#[path = "extended_ddl_form_cases.rs"]
mod cases;

use cases::{Form, FORMS};

fn tag_matches(tag: Option<String>, expected: &str, label: &str) {
    let tag = tag.unwrap_or_else(|| panic!("{label}: no CommandComplete"));
    assert!(
        tag.starts_with(expected),
        "{label}: command tag {tag:?} should start with {expected:?}"
    );
}

async fn prepared_session(form: &Form) -> CancelSession {
    let mut session = CancelSession::start().await;
    for sql in form.setup {
        let frames = session.owner(sql).await;
        assert_eq!(
            wire::error_code(&frames),
            None,
            "{}: setup {sql} failed",
            form.name
        );
    }
    assert_eq!(
        scalar(&session.observer(form.probe).await).as_deref(),
        Some(form.before),
        "{}: probe before",
        form.name
    );
    session
}

/// Explicit block: private until COMMIT, discarded by ROLLBACK, re-run and published.
async fn run_explicit(form: &Form) {
    let label = format!("{} (explicit)", form.name);
    let mut session = prepared_session(form).await;
    if !form.explicit {
        // Unselected for staging: the block rejects it deterministically and recovers.
        assert_eq!(ready_status(&session.owner("BEGIN").await), Some(b'T'));
        let rejected = session.owner_prepare("form_ddl_rejected", form.ddl).await;
        assert_eq!(
            wire::error_code(&rejected).as_deref(),
            Some("0A000"),
            "{label}"
        );
        assert_eq!(ready_status(&session.owner("ROLLBACK").await), Some(b'I'));
        assert_eq!(
            scalar(&session.owner(form.probe).await).as_deref(),
            Some(form.before),
            "{label}: rejected form changed nothing"
        );
        session.finish().await;
        return;
    }
    for attempt in ["ROLLBACK", "COMMIT"] {
        assert_eq!(ready_status(&session.owner("BEGIN").await), Some(b'T'));
        let name = format!("form_ddl_{}", attempt.to_lowercase());
        let prepared = session.owner_prepare(&name, form.ddl).await;
        assert_eq!(wire::error_code(&prepared), None, "{label}: prepare");
        let executed = session.owner_execute(&name).await;
        assert_eq!(wire::error_code(&executed), None, "{label}: execute");
        assert_eq!(ready_status(&executed), Some(b'T'), "{label}: block status");
        tag_matches(command_tag(&executed), form.tag, &label);
        assert_eq!(
            scalar(&session.owner(form.probe).await).as_deref(),
            Some(form.after),
            "{label}: owner sees its staged change"
        );
        assert_eq!(
            scalar(&session.observer(form.probe).await).as_deref(),
            Some(form.before),
            "{label}: observer is isolated before {attempt}"
        );
        let finished = session.owner(attempt).await;
        assert_eq!(ready_status(&finished), Some(b'I'), "{label}: {attempt}");
        let expected = if attempt == "COMMIT" {
            form.after
        } else {
            form.before
        };
        for (who, frames) in [
            ("owner", session.owner(form.probe).await),
            ("observer", session.observer(form.probe).await),
        ] {
            assert_eq!(
                scalar(&frames).as_deref(),
                Some(expected),
                "{label}: {who} after {attempt}"
            );
        }
    }
    session.finish().await;
}

/// Implicit Parse/Bind/Execute/Sync publishes before the cycle returns ready.
async fn run_implicit(form: &Form) {
    let label = format!("{} (implicit)", form.name);
    let mut session = prepared_session(form).await;
    let executed = session
        .owner_frames(vec![
            wire::parse_frame("form_ddl", form.ddl),
            wire::bind_frame("form_portal", "form_ddl", &[]),
            wire::execute_frame("form_portal"),
            wire::sync_frame(),
        ])
        .await;
    assert_eq!(wire::error_code(&executed), None, "{label}: execute");
    assert_eq!(ready_status(&executed), Some(b'I'), "{label}: ready status");
    tag_matches(command_tag(&executed), form.tag, &label);
    assert_eq!(
        scalar(&session.observer(form.probe).await).as_deref(),
        Some(form.after),
        "{label}: observer sees the published change"
    );
    session.finish().await;
}

#[test]
fn should_publish_every_selected_ddl_form_through_extended_protocol() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // Act
    let completed = runtime.block_on(async {
        let mut completed = 0;
        for form in FORMS {
            run_explicit(form).await;
            run_implicit(form).await;
            completed += 1;
        }
        completed
    });

    // Assert
    assert_eq!(completed, FORMS.len(), "every form ran in both boundaries");
}

struct PrimaryKeyTimingCase {
    create: &'static str,
    add_key: &'static str,
    insert: &'static str,
    insert_null: &'static str,
    columns: &'static [&'static str],
}

const PRIMARY_KEY_CASES: &[PrimaryKeyTimingCase] = &[
    PrimaryKeyTimingCase {
        create: "CREATE TABLE pk_timing_single (id INT)",
        add_key: "ALTER TABLE pk_timing_single ADD CONSTRAINT timing_pk PRIMARY KEY (id)",
        insert: "INSERT INTO pk_timing_single VALUES (1)",
        insert_null: "INSERT INTO pk_timing_single VALUES (NULL)",
        columns: &["id"],
    },
    PrimaryKeyTimingCase {
        create: "CREATE TABLE pk_timing_tuple (scope_id UUID, item_id UUID)",
        add_key: "ALTER TABLE pk_timing_tuple ADD CONSTRAINT timing_pk PRIMARY KEY (scope_id, item_id)",
        insert: "INSERT INTO pk_timing_tuple VALUES ('00000000-0000-0000-0000-000000000001',                  '00000000-0000-0000-0000-000000000002')",
        insert_null: "INSERT INTO pk_timing_tuple VALUES ('00000000-0000-0000-0000-000000000001', NULL)",
        columns: &["scope_id", "item_id"],
    },
];

const PRIMARY_KEY_METADATA: &str = "SELECT conname, contype, condeferrable, condeferred      FROM pg_constraint WHERE conname = 'timing_pk' ORDER BY conkey";
const PRIMARY_KEY_COLUMNS: &str = "SELECT column_name FROM information_schema.key_column_usage      WHERE constraint_name = 'timing_pk' ORDER BY ordinal_position";

fn assert_immediate_primary_key_metadata(
    metadata: &[(u8, Vec<u8>)],
    columns: &[(u8, Vec<u8>)],
    expected_columns: &[&str],
) {
    assert_eq!(wire::error_code(metadata), None);
    assert_eq!(wire::error_code(columns), None);
    let expected_row = ["timing_pk", "p", "f", "f"].map(|value| Some(value.to_owned()));
    assert_eq!(
        wire::data_rows(metadata),
        vec![expected_row.to_vec(); expected_columns.len()]
    );
    let expected_columns = expected_columns
        .iter()
        .map(|column| vec![Some((*column).to_owned())])
        .collect::<Vec<_>>();
    assert_eq!(wire::data_rows(columns), expected_columns);
}

async fn check_primary_key_timing(case: &PrimaryKeyTimingCase) -> usize {
    let mut session = CancelSession::start().await;
    assert_eq!(wire::error_code(&session.owner(case.create).await), None);
    assert_eq!(wire::error_code(&session.owner(case.insert).await), None);
    for (suffix, finish) in [(" nOt\n  DeFeRrAbLe", "ROLLBACK"), ("", "COMMIT")] {
        assert_eq!(ready_status(&session.owner("BEGIN").await), Some(b'T'));
        let added = session.owner(&format!("{}{suffix}", case.add_key)).await;
        assert_eq!(
            wire::error_code(&added),
            None,
            "adding key with {suffix:?}: {added:?}"
        );
        tag_matches(command_tag(&added), "ALTER TABLE", case.add_key);
        let metadata = session.owner(PRIMARY_KEY_METADATA).await;
        let columns = session.owner(PRIMARY_KEY_COLUMNS).await;
        assert_immediate_primary_key_metadata(&metadata, &columns, case.columns);
        let uncommitted = session.observer(PRIMARY_KEY_METADATA).await;
        assert_eq!(wire::error_code(&uncommitted), None);
        assert_eq!(
            wire::data_rows(&uncommitted),
            Vec::<Vec<Option<String>>>::new()
        );

        for (insert, expected) in [(case.insert, "23505"), (case.insert_null, "23502")] {
            assert_eq!(
                wire::error_code(&session.owner("SAVEPOINT probe").await),
                None
            );
            let rejected = session.owner(insert).await;
            assert_eq!(wire::error_code(&rejected).as_deref(), Some(expected));
            assert_eq!(
                wire::error_code(&session.owner("ROLLBACK TO SAVEPOINT probe").await),
                None
            );
            assert_eq!(
                wire::error_code(&session.owner("RELEASE SAVEPOINT probe").await),
                None
            );
        }
        assert_eq!(ready_status(&session.owner(finish).await), Some(b'I'));
        if finish == "ROLLBACK" {
            let rolled_back = session.observer(PRIMARY_KEY_METADATA).await;
            assert_eq!(wire::error_code(&rolled_back), None);
            assert_eq!(
                wire::data_rows(&rolled_back),
                Vec::<Vec<Option<String>>>::new()
            );
        }
    }
    let visible = session.observer(PRIMARY_KEY_METADATA).await;
    assert_eq!(wire::error_code(&visible), None);
    session.finish().await;
    wire::data_rows(&visible).len()
}

#[test]
fn should_install_an_immediate_named_primary_key_given_the_explicit_default_timing() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // Act
    let published = runtime.block_on(async {
        let mut published = Vec::new();
        for case in PRIMARY_KEY_CASES {
            published.push(check_primary_key_timing(case).await);
        }
        published
    });

    // Assert
    assert_eq!(published, [1, 2]);
}

#[test]
fn should_reject_an_unsupported_primary_key_timing_suffix() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let case = &PRIMARY_KEY_CASES[0];

    runtime.block_on(async {
        let mut session = CancelSession::start().await;
        assert_eq!(wire::error_code(&session.owner(case.create).await), None);

        // Act
        let mut outcomes = Vec::new();
        for suffix in [
            " DEFERRABLE",
            " DEFERRABLE INITIALLY DEFERRED",
            " DEFERRABLE INITIALLY IMMEDIATE",
            " NOT DEFERRABLE INITIALLY IMMEDIATE",
            " NOT DEFERRABLE stray",
            " NOT",
        ] {
            outcomes.push((
                suffix,
                session.owner(&format!("{}{suffix}", case.add_key)).await,
            ));
        }
        let metadata = session.observer(PRIMARY_KEY_METADATA).await;
        session.finish().await;

        // Assert
        for (suffix, frames) in outcomes {
            assert_eq!(
                wire::error_code(&frames).as_deref(),
                Some("0A000"),
                "{suffix}"
            );
        }
        assert_eq!(wire::error_code(&metadata), None);
        assert_eq!(
            wire::data_rows(&metadata),
            Vec::<Vec<Option<String>>>::new()
        );
    });
}
