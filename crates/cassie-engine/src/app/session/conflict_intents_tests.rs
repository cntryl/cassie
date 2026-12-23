use std::sync::Arc;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;

const UPSERTS: usize = 200;
/// The copies that can hold an entry: one for each version that was made while
/// the entry's part of the list was filling up.
const MAX_COPIES: usize = 64;

#[test]
fn should_not_copy_every_earlier_intent_for_each_upsert() {
    for is_same_row in [true, false] {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("memory fixture");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for sql in ["CREATE TABLE counted (id INT PRIMARY KEY, n INT)", "BEGIN"] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }

        // Act
        let mut versions = Vec::with_capacity(UPSERTS);
        for upsert in 0..UPSERTS {
            let id = if is_same_row { 0 } else { upsert };
            let sql = format!(
                "INSERT INTO counted VALUES ({id}, 1) \
                 ON CONFLICT (id) DO UPDATE SET n = counted.n + excluded.n"
            );
            cassie.execute_sql(&session, &sql, vec![]).expect(&sql);
            versions.push(session.transaction_conflict_intents());
        }

        // Assert
        for (upsert, version) in versions.iter().enumerate() {
            assert_eq!(
                version.len(),
                upsert + 1,
                "older versions stay as they were"
            );
        }
        let latest = versions.last().expect("the last version");
        let copies = latest.iter().map(Arc::strong_count).max();
        assert!(
            copies <= Some(MAX_COPIES),
            "an intent is held by {copies:?} copies, same row: {is_same_row}"
        );
    }
}
