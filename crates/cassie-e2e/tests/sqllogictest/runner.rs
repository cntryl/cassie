//! Runs a sqllogictest file over pgwire and compares the results.

use std::fmt::Write as _;

use md5::{Digest, Md5};
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

use super::script::{parse, Expected, Record, Sort};
use crate::support_sql::{new_in_memory_cassie, test_root_password};

#[derive(Default)]
pub struct Report {
    pub checks: usize,
    /// The line of each failed check and what went wrong.
    pub failures: Vec<(usize, String)>,
}

/// Runs every statement of `script`, and every `parts`-th query from `part` on.
pub fn run(script: &str, (part, parts): (usize, usize)) -> Report {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = new_in_memory_cassie().expect("memory fixture");
        cassie.startup().expect("start Cassie");
        let user = cassie.default_network_user().to_owned();
        let server = crate::support_pgwire::spawn_server(cassie).await;
        let (client, connection) = tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(server.addr.port())
            .user(user)
            .password(test_root_password())
            .dbname("postgres")
            .connect(NoTls)
            .await
            .expect("connect over pgwire");
        let connection = tokio::spawn(connection);
        let mut report = Report::default();
        let mut queries = 0;
        for record in parse(script) {
            if matches!(record.expected, Expected::Rows { .. }) {
                queries += 1;
                if queries % parts != part {
                    continue;
                }
            }
            report.checks += 1;
            if let Some(problem) = check(&client, &record).await {
                let problem = format!("{problem}\n    {}", record.sql.replace('\n', " "));
                report.failures.push((record.line, problem));
            }
        }
        drop(client);
        connection
            .await
            .expect("connection task")
            .expect("close the connection");
        server.stop().await;
        report
    })
}

async fn check(client: &Client, record: &Record) -> Option<String> {
    let answer = client.simple_query(&record.sql).await;
    match (&record.expected, answer) {
        (Expected::Failure, Err(_)) | (Expected::Success, Ok(_)) => None,
        (Expected::Failure, Ok(_)) => Some("succeeded instead of failing".to_owned()),
        (_, Err(error)) => Some(error.as_db_error().map_or_else(
            || error.to_string(),
            |error| format!("{}: {}", error.code().code(), error.message()),
        )),
        (
            Expected::Rows {
                types,
                sort,
                values,
            },
            Ok(messages),
        ) => difference(&result_values(&messages, types, sort), values),
    }
}

/// The values of a result in the text form and the order that the files use.
fn result_values(messages: &[SimpleQueryMessage], types: &[char], sort: &Sort) -> Vec<String> {
    let mut rows = messages
        .iter()
        .filter_map(|message| match message {
            SimpleQueryMessage::Row(row) => Some(
                (0..row.len())
                    .map(|column| value_text(row.get(column), types.get(column).copied()))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>();
    if matches!(sort, Sort::Rows) {
        rows.sort();
    }
    let mut values = rows.concat();
    if matches!(sort, Sort::Values) {
        values.sort();
    }
    values
}

fn value_text(value: Option<&str>, kind: Option<char>) -> String {
    match (kind, value) {
        (_, None) => "NULL".to_owned(),
        (Some('I'), Some("t")) => "1".to_owned(),
        (Some('I'), Some("f")) => "0".to_owned(),
        // The files cut the fraction of a column that they read as an integer.
        (Some('I'), Some(value)) => value.split('.').next().unwrap_or(value).to_owned(),
        (Some('R'), Some(value)) => value
            .parse::<f64>()
            .map_or_else(|_| value.to_owned(), |number| format!("{number:.3}")),
        (_, Some("")) => "(empty)".to_owned(),
        (_, Some(value)) => value.to_owned(),
    }
}

/// How `found` differs from `expected`, which can be a count and a hash.
fn difference(found: &[String], expected: &[String]) -> Option<String> {
    let first = |values: &[String]| values[..values.len().min(12)].join(" ");
    let hashed = match expected {
        [line] => line.split_once(" values hashing to "),
        _ => None,
    };
    let is_same = match hashed {
        Some((count, hash)) => count.parse() == Ok(found.len()) && hash == md5_of(found),
        None => found == expected,
    };
    (!is_same).then(|| {
        let (expected, count) = (first(expected), found.len());
        format!(
            "expected [{expected}], found {count} values [{}]",
            first(found)
        )
    })
}

fn md5_of(values: &[String]) -> String {
    let mut digest = Md5::new();
    for value in values {
        digest.update(value);
        digest.update("\n");
    }
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut hash, byte| {
            write!(hash, "{byte:02x}").expect("write to a string");
            hash
        })
}
