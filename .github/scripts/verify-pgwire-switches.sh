#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

check_observation_validators() {
  local fixtures="$work/checks"
  local fixture rc
  mkdir -p "$fixtures"
  printf '1\n1\n%s\n' "$fence" > "$fixtures/valid-rows"
  printf '1\n2\n%s\n' "$fence" > "$fixtures/wrong-row"
  printf '1\n%s\n' "$fence" > "$fixtures/missing-row"
  checked_rows "$fixtures/valid-rows" 2
  if checked_rows "$fixtures/wrong-row" 2 || checked_rows "$fixtures/missing-row" 2; then
    return 1
  fi

  printf '10\t100\tcassie\t4\t2\n11\t101\tworker\t8\t5\n' > "$fixtures/before"
  printf '10\t100\tcassie\t5\t2\n11\t101\tworker\t10\t6\n' > "$fixtures/after"
  printf '10\t100\tcassie\t1\t0\n11\t101\tworker\t2\t1\n' > "$fixtures/expected"
  thread_delta "$fixtures/before" "$fixtures/after" > "$fixtures/delta"
  diff -u "$fixtures/expected" "$fixtures/delta"
  sed 's/101/103/' "$fixtures/after" > "$fixtures/reused-tid"
  sed 's/worker\t10/worker\t7/' "$fixtures/after" > "$fixtures/rolled-back"
  head -n 1 "$fixtures/after" > "$fixtures/missing-tid"
  sed 's/worker/renamed/' "$fixtures/after" > "$fixtures/renamed-tid"
  cp "$fixtures/after" "$fixtures/new-tid"
  printf '12\t102\tworker\t7\t2\n' >> "$fixtures/new-tid"
  for fixture in reused-tid missing-tid renamed-tid new-tid; do
    rc=0
    thread_delta "$fixtures/before" "$fixtures/$fixture" > /dev/null 2>&1 || rc=$?
    [[ $rc == 21 ]]
  done
  rc=0
  thread_delta "$fixtures/before" "$fixtures/rolled-back" > /dev/null 2>&1 || rc=$?
  [[ $rc == 22 ]]
  printf '%s\n' '{"messages":{"bind":2,"describe":2,"execute":2,"sync":2},"workers":{"pgwire_bind_plan":2,"pgwire_extended_query":2},"admission":{"immediate_grants":2}}' > "$fixtures/named-metrics"
  validate_metrics candidate named 2 "$fixtures/named-metrics"
  jq '.messages.parse = 2' "$fixtures/named-metrics" > "$fixtures/unexpected-parse"
  if validate_metrics candidate named 2 "$fixtures/unexpected-parse"; then return 1; fi
  check_simple_copy_counter "$fixtures"
  check_warmup_stability
}

check_simple_copy_counter() {
  local fixtures=$1
  printf '%s\n' '{"messages":{"query":2},"workers":{"pgwire_simple_query":2},"admission":{"immediate_grants":2}}' > "$fixtures/simple-metrics"
  jq '.workers.pgwire_copy_parse = 1' "$fixtures/simple-metrics" > "$fixtures/simple-copy-once"
  jq '.workers.pgwire_copy_parse = 2' "$fixtures/simple-metrics" > "$fixtures/simple-copy-every-request"
  jq '.workers.pgwire_copy_parse = 3' "$fixtures/simple-metrics" > "$fixtures/simple-copy-excess"
  jq '.workers.pgwire_copy_parse = 1 | .workers.pgwire_describe = 1' \
    "$fixtures/simple-metrics" > "$fixtures/simple-unknown-worker"
  validate_metrics candidate simple 2 "$fixtures/simple-metrics"
  validate_metrics candidate simple 2 "$fixtures/simple-copy-once"
  validate_metrics candidate simple 2 "$fixtures/simple-copy-every-request"
  validate_metrics control simple 2 "$fixtures/simple-copy-every-request"
  if validate_metrics candidate simple 2 "$fixtures/simple-copy-excess" ||
     validate_metrics candidate simple 2 "$fixtures/simple-unknown-worker" ||
     validate_metrics control simple 2 "$fixtures/simple-copy-once"; then
    return 1
  fi
}

check_warmup_stability() (
  local directory="$work/check-warmup" snapshots=0
  mkdir -p "$directory"
  start_client() { printf 'opened\n' >> "$directory/client-starts.txt"; }
  run_batch() {
    [[ $1 == "$work/unnamed-measured.psql" ]] || return 1
    awk -v count="$measured_requests" -v fence="$fence" 'BEGIN {
      for (row = 0; row < count; row++) print "1"
      print fence
    }'
  }
  snapshot_threads() {
    ((snapshots += 1))
    printf '10\t100\tworker\t%s\t0\n' "$snapshots"
    if (( snapshots >= 2 )); then printf '11\t101\tworker\t%s\t0\n' "$snapshots"; fi
  }
  warm_client unnamed "$directory"
  [[ $(< "$directory/client-starts.txt") == opened ]]
  [[ $(< "$directory/warmup-batches.txt") == 3 ]]
  [[ -s $directory/warmup-2-thread-deltas.log ]]
)

