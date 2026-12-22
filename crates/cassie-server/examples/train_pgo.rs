//! Exercises a running server to record the profile that guides release builds.
//!
//! `docker build --target pgo-profile` starts an instrumented server, runs this
//! client against it and keeps the merged profile. The schema and statements
//! are deliberately not those of `tools/parity`, so a parity result also shows
//! whether the profile helps SQL that it was not trained on.
//!
//! `CASSIE_PGO_TARGET` is a tokio-postgres connection string.

use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const DEPOTS: usize = 24;
const CARRIERS: usize = 60;
const DRIVERS: usize = 400;
const SHIPMENTS: usize = 6_000;
const EVENTS: usize = 9_000;
const INSERT_ROWS: usize = 200;
const READ_ROUNDS: usize = 20;
const WRITE_ROUNDS: usize = 20;

const SCHEMA: &[&str] = &[
    "CREATE TABLE depots (id INTEGER PRIMARY KEY, city TEXT NOT NULL, zone TEXT NOT NULL)",
    "CREATE TABLE carriers (id INTEGER PRIMARY KEY, title TEXT NOT NULL, active BOOLEAN NOT NULL)",
    "CREATE TABLE drivers (id INTEGER PRIMARY KEY, carrier_id INTEGER NOT NULL REFERENCES carriers(id), \
     badge TEXT NOT NULL)",
    "CREATE INDEX drivers_carrier_idx ON drivers (carrier_id)",
    "CREATE TABLE driver_depots (driver_id INTEGER NOT NULL REFERENCES drivers(id), \
     depot_id INTEGER NOT NULL REFERENCES depots(id), PRIMARY KEY (driver_id, depot_id))",
    "CREATE INDEX driver_depots_depot_idx ON driver_depots (depot_id)",
    "CREATE TABLE shipments (id INTEGER PRIMARY KEY, depot_id INTEGER NOT NULL REFERENCES depots(id), \
     driver_id INTEGER NOT NULL REFERENCES drivers(id), booked_on DATE NOT NULL, state TEXT NOT NULL, \
     weight INTEGER NOT NULL, charge NUMERIC(12, 2) NOT NULL, note TEXT)",
    "CREATE INDEX shipments_depot_date_idx ON shipments (depot_id, booked_on)",
    "CREATE INDEX shipments_driver_idx ON shipments (driver_id)",
    "CREATE TABLE shipment_events (shipment_id INTEGER NOT NULL REFERENCES shipments(id), \
     step INTEGER NOT NULL, minutes INTEGER NOT NULL, delay INTEGER NOT NULL, \
     PRIMARY KEY (shipment_id, step))",
    "CREATE TABLE checkpoints (stream TEXT PRIMARY KEY, position BIGINT NOT NULL)",
];

