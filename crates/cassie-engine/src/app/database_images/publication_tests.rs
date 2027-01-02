use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::{Cassie, DatabaseRestoreSession};
use crate::app::CassieSession;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

pub(super) const RESTORED: &str = "restored";
const HANG_GUARD: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum HydrationPoint {
    BeforeLoading,
    AfterLoading,
}

type HydrationPause = (HydrationPoint, Box<dyn FnOnce()>);

thread_local! {
    static PAUSE: RefCell<Option<HydrationPause>> = const { RefCell::new(None) };
}

pub(in crate::app) fn pause_at(point: HydrationPoint) {
    let pause = PAUSE.with(|slot| slot.borrow_mut().take_if(|(armed, _)| *armed == point));
    if let Some((_, pause)) = pause {
        pause();
    }
}

fn with_paused_hydration<T>(
    mut restore: DatabaseRestoreSession,
    point: HydrationPoint,
    during: impl FnOnce() -> T,
) -> (Result<(), CassieError>, T) {
    let (reached_tx, reached_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            PAUSE.with(|slot| {
                slot.replace(Some((
                    point,
                    Box::new(move || {
                        reached_tx
                            .send(())
                            .expect("signal restore hydration boundary");
                        resume_rx.recv_timeout(HANG_GUARD).expect("resume restore");
                    }),
                )));
            });
            restore.finish()
        });
        reached_rx
            .recv_timeout(HANG_GUARD)
            .expect("reach restore hydration boundary");
        let observation = during();
        resume_tx.send(()).expect("release restore hydration");
        (worker.join().expect("restore worker"), observation)
    })
}

pub(super) fn memory() -> Cassie {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("start fixture");
    cassie
}

fn local(path: &Path) -> Cassie {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
        .expect("local fixture");
    cassie.startup().expect("start local fixture");
    cassie
}

struct LocalDirectory(PathBuf);

impl Drop for LocalDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn sql(cassie: &Cassie, session: &CassieSession, statement: &str) -> QueryResult {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
}

fn image(cassie: &Cassie) -> Vec<u8> {
    image_of(cassie, "postgres")
}

pub(super) fn image_of(cassie: &Cassie, database: &str) -> Vec<u8> {
    let mut backup = cassie
        .begin_database_backup(database)
        .expect("begin source image");
    let mut bytes = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("next image chunk") {
        bytes.extend(chunk);
    }
    bytes
}

pub(super) fn stage_restore(cassie: &Cassie, bytes: &[u8]) -> DatabaseRestoreSession {
    let mut restore = cassie
        .begin_database_restore(RESTORED)
        .expect("stage restore");
    restore.push_chunk(bytes).expect("load restore image");
    restore
}

fn peer(cassie: &Cassie) -> CassieSession {
    sql(
        cassie,
        &cassie.create_session("root", None),
        "CREATE DATABASE peer_db",
    );
    cassie.create_session("root", Some("peer_db".to_owned()))
}

#[test]
fn should_keep_peer_reads_available_during_database_restore_hydration() {
    // Arrange
    let source = memory();
    let source_session = source.create_session("root", None);
    sql(
        &source,
        &source_session,
        "CREATE TABLE restored_rows (amount INT)",
    );
    sql(
        &source,
        &source_session,
        "INSERT INTO restored_rows VALUES (10)",
    );
    let target = memory();
    let peer = peer(&target);
    sql(&target, &peer, "CREATE TABLE peer_rows (amount INT)");
    sql(&target, &peer, "INSERT INTO peer_rows VALUES (70)");
    let restore = stage_restore(&target, &image(&source));

    // Act
    let (finished, peer_read) =
        with_paused_hydration(restore, HydrationPoint::BeforeLoading, || {
            target.execute_sql(&peer, "SELECT amount FROM peer_rows", vec![])
        });

    // Assert
    finished.expect("publish restore");
    assert_eq!(
        peer_read.expect("peer read during hydration").rows(),
        &[vec![Value::Int64(70)]]
    );
    let restored = target.create_session("root", Some(RESTORED.to_owned()));
    assert_eq!(
        sql(&target, &restored, "SELECT amount FROM restored_rows").rows(),
        &[vec![Value::Int64(10)]]
    );
    assert_eq!(
        target.catalog.get_database(RESTORED),
        target.midge.get_database(RESTORED).unwrap()
    );
}