readonly candidate=a89f05e5f194b54b7536436ea8775b74ba953637
readonly simple_change=285bc1c03d4fd9dc8b2d7ff80ce37b9de30f0253
readonly prepared_change=fe4aecad2a9907a82050bc9d5d822de11ef981d0
readonly candidate_tree=f1d8bce548e2c1d396ee7559031d4574b609413c
readonly control_tree=16bff3c216a5f9d0d24fc868b34b2032db0a312f
readonly psql=/usr/lib/postgresql/18/bin/psql
readonly database=cassie
readonly pg_port=15432
readonly rest_url=http://127.0.0.1:18080
readonly fence=cassie_end_of_window
readonly measured_requests=1800 trace_requests=200 warmup_batch_limit=4
readonly arm64_user_regs=x0,x1,x2,x3,x4,x5,x6,x7,x8,x9,x10,x11,x12,x13,x14,x15,x16,x17,x18,x19,x20,x21,x22,x23,x24,x25,x26,x27,x28,x29,lr,sp,pc
# Perf's dynamic DWARF mask can include SVE VG on ARM64, which the tracepoint PMU cannot sample.
readonly -a scheduler_event_args=(
  --call-graph dwarf "--user-regs=$arm64_user_regs" -e sched:sched_switch -e sched:sched_wakeup
)

prepare_sources() {
  local engine=crates/cassie-engine/src/app wire=crates/cassie-server/src/pgwire
  local connection="$wire/connection" role patch
  local -a prepared_paths=(
    "$engine/mod.rs"
    "$engine/session/transaction_origin.rs"
    "$engine/session/wire_failure.rs"
    "$engine/type_scope.rs"
    "$connection/extended.rs"
    "$connection/extended/bind.rs"
    "$connection/extended/descriptors.rs"
    "$connection/extended/execute.rs"
    "$connection/extended/transaction_boundary.rs"
    "$connection/transactions.rs"
    "$connection/worker_lease.rs"
    "$wire/protocol/mod.rs"
  )
  for role in control candidate; do
    git worktree add --detach "$work/$role" "$candidate"
  done
  git diff --binary "${prepared_change}^" "$prepared_change" -- "${prepared_paths[@]}" > "$evidence/reverse-prepared.patch"
  git diff --binary "${simple_change}^" "$simple_change" -- "$connection/blocking.rs" "$connection/copy.rs" > "$evidence/reverse-simple.patch"
  for patch in "$evidence"/reverse-{prepared,simple}.patch; do
    git -C "$work/control" apply --index -R --check "$patch"
    git -C "$work/control" apply --index -R "$patch"
  done
  git -C "$work/control" diff --cached --check
  git -C "$work/control" diff --cached --name-only > "$evidence/control-paths.txt"
  git -C "$work/control" write-tree > "$evidence/control-tree.txt"
  git -C "$work/candidate" rev-parse 'HEAD^{tree}' > "$evidence/candidate-tree.txt"
  [[ $(< "$evidence/control-tree.txt") == "$control_tree" ]]
  [[ $(< "$evidence/candidate-tree.txt") == "$candidate_tree" ]]
  cmp "$work/control/Cargo.lock" "$work/candidate/Cargo.lock"
  sha256sum "$work"/{control,candidate}/Cargo.lock > "$evidence/lockfiles.sha256"
  awk '/^name = "cntryl-midge"$/ { getline; print; exit }' "$work/candidate/Cargo.lock" > "$evidence/midge-version.txt"
  [[ $(< "$evidence/midge-version.txt") == 'version = "0.11.10"' ]]
}

build_sources() {
  local role
  mkdir -p "$work/bin"
  for role in control candidate; do
    (
      cd "$work/$role"
      rustup toolchain install
      rustc --version --verbose
      CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --locked --release -p cassie --bin cassie \
        --features replay-benchmark-observation
      mv target/release/cassie "$work/bin/$role"
      rm -rf -- target
    ) > "$evidence/$role-build.log" 2>&1
    sha256sum "$work/bin/$role" > "$evidence/$role-binary.sha256"
    readelf -n "$work/bin/$role" > "$evidence/$role-elf-notes.txt"
    nm -n --demangle "$work/bin/$role" | gzip > "$evidence/$role-symbols.txt.gz"
  done
}