/// Reads by shape: lookups, pages, scans, joins, grouping, windows and CTEs.
const READS: &[&str] = &[
    "SELECT 1",
    "SELECT id, state, weight, charge FROM shipments WHERE id = 1234",
    "SELECT id, state, note FROM shipments WHERE id IN (17, 940, 2205, 5100)",
    "SELECT id, booked_on, state FROM shipments WHERE depot_id = 7 ORDER BY booked_on, id LIMIT 25",
    "SELECT id, weight FROM shipments WHERE driver_id = 42 ORDER BY id",
    "SELECT id, badge FROM drivers WHERE badge LIKE 'badge-01%' ORDER BY badge LIMIT 40",
    "SELECT COUNT(*), MIN(weight), MAX(weight), AVG(weight) FROM shipments WHERE state = 'moving'",
    "SELECT COUNT(*), SUM(minutes) FROM shipment_events WHERE delay > 20 AND minutes < 300",
    "SELECT state, COUNT(*), SUM(weight) FROM shipments GROUP BY state ORDER BY state",
    "SELECT shipment_id, SUM(minutes) FROM shipment_events GROUP BY shipment_id \
     HAVING SUM(delay) > 70 ORDER BY shipment_id LIMIT 50",
    "SELECT SUM(charge) FROM shipments WHERE booked_on BETWEEN DATE '2024-03-01' AND DATE '2024-05-31'",
    "SELECT d.zone, COUNT(*), SUM(s.weight) FROM shipments s JOIN depots d ON d.id = s.depot_id \
     WHERE s.booked_on >= DATE '2024-06-01' GROUP BY d.zone ORDER BY d.zone",
    "SELECT SUM(CASE WHEN d.zone = 'north' THEN s.weight ELSE 0 END), \
     SUM(CASE WHEN s.state = 'done' THEN 1 ELSE 0 END), COUNT(*) \
     FROM shipments s JOIN depots d ON d.id = s.depot_id JOIN drivers r ON r.id = s.driver_id \
     WHERE r.carrier_id < 30",
    "SELECT s.id, r.badge, d.city FROM shipments s JOIN drivers r ON r.id = s.driver_id \
     JOIN depots d ON d.id = s.depot_id WHERE s.depot_id = 3 ORDER BY s.id LIMIT 30",
    "SELECT DISTINCT d.id, d.city FROM carriers c JOIN drivers r ON r.carrier_id = c.id \
     JOIN driver_depots a ON a.driver_id = r.id JOIN depots d ON d.id = a.depot_id \
     WHERE c.id = 11 ORDER BY d.id, d.city",
    "SELECT DISTINCT r.id, r.badge FROM depots d JOIN driver_depots a ON a.depot_id = d.id \
     JOIN drivers r ON r.id = a.driver_id WHERE d.id = 5 ORDER BY r.id, r.badge",
    "SELECT r.id, COUNT(s.id) FROM drivers r LEFT JOIN shipments s ON s.driver_id = r.id \
     WHERE r.carrier_id = 9 GROUP BY r.id ORDER BY r.id",
    "WITH loads AS (SELECT depot_id, SUM(weight) AS total FROM shipments GROUP BY depot_id) \
     SELECT depot_id, total, RANK() OVER (ORDER BY total DESC) FROM loads ORDER BY depot_id",
    "SELECT id FROM carriers c WHERE EXISTS (SELECT 1 FROM drivers r WHERE r.carrier_id = c.id) \
     AND c.active ORDER BY id",
    "SELECT UPPER(city), LENGTH(city), COALESCE(NULLIF(zone, 'north'), 'other') FROM depots ORDER BY id",
];

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let target = std::env::var("CASSIE_PGO_TARGET")?;
    let client = connect(&target).await?;
    for statement in SCHEMA {
        client.batch_execute(statement).await?;
    }
    load(&client).await?;
    for statement in READS {
        if rows(&client, statement).await? == 0 {
            return Err(format!("training read returned no rows: {statement}").into());
        }
    }
    for _ in 0..READ_ROUNDS {
        for statement in READS {
            rows(&client, statement).await?;
        }
    }
    prepared_reads(&client).await?;
    projector_writes(&client).await?;
    println!("trained {} read shapes", READS.len());
    Ok(())
}

