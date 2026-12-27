# Scheduled Retention Operator Guide

Scheduled retention is driven by an external UTC scheduler over Cassie's
administrative PostgreSQL wire connection. Cassie stores schedule progress and
executes one bounded batch per due call. A due call reads the rows in the stable
order of their row IDs and stops after 256 expired rows, whether it deletes them
or a foreign key keeps them. Rows that are not expired do not count, so an
expired row is found wherever it is stored. The call checks for a following row
and commits row deletes, referential effects, and progress together.

## Configure a daily policy

Create the policy as usual, then set its first UTC due instant. The start must
be UTC midnight. Each successful daily window advances `next_due_at` by one day.

```sql
CREATE RETENTION POLICY events_retention
  ON public.events USING event_at RETAIN FOR '30 days';

ALTER RETENTION POLICY events_retention
  SCHEDULE DAILY START AT '2026-01-02T00:00:00Z';
```

Connect as the administrative `root` role to schedule, suspend, resume, or run
scheduled enforcement. Configure the scheduler with an admin-only DSN and keep
its credential in the scheduler's secret store.

## Run one bounded tick each minute

The external scheduler compares UTC now with the persisted `next_due_at` and
passes that exact due instant as `DUE AT`. This keeps the cutoff for a missed
schedule occurrence distinct from the time when the external process noticed
it. Cassie starts the oldest due window; when a window is pending, each later
tick advances at most one batch in that same window. If several daily runs were
missed, the scheduler keeps passing the oldest `next_due_at` until that window
completes, then catches up the next day on a later tick.

```sh
#!/usr/bin/env bash
set -euo pipefail

: "${CASSIE_ADMIN_DSN:?set an administrative PostgreSQL wire DSN}"

while :; do
  now="$(date -u +'%Y-%m-%dT%H:%M:%SZ')"
  due_at="$(psql "$CASSIE_ADMIN_DSN" -X -At -v ON_ERROR_STOP=1 \
    -c "SELECT next_due_at::TEXT FROM pg_catalog.pg_retention_policies WHERE policy_name = 'events_retention' AND schedule_state = 'active' AND next_due_at <= '$now'::TIMESTAMPTZ")"
  if [[ -n "$due_at" ]]; then
    psql "$CASSIE_ADMIN_DSN" -X -v ON_ERROR_STOP=1 \
      -c "ENFORCE RETENTION POLICY events_retention DUE AT '$due_at'"
  fi
  sleep 60
done
```

The loop is intentionally outside Cassie. Run only one tick worker per policy
unless the external scheduler provides overlap control. Cassie's collection
gates serialize overlapping calls on one node, so a duplicate call observes
the committed cursor and does not double-delete rows.

Policy creation, changes, and enforcement take the collection write gates.
A control command waits for the active batch, then loads the committed policy
before applying its change. A canceled or timed-out caller can leave the gate
queue while the active batch continues. If a policy changes collection owners
or the captured table is dropped and recreated, the queued command returns
an error. Retry that operation after looking up the current policy.
If binding finds the policy for `CREATE RETENTION POLICY IF NOT EXISTS`, that
invocation leaves the policy unchanged.

A call waits for every open transaction that wrote one of the rows it would
delete, without holding the gates, and then reads the policy and the rows
again. A transaction that stays open therefore delays the call until the
statement timeout. The call then returns `57014` and changes nothing; the next
tick repeats it. See the [row-update contract](pgwire-transaction-contract.md).

Inspect schedule and window state with:

```sql
SELECT policy_name, schedule_state, next_due_at, pending_cutoff,
       pending_scanned_rows, pending_deleted_rows, pending_skipped_rows,
       last_successful_cutoff, last_deleted_rows, last_skipped_rows,
       last_failure, last_error
FROM pg_catalog.pg_retention_policies
WHERE policy_name = 'events_retention';
```

`pending_cutoff` records the original `DUE AT` instant. Cassie saves the configured
retention duration when the window opens. Each batch uses that duration to test
`event_at < pending_cutoff - saved_duration`, including after a restart or a
change to the policy. The changed duration takes effect when the next window
opens.

After an upgrade, a previously pending window without a saved duration adopts
the current stored policy duration before its first replay or before that
duration is changed, provided the duration can be applied to the saved cutoff.
If it cannot, replay reports an error and preserves the cutoff, cursor, and
rows. A corrective `ALTER RETENTION POLICY ... RETAIN FOR` saves the first usable
duration for that cutoff. An already saved duration remains authoritative. If
it cannot be applied, replay reports an error and preserves progress.
A duration changed before the upgrade cannot be recovered from the old window
record.

Progress remains pending while another row follows the current page. The
tick that reaches the end completes the window, including when exactly 256
rows remain. It moves the completed counters to `last_deleted_rows` and
`last_skipped_rows`, advances `last_successful_cutoff`, and moves
`next_due_at` one day forward.

## Suspend, replay, and resume

Suspending the schedule lets the current batch finish, then makes future
`DUE AT` ticks no-ops and preserves pending progress. Dropping the policy
after a batch removes its schedule and progress. If a batch stopped after a
committed cursor advance, use explicit `AT` to finish the pending window, even
while suspended. After acquiring the gates, `AT` uses the pending window's
stored enforcement instant if one exists. Otherwise it performs a one-off
enforcement at the requested cutoff and preserves the current schedule.

```sql
ALTER RETENTION POLICY events_retention SUSPEND;

-- Check pending_cutoff and pending_* counters before replay.
ENFORCE RETENTION POLICY events_retention AT '2026-01-02T00:00:00Z';

ALTER RETENTION POLICY events_retention RESUME;
```

The command deletes in the batches of the scheduled job, 256 rows in each commit. A cancellation
or an error keeps the committed batches, and the same command deletes the rest. The policy
records the count of the last command only.

The replay retains the original cutoff and resumes after the saved row ID. It
does not advance `last_successful_cutoff` until the entire window completes. A
later row correction behind the saved cursor is picked up by the next daily
window. `last_failure` retains the most recent scheduled failure after a
successful retry. `last_error` clears on success. If a later batch fails,
Cassie preserves the last committed cursor and counts so the same window can
resume after reopening.

Keep the progress row and maintenance diagnostics with operational incident
records. Do not advance `next_due_at` manually; retry or resume the persisted
window so row and cursor state remain aligned.