capture_environment() {
  [[ $(uname -m) == aarch64 ]]
  local -a cpus=()
  mapfile -t cpus < <(awk '/^Cpus_allowed_list:/ {
    count = split($2, ranges, ",")
    for (i = 1; i <= count; i++) {
      size = split(ranges[i], bounds, "-")
      for (cpu = bounds[1]; cpu <= bounds[size]; cpu++) print cpu
    }
  }' /proc/self/status)
  [[ ${#cpus[@]} -ge 3 ]]
  server_cpus="${cpus[0]},${cpus[1]}"
  client_cpu=${cpus[2]}
  {
    uname -a
    lscpu
    "$psql" --version
    dpkg-query --show postgresql-client-18 libpq5
    printf 'server_cpus=%s\nclient_cpu=%s\ngithub_sha=%s\ngithub_run=%s\ngithub_attempt=%s\nrunner_image=%s %s\n' \
      "$server_cpus" "$client_cpu" "${GITHUB_SHA:-}" "${GITHUB_RUN_ID:-}" \
      "${GITHUB_RUN_ATTEMPT:-}" "${ImageOS:-}" "${ImageVersion:-}"
    printf 'candidate_commit=%s\nstorage=memory\nquery_workers=1\ntokio_workers=2\nquery_memory_bytes=67108864\nshared_query_memory_bytes=268435456\nresult_cache=false\n' "$candidate"
    printf 'warmup_requests_per_batch=%s\nwarmup_batch_limit=%s\nmeasured_requests=%s\ntrace_requests=%s\n' \
      "$measured_requests" "$warmup_batch_limit" "$measured_requests" "$trace_requests"
    printf 'lifecycle_tests=https://github.com/cntryl/cassie/actions/runs/52616492639/job/162819758050\n'
    printf 'deadline_cancellation_admission=https://github.com/cntryl/cassie/actions/runs/52616492639/job/162819757894\n'
  } > "$evidence/environment.txt"
}

start_server() {
  local role=$1 directory=$2 ready=false attempt
  password=$(cat /proc/sys/kernel/random/uuid) || return 1
  CASSIE_ROOT_PASSWORD="$password" CASSIE_DEFAULT_DATABASE="$database" \
    CASSIE_STORAGE_MODE=memory CASSIE_EXECUTION_RESULT_CACHE_ENABLED=false \
    CASSIE_MAX_QUERY_WORKERS=1 CASSIE_QUERY_MEMORY_BUDGET_BYTES=67108864 \
    CASSIE_SHARED_QUERY_MEMORY_BUDGET_BYTES=268435456 TOKIO_WORKER_THREADS=2 \
    CASSIE_PGWIRE_LISTEN="127.0.0.1:$pg_port" CASSIE_REST_LISTEN=127.0.0.1:18080 \
    taskset -c "$server_cpus" "$work/bin/$role" > "$directory/server.log" 2>&1 &
  server_pid=$!
  printf '%s\n' "$server_pid" > "$directory/server-pid.txt"
  for ((attempt = 0; attempt < 150; attempt++)); do
    kill -0 "$server_pid" 2>/dev/null || return 1
    if curl --noproxy '*' --silent --fail --max-time 1 "$rest_url/readyz" > /dev/null; then
      ready=true
      break
    fi
    sleep 0.1
  done
  [[ $ready == true ]] || return 1
  taskset -pc "$server_pid" > "$directory/server-affinity.txt" || return 1
  printf '{"username":"root","password":"%s"}' "$password" |
    curl --noproxy '*' --silent --show-error --fail --max-time 10 --output /dev/null \
      -H 'Content-Type: application/json' --data-binary @- \
      --cookie-jar "$work/admin-cookie" "$rest_url/api/v1/auth/login"
}

stop_server() {
  if [[ -n ${server_pid:-} ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
    server_pid=
  fi
}

start_client() {
  local directory=$1 input output
  coproc PGWIRE {
    exec env PGPASSWORD="$password" PGSSLMODE=disable PGGSSENCMODE=disable PGCONNECT_TIMEOUT=5 \
      taskset -c "$client_cpu" stdbuf -oL "$psql" -XqAtw -v ON_ERROR_STOP=1 \
        -h 127.0.0.1 -p "$pg_port" -U root -d "$database" 2> "$directory/client.log"
  }
  client_pid=${PGWIRE_PID:-}
  input=${PGWIRE[1]:-}
  output=${PGWIRE[0]:-}
  [[ -n $client_pid && -n $input && -n $output ]] || return 1
  exec {client_input}>&"$input" {client_output}<&"$output" || return 1
  printf '%s\n' "$client_pid" > "$directory/client-pid.txt"
}

stop_client() {
  if [[ -n ${client_pid:-} ]]; then
    kill "$client_pid" 2>/dev/null || true
    wait "$client_pid" 2>/dev/null || true
    client_pid=
  fi
  if [[ -v client_input ]]; then
    exec {client_input}>&-
    unset client_input
  fi
  if [[ -v client_output ]]; then
    exec {client_output}<&-
    unset client_output
  fi
}

write_batch() {
  local protocol=$1 requests=$2 destination=$3 request index
  case "$protocol" in
    simple) request='SELECT 1;' ;;
    unnamed) request='SELECT 1 \bind \g' ;;
    named) request='\bind_named cassie2096 \g' ;;
    *) return 1 ;;
  esac
  {
    for ((index = 0; index < requests; index++)); do printf '%s\n' "$request"; done
    printf '\\echo %s\n' "$fence"
  } > "$destination"
}

run_batch() {
  local commands=$1 line writer
  cat "$commands" >&"$client_input" &
  writer=$!
  while IFS= read -r -t 20 -u "$client_output" line; do
    printf '%s\n' "$line"
    if [[ $line == "$fence" ]]; then
      wait "$writer"
      return
    fi
  done
  kill "$writer" 2>/dev/null || true
  wait "$writer" 2>/dev/null || true
  return 1
}

checked_rows() {
  awk -v requests="$2" -v fence="$fence" '
    NR <= requests && $0 != "1" { bad = 1 }
    NR == requests + 1 && $0 != fence { bad = 1 }
    END { exit (bad || NR != requests + 1) }
  ' "$1"
}

warm_client() {
  local protocol=$1 directory=$2 batch prefix previous='' rc
  start_client "$directory" || { reject_window "$directory" client_start_failed; return 1; }
  if [[ $protocol == named ]]; then
    printf '%s\n' 'SELECT 1 \parse cassie2096' >&"$client_input" || {
      reject_window "$directory" client_prepare_failed; return 1;
    }
  fi

  # A short warmup can leave Tokio's blocking pool growing during the measurement.
  # Reuse this connection and verify the same full batch until consecutive snapshots agree.
  for ((batch = 1; batch <= warmup_batch_limit; batch++)); do
    prefix="$directory/warmup-$batch"
    run_batch "$work/$protocol-measured.psql" > "$prefix-rows.txt" || {
      reject_window "$directory" warmup_execution_failed; return 1;
    }
    checked_rows "$prefix-rows.txt" "$measured_requests" || {
      reject_window "$directory" warmup_row_oracle_failed; return 1;
    }
    snapshot_threads > "$prefix-threads.tsv" 2> "$prefix-snapshot.log" || {
      reject_window "$directory" warmup_thread_snapshot_failed; return 1;
    }
    if [[ -n $previous ]]; then
      if thread_delta "$previous" "$prefix-threads.tsv" > "$prefix-thread-deltas.tsv" 2> "$prefix-thread-deltas.log"; then
        printf '%s\n' "$batch" > "$directory/warmup-batches.txt"
        return
      else
        rc=$?
        if [[ $rc != 21 ]]; then
          reject_window "$directory" invalid_warmup_thread_counters
          return 1
        fi
      fi
    fi
    previous="$prefix-threads.tsv"
  done
  reject_window "$directory" warmup_thread_identity_unstable
}

snapshot_threads() {
  awk '
    BEGIN { OFS = "\t" }
    {
      split(FILENAME, parts, "/"); tid = parts[5]
      if (parts[6] == "stat") {
        sub(/^.*\) /, ""); split($0, fields, " "); start[tid] = fields[20]
      } else if ($1 == "Name:") {
        sub(/^Name:[[:space:]]+/, ""); name[tid] = $0
      } else if ($1 == "voluntary_ctxt_switches:") {
        voluntary[tid] = $2
      } else if ($1 == "nonvoluntary_ctxt_switches:") {
        involuntary[tid] = $2
      }
    }
    END {
      for (tid in start) {
        if (!start[tid] || !(tid in name) || !(tid in voluntary) || !(tid in involuntary)) {
          print "incomplete task snapshot for " tid > "/dev/stderr"
          bad = 1
        } else {
          print tid, start[tid], name[tid], voluntary[tid], involuntary[tid]; count++
        }
      }
      exit (bad || !count)
    }
  ' "/proc/$server_pid/task/"*/{stat,status} | sort -n
}