/// Waits for the server to accept the connection.
async fn connect(target: &str) -> Result<Client> {
    let mut attempts = 0;
    loop {
        match tokio_postgres::connect(target, NoTls).await {
            Ok((client, connection)) => {
                tokio::spawn(connection);
                return Ok(client);
            }
            Err(error) if attempts == 150 => return Err(error.into()),
            Err(_) => attempts += 1,
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn rows(client: &Client, statement: &str) -> Result<usize> {
    let messages = client
        .simple_query(statement)
        .await
        .map_err(|error| format!("{statement}: {error:?}"))?;
    Ok(messages
        .iter()
        .filter(|message| matches!(message, SimpleQueryMessage::Row(_)))
        .count())
}

/// Spreads keys over `range` without a random source, so runs are repeatable.
const fn spread(index: usize, range: usize) -> usize {
    index.wrapping_mul(2_654_435_761) % 1_000_003 % range
}

async fn load(client: &Client) -> Result<()> {
    insert(client, "depots", DEPOTS, |id| {
        let zone = ["north", "south", "east", "west"][id % 4];
        format!("({id}, 'city {id:02}', '{zone}')")
    })
    .await?;
    insert(client, "carriers", CARRIERS, |id| {
        format!("({id}, 'carrier {id:03}', {})", !id.is_multiple_of(5))
    })
    .await?;
    insert(client, "drivers", DRIVERS, |id| {
        format!("({id}, {}, 'badge-{id:04}')", 1 + id % CARRIERS)
    })
    .await?;
    insert(client, "driver_depots", DRIVERS * 3, |row| {
        let driver = 1 + (row - 1) / 3;
        // Consecutive offsets keep the three depots of one driver distinct.
        let depot = 1 + (spread(driver, DEPOTS) + row % 3) % DEPOTS;
        format!("({driver}, {depot})")
    })
    .await?;
    insert(client, "shipments", SHIPMENTS, |id| {
        let state = ["booked", "moving", "done"][spread(id, 3)];
        let note = if id % 3 == 0 {
            "NULL".to_owned()
        } else {
            format!("'handle load {id} with care'")
        };
        format!(
            "({id}, {}, {}, '2024-{:02}-{:02}', '{state}', {}, {}.{:02}, {note})",
            1 + spread(id, DEPOTS),
            1 + spread(id + 7, DRIVERS),
            1 + spread(id, 12),
            1 + spread(id + 3, 28),
            50 + spread(id, 4_000),
            20 + spread(id, 900),
            id % 100,
        )
    })
    .await?;
    insert(client, "shipment_events", EVENTS, |row| {
        let shipment = 1 + (row - 1) / 3;
        format!(
            "({shipment}, {}, {}, {})",
            row % 3,
            spread(row, 600),
            spread(row + 11, 45)
        )
    })
    .await
}

async fn insert(
    client: &Client,
    table: &str,
    count: usize,
    row: impl Fn(usize) -> String,
) -> Result<()> {
    let mut next = 1;
    while next <= count {
        let last = count.min(next + INSERT_ROWS - 1);
        let mut statement = format!("INSERT INTO {table} VALUES ");
        for id in next..=last {
            let separator = if id == next { "" } else { ", " };
            write!(statement, "{separator}{}", row(id))?;
        }
        client
            .batch_execute(&statement)
            .await
            .map_err(|error| format!("{table}: {error:?}"))?;
        next = last + 1;
    }
    Ok(())
}

/// The extended protocol: bound parameters and binary results.
async fn prepared_reads(client: &Client) -> Result<()> {
    let lookup = client
        .prepare("SELECT id, state, weight FROM shipments WHERE id = $1")
        .await?;
    let page = client
        .prepare(
            "SELECT id, weight FROM shipments WHERE depot_id = $1 ORDER BY booked_on, id LIMIT 20",
        )
        .await?;
    for round in 0..READ_ROUNDS * 25 {
        let id = i32::try_from(1 + spread(round, SHIPMENTS))?;
        client.query_one(&lookup, &[&id]).await?;
        let depot = i32::try_from(1 + spread(round, DEPOTS))?;
        client.query(&page, &[&depot]).await?;
    }
    Ok(())
}

/// A projector's transaction: append, update, delete and advance a checkpoint.
async fn projector_writes(client: &Client) -> Result<()> {
    for round in 1..=WRITE_ROUNDS {
        let id = SHIPMENTS + round;
        client
            .batch_execute(&format!(
                "BEGIN; \
                 INSERT INTO shipments VALUES ({id}, {}, {}, '2024-12-30', 'booked', 75, 31.50, NULL); \
                 UPDATE shipments SET state = 'moving' WHERE id = {id}; \
                 DELETE FROM shipment_events WHERE shipment_id = {round} AND step = 0; \
                 INSERT INTO checkpoints VALUES ('freight', {round}) \
                 ON CONFLICT (stream) DO UPDATE SET position = EXCLUDED.position; \
                 COMMIT",
                1 + round % DEPOTS,
                1 + round % DRIVERS,
            ))
            .await
            .map_err(|error| format!("projector transaction: {error:?}"))?;
        rows(
            client,
            "SELECT state, COUNT(*) FROM shipments GROUP BY state",
        )
        .await?;
    }
    Ok(())
}
