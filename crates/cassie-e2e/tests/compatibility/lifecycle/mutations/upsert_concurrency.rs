use super::*;
use futures_util::TryStreamExt;
use std::time::Duration;

async fn create_upsert_fixture(client: &tokio_postgres::Client) {
    client
        .batch_execute(
            "CREATE TABLE compat_upsert_wait_rows ( \
               id INT PRIMARY KEY, inserted_by TEXT NOT NULL, update_count INT NOT NULL)",
        )
        .await
        .expect("create a row that distinguishes the conflict and insert paths");
    client
        .batch_execute("BEGIN")
        .await
        .expect("begin the owner transaction");
    client
        .batch_execute("INSERT INTO compat_upsert_wait_rows VALUES (1, 'owner', 0)")
        .await
        .expect("hold the unique key in an uncommitted transaction");
}

/// Finished statements keep no memory beyond the results they left cached.
fn assert_only_cached_results_hold_memory(server: &CompatibilityServer) {
    let metrics = server.cassie.metrics();
    assert_eq!(
        metrics["query"]["current_accounted_memory_bytes"],
        metrics["execution_result_cache"]["accounted_retained_bytes"]
    );
}

fn start_waiting_upsert(
    waiter: tokio_postgres::Client,
) -> tokio::task::JoinHandle<Result<tokio_postgres::Row, tokio_postgres::Error>> {
    tokio::spawn(async move {
        waiter
            .query_one(
                "INSERT INTO compat_upsert_wait_rows VALUES (1, 'waiter', 0) \
                 ON CONFLICT (id) DO UPDATE \
                   SET update_count = compat_upsert_wait_rows.update_count + 1 \
                 RETURNING inserted_by, update_count",
                &[],
            )
            .await
    })
}