thread_delta() {
  awk -F '\t' '
    BEGIN { OFS = "\t" }
    FILENAME == ARGV[1] { start[$1] = $2; name[$1] = $3; vol[$1] = $4; invol[$1] = $5; next }
    {
      seen[$1] = 1
      if (!($1 in start) || $2 != start[$1] || $3 != name[$1]) {
        print "thread identity changed for " $1 > "/dev/stderr"; churn = 1
      } else if ($4 < vol[$1] || $5 < invol[$1]) {
        print "thread counters regressed for " $1 > "/dev/stderr"; regression = 1
      } else {
        print $1, $2, $3, $4 - vol[$1], $5 - invol[$1]
      }
    }
    END {
      for (tid in start) if (!(tid in seen)) {
        print "thread disappeared: " tid > "/dev/stderr"; churn = 1
      }
      if (regression) exit 22
      if (churn) exit 21
    }
  ' "$1" "$2"
}

snapshot_metrics() {
  curl --noproxy '*' --silent --show-error --fail --max-time 5 \
    --cookie "$work/admin-cookie" "$rest_url/metrics" | jq -e '.pgwire | objects'
}

delta_metrics() {
  jq -n --slurpfile before "$1" --slurpfile after "$2" '
    def delta($old; $new):
      if ($old | type) != "object" or ($new | type) != "object" then error("missing counters")
      else [($old + $new | keys[]) as $key |
        {key: $key, value: (($new[$key] // 0) - ($old[$key] // 0))} |
        if .value < 0 then error("counter regressed: " + .key) else select(.value != 0) end] |
        from_entries end;
    $before[0] as $old | $after[0] as $new |
    {
      messages: delta($old.messages_total; $new.messages_total),
      workers: delta(($old.worker_observations | map_values(.workers)); ($new.worker_observations | map_values(.workers))),
      admission: delta($old.query_worker_admission; $new.query_worker_admission)
    }
  '
}

validate_metrics() {
  local role=$1 protocol=$2 count=$3 source=$4
  # Candidate simple reads can still dispatch one COPY probe per request for deferred cleanup.
  jq -e --arg role "$role" --arg protocol "$protocol" --argjson n "$count" '
    (if $protocol == "simple" then {query: $n}
    elif $protocol == "unnamed" then {parse: $n, bind: $n, describe: $n, execute: $n, sync: $n}
    else {bind: $n, describe: $n, execute: $n, sync: $n} end) as $messages |
    (if $protocol == "simple" then
      {pgwire_simple_query: $n} + (if $role == "control" then {pgwire_copy_parse: $n} else {} end)
    else {pgwire_bind_plan: $n, pgwire_extended_query: $n} +
      (if $protocol == "unnamed" then {pgwire_register_prepared: $n} else {} end) +
      (if $role == "control" or $protocol == "unnamed" then {pgwire_describe: (2 * $n)} else {} end) +
      (if $role == "control" then {pgwire_implicit_begin: $n, pgwire_implicit_commit: $n} else {} end)
    end) as $workers |
    {messages: $messages, workers: $workers, admission: {immediate_grants: $n}} as $expected |
    if $role == "candidate" and $protocol == "simple" and (.workers | has("pgwire_copy_parse")) then
      .workers.pgwire_copy_parse as $copy |
      ($copy | type == "number" and . == floor and . >= 0 and . <= $n) and
      (del(.workers.pgwire_copy_parse) == $expected)
    else . == $expected end
  ' "$source" > /dev/null
}

reject_window() {
  printf '%s\n' "$2" > "$1/status.txt"
  printf '%s: %s\n' "$1" "$2" >&2
  return 1
}

measure_window() {
  local block=$1 ordinal=$2 role=$3 protocol=$4 directory=$5 tree binary rc
  mkdir -p "$directory" || return 1
  tree=$(< "$evidence/$role-tree.txt")
  read -r binary _ < "$evidence/$role-binary.sha256" || return 1
  jq -n --arg block "$block" --argjson ordinal "$ordinal" --arg role "$role" \
    --arg protocol "$protocol" --arg tree "$tree" --arg binary "$binary" --argjson pid "$server_pid" \
    '{block: $block, ordinal: $ordinal, role: $role, protocol: $protocol, tree: $tree, binary_sha256: $binary, server_pid: $pid}' \
    > "$directory/identity.json" || return 1

  warm_client "$protocol" "$directory" || return 1
  snapshot_metrics > "$directory/metrics-before.json" || { reject_window "$directory" metrics_before_failed; return 1; }
  snapshot_threads > "$directory/threads-before.tsv" 2> "$directory/threads-before.log" || {
    reject_window "$directory" thread_snapshot_before_failed; return 1;
  }
  run_batch "$work/$protocol-measured.psql" > "$directory/rows.txt" || {
    reject_window "$directory" execution_failed; return 1;
  }
  snapshot_threads > "$directory/threads-after.tsv" 2> "$directory/threads-after.log" || {
    reject_window "$directory" thread_snapshot_after_failed; return 1;
  }
  snapshot_metrics > "$directory/metrics-after.json" || { reject_window "$directory" metrics_after_failed; return 1; }
  checked_rows "$directory/rows.txt" "$measured_requests" || { reject_window "$directory" row_oracle_failed; return 1; }
  if thread_delta "$directory/threads-before.tsv" "$directory/threads-after.tsv" > "$directory/thread-deltas.tsv" 2> "$directory/thread-deltas.log"; then
    :
  else
    rc=$?
    if [[ $rc == 21 ]]; then
      reject_window "$directory" thread_identity_changed
    else
      reject_window "$directory" invalid_thread_counters
    fi
    return 1
  fi
  delta_metrics "$directory/metrics-before.json" "$directory/metrics-after.json" > "$directory/metric-deltas.json" || {
    reject_window "$directory" invalid_runtime_counters; return 1;
  }
  validate_metrics "$role" "$protocol" "$measured_requests" "$directory/metric-deltas.json" || {
    reject_window "$directory" frontend_worker_or_admission_mismatch; return 1;
  }
  jq -c --argjson requests "$measured_requests" --rawfile deltas "$directory/thread-deltas.tsv" '
    ($deltas | rtrimstr("\n") | split("\n") | map(split("\t") |
      {tid: (.[0] | tonumber), start: (.[1] | tonumber), name: .[2], voluntary: (.[3] | tonumber), involuntary: (.[4] | tonumber)})) as $threads |
    ($threads | group_by(.name) | map({name: .[0].name, threads: length, voluntary: (map(.voluntary) | add), involuntary: (map(.involuntary) | add)})) as $groups |
    . + {requests: $requests, threads: $threads, by_thread_name: $groups,
      voluntary: ($threads | map(.voluntary) | add), involuntary: ($threads | map(.involuntary) | add)}
  ' "$directory/identity.json" > "$directory/counts.json" || { reject_window "$directory" invalid_thread_record; return 1; }
  printf 'accepted\n' > "$directory/status.txt"
}

measure_arm() {
  local block=$1 ordinal=$2 role=$3 protocol attempt directory window reason
  shift 3
  # Retry only observable task churn. Keep the complete rejected arm for inspection.
  for attempt in 1 2 3; do
    directory="$evidence/counts/$block-$ordinal-$role-attempt-$attempt"
    mkdir -p "$directory" || return 1
    if ! start_server "$role" "$directory"; then
      stop_server
      reject_window "$directory" server_start_failed
      return 1
    fi
    reason=accepted
    for protocol in "$@"; do
      window="$directory/$protocol"
      if ! measure_window "$block" "$ordinal" "$role" "$protocol" "$window"; then
        reason=window_setup_failed
        if [[ -s $window/status.txt ]]; then
          reason=$(< "$window/status.txt")
        else
          reject_window "$window" "$reason" || true
        fi
        stop_client
        break
      fi
      stop_client
    done
    stop_server
    printf '%s\n' "$reason" > "$directory/status.txt" || return 1
    if [[ $reason == accepted ]]; then
      cat "$directory"/*/counts.json >> "$evidence/accepted-counts.jsonl"
      return
    fi
    case "$reason" in
      thread_identity_changed|thread_snapshot_before_failed|thread_snapshot_after_failed|warmup_thread_identity_unstable|warmup_thread_snapshot_failed) ;;
      *) return 1 ;;
    esac
  done
  return 1
}

measure_pairs() {
  local block
  : > "$evidence/accepted-counts.jsonl"
  local -a forward=(simple unnamed named) reverse=(named unnamed simple)
  measure_arm aa 1 candidate "${forward[@]}" || return 1
  measure_arm aa 2 candidate "${reverse[@]}" || return 1
  for block in {1..6}; do
    if (( block % 2 == 1 )); then
      measure_arm "$block" 1 control "${forward[@]}" || return 1
      measure_arm "$block" 2 candidate "${reverse[@]}" || return 1
    else
      measure_arm "$block" 1 candidate "${forward[@]}" || return 1
      measure_arm "$block" 2 control "${reverse[@]}" || return 1
    fi
  done
  jq -s '
    def rate: {voluntary: (.voluntary / .requests), involuntary: (.involuntary / .requests), total: ((.voluntary + .involuntary) / .requests)};
    def window($block; $role; $ordinal):
      map(select(.block == $block and .role == $role and ($ordinal == null or .ordinal == $ordinal))) |
      if length != 1 then error("missing or duplicate measurement window") else .[0] | rate end;
    def difference($first; $second):
      {voluntary: ($first.voluntary - $second.voluntary), involuntary: ($first.involuntary - $second.involuntary), total: ($first.total - $second.total)};
    if length != 42 then error("expected 42 accepted measurement windows") else . end |
    group_by(.protocol) | map(.[0].protocol as $protocol |
      [window("aa"; "candidate"; 1), window("aa"; "candidate"; 2)] as $aa |
      [range(1; 7) | tostring] as $blocks |
      . as $measurements |
      [$blocks[] as $block | $measurements |
        window($block; "control"; null) as $control | window($block; "candidate"; null) as $candidate |
        {block: $block, control: $control, candidate: $candidate, delta: difference($candidate; $control)}] as $pairs |
      (difference($aa[0]; $aa[1]) | map_values(abs)) as $aa_spread |
      {protocol: $protocol, aa: $aa, aa_spread: $aa_spread, pairs: $pairs}) |
    if map(.protocol) == ["named", "simple", "unnamed"] then . else error("unexpected protocol groups") end
  ' "$evidence/accepted-counts.jsonl" > "$evidence/paired-summary.json"
}

find_perf() {
  local tool
  if perf version > "$evidence/perf-version.txt" 2> "$evidence/perf-prepare.log"; then
    command -v perf
    return
  fi
  for tool in /usr/lib/linux-tools/*/perf; do
    if [[ -x $tool ]] && "$tool" version > "$evidence/perf-version.txt" 2>> "$evidence/perf-prepare.log"; then
      printf '%s\n' "$tool"
      return
    fi
  done
  return 1
}

prepare_trace_recorder() {
  local perf
  local directory="$evidence/scheduler" trace_data="$work/perf-capability.data"
  mkdir -p "$directory" || return 1
  if ! perf=$(find_perf); then
    reject_window "$directory" attribution_unavailable_perf_tool
    return 1
  fi
  if ! sudo -n test -e /sys/kernel/tracing/events/sched/sched_switch/id; then
    sudo -n mount -t tracefs nodev /sys/kernel/tracing >> "$evidence/perf-prepare.log" 2>&1 || true
  fi
  if ! sudo -n test -e /sys/kernel/tracing/events/sched/sched_switch/id ||
     ! sudo -n test -e /sys/kernel/tracing/events/sched/sched_wakeup/id; then
    reject_window "$directory" attribution_unavailable_tracepoints
    return 1
  fi
  # Keep the register help as a diagnostic alongside the actual recording probe.
  "$perf" record '--user-regs=?' > "$directory/perf-registers.txt" 2>&1 || true
  printf '%s\n' "${scheduler_event_args[@]}" > "$directory/perf-event-options.txt" || return 1
  # Open both events on a harmless owned child before starting the Rust builds.
  # Keep the raw stack bytes outside the uploaded directory.
  if ! sudo -n timeout --signal=INT --kill-after=2s 10s "$perf" record -vv --no-inherit \
      "${scheduler_event_args[@]}" -o "$trace_data" -- /usr/bin/sleep 0.1 \
      > "$directory/perf-capability.log" 2>&1; then
    reject_window "$directory" attribution_unavailable_capability_recording_failed
    return 1
  fi
  if ! sudo -n timeout 5s "$perf" evlist -v -i "$trace_data" > "$directory/perf-capability-events.txt" 2>&1 ||
     ! grep -Fq 'sched:sched_switch' "$directory/perf-capability-events.txt" ||
     ! grep -Fq 'sched:sched_wakeup' "$directory/perf-capability-events.txt"; then
    reject_window "$directory" attribution_unavailable_capability_events_missing
    return 1
  fi
  printf '%s\n' "$perf" > "$directory/perf-path.txt" || return 1
  printf 'recorder_preflight_passed\n' > "$directory/status.txt"
}

trace_window() (
  local perf=$1 role=$2 protocol=$3 directory=$4 tids ack rc
  local controls="$work/perf-control-$role-$protocol" perf_pid=''
  local trace_data="$controls/scheduler.data"
  local trace_limit=$((192 * 1024 * 1024))
  trap 'stop_client; if [[ -n $perf_pid ]]; then wait "$perf_pid" 2>/dev/null || true; fi' EXIT
  mkdir -p "$directory" "$controls" || exit 1
  warm_client "$protocol" "$directory" || exit 1
  snapshot_metrics > "$directory/metrics-before.json" || { reject_window "$directory" metrics_before_failed; exit 1; }
  snapshot_threads > "$directory/threads-before.tsv" || { reject_window "$directory" thread_snapshot_before_failed; exit 1; }
  tids=$(cut -f1 "$directory/threads-before.tsv" | paste -sd, -) || exit 1
  [[ -n $tids ]] || exit 1
  printf 'Cassie emitting TIDs: %s\n' "$tids" > "$directory/trace-scope.txt"
  mkfifo "$controls/command" "$controls/ack" || exit 1
  exec {command_fd}<>"$controls/command" {ack_fd}<>"$controls/ack"

  # Each stack is sampled in the Cassie thread emitting the tracepoint.
  sudo -n timeout --signal=INT --kill-after=5s 45s "$perf" record -t "$tids" --delay=-1 \
    --control="fifo:$controls/command,$controls/ack" --max-size=192M \
    "${scheduler_event_args[@]}" \
    -o "$trace_data" > "$directory/perf-record.log" 2>&1 &
  perf_pid=$!
  rc=0
  if printf 'enable\n' >&"$command_fd" && IFS= read -r -t 15 -u "$ack_fd" ack && [[ $ack == ack ]]; then
    run_batch "$work/$protocol-trace.psql" > "$directory/rows.txt" || rc=1
    printf 'disable\n' >&"$command_fd"
    if ! IFS= read -r -t 15 -u "$ack_fd" ack || [[ $ack != ack ]]; then rc=1; fi
  else
    rc=1
  fi
  printf 'stop\n' >&"$command_fd"
  wait "$perf_pid" || rc=1
  perf_pid=''
  if [[ -e $trace_data ]]; then
    sudo -n chown "$(id -u):$(id -g)" "$trace_data" || rc=1
    stat -c %s "$trace_data" > "$directory/trace-size-bytes.txt" || rc=1
  fi
  if (( rc != 0 )); then reject_window "$directory" attribution_unavailable_recording_failed; exit 1; fi

  snapshot_threads > "$directory/threads-after.tsv" || { reject_window "$directory" thread_snapshot_after_failed; exit 1; }
  thread_delta "$directory/threads-before.tsv" "$directory/threads-after.tsv" > "$directory/thread-deltas.tsv" || {
    reject_window "$directory" attribution_unavailable_thread_identity_changed; exit 1;
  }
  snapshot_metrics > "$directory/metrics-after.json" || { reject_window "$directory" metrics_after_failed; exit 1; }
  checked_rows "$directory/rows.txt" "$trace_requests" || { reject_window "$directory" trace_row_oracle_failed; exit 1; }
  delta_metrics "$directory/metrics-before.json" "$directory/metrics-after.json" > "$directory/metric-deltas.json" || {
    reject_window "$directory" invalid_runtime_counters; exit 1;
  }
  validate_metrics "$role" "$protocol" "$trace_requests" "$directory/metric-deltas.json" || {
    reject_window "$directory" frontend_worker_or_admission_mismatch; exit 1;
  }
  if [[ ! -s $directory/trace-size-bytes.txt ]] || (( $(< "$directory/trace-size-bytes.txt") >= trace_limit )); then
    reject_window "$directory" attribution_unavailable_trace_size_limit
    exit 1
  fi
  # DWARF samples include stack memory. Publish the symbolic decode only.
  DEBUGINFOD_URLS= "$perf" script --show-lost-events -i "$trace_data" \
    > "$directory/scheduler.txt" 2> "$directory/perf-script.log" || {
    reject_window "$directory" attribution_unavailable_decode_failed; exit 1;
  }
  "$perf" buildid-list -i "$trace_data" > "$directory/build-ids.txt" || exit 1
  if grep -Eiq 'perf size limit reached|truncat' "$directory/perf-record.log" "$directory/perf-script.log" ||
     grep -Eiq 'lost [1-9][0-9]* (events|chunks)|PERF_RECORD_LOST' \
       "$directory/perf-record.log" "$directory/perf-script.log" "$directory/scheduler.txt" ||
     ! grep -Eq 'sched:sched_switchH?:' "$directory/scheduler.txt" ||
     ! grep -Eq 'sched:sched_wakeupH?:' "$directory/scheduler.txt" ||
     ! grep -Eq 'cassie::|cassie_engine::|tokio::runtime::|midge::' "$directory/scheduler.txt"; then
    reject_window "$directory" attribution_unavailable_incomplete_events_or_symbols
    exit 1
  fi
  printf 'collected_pending_stack_review\n' > "$directory/status.txt"
)

attribute_switches() {
  local perf=$1 role protocol missing=0 directory
  for role in control candidate; do
    for protocol in simple unnamed named; do
      directory="$evidence/scheduler/$role-$protocol"
      mkdir -p "$directory"
      if ! start_server "$role" "$directory"; then
        reject_window "$directory" server_start_failed || true
        missing=1
      elif ! trace_window "$perf" "$role" "$protocol" "$directory"; then
        if [[ ! -s $directory/status.txt ]]; then
          reject_window "$directory" attribution_unavailable_trace_setup_failed || true
        fi
        missing=1
      fi
      stop_server
    done
  done
  if (( missing )); then reject_window "$evidence/scheduler" attribution_unavailable_in_one_or_more_windows; return 1; fi
  printf 'collected_pending_stack_review\n' > "$evidence/scheduler/status.txt"
}

work=$(mktemp -d "${RUNNER_TEMP:?}/pgwire-work.XXXXXX")
if [[ ${1:-} == --check-validators ]]; then
  check_observation_validators
  printf 'row, task, warmup, and frontend validator fixtures passed\n'
  exit 0
fi
evidence=${1:?expected the workflow artifact directory}
trap 'stop_client; stop_server' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$evidence"
check_observation_validators > "$evidence/validator-checks.log" 2>&1
printf 'row, task, warmup, and frontend validator fixtures passed\n' >> "$evidence/validator-checks.log"
capture_environment
trace_perf=''
if prepare_trace_recorder; then
  trace_perf=$(< "$evidence/scheduler/perf-path.txt")
fi
prepare_sources > "$evidence/source-preparation.log" 2>&1
build_sources
taskset -pc "$client_cpu" "$$" > "$evidence/controller-affinity.txt"

for protocol in simple unnamed named; do
  write_batch "$protocol" "$measured_requests" "$work/$protocol-measured.psql"
  write_batch "$protocol" "$trace_requests" "$work/$protocol-trace.psql"
done

outcome=0
if measure_pairs; then
  printf 'collected_pending_reduction_review\n' > "$evidence/status.txt"
else
  reject_window "$evidence" incomplete_pair_measurements || true
  outcome=1
fi
if [[ -n $trace_perf ]]; then
  attribute_switches "$trace_perf" || outcome=1
else
  outcome=1
fi
exit "$outcome"