#[test]
fn should_preserve_peer_records_published_during_restore_preparation() {
    // Arrange
    let source = memory();
    let target = memory();
    let peer = peer(&target);
    let restore = stage_restore(&target, &image(&source));

    // Act
    let (finished, ()) = with_paused_hydration(restore, HydrationPoint::AfterLoading, || {
        sql(&target, &peer, "CREATE TABLE peer_new (amount INT)");
        sql(&target, &peer, "INSERT INTO peer_new VALUES (73)");
    });

    // Assert
    finished.expect("publish restore without replacing peer records");
    let peer_table = "peer_db.public.peer_new";
    let live = target
        .catalog
        .get_collection(peer_table)
        .expect("live peer table");
    let durable = target
        .midge
        .collection_metadata(peer_table)
        .unwrap()
        .expect("stored peer table");
    assert_eq!(live.storage_id, durable.storage_id);
    assert_eq!(
        sql(&target, &peer, "SELECT amount FROM peer_new").rows(),
        &[vec![Value::Int64(73)]]
    );
}

#[test]
fn should_reject_restore_publication_after_database_owner_replacement() {
    // Arrange
    let source = memory();
    let target = memory();
    let root = target.create_session("root", None);
    let restore = stage_restore(&target, &image(&source));
    let restore_owner = restore
        .staged
        .as_ref()
        .expect("private owner")
        .metadata
        .clone();

    // Act
    let (finished, replacement) =
        with_paused_hydration(restore, HydrationPoint::AfterLoading, || {
            sql(&target, &root, "DROP DATABASE IF EXISTS restored");
            sql(&target, &root, "CREATE DATABASE restored");
            let replacement = target
                .midge
                .get_database(RESTORED)
                .unwrap()
                .expect("replacement owner");
            let replacement_session = target.create_session("root", Some(RESTORED.to_owned()));
            sql(
                &target,
                &replacement_session,
                "CREATE TABLE replacement_rows (amount INT)",
            );
            sql(
                &target,
                &replacement_session,
                "INSERT INTO replacement_rows VALUES (71)",
            );
            replacement
        });

    // Assert
    assert_ne!(restore_owner.physical_family, replacement.physical_family);
    assert!(
        matches!(&finished, Err(CassieError::NotFound(message) | CassieError::InvalidQuery(message))
            if message.contains(RESTORED)),
        "{finished:?}"
    );
    assert_eq!(
        target.catalog.get_database(RESTORED),
        Some(replacement.clone())
    );
    assert_eq!(
        target.midge.get_database(RESTORED).unwrap(),
        Some(replacement)
    );
    let session = target.create_session("root", Some(RESTORED.to_owned()));
    assert_eq!(
        sql(&target, &session, "SELECT amount FROM replacement_rows").rows(),
        &[vec![Value::Int64(71)]]
    );
}

#[test]
fn should_keep_the_restore_target_private_during_catalog_preparation() {
    // Arrange
    let source = memory();
    let target = memory();
    let restore = stage_restore(&target, &image(&source));

    // Act
    let (finished, (admission, durable)) =
        with_paused_hydration(restore, HydrationPoint::AfterLoading, || {
            (
                target.ensure_database_exists(RESTORED),
                target.midge.get_database(RESTORED).unwrap(),
            )
        });

    // Assert
    finished.expect("publish prepared database");
    assert!(
        matches!(admission, Err(CassieError::CatalogObjectNotFound { name, .. }) if name == RESTORED)
    );
    assert_eq!(durable, None);
    target
        .ensure_database_exists(RESTORED)
        .expect("admit published target");
}

#[test]
fn should_preserve_the_allocator_boundary_when_another_database_wins_restore() {
    // Arrange
    let source = memory();
    let (imported_id, _) = seed_analytical_image(&source);
    let target = memory();
    let prior = target.midge.allocate_object_id().unwrap();
    assert!(prior + 1 < imported_id);
    let root = target.create_session("root", None);
    let restore = stage_restore(&target, &image(&source));

    // Act
    let (finished, allocated) =
        with_paused_hydration(restore, HydrationPoint::AfterLoading, || {
            sql(&target, &root, "CREATE DATABASE restored");
            target
                .midge
                .namespace_metadata("restored.public")
                .unwrap()
                .expect("winning public namespace")
                .object_id
        });

    // Assert
    assert!(matches!(finished, Err(CassieError::InvalidQuery(_))));
    assert_eq!(allocated, prior + 1, "imported relation ID {imported_id}");
    let _ = restored_catalog_owners(&target);
}