async fn wait_for_upsert_boundary<T>(
    server: &CompatibilityServer,
    pending: &tokio::task::JoinHandle<T>,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if server.cassie.metrics()["transactions"]["unique_waiters"]
                .as_u64()
                .is_some_and(|count| count > 0)
            {
                break;
            }
            assert!(
                !pending.is_finished(),
                "upsert completed before acquiring its unique-owner wait"
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("waiter reaches the owned-key boundary");
}

async fn assert_upsert_waited_for_owner(
    server: &CompatibilityServer,
    owner: &tokio_postgres::Client,
    waiter: tokio_postgres::Client,
    commit_owner: bool,
) -> (bool, Result<tokio_postgres::Row, tokio_postgres::Error>) {
    let mut pending = start_waiting_upsert(waiter);
    wait_for_upsert_boundary(server, &pending).await;
    let completed_before_owner = pending.is_finished();
    owner
        .batch_execute(if commit_owner { "COMMIT" } else { "ROLLBACK" })
        .await
        .expect("finish the unique-key owner transaction");
    let result = tokio::time::timeout(Duration::from_secs(5), &mut pending)
        .await
        .expect("upsert finishes after owner resolution")
        .expect("upsert task finishes");
    (completed_before_owner, result)
}

#[test]
fn should_resolve_targetless_do_nothing_before_reporting_insert_given_an_owned_primary_key() {
    // Arrange
    current_thread_runtime().block_on(async {
        for simple_protocol in [true, false] {
            let server = CompatibilityServer::start("targetless_do_nothing_wait").await;
            let (owner, owner_connection) = server.connect().await;
            let (waiter, waiter_connection) = server.connect().await;
            owner
                .batch_execute(
                    "CREATE TABLE targetless_do_nothing (id INT PRIMARY KEY, inserted_by TEXT)",
                )
                .await
                .expect("create single-primary-key table");
            owner.batch_execute("BEGIN").await.expect("begin owner transaction");
            owner
                .batch_execute(
                    "INSERT INTO targetless_do_nothing VALUES (1, 'owner')",
                )
                .await
                .expect("stage primary-key owner row");

            // Act
            let pending = tokio::spawn(async move {
                let sql = "INSERT INTO targetless_do_nothing VALUES (1, 'waiter') ON CONFLICT DO NOTHING RETURNING id";
                if simple_protocol {
                    let messages = waiter.simple_query(sql).await?;
                    let rows = messages
                        .iter()
                        .filter(|message| matches!(message, tokio_postgres::SimpleQueryMessage::Row(_)))
                        .count();
                    let affected = messages.iter().find_map(|message| match message {
                        tokio_postgres::SimpleQueryMessage::CommandComplete(count) => Some(*count),
                        _ => None,
                    });
                    Ok::<_, tokio_postgres::Error>((rows, affected))
                } else {
                    let stream = waiter.query_raw(
                        sql,
                        std::iter::empty::<&(dyn tokio_postgres::types::ToSql + Sync)>(),
                    ).await?;
                    tokio::pin!(stream);
                    let mut rows = 0;
                    while stream.as_mut().try_next().await?.is_some() {
                        rows += 1;
                    }
                    Ok((rows, stream.rows_affected()))
                }
            });
            let reached_wait = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if server.cassie.metrics()["transactions"]["unique_waiters"]
                        .as_u64()
                        .is_some_and(|count| count > 0)
                    {
                        return true;
                    }
                    if pending.is_finished() {
                        return false;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("waiter reaches resolution or completes");
            owner
                .batch_execute("COMMIT")
                .await
                .expect("commit primary-key owner");
            let (returned_rows, affected_rows) = tokio::time::timeout(
                Duration::from_secs(5),
                pending,
            )
            .await
            .expect("targetless conflict resolves after owner commit")
            .expect("waiter task")
            .expect("targetless DO NOTHING succeeds");
            let stored = owner
                .query("SELECT id, inserted_by FROM targetless_do_nothing", &[])
                .await
                .expect("read stored row");

            // Assert
            assert!(reached_wait, "ON CONFLICT DO NOTHING must wait for its conflicting key");
            assert_eq!(returned_rows, 0, "conflicting insert returned a row");
            assert_eq!(affected_rows, Some(0), "waiter's insert completion count");
            assert_eq!(stored.len(), 1);
            assert_eq!(stored[0].get::<_, String>(1), "owner");
            drop(owner);
            server.shutdown(owner_connection).await;
            waiter_connection.abort();
            let _ = waiter_connection.await;
        }
    });
}

#[test]
fn should_recheck_the_conflicting_row_given_an_upsert_waiter_when_the_owner_commits() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("upsert_wait_owner_commit").await;
        let (owner, owner_connection) = server.connect().await;
        let (waiter, waiter_connection) = server.connect().await;
        create_upsert_fixture(&owner).await;

        // Act
        let (completed_before_owner_commit, returned) =
            assert_upsert_waited_for_owner(&server, &owner, waiter, true).await;
        let rows = owner
            .query(
                "SELECT inserted_by, update_count FROM compat_upsert_wait_rows WHERE id = 1",
                &[],
            )
            .await
            .expect("read the committed conflict row");

        // Assert
        let returned = returned.expect("upsert should update the committed conflicting row");
        assert!(!completed_before_owner_commit);
        assert_eq!(returned.get::<_, String>(0), "owner");
        assert_eq!(returned.get::<_, i32>(1), 1);
        assert_eq!(rows[0].get::<_, String>(0), "owner");
        assert_eq!(rows[0].get::<_, i32>(1), 1);
        drop(owner);
        server.shutdown(owner_connection).await;
        waiter_connection.abort();
        let _ = waiter_connection.await;
    });
}

