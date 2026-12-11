use super::*;

#[test]
fn should_enforce_table_unique_nulls_not_distinct_constraint() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("table_unique_nulls_not_distinct").await;
        let (client, connection) = server.connect().await;

        // Act
        let created = client
            .batch_execute(
                "CREATE TABLE compat_unique_nulls_not_distinct (value INT, \
                   CONSTRAINT compat_unique_nulls_not_distinct_key \
                   UNIQUE NULLS NOT DISTINCT (value))",
            )
            .await;
        let index_metadata = if created.is_ok() {
            Some(
                client
                    .query_one(
                        "SELECT constraint_row.conindid = index_row.indexrelid, \
                                index_row.indnullsnotdistinct \
                         FROM pg_catalog.pg_constraint AS constraint_row \
                         JOIN pg_catalog.pg_index AS index_row \
                           ON index_row.indexrelid = constraint_row.conindid \
                         WHERE constraint_row.conname = \
                           'compat_unique_nulls_not_distinct_key'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let (first_null, duplicate_null, rows) = if created.is_ok() {
            let first_null = client
                .execute(
                    "INSERT INTO compat_unique_nulls_not_distinct VALUES (NULL)",
                    &[],
                )
                .await;
            let duplicate_null = if first_null.is_ok() {
                Some(
                    client
                        .execute(
                            "INSERT INTO compat_unique_nulls_not_distinct VALUES (NULL)",
                            &[],
                        )
                        .await,
                )
            } else {
                None
            };
            let rows = if duplicate_null.as_ref().is_some_and(Result::is_err) {
                client
                    .query("SELECT value FROM compat_unique_nulls_not_distinct", &[])
                    .await
                    .ok()
            } else {
                None
            };
            (Some(first_null), duplicate_null, rows)
        } else {
            (None, None, None)
        };
        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(
            created.is_ok(),
            "table UNIQUE NULLS NOT DISTINCT should be accepted: {created:?}"
        );
        assert_eq!(
            first_null
                .expect("insert the first NULL key")
                .expect("the first NULL key should be accepted"),
            1
        );
        let index_metadata = index_metadata
            .expect("inspect the backing index metadata")
            .expect("read the unique constraint's backing index");
        assert!(index_metadata.get::<_, bool>(0));
        assert!(index_metadata.get::<_, bool>(1));
        let duplicate_null = duplicate_null
            .expect("attempt a duplicate NULL key")
            .expect_err("a table unique constraint must treat NULL keys as equal");
        assert_eq!(db_error(&duplicate_null).code().code(), "23505");
        assert_eq!(rows.expect("read the remaining row").len(), 1);
    });
}