#[test]
fn should_restore_extension_metadata_only_in_the_target_database() {
    // Arrange
    let source = memory();
    let source_session = source.create_session("root", None);
    let _ = source
        .midge
        .allocate_object_id()
        .expect("offset source object IDs");
    sql(&source, &source_session, "CREATE EXTENSION pgcrypto");
    let mut imported = source
        .catalog
        .get_extension("postgres", "pgcrypto")
        .unwrap();
    RESTORED.clone_into(&mut imported.database);
    imported.schema = crate::catalog::canonical_schema_name(RESTORED, "public");
    let target = memory();
    let peer_session = target.create_session("root", None);
    sql(&target, &peer_session, "CREATE EXTENSION pgcrypto");
    let peer = target
        .catalog
        .get_extension("postgres", "pgcrypto")
        .unwrap();
    assert_ne!(peer.object_id, imported.object_id);
    let mut restore = stage_restore(&target, &image(&source));

    // Act
    restore.finish().expect("publish the target extension");

    // Assert
    assert_eq!(
        (
            target.catalog.get_extension("postgres", "pgcrypto"),
            target.catalog.get_extension(RESTORED, "pgcrypto")
        ),
        (Some(peer.clone()), Some(imported.clone())),
    );
    let extensions = target.midge.list_extensions().expect("durable extensions");
    assert_eq!(extensions, [peer, imported]);
    let restored = target.create_session("root", Some(RESTORED.to_owned()));
    assert_eq!(
        sql(
            &target,
            &restored,
            "SELECT digest('hello', 'sha256') IS NOT NULL"
        )
        .rows(),
        &[vec![Value::Bool(true)]]
    );
}

#[test]
fn should_bind_a_restored_view_to_its_target_database() {
    // Arrange
    let source = memory();
    let source_session = source.create_session("root", None);
    for statement in [
        "CREATE TABLE view_rows (amount INT)",
        "INSERT INTO view_rows VALUES (10)",
        "CREATE VIEW view_owner AS SELECT amount FROM view_rows",
    ] {
        sql(&source, &source_session, statement);
    }
    let target = memory();
    let peer = target.create_session("root", None);
    sql(&target, &peer, "CREATE TABLE view_rows (amount INT)");
    sql(&target, &peer, "INSERT INTO view_rows VALUES (70)");

    // Act
    stage_restore(&target, &image(&source)).finish().unwrap();
    let restored = target.create_session("root", Some(RESTORED.to_owned()));
    let view = sql(&target, &restored, "SELECT amount FROM view_owner");

    // Assert
    assert_eq!(view.rows(), &[vec![Value::Int64(10)]]);
    assert_eq!(
        sql(&target, &peer, "SELECT amount FROM view_rows").rows(),
        &[vec![Value::Int64(70)]]
    );
    let stored = target
        .midge
        .get_view("restored.public.view_owner")
        .unwrap()
        .expect("durable view definition");
    assert_eq!(stored.function_dependency_database, RESTORED);
}

#[test]
fn should_bind_a_restored_view_to_its_own_function_identity() {
    // Arrange
    let source = memory();
    let source_root = source.create_session("root", None);
    sql(&source, &source_root, "CREATE DATABASE restored");
    let source_database = source.create_session("root", Some(RESTORED.to_owned()));
    sql(
        &source,
        &source_database,
        r#"CREATE FUNCTION owner_number() RETURNS INT IMMUTABLE AS "10""#,
    );
    sql(
        &source,
        &source_database,
        "CREATE VIEW routine_view AS SELECT owner_number() AS amount",
    );
    let imported = source
        .catalog
        .get_function("restored.public.owner_number")
        .unwrap();

    let target = memory();
    let peer = target.create_session("root", None);
    sql(&target, &peer, "CREATE DATABASE equal_counter");
    sql(
        &target,
        &peer,
        r#"CREATE FUNCTION owner_number() RETURNS INT IMMUTABLE AS "70""#,
    );
    let peer_function = target
        .catalog
        .get_function("postgres.public.owner_number")
        .unwrap();
    assert_eq!(peer_function.object_id, imported.object_id);

    // Act
    stage_restore(&target, &image_of(&source, RESTORED))
        .finish()
        .unwrap();
    let restored = target.create_session("root", Some(RESTORED.to_owned()));
    let view = sql(&target, &restored, "SELECT amount FROM routine_view");

    // Assert
    let definition = target
        .catalog
        .get_view("restored.public.routine_view")
        .unwrap();
    assert_eq!(definition.function_dependency_database, RESTORED);
    assert_eq!(definition.function_dependency_ids, [imported.object_id]);
    assert_eq!(
        target.catalog.get_function("restored.public.owner_number"),
        Some(imported)
    );
    assert_eq!(
        sql(&target, &peer, "SELECT owner_number()").rows(),
        [vec![Value::Int64(70)]]
    );
    assert_eq!(
        sql(&target, &restored, "SELECT owner_number()").rows(),
        [vec![Value::Int64(10)]]
    );
    assert_eq!(view.rows(), [vec![Value::Int64(10)]]);
}