#[test]
fn should_insert_the_waiting_row_given_an_upsert_waiter_when_the_owner_rolls_back() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("upsert_wait_owner_rollback").await;
        let (owner, owner_connection) = server.connect().await;
        let (waiter, waiter_connection) = server.connect().await;
        create_upsert_fixture(&owner).await;

        // Act
        let (completed_before_owner_rollback, returned) =
            assert_upsert_waited_for_owner(&server, &owner, waiter, false).await;
        let rows = owner
            .query(
                "SELECT inserted_by, update_count FROM compat_upsert_wait_rows WHERE id = 1",
                &[],
            )
            .await
            .expect("read the row inserted after the owner rolled back");

        // Assert
        let returned = returned.expect("upsert should insert after the owner rolls back");
        assert!(!completed_before_owner_rollback);
        assert_eq!(returned.get::<_, String>(0), "waiter");
        assert_eq!(returned.get::<_, i32>(1), 0);
        assert_eq!(rows[0].get::<_, String>(0), "waiter");
        assert_eq!(rows[0].get::<_, i32>(1), 0);
        drop(owner);
        server.shutdown(owner_connection).await;
        waiter_connection.abort();
        let _ = waiter_connection.await;
    });
}

#[test]
fn should_evaluate_upsert_defaults_once_given_owner_resolution_when_returning_final_rows() {
    // Arrange
    current_thread_runtime().block_on(async {
        for (commit, explicit) in [(true, false), (false, false), (true, true), (false, true)] {
            let server = CompatibilityServer::start("upsert_default_once").await;
            let (owner, owner_connection) = server.connect().await;
            let (waiter, waiter_connection) = server.connect().await;
            for sql in ["CREATE TABLE upsert_default_rows (id SERIAL PRIMARY KEY, label TEXT UNIQUE, marker INT)", "BEGIN", "INSERT INTO upsert_default_rows(label,marker) VALUES ('same',0)"] {
                owner.batch_execute(sql).await.expect("owner staged serial row");
            }
            let sql = if explicit { "INSERT INTO upsert_default_rows(id,label,marker) VALUES (DEFAULT,'same',0) ON CONFLICT(label) DO UPDATE SET marker=excluded.id RETURNING id,marker" } else { "INSERT INTO upsert_default_rows(label,marker) VALUES ('same',0) ON CONFLICT(label) DO UPDATE SET marker=excluded.id RETURNING id,marker" };
            let pending = tokio::spawn(async move { waiter.query_one(sql, &[]).await });
            wait_for_upsert_boundary(&server, &pending).await;
            // Act
            owner.batch_execute(if commit { "COMMIT" } else { "ROLLBACK" }).await.expect("resolve owner");
            let returned = tokio::time::timeout(Duration::from_secs(5), pending).await.expect("upsert completes").expect("waiter task").expect("upsert row");
            let next = owner.query_one("INSERT INTO upsert_default_rows(label,marker) VALUES ('next',0) RETURNING id", &[]).await.expect("next serial value");
            // Assert
            assert_eq!(returned.get::<_,i32>(0), if commit { 1 } else { 2 });
            assert_eq!(returned.get::<_,i32>(1), if commit { 2 } else { 0 });
            assert_eq!(next.get::<_,i32>(0),3,"wait must not reevaluate sequence defaults");
            assert_eq!(server.cassie.metrics()["transactions"]["unique_waiters"],0);
            drop(owner);
            server.shutdown(owner_connection).await;
            waiter_connection.abort();
            let _ = waiter_connection.await;
        }
    });
}