#[test]
fn should_enforce_composite_unique_nulls_not_distinct_constraint() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("composite_unique_nulls_not_distinct").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute(
                "CREATE TABLE compat_composite_unique_nulls_not_distinct \
                   (tenant_id INT, key_value INT, \
                    CONSTRAINT compat_composite_unique_nulls_not_distinct_key \
                    UNIQUE NULLS NOT DISTINCT (tenant_id, key_value))",
            )
            .await
            .expect("create a composite unique constraint with NND NULL policy");

        // Act
        client
            .execute(
                "INSERT INTO compat_composite_unique_nulls_not_distinct VALUES (1, NULL)",
                &[],
            )
            .await
            .expect("insert the first composite NULL key");
        client
            .execute(
                "INSERT INTO compat_composite_unique_nulls_not_distinct VALUES (2, NULL)",
                &[],
            )
            .await
            .expect("a different leading key may also have a NULL value");
        let duplicate_null = client
            .execute(
                "INSERT INTO compat_composite_unique_nulls_not_distinct VALUES (1, NULL)",
                &[],
            )
            .await
            .expect_err("a repeated composite key containing NULL must conflict");
        let metadata = client
            .query_one(
                "SELECT index_row.indnullsnotdistinct FROM pg_catalog.pg_index index_row \
                 JOIN pg_catalog.pg_class index_class ON index_row.indexrelid = index_class.oid \
                 JOIN pg_catalog.pg_namespace namespace ON index_class.relnamespace = namespace.oid \
                 WHERE index_class.relname = 'compat_composite_unique_nulls_not_distinct_key' \
                   AND namespace.nspname = 'public'",
                &[],
            )
            .await
            .expect("inspect the composite constraint backing index");

        // Assert
        assert_eq!(db_error(&duplicate_null).code().code(), "23505");
        assert!(metadata.get::<_, bool>(0));
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_drop_unique_constraint_backing_index_with_constraint() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("unique_constraint_index_lifecycle").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute(
                "CREATE TABLE compat_unique_constraint_index (value INT, \
                   CONSTRAINT compat_unique_constraint_index_key UNIQUE (value))",
            )
            .await
            .expect("create a table with a unique constraint");

        // Act
        let blocked_index_drop = client
            .batch_execute("DROP INDEX compat_unique_constraint_index_key")
            .await
            .expect_err("the unique constraint must own its backing index");
        client
            .batch_execute(
                "ALTER TABLE compat_unique_constraint_index \
                 DROP CONSTRAINT compat_unique_constraint_index_key",
            )
            .await
            .expect("drop the constraint and its backing index");
        let remaining_indexes = client
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_class \
                 WHERE relname = 'compat_unique_constraint_index_key'",
                &[],
            )
            .await
            .expect("inspect index cleanup");

        // Assert
        assert_eq!(db_error(&blocked_index_drop).code().code(), "2BP01");
        assert_eq!(remaining_indexes.get::<_, i64>(0), 0);
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_accept_explicit_not_deferrable_on_added_named_unique_constraints() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("alter_unique_not_deferrable").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute(
                "CREATE TABLE compat_alter_unique_plain (scope_id INT, external_id TEXT)",
            )
            .await
            .expect("create ordinary unique constraint table");
        client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_plain \
                 ADD CONSTRAINT compat_alter_unique_plain_key \
                 UNIQUE (scope_id, external_id) NOT DEFERRABLE",
            )
            .await
            .expect("add explicitly immediate ordinary unique constraint");
        client
            .batch_execute("CREATE TABLE compat_alter_unique_nnd (value INT)")
            .await
            .expect("create NULLS NOT DISTINCT table");
        client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_nnd \
                 ADD CONSTRAINT compat_alter_unique_nnd_key \
                 UNIQUE NULLS NOT DISTINCT (value) NOT DEFERRABLE",
            )
            .await
            .expect("add explicitly immediate NULLS NOT DISTINCT constraint");
        client
            .batch_execute(
                "CREATE TABLE compat_alter_unique_rollback (scope_id INT, external_id TEXT)",
            )
            .await
            .expect("create rollback constraint table");

        // Act
        let plain_timings = client
            .query(
                "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                 WHERE conname = 'compat_alter_unique_plain_key'",
                &[],
            )
            .await
            .expect("read ordinary unique timing rows");
        let nnd_timing = client
            .query_one(
                "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                 WHERE conname = 'compat_alter_unique_nnd_key'",
                &[],
            )
            .await
            .expect("read NULLS NOT DISTINCT timing");
        let first_plain_null = client
            .execute(
                "INSERT INTO compat_alter_unique_plain VALUES (1, NULL)",
                &[],
            )
            .await;
        let second_plain_null = if first_plain_null.is_ok() {
            Some(
                client
                    .execute(
                        "INSERT INTO compat_alter_unique_plain VALUES (1, NULL)",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let first_plain_value = client
            .execute(
                "INSERT INTO compat_alter_unique_plain VALUES (2, 'same')",
                &[],
            )
            .await;
        let duplicate_plain_value = if first_plain_value.is_ok() {
            Some(
                client
                    .execute(
                        "INSERT INTO compat_alter_unique_plain VALUES (2, 'same')",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let first_nnd_null = client
            .execute("INSERT INTO compat_alter_unique_nnd VALUES (NULL)", &[])
            .await;
        let duplicate_nnd_null = if first_nnd_null.is_ok() {
            Some(
                client
                    .execute("INSERT INTO compat_alter_unique_nnd VALUES (NULL)", &[])
                    .await,
            )
        } else {
            None
        };
        let first_nnd_value = client
            .execute("INSERT INTO compat_alter_unique_nnd VALUES (7)", &[])
            .await;
        let duplicate_nnd_value = if first_nnd_value.is_ok() {
            Some(
                client
                    .execute("INSERT INTO compat_alter_unique_nnd VALUES (7)", &[])
                    .await,
            )
        } else {
            None
        };
        client
            .batch_execute("BEGIN")
            .await
            .expect("begin the explicit-immediate constraint rollback");
        client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_rollback \
                 ADD CONSTRAINT compat_alter_unique_rollback_key \
                 UNIQUE (scope_id) NOT DEFERRABLE",
            )
            .await
            .expect("add a valid explicit-immediate constraint before rollback");
        client
            .batch_execute("ROLLBACK")
            .await
            .expect("roll back a valid explicit-immediate constraint");
        let rolled_back_count = client
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_constraint \
                 WHERE conname = 'compat_alter_unique_rollback_key'",
                &[],
            )
            .await
            .expect("inspect rolled-back constraint");
        client
            .execute(
                "INSERT INTO compat_alter_unique_rollback VALUES (3, 'first'), (3, 'second')",
                &[],
            )
            .await
            .expect("the rollback must remove its temporary uniqueness rule");
        let contradictory_timing = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_plain \
                 ADD CONSTRAINT compat_alter_unique_bad_timing UNIQUE (external_id) \
                 NOT DEFERRABLE INITIALLY DEFERRED",
            )
            .await;
        let deferred_timing = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_plain \
                 ADD CONSTRAINT compat_alter_unique_deferred UNIQUE (external_id) \
                 DEFERRABLE INITIALLY DEFERRED",
            )
            .await;

        // Assert
        assert!(
            !plain_timings.is_empty(),
            "the named ordinary unique constraint should have catalog rows"
        );
        for plain_timing in plain_timings {
            assert!(!plain_timing.get::<_, bool>(0));
            assert!(!plain_timing.get::<_, bool>(1));
        }
        assert!(!nnd_timing.get::<_, bool>(0));
        assert!(!nnd_timing.get::<_, bool>(1));
        assert_eq!(first_plain_null.expect("insert first ordinary NULL key"), 1);
        assert_eq!(
            second_plain_null
                .expect("insert second ordinary NULL key")
                .expect("ordinary unique constraints permit duplicate NULL keys"),
            1
        );
        assert_eq!(first_plain_value.expect("insert first ordinary key"), 1);
        assert_eq!(
            db_error(
                &duplicate_plain_value
                    .expect("attempt duplicate ordinary key")
                    .expect_err("ordinary unique keys reject duplicates")
            )
            .code()
            .code(),
            "23505"
        );
        assert_eq!(first_nnd_null.expect("insert first NND NULL key"), 1);
        assert_eq!(
            db_error(
                &duplicate_nnd_null
                    .expect("attempt duplicate NND NULL key")
                    .expect_err("NULLS NOT DISTINCT treats NULL keys as equal")
            )
            .code()
            .code(),
            "23505"
        );
        assert_eq!(first_nnd_value.expect("insert first NND value"), 1);
        assert_eq!(
            db_error(
                &duplicate_nnd_value
                    .expect("attempt duplicate NND value")
                    .expect_err("NULLS NOT DISTINCT also rejects duplicate values")
            )
            .code()
            .code(),
            "23505"
        );
        assert_eq!(rolled_back_count.get::<_, i64>(0), 0);
        assert!(contradictory_timing.is_err());
        assert!(deferred_timing.is_err());
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_accept_initially_immediate_on_added_named_unique_constraints() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("alter_unique_initially_immediate").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute(
                "CREATE TABLE compat_alter_unique_initially_immediate_plain (value INT)",
            )
            .await
            .expect("create ordinary unique table");
        client
            .batch_execute(
                "CREATE TABLE compat_alter_unique_initially_immediate_nnd (value INT)",
            )
            .await
            .expect("create NULLS NOT DISTINCT table");
        client
            .batch_execute("CREATE TABLE compat_alter_unique_initially_deferred (value INT)")
            .await
            .expect("create initially-deferred constraint table");

        // Act
        let plain_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_initially_immediate_plain \
                 ADD CONSTRAINT compat_alter_unique_initially_immediate_plain_key \
                 UNIQUE (value) NOT DEFERRABLE INITIALLY IMMEDIATE",
            )
            .await;
        let nnd_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_initially_immediate_nnd \
                 ADD CONSTRAINT compat_alter_unique_initially_immediate_nnd_key \
                 UNIQUE NULLS NOT DISTINCT (value) NOT DEFERRABLE INITIALLY IMMEDIATE",
            )
            .await;
        let plain_timing = client
            .query_one(
                "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                 WHERE conname = 'compat_alter_unique_initially_immediate_plain_key'",
                &[],
            )
            .await;
        let nnd_timing = client
            .query_one(
                "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                 WHERE conname = 'compat_alter_unique_initially_immediate_nnd_key'",
                &[],
            )
            .await;
        let deferred = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_initially_deferred \
                 ADD CONSTRAINT compat_alter_unique_initially_deferred_key UNIQUE (value) \
                 NOT DEFERRABLE INITIALLY DEFERRED",
            )
            .await;

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(
            plain_added.is_ok(),
            "ordinary UNIQUE with explicit immediate timing should be accepted: {plain_added:?}"
        );
        assert!(
            nnd_added.is_ok(),
            "UNIQUE NULLS NOT DISTINCT with explicit immediate timing should be accepted: {nnd_added:?}"
        );
        let plain_timing = plain_timing.expect("read ordinary unique timing");
        let nnd_timing = nnd_timing.expect("read NULLS NOT DISTINCT timing");
        assert!(!plain_timing.get::<_, bool>(0));
        assert!(!plain_timing.get::<_, bool>(1));
        assert!(!nnd_timing.get::<_, bool>(0));
        assert!(!nnd_timing.get::<_, bool>(1));
        assert!(deferred.is_err(), "initially deferred must remain rejected");
    });
}