#[test]
fn should_restore_an_image_from_a_quoted_database_name() {
    // Arrange
    let source = memory();
    let root = source.create_session("root", None);
    sql(&source, &root, r#"CREATE DATABASE "TenantCase""#);
    let scoped = source.create_session("root", Some("TenantCase".to_owned()));
    sql(
        &source,
        &scoped,
        r#"CREATE TABLE "TenantCase" (amount INT)"#,
    );
    sql(&source, &scoped, r#"INSERT INTO "TenantCase" VALUES (10)"#);
    let target = memory();
    let mut restore = stage_restore(&target, &image_of(&source, "TenantCase"));

    // Act
    let outcome = restore.finish();

    // Assert
    outcome.expect("restore an image from the exact quoted database");
    let restored = target.create_session("root", Some(RESTORED.to_owned()));
    assert_eq!(
        sql(&target, &restored, r#"SELECT amount FROM "TenantCase""#).rows(),
        &[vec![Value::Int64(10)]]
    );
    let _ = restored_catalog_owners(&target);
}

fn relation_id(cassie: &Cassie, collection: &str) -> u64 {
    cassie
        .midge
        .current_row_schema_identity(collection)
        .unwrap()
        .expect("physical relation id")
}

fn restored_catalog_owners(cassie: &Cassie) -> (crate::catalog::DatabaseMeta, u64, u64) {
    let owner = cassie.midge.get_database(RESTORED).unwrap().unwrap();
    assert_eq!(cassie.catalog.get_database(RESTORED).as_ref(), Some(&owner));
    let [public, graph] = ["restored.public", "restored.cassie_graph"].map(|name| {
        let durable = cassie.midge.namespace_metadata(name).unwrap().unwrap();
        let live = cassie.catalog.get_namespace(name).unwrap();
        assert_eq!(live.object_id, durable.object_id);
        durable.object_id
    });
    (owner, public, graph)
}

fn seed_analytical_image(cassie: &Cassie) -> (u64, u64) {
    for _ in 0..48 {
        let _ = cassie
            .midge
            .allocate_object_id()
            .expect("advance source object counter");
    }
    let session = cassie.create_session("root", None);
    for statement in [
        "CREATE TABLE aba_source (amount INT)",
        "INSERT INTO aba_source VALUES (10)",
        "CREATE MATERIALIZED PROJECTION aba_projection WITH (analytical = true)
         AS SELECT amount FROM aba_source",
        "ALTER MATERIALIZED PROJECTION aba_projection BUILD VERSION",
    ] {
        sql(cassie, &session, statement);
    }
    let source_id = relation_id(cassie, "postgres.public.aba_source");
    let projection = cassie
        .midge
        .projection_metadata("postgres.public.aba_projection")
        .unwrap()
        .expect("versioned analytical projection");
    let high_water = projection.versions.iter().fold(source_id, |high, version| {
        high.max(relation_id(cassie, &version.output_collection))
    });
    (source_id, high_water)
}

#[test]
fn should_reopen_an_imported_relation_without_reusing_its_physical_id() {
    // Arrange
    let source = memory();
    let (imported_id, imported_high_water) = seed_analytical_image(&source);
    let directory = LocalDirectory(
        std::env::temp_dir().join(format!("cassie-image-owner-{}", uuid::Uuid::new_v4())),
    );
    let target = local(&directory.0);
    stage_restore(&target, &image(&source))
        .finish()
        .expect("import projection image");
    let original_owners = restored_catalog_owners(&target);
    target.shutdown();
    drop(target);

    // Act
    let reopened = local(&directory.0);
    let imported_table = "restored.public.aba_source";
    let restored_id = relation_id(&reopened, imported_table);
    let restored_generation = reopened
        .midge
        .collection_generation(imported_table)
        .unwrap();
    let first_allocation = reopened
        .midge
        .allocate_object_id()
        .expect("reopened counter");
    // Drive an uncorrected allocator to the slot just before the imported ID.
    for _ in first_allocation..(imported_id - 1) {
        let _ = reopened
            .midge
            .allocate_object_id()
            .expect("advance old target counter");
    }
    let session = reopened.create_session("root", Some(RESTORED.to_owned()));
    for statement in [
        "DROP TABLE aba_source",
        "CREATE TABLE aba_source (amount INT)",
        "INSERT INTO aba_source VALUES (20)",
        "ALTER MATERIALIZED PROJECTION aba_projection ACTIVATE VERSION v2",
    ] {
        sql(&reopened, &session, statement);
    }
    let replacement_id = relation_id(&reopened, imported_table);
    let replacement_generation = reopened
        .midge
        .collection_generation(imported_table)
        .unwrap();
    let base = sql(&reopened, &session, "SELECT amount, _id FROM aba_source");
    let covered = sql(
        &reopened,
        &session,
        "SELECT amount FROM aba_source ORDER BY amount",
    );

    // Assert
    assert_eq!(restored_catalog_owners(&reopened), original_owners);
    assert_eq!(restored_id, imported_id);
    assert_eq!(replacement_generation, restored_generation);
    assert_eq!(base.rows().len(), 1);
    assert_eq!(base.rows()[0][0], Value::Int64(20));
    assert_eq!(
        covered.rows(), &[vec![Value::Int64(20)]],
        "imported ID {imported_id}, replacement ID {replacement_id}, reopened allocation {first_allocation}"
    );
    assert_ne!(replacement_id, imported_id);
    assert!(first_allocation > imported_high_water);
}

fn legacy_index_image(index: &str) -> Vec<u8> {
    let source = memory();
    let session = source.create_session("root", None);
    sql(&source, &session, "CREATE TABLE owner_rows (amount INT)");
    sql(&source, &session, "INSERT INTO owner_rows VALUES (42)");
    sql(
        &source,
        &session,
        &format!("CREATE INDEX {index} ON owner_rows (amount)"),
    );
    source
        .midge
        .update_index_metadata(
            "postgres.public.owner_rows",
            &format!("postgres.public.{index}"),
            |metadata| {
                assert!(metadata.options.remove("__cassie_catalog_oid").is_some());
                Ok(())
            },
            |_| {},
        )
        .expect("write legacy index metadata");
    image(&source)
}

fn restored_index_oid(cassie: &Cassie, database: &str, index: &str) -> QueryResult {
    let session = cassie.create_session("root", Some(database.to_owned()));
    sql(
        cassie,
        &session,
        &format!("SELECT oid::text FROM pg_catalog.pg_class WHERE relname = '{index}'"),
    )
}

#[test]
fn should_preserve_colliding_legacy_restore_index_oids_after_reopen() {
    // Arrange
    // Both names hash to the same legacy fallback OID in their restored databases.
    const PEER_INDEX: &str = "i_3599f7b4ff04c582";
    const RESTORED_INDEX: &str = "i_55b72c941642c6ea";
    let directory = LocalDirectory(
        std::env::temp_dir().join(format!("cassie-image-index-{}", uuid::Uuid::new_v4())),
    );
    let target = local(&directory.0);
    let mut peer_restore = target.begin_database_restore("z_peer").unwrap();
    peer_restore
        .push_chunk(&legacy_index_image(PEER_INDEX))
        .unwrap();
    peer_restore.finish().expect("restore first legacy index");
    drop(peer_restore);
    let peer_before = restored_index_oid(&target, "z_peer", PEER_INDEX);

    // Act
    let mut imported = target.begin_database_restore("a_restore").unwrap();
    imported
        .push_chunk(&legacy_index_image(RESTORED_INDEX))
        .unwrap();
    imported.finish().expect("restore colliding legacy index");
    drop(imported);
    let imported_before = restored_index_oid(&target, "a_restore", RESTORED_INDEX);
    let peer_after = restored_index_oid(&target, "z_peer", PEER_INDEX);
    target.shutdown();
    drop(target);
    let reopened = local(&directory.0);

    // Assert
    assert_eq!(
        peer_before.rows(),
        &[vec![Value::String("2793791311".into())]]
    );
    assert_eq!(peer_after.rows(), peer_before.rows());
    assert_eq!(
        imported_before.rows(),
        &[vec![Value::String("2793791312".into())]]
    );
    for (database, index, before) in [
        ("z_peer", PEER_INDEX, peer_before),
        ("a_restore", RESTORED_INDEX, imported_before),
    ] {
        assert_eq!(
            restored_index_oid(&reopened, database, index).rows(),
            before.rows()
        );
        // Updating uses an exact physical metadata key without a fallback scan.
        reopened
            .midge
            .update_index_metadata(
                &format!("{database}.public.owner_rows"),
                &format!("{database}.public.{index}"),
                |_| Ok(()),
                |_| {},
            )
            .expect("restored index has its exact target key");
    }
}