#[test]
fn should_release_waiting_upsert_candidates_given_cancellation_when_the_owner_still_holds_its_key()
{
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("upsert_cancel").await;
        let (owner, owner_connection) = server.connect().await;
        let (waiter, waiter_connection) = server.connect().await;
        create_upsert_fixture(&owner).await;
        let cancellation = waiter.cancel_token();
        let pending = start_waiting_upsert(waiter);
        wait_for_upsert_boundary(&server, &pending).await;
        // Act
        cancellation
            .cancel_query(NoTls)
            .await
            .expect("cancel waiting statement");
        let canceled = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("cancel completes")
            .expect("waiter task")
            .expect_err("canceled upsert");
        owner
            .batch_execute("COMMIT")
            .await
            .expect("owner can still commit");
        let row = owner
            .query_one(
                "SELECT inserted_by,update_count FROM compat_upsert_wait_rows",
                &[],
            )
            .await
            .expect("committed owner row");
        // Assert
        assert_eq!(
            canceled.as_db_error().expect("SQL error").code().code(),
            "57014"
        );
        assert_eq!(row.get::<_, String>(0), "owner");
        assert_eq!(row.get::<_, i32>(1), 0);
        assert_eq!(server.cassie.metrics()["transactions"]["unique_waiters"], 0);
        assert_only_cached_results_hold_memory(&server);
        drop(owner);
        server.shutdown(owner_connection).await;
        waiter_connection.abort();
        let _ = waiter_connection.await;
    });
}

#[test]
fn should_keep_the_row_of_a_filtered_upsert_until_its_transaction_ends() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("upsert_filtered_claim").await;
        let (owner, owner_connection) = server.connect().await;
        let (waiter, waiter_connection) = server.connect().await;
        create_upsert_fixture(&owner).await;
        waiter.batch_execute("BEGIN").await.expect("explicit waiter transaction");
        let pending = tokio::spawn(async move {
            let result = waiter.query("INSERT INTO compat_upsert_wait_rows VALUES (1,'filtered',0) ON CONFLICT(id) DO UPDATE SET update_count=1 WHERE false RETURNING id", &[]).await;
            (waiter,result)
        });
        wait_for_upsert_boundary(&server, &pending).await;
        // Act
        owner.batch_execute("COMMIT").await.expect("resolve owner");
        let (waiter, filtered) = tokio::time::timeout(Duration::from_secs(5), pending).await.expect("filtered action completes").expect("waiter task");
        let following = tokio::spawn(async move {
            let row = owner.query_one("INSERT INTO compat_upsert_wait_rows VALUES (1,'next',0) ON CONFLICT(id) DO UPDATE SET update_count=compat_upsert_wait_rows.update_count+1 RETURNING update_count", &[]).await;
            (owner, row)
        });
        wait_for_upsert_boundary(&server, &following).await;
        waiter.batch_execute("ROLLBACK").await.expect("finish waiter");
        let (owner, following) = tokio::time::timeout(Duration::from_secs(5), following).await.expect("the row is free after the rollback").expect("following task");
        // Assert
        assert!(filtered.expect("filtered action succeeds").is_empty());
        assert_eq!(following.expect("following writer").get::<_,i32>(0),1);
        drop((owner,waiter));
        server.shutdown(owner_connection).await;
        waiter_connection.abort();
        let _ = waiter_connection.await;
    });
}

#[test]
fn should_recheck_nonarbiter_uniqueness_given_owner_resolution_when_upsert_selects_one_constraint()
{
    // Arrange
    current_thread_runtime().block_on(async {
        for commit in [true,false] {
            let server=CompatibilityServer::start("upsert_nonarbiter").await;
            let (owner,owner_connection)=server.connect().await;
            let (waiter,waiter_connection)=server.connect().await;
            for sql in ["CREATE TABLE upsert_nonarbiter(id INT PRIMARY KEY,token TEXT UNIQUE,marker INT)","INSERT INTO upsert_nonarbiter VALUES(2,'taken',0)","BEGIN","INSERT INTO upsert_nonarbiter VALUES(1,'owner',0)"] { owner.batch_execute(sql).await.expect(sql); }
            let pending=tokio::spawn(async move { waiter.query_one("INSERT INTO upsert_nonarbiter VALUES(1,'taken',0) ON CONFLICT(id) DO UPDATE SET marker=upsert_nonarbiter.marker+1 RETURNING id,token,marker",&[]).await });
            wait_for_upsert_boundary(&server,&pending).await;
            // Act
            owner.batch_execute(if commit {"COMMIT"}else{"ROLLBACK"}).await.expect("resolve owner");
            let result=tokio::time::timeout(Duration::from_secs(5),pending).await.expect("upsert finishes").expect("waiter task");
            let rows=owner.query("SELECT id FROM upsert_nonarbiter ORDER BY id",&[]).await.expect("atomic final rows");
            // Assert
            if commit {
                let row=result.expect("update ignores unused conflicting proposed token");
                assert_eq!(row.get::<_,i32>(0),1);
                assert_eq!(row.get::<_,String>(1),"owner");
                assert_eq!(row.get::<_,i32>(2),1);
                assert_eq!(rows.len(),2);
            } else {
                assert_eq!(result.expect_err("insert checks other unique constraint").as_db_error().expect("SQL error").code().code(),"23505");
                assert_eq!(rows.len(),1);
                assert_eq!(rows[0].get::<_,i32>(0),2);
            }
            drop(owner);
            server.shutdown(owner_connection).await;
            waiter_connection.abort();let _=waiter_connection.await;
        }
    });
}