#[test]
fn should_accept_immediate_unique_timing_before_a_comment_with_timing_words() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("alter_unique_timing_comment").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_alter_unique_comment_plain (value INT)")
            .await
            .expect("create ordinary unique table");
        client
            .batch_execute("CREATE TABLE compat_alter_unique_comment_nnd (value INT)")
            .await
            .expect("create NULLS NOT DISTINCT table");

        // Act
        let plain_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_comment_plain \
                 ADD CONSTRAINT compat_alter_unique_comment_plain_key \
                 UNIQUE (value) NOT DEFERRABLE INITIALLY IMMEDIATE /* not deferred */",
            )
            .await;
        let nnd_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_comment_nnd \
                 ADD CONSTRAINT compat_alter_unique_comment_nnd_key \
                 UNIQUE NULLS NOT DISTINCT (value) NOT DEFERRABLE INITIALLY IMMEDIATE \
                 /* not deferred */",
            )
            .await;
        let plain_timing = if plain_added.is_ok() {
            Some(
                client
                    .query_one(
                        "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                         WHERE conname = 'compat_alter_unique_comment_plain_key'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let nnd_timing = if nnd_added.is_ok() {
            Some(
                client
                    .query_one(
                        "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                         WHERE conname = 'compat_alter_unique_comment_nnd_key'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(
            plain_added.is_ok(),
            "ordinary UNIQUE with a trailing comment should be accepted: {plain_added:?}"
        );
        assert!(
            nnd_added.is_ok(),
            "UNIQUE NULLS NOT DISTINCT with a trailing comment should be accepted: {nnd_added:?}"
        );
        for timing in [plain_timing, nnd_timing] {
            let timing = timing.expect("read timing for an accepted unique constraint");
            let timing = timing.expect("read the accepted unique constraint timing");
            assert!(!timing.get::<_, bool>(0));
            assert!(!timing.get::<_, bool>(1));
        }
    });
}

#[test]
fn should_accept_immediate_unique_timing_after_a_comment_separator() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("alter_unique_comment_boundary").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_alter_unique_boundary_plain (value INT)")
            .await
            .expect("create ordinary unique table");
        client
            .batch_execute("CREATE TABLE compat_alter_unique_boundary_nnd (value INT)")
            .await
            .expect("create NULLS NOT DISTINCT table");

        // Act
        let plain_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_boundary_plain \
                 ADD CONSTRAINT compat_alter_unique_boundary_plain_key \
                 UNIQUE (value)/* not deferred */NOT DEFERRABLE INITIALLY IMMEDIATE",
            )
            .await;
        let nnd_added = client
            .batch_execute(
                "ALTER TABLE compat_alter_unique_boundary_nnd \
                 ADD CONSTRAINT compat_alter_unique_boundary_nnd_key \
                 UNIQUE NULLS NOT DISTINCT (value)/* not deferred */NOT DEFERRABLE \
                 INITIALLY IMMEDIATE",
            )
            .await;
        let plain_timing = if plain_added.is_ok() {
            Some(
                client
                    .query_one(
                        "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                         WHERE conname = 'compat_alter_unique_boundary_plain_key'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let nnd_timing = if nnd_added.is_ok() {
            Some(
                client
                    .query_one(
                        "SELECT condeferrable, condeferred FROM pg_catalog.pg_constraint \
                         WHERE conname = 'compat_alter_unique_boundary_nnd_key'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(
            plain_added.is_ok(),
            "ordinary UNIQUE with a comment separator should be accepted: {plain_added:?}"
        );
        assert!(
            nnd_added.is_ok(),
            "UNIQUE NULLS NOT DISTINCT with a comment separator should be accepted: {nnd_added:?}"
        );
        for timing in [plain_timing, nnd_timing] {
            let timing = timing.expect("read timing for an accepted unique constraint");
            let timing = timing.expect("read the accepted unique constraint timing");
            assert!(!timing.get::<_, bool>(0));
            assert!(!timing.get::<_, bool>(1));
        }
    });
}
