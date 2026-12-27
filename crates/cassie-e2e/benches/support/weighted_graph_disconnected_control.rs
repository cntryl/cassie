//! Disconnected invalid-weight control for the paired social graph stores.

use cassie::app::{Cassie, CassieSession};
use serde::Serialize;

pub(super) const WEIGHT_INDEX: &str =
    "CREATE INDEX bench_knows_invalid_weight ON bench_knows ((1)) \
    WHERE weight IS NULL OR weight < 0";

#[derive(Serialize)]
pub(super) struct Edge {
    id: i64,
    src: i64,
    dst: i64,
    weight: i32,
}

impl Edge {
    pub(super) const fn after_fixture(people: i64, edges: i64) -> Self {
        // The social loader uses consecutive positive IDs, and both endpoints of
        // every loaded edge are in 1..=people. Neither new vertex has an existing incident edge.
        Self {
            id: edges + 1,
            src: people + 1,
            dst: people + 2,
            weight: -1,
        }
    }

    pub(super) fn route_sqlstate(
        &self,
        cassie: &Cassie,
        session: &CassieSession,
        route: &str,
    ) -> Option<&'static str> {
        let Self {
            id,
            src,
            dst,
            weight,
        } = self;
        cassie
            .execute_sql(
                session,
                &format!("INSERT INTO bench_person (id) VALUES ({src}), ({dst})"),
                Vec::new(),
            )
            .expect("insert fresh disconnected graph vertices");
        cassie
            .execute_sql(
                session,
                &format!(
                    "INSERT INTO bench_knows (id, src, dst, weight) \
                     VALUES ({id}, {src}, {dst}, {weight})"
                ),
                Vec::new(),
            )
            .expect("insert committed disconnected negative graph edge");
        cassie
            .execute_sql(session, route, Vec::new())
            .err()
            .map(|error| error.sql_state())
    }
}