#[test]
fn should_release_prior_keys_when_a_canceled_upsert_aborts_the_transaction() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("upsert_prior_claims").await;
        let (owner, owner_connection) = server.connect().await;
        let (waiter, waiter_connection) = server.connect().await;
        let (following, following_connection) = server.connect().await;
        create_upsert_fixture(&owner).await;
        waiter.batch_execute("BEGIN").await.expect("begin waiter");
        waiter
            .batch_execute("INSERT INTO compat_upsert_wait_rows VALUES (7, 'prior', 0)")
            .await
            .expect("own earlier key");
        let cancellation = waiter.cancel_token();
        let pending = tokio::spawn(async move {
            let result = waiter
                .query_one(
                    "INSERT INTO compat_upsert_wait_rows VALUES (1, 'waiter', 0) \
                     ON CONFLICT (id) DO UPDATE SET update_count = 1 RETURNING id",
                    &[],
                )
                .await;
            (waiter, result)
        });
        wait_for_upsert_boundary(&server, &pending).await;

        // Act
        cancellation.cancel_query(NoTls).await.expect("cancel wait");
        let (waiter, canceled) = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("cancel finishes")
            .expect("waiter task");
        let still_failed = waiter.batch_execute("SELECT 1").await;
        let row = tokio::time::timeout(
            Duration::from_secs(5),
            following.query_one(
                "INSERT INTO compat_upsert_wait_rows VALUES (7, 'following', 0) \
                 ON CONFLICT (id) DO UPDATE SET update_count = 1 RETURNING inserted_by",
                &[],
            ),
        )
        .await
        .expect("earlier key released before rollback")
        .expect("following insert");
        owner
            .batch_execute("COMMIT")
            .await
            .expect("owner key unaffected");
        waiter
            .batch_execute("ROLLBACK")
            .await
            .expect("end failed transaction");
        let stored = owner
            .query(
                "SELECT id, inserted_by FROM compat_upsert_wait_rows ORDER BY id",
                &[],
            )
            .await
            .expect("read committed rows");

        // Assert
        assert_eq!(
            canceled
                .expect_err("canceled statement")
                .as_db_error()
                .unwrap()
                .code()
                .code(),
            "57014"
        );
        assert_eq!(
            still_failed
                .expect_err("aborted transaction")
                .as_db_error()
                .unwrap()
                .code()
                .code(),
            "25P02"
        );
        assert_eq!(row.get::<_, String>(0), "following");
        assert_eq!(stored.len(), 2);
        assert_eq!(
            (
                stored[0].get::<_, i32>(0),
                stored[0].get::<_, String>(1).as_str()
            ),
            (1, "owner")
        );
        assert_eq!(
            (
                stored[1].get::<_, i32>(0),
                stored[1].get::<_, String>(1).as_str()
            ),
            (7, "following")
        );
        assert_eq!(server.cassie.metrics()["transactions"]["unique_waiters"], 0);
        drop((owner, waiter, following));
        server.shutdown(owner_connection).await;
        waiter_connection.abort();
        following_connection.abort();
        let _ = waiter_connection.await;
        let _ = following_connection.await;
    });
}

