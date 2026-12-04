use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::runtime::test_sync::{join_test_thread, recv_test};
use crate::types::Value;

thread_local! {
    static AFTER_SKIPPING_INITIAL_ADMISSION: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

pub(super) fn after_skipping_initial_admission() {
    let hook = AFTER_SKIPPING_INITIAL_ADMISSION.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[test]
fn should_recheck_autocommit_admission_when_a_row_owner_appears() {
    // Arrange
    const INCREMENT: &str = "UPDATE racing_increment SET n = n + 1 WHERE id = 1";
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let owner = cassie.create_session("owner", None);
    for sql in [
        "CREATE TABLE racing_increment (id INT, n INT)",
        "INSERT INTO racing_increment VALUES (1, 0)",
    ] {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    }
    let (checked_tx, checked_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (advanced_tx, advanced_rx) = mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(advanced_tx.clone());
    let completed = Arc::new(AtomicBool::new(false));

    // Act
    let worker = {
        let cassie = cassie.clone();
        let completed = Arc::clone(&completed);
        std::thread::spawn(move || {
            let session = cassie.create_session("autocommit waiter", None);
            AFTER_SKIPPING_INITIAL_ADMISSION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    checked_tx.send(()).expect("signal initial owner check");
                    let () = recv_test(&resume_rx, "owner staged before gate entry");
                }));
            });
            let result = cassie.execute_sql(&session, INCREMENT, vec![]);
            completed.store(true, Ordering::Release);
            advanced_tx.send(()).expect("signal completion");
            result
        })
    };
    let () = recv_test(&checked_rx, "autocommit skipped the initial owner check");
    for sql in ["BEGIN", INCREMENT] {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    }
    resume_tx.send(()).expect("admit autocommit mutation");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Err(error) = advanced_rx.recv_timeout(remaining) {
            cassie
                .execute_sql(&owner, "ROLLBACK", vec![])
                .expect("release owner after hang");
            panic!("autocommit request reached neither row wait nor completion: {error}");
        }
        if completed.load(Ordering::Acquire) || cassie.transaction_unique_waits.waiting_count() == 1
        {
            break;
        }
    }
    cassie
        .execute_sql(&owner, "COMMIT", vec![])
        .expect("release row owner");
    let updated = join_test_thread(worker, "autocommit increment").expect("autocommit succeeds");
    let rows = cassie
        .execute_sql(&owner, "SELECT n FROM racing_increment", vec![])
        .expect("committed increment");

    // Assert
    assert_eq!(updated.command(), "UPDATE 1");
    assert_eq!(rows.rows(), &[vec![Value::Int64(2)]]);
}
