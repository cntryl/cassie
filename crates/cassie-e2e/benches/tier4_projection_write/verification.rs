use std::io;

use tokio_postgres::{Client, SimpleQueryMessage};

pub async fn verify(
    client: &Client,
    seed_rows: usize,
    written_rows: usize,
    expected_checkpoint: usize,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let mut seed = 0;
    let mut written = 0;
    for message in client
        .simple_query("SELECT title FROM replay_bench")
        .await?
    {
        if let SimpleQueryMessage::Row(row) = message {
            match row.get(0) {
                Some("seed") => seed += 1,
                Some("title") => written += 1,
                other => {
                    return Err(
                        io::Error::other(format!("unexpected row payload {other:?}")).into(),
                    )
                }
            }
        }
    }
    if (seed, written) != (seed_rows, written_rows) {
        return Err(io::Error::other(format!(
            "expected {seed_rows} seed and {written_rows} written rows, got {seed} and {written}"
        ))
        .into());
    }

    let messages = client
        .simple_query("SELECT position FROM replay_bench_checkpoint")
        .await?;
    let mut checkpoints = messages.iter().filter_map(|message| match message {
        SimpleQueryMessage::Row(row) => Some(row.get(0)),
        _ => None,
    });
    let actual = checkpoints
        .next()
        .flatten()
        .ok_or_else(|| io::Error::other("missing or NULL checkpoint"))?
        .parse::<usize>()?;
    if actual != expected_checkpoint || checkpoints.next().is_some() {
        return Err(io::Error::other(format!(
            "expected one checkpoint at {expected_checkpoint}, first checkpoint was {actual}"
        ))
        .into());
    }
    Ok((seed + written, actual))
}