#[test]
fn should_publish_no_partial_upsert_given_repeated_conflict_rows_when_the_owner_commits() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server=CompatibilityServer::start("upsert_atomic_cardinality").await;
        let (owner,owner_connection)=server.connect().await;
        let (waiter,waiter_connection)=server.connect().await;
        create_upsert_fixture(&owner).await;
        let pending=tokio::spawn(async move { waiter.query("INSERT INTO compat_upsert_wait_rows VALUES(1,'first',0),(1,'second',0) ON CONFLICT(id) DO UPDATE SET update_count=compat_upsert_wait_rows.update_count+1 RETURNING id",&[]).await });
        wait_for_upsert_boundary(&server,&pending).await;
        // Act
        owner.batch_execute("COMMIT").await.expect("resolve owner");
        let error=tokio::time::timeout(Duration::from_secs(5),pending).await.expect("statement finishes").expect("waiter task").expect_err("one row affected twice");
        let row=owner.query_one("SELECT inserted_by,update_count FROM compat_upsert_wait_rows WHERE id=1",&[]).await.expect("committed state");
        let next=tokio::time::timeout(Duration::from_secs(5),owner.query_one("INSERT INTO compat_upsert_wait_rows VALUES(1,'next',0) ON CONFLICT(id) DO UPDATE SET update_count=1 RETURNING update_count",&[])).await.expect("failed statement released claims").expect("next upsert");
        // Assert
        assert_eq!(error.as_db_error().expect("SQL error").code().code(),"21000");
        assert_eq!(row.get::<_,String>(0),"owner");
        assert_eq!(row.get::<_,i32>(1),0);
        assert_eq!(next.get::<_,i32>(0),1);
        drop(owner);server.shutdown(owner_connection).await;
        waiter_connection.abort();let _=waiter_connection.await;
    });
}

#[test]
fn should_preserve_json_sql_null_given_owner_resolution_when_upsert_has_a_column_default() {
    // Arrange
    current_thread_runtime().block_on(async {
        for commit in [true, false] {
            let server = CompatibilityServer::start("upsert_json_null_default").await;
            let (owner, owner_connection) = server.connect().await;
            let (waiter, waiter_connection) = server.connect().await;
            for sql in [
                "CREATE TABLE upsert_json_null_rows (id INT PRIMARY KEY, v JSONB DEFAULT '{\"default\":1}'::jsonb)",
                "BEGIN",
                "INSERT INTO upsert_json_null_rows VALUES (1,'{\"owner\":1}'::jsonb)",
            ] {
                owner.batch_execute(sql).await.expect("stage JSON owner");
            }
            let pending = tokio::spawn(async move {
                waiter.query_one("INSERT INTO upsert_json_null_rows VALUES (1,NULL) ON CONFLICT(id) DO UPDATE SET v=excluded.v WHERE excluded.v IS NULL RETURNING v IS NULL", &[]).await
            });
            wait_for_upsert_boundary(&server, &pending).await;

            // Act
            owner.batch_execute(if commit { "COMMIT" } else { "ROLLBACK" })
                .await.expect("resolve JSON owner");
            let returned = tokio::time::timeout(Duration::from_secs(5), pending)
                .await.expect("waiter completes").expect("waiter task").expect("upsert row");
            let stored = owner.query_one("SELECT v IS NULL FROM upsert_json_null_rows", &[])
                .await.expect("read final JSON value");

            // Assert
            assert!(returned.get::<_, bool>(0));
            assert!(stored.get::<_, bool>(0));
            assert_only_cached_results_hold_memory(&server);
            drop(owner);
            server.shutdown(owner_connection).await;
            waiter_connection.abort();
            let _ = waiter_connection.await;
        }
    });
}
