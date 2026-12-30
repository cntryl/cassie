#!/usr/bin/env bash
set -euo pipefail

check_dispatch_inputs() {
  local revision=$1 digest=$2 mode=$3 origin=$4 workflow_revision=$5
  if [[ ! $revision =~ ^[0-9a-f]{40}$ ]]; then
    echo 'Provide a full source revision' >&2
    return 1
  fi
  case "$mode:$origin" in
    qualification:ghcr|exchange-timing:ghcr)
      if [[ ! $digest =~ ^sha256:[0-9a-f]{64}$ ]]; then
        echo 'GHCR verification requires an immutable image digest' >&2
        return 1
      fi
      ;;
    qualification:runner-build|exchange-timing:runner-build)
      if [[ -n $digest || $revision != "$workflow_revision" ]]; then
        echo 'Runner-built verification requires the exact dispatch commit and an empty image digest' >&2
        return 1
      fi
      ;;
    *)
      echo 'Unsupported projection verification mode or image origin' >&2
      return 1
      ;;
  esac
}

check_image_report() {
  local report=$1 revision=$2 expected_id=${3:-}
  jq -e --arg rev "$revision" --arg id "$expected_id" '
    .[0] | .Architecture == "arm64" and .Os == "linux" and
    .Config.Labels["org.opencontainers.image.revision"] == $rev and
    ($id == "" or .Id == $id)
  ' "$report" > /dev/null
}

check_serial_report() {
  local report=$1 workload=$2 warmups=$3 samples=$4 expected=$5 instrumented=${6:-false}
  jq -e --arg workload "$workload" --argjson warmups "$warmups" --argjson samples "$samples" \
    --argjson expected "$expected" --argjson instrumented "$instrumented" '
    ([.raw_samples_ns[] | tonumber] | sort) as $durations |
    ($samples / 2 | floor) as $middle |
    (if $samples % 2 == 0 then (($durations[$middle - 1] + $durations[$middle]) / 2 | floor)
      else $durations[$middle] end) as $median |
    .status == "valid" and .errors == 0 and .workload == $workload and
    .warmups == $warmups and .samples == $samples and
    .verified_row_count == $expected and .verified_checkpoint == $expected and
    .storage == "local" and .shape == "unindexed" and .seed_rows == 0 and
    .topology == "external server" and .requested_transaction_mode == "replayable" and
    .instrumented_exchange_timings == $instrumented and .worker_observations_enabled == false and
    ($durations | length == $samples) and
    (.p50_ns | tonumber | . == $median) and
    (if $instrumented then
      (.exchange_samples_ns | type == "array" and length == $samples and
        all(.[]; type == "array" and length == 5 and all(.[]; type == "string" and test("^[0-9]+$"))))
    else true end)
  ' "$report" > /dev/null
}

runs_empty_query_control() {
  [[ $1 == exchange-timing && $2 == runner-build ]]
}

check_empty_query_report() {
  local report=$1 warmups=$2 samples=$3 address=$4
  check_serial_report "$report" empty_query "$warmups" "$samples" 0 true || return 1
  jq -e --arg address "$address" --argjson exchanges "$((5 * (warmups + samples)))" '
    .target == $address and
    (.empty_query_control | .verified_client_exchanges == $exchanges and
      .client_result == "CommandComplete(0)" and .raw_witness == {cycles: 5, separate_connection: true, frontend: "Query",
        empty_query_response_payload_bytes: 0, ready_for_query_status: "I", data_frames: 0})
  ' "$report" > /dev/null
}

check_serial_receipt_validator() {
  local fixture
  fixture=$(mktemp "${RUNNER_TEMP:?}/serial-proof.XXXXXX")
  cat > "$fixture" <<'JSON'
{
  "status": "valid", "errors": 0, "workload": "transaction", "warmups": 1, "samples": 2,
  "verified_row_count": 3, "verified_checkpoint": 3, "storage": "local", "shape": "unindexed",
  "seed_rows": 0, "topology": "external server", "requested_transaction_mode": "replayable",
  "instrumented_exchange_timings": false, "worker_observations_enabled": false,
  "p50_ns": "1000000", "raw_samples_ns": ["1000000", "1000000"]
}
JSON
  check_serial_report "$fixture" transaction 1 2 3
  if check_serial_report "$fixture" transaction 1 2 2 || check_serial_report "$fixture" no_write 1 2 3; then
    echo 'Serial validator accepted mismatched checkpoint or workload' >&2
    return 1
  fi
}

should_require_five_exchanges_per_instrumented_sample() {
  local complete incomplete
  complete=$(mktemp "${RUNNER_TEMP:?}/exchange-proof.XXXXXX")
  incomplete=$(mktemp "${RUNNER_TEMP:?}/exchange-incomplete.XXXXXX")
  # Arrange
  cat > "$complete" <<'JSON'
{
  "status": "valid", "errors": 0, "workload": "no_write", "warmups": 1, "samples": 2,
  "verified_row_count": 0, "verified_checkpoint": 0, "storage": "local", "shape": "unindexed",
  "seed_rows": 0, "topology": "external server", "requested_transaction_mode": "replayable",
  "instrumented_exchange_timings": true, "worker_observations_enabled": false,
  "p50_ns": "1000000", "raw_samples_ns": ["1000000", "1000000"],
  "exchange_samples_ns": [["1", "2", "3", "4", "5"], ["0", "1", "2", "3", "4"]]
}
JSON
  jq 'del(.exchange_samples_ns[1][4])' "$complete" > "$incomplete"

  # Act
  check_serial_report "$complete" no_write 1 2 0 true

  # Assert
  if check_serial_report "$incomplete" no_write 1 2 0 true; then
    echo 'Instrumented serial validator accepted an incomplete exchange sample' >&2
    return 1
  fi
  if check_serial_report "$complete" no_write 1 2 0; then
    echo 'Uninstrumented serial validator accepted instrumented samples' >&2
    return 1
  fi
}

should_limit_empty_query_to_runner_build() {
  # Arrange
  local diagnostic=exchange-timing full=qualification

  # Act
  runs_empty_query_control "$diagnostic" runner-build

  # Assert
  if runs_empty_query_control "$diagnostic" ghcr ||
     runs_empty_query_control "$full" runner-build ||
     runs_empty_query_control "$full" ghcr; then
    echo 'Empty-query control was selected outside runner-built exchange timing' >&2
    return 1
  fi
}

should_require_an_idle_empty_query_witness() {
  local complete invalid
  complete=$(mktemp "${RUNNER_TEMP:?}/empty-query-proof.XXXXXX")
  invalid=$(mktemp "${RUNNER_TEMP:?}/empty-query-invalid.XXXXXX")

  # Arrange
  cat > "$complete" <<'JSON'
{
  "status":"valid","errors":0,"workload":"empty_query","warmups":1,"samples":2,
  "verified_row_count":0,"verified_checkpoint":0,"storage":"local","shape":"unindexed",
  "seed_rows":0,"topology":"external server","requested_transaction_mode":"replayable",
  "target":"127.0.0.1:5432","instrumented_exchange_timings":true,"worker_observations_enabled":false,
  "p50_ns":"18","raw_samples_ns":["17","19"],
  "exchange_samples_ns":[["1","2","3","4","5"],["1","2","3","4","6"]],
  "empty_query_control":{
    "verified_client_exchanges":15,"client_result":"CommandComplete(0)",
    "raw_witness":{
      "cycles":5,"separate_connection":true,"frontend":"Query",
      "empty_query_response_payload_bytes":0,"ready_for_query_status":"I","data_frames":0
    }
  }
}
JSON
  jq '.empty_query_control.raw_witness.ready_for_query_status = "T"' "$complete" > "$invalid"

  # Act
  check_empty_query_report "$complete" 1 2 127.0.0.1:5432

  # Assert
  if check_empty_query_report "$invalid" 1 2 127.0.0.1:5432 ||
     check_empty_query_report "$complete" 1 2 127.0.0.1:5433; then
    echo 'Empty-query validator accepted a non-idle or mismatched wire witness' >&2
    return 1
  fi
}

should_require_a_matching_dispatch_checkout_for_runner_images() {
  local checkout=0123456789abcdef0123456789abcdef01234567
  local other=89abcdef0123456789abcdef0123456789abcdef

  # Arrange
  local mode origin=runner-build

  for mode in exchange-timing qualification; do
    # Act
    check_dispatch_inputs "$checkout" "" "$mode" "$origin" "$checkout"

    # Assert
    if check_dispatch_inputs "$other" "" "$mode" "$origin" "$checkout" 2>/dev/null; then
      echo 'Runner image selection accepted a different source revision' >&2
      return 1
    fi
  done
}

should_reject_mixed_image_origins() {
  local checkout=0123456789abcdef0123456789abcdef01234567
  local digest=sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef

  # Arrange
  local mode

  for mode in exchange-timing qualification; do
    # Act
    check_dispatch_inputs "$checkout" "$digest" "$mode" ghcr "$checkout"

    # Assert
    if check_dispatch_inputs "$checkout" "$digest" "$mode" runner-build "$checkout" 2>/dev/null ||
       check_dispatch_inputs "$checkout" "" "$mode" ghcr "$checkout" 2>/dev/null; then
      echo 'Image selection accepted mixed origins' >&2
      return 1
    fi
  done
}

should_validate_the_runner_image_identity() {
  local report revision image_id other_id
  revision=0123456789abcdef0123456789abcdef01234567
  image_id=sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
  other_id=sha256:89abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567

  # Arrange
  report=$(mktemp "${RUNNER_TEMP:?}/projection-image-proof.XXXXXX")
  jq -n --arg rev "$revision" --arg id "$image_id" '
    [{Id: $id, Architecture: "arm64", Os: "linux", Config: {Labels: {"org.opencontainers.image.revision": $rev}}}]
  ' > "$report"

  # Act
  check_image_report "$report" "$revision" "$image_id"

  # Assert
  if check_image_report "$report" "$revision" "$other_id" ||
     check_image_report "$report" "${revision%7}8" "$image_id"; then
    echo 'Image validator accepted a different image ID or source revision' >&2
    return 1
  fi
  jq '.[0].Architecture = "amd64"' "$report" > "$report.wrong-arch"
  if check_image_report "$report.wrong-arch" "$revision" "$image_id"; then
    echo 'Image validator accepted a different architecture' >&2
    return 1
  fi
}

build_drivers() {
  local -a clients=(tier4_projection_write)
  local -a targets=(--bench tier4_projection_write)
  local owner
  if [[ $verification_mode == qualification ]]; then
    clients+=(tier4_projection_sustained)
    targets+=(--bench tier4_projection_sustained)
  fi
  rustup toolchain install > "$evidence/rustup.log" 2>&1
  rustc --version --verbose > "$evidence/rustc.txt"
  cargo bench --locked -p cassie-e2e "${targets[@]}" \
    --no-run --message-format=json-render-diagnostics \
    > "$evidence/build-clients.jsonl" 2> "$evidence/build-clients.log"
  for owner in "${clients[@]}"; do
    copy_driver "$owner" "$evidence/build-clients.jsonl" "$work/$owner"
  done
  if [[ $verification_mode == exchange-timing ]]; then
    sha256sum "$work/tier4_projection_write" > "$evidence/driver-sha256.txt"
    return
  fi
  cargo bench --locked -p cassie-e2e --bench tier4_projection_write \
    --features replay-benchmark-observation --no-run --message-format=json-render-diagnostics \
    > "$evidence/build-observer.jsonl" 2> "$evidence/build-observer.log"
  copy_driver tier4_projection_write "$evidence/build-observer.jsonl" "$work/projection-observer"
  sha256sum "$work"/{tier4_projection_write,tier4_projection_sustained,projection-observer} \
    > "$evidence/driver-sha256.txt"
}

copy_driver() {
  local owner=$1 log=$2 destination=$3 executable
  executable=$(jq -ser --arg owner "$owner" '
    [.[] | select(.reason == "compiler-artifact" and .target.name == $owner and
      (.target.kind | index("bench"))) | .executable | strings] |
    if length == 1 then .[0] else error("expected one benchmark executable") end
  ' "$log")
  install -m 0755 "$executable" "$destination"
}

driver_source() {
  local hash
  read -r hash _ < <(sha256sum "$1")
  printf '%s tokio-postgres %s benchmark-profile SHA256 %s\n' "$revision" "$client_version" "$hash"
}

create_volume() {
  local directory=$1
  active_volume=$(docker volume create) || return 1
  printf '%s\n' "$active_volume" > "$directory/volume.txt"
}

start_server() {
  local name=$1 password=$2 directory=$3 health attempt rest_address
  local -a image_policy=()
  if [[ $image_origin == runner-build ]]; then image_policy+=(--pull=never); fi
  active_container=$(docker create "${image_policy[@]}" --name "$name" --platform linux/arm64 --cpus 4 --memory 2g \
    --mount "type=volume,source=$active_volume,target=/data" \
    --publish 127.0.0.1::5432 --publish 127.0.0.1::8080 \
    --env "CASSIE_ROOT_PASSWORD=$password" --env CASSIE_STORAGE_MODE=local \
    --env CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN=1 \
    --env CASSIE_AUTH_USER_ATTEMPTS_PER_MINUTE=1000 \
    --env CASSIE_AUTH_IP_ATTEMPTS_PER_MINUTE=1000 \
    "$image" 2> "$directory/container-create.log") || return 1
  printf '%s\n' "$active_container" > "$directory/container-id.txt" || return 1
  if [[ $image_origin == runner-build ]]; then
    docker inspect --format '{{.Image}}' "$active_container" > "$directory/image-id.txt" || return 1
    [[ $(< "$directory/image-id.txt") == "$image" ]] || return 1
  fi
  docker start "$active_container" > "$directory/container-start.log" 2>&1 || return 1
  pg_address=$(docker port "$active_container" 5432/tcp) || return 1
  rest_address=$(docker port "$active_container" 8080/tcp) || return 1
  [[ $pg_address =~ ^127\.0\.0\.1:[0-9]+$ && $rest_address =~ ^127\.0\.0\.1:[0-9]+$ ]] || return 1
  printf '%s\n' "$pg_address" > "$directory/pgwire-address.txt" || return 1
  docker inspect --format '{{json .HostConfig.PortBindings}} {{json .Mounts}} {{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}' \
    "$active_container" > "$directory/placement.txt" || return 1
  health="http://$rest_address/readyz"
  for ((attempt = 0; attempt < 100; attempt++)); do
    if curl --noproxy '*' --silent --fail --max-time 1 "$health" > "$directory/ready.json"; then
      return 0
    fi
    [[ $(docker inspect --format '{{.State.Running}}' "$active_container") == true ]] || return 1
    sleep 0.2
  done
  echo 'Docker Cassie did not become ready' >&2
  return 1
}

stop_server() {
  local directory=$1
  docker stop --time 60 "$active_container" > "$directory/container-stop.log" 2>&1 || return 1
  docker logs "$active_container" > "$directory/container.log" 2>&1 || return 1
  docker inspect --format '{{json .State}}' "$active_container" > "$directory/container-state.json" || return 1
  jq -e '.ExitCode == 0 and .OOMKilled == false and .Status == "exited"' \
    "$directory/container-state.json" > /dev/null || return 1
  docker rm "$active_container" > /dev/null || return 1
  active_container=''
}

cleanup() {
  local directory=$1
  if [[ -n ${active_container:-} ]]; then
    docker logs "$active_container" > "$directory/container-failure.log" 2>&1 || true
    docker rm --force "$active_container" >> "$directory/cleanup.log" 2>&1 || true
    active_container=''
  fi
  if [[ -n ${active_volume:-} ]]; then
    docker volume rm "$active_volume" >> "$directory/cleanup.log" 2>&1 || true
    active_volume=''
  fi
}

run_driver() {
  local prefix=$1 status=0
  shift
  /usr/bin/time -v -o "$prefix.time.txt" "$@" > "$prefix.jsonl" 2> "$prefix.log" || status=$?
  printf '%s\n' "$status" > "$prefix.exit-code.txt" || return 1
  return "$status"
}

serial_arm() {
  local block=$1 workload=$2 directory=$3 expected=0 instrumented=false
  local summary=${4:-"$evidence/serial-summary.jsonl"}
  local resource="$run_id-$block-$workload"
  if [[ $workload == transaction ]]; then expected=1200; fi
  mkdir -p "$directory"/{live,reopened} || return 1
  create_volume "$directory" || return 1
  start_server "$resource-live" projection-benchmark "$directory/live" || return 1
  local -a settings=(
    "CASSIE_PROJECTION_BENCH_SOURCE=$serial_source" "CASSIE_PROJECTION_BENCH_SERVER_SOURCE=$image"
    CASSIE_PROJECTION_BENCH_STORAGE=local CASSIE_PROJECTION_BENCH_WARMUPS=200 CASSIE_PROJECTION_BENCH_SAMPLES=1000
    "CASSIE_PROJECTION_BENCH_WORKLOAD=$workload" CASSIE_PROJECTION_BENCH_MODE=replayable
    CASSIE_PROJECTION_BENCH_SHAPE=unindexed CASSIE_PROJECTION_BENCH_SEED=0
  )
  if [[ $verification_mode == exchange-timing ]]; then
    settings+=(CASSIE_PROJECTION_BENCH_INSTRUMENT=yes)
    instrumented=true
  fi
  run_driver "$directory/live/serial" env "${settings[@]}" "CASSIE_PROJECTION_BENCH_REMOTE=$pg_address" \
    "$work/tier4_projection_write" || return 1
  local report="$directory/live/serial.jsonl"
  if [[ $workload == empty_query ]]; then
    check_empty_query_report "$report" 200 1000 "$pg_address" || return 1
  else
    check_serial_report "$report" "$workload" 200 1000 "$expected" "$instrumented" || return 1
  fi
  stop_server "$directory/live" || return 1
  start_server "$resource-reopened" projection-benchmark "$directory/reopened" || return 1
  run_driver "$directory/reopened/serial" env "${settings[@]}" "CASSIE_PROJECTION_BENCH_REMOTE=$pg_address" \
    CASSIE_PROJECTION_BENCH_VERIFY_REOPEN=yes "$work/tier4_projection_write" || return 1
  jq -e --argjson expected "$expected" --arg workload "$workload" '
    .record == "reopened_verification" and .status == "valid" and .run.workload == $workload and
    .verified_row_count == $expected and .verified_checkpoint == $expected
  ' "$directory/reopened/serial.jsonl" > /dev/null || return 1
  stop_server "$directory/reopened" || return 1
  jq -c --argjson block "$block" '{block: $block, workload, p50_ns, p95_ns, verified_row_count, verified_checkpoint}' \
    "$report" >> "$summary"
}

sustained_arm() {
  local clients=$1 directory=$2 resource="$run_id-sustained-$1"
  mkdir -p "$directory"/{live,reopened} || return 1
  create_volume "$directory" || return 1
  start_server "$resource-live" sustained-benchmark "$directory/live" || return 1
  local -a settings=(
    "CASSIE_SUSTAINED_SOURCE=$sustained_source" "CASSIE_SUSTAINED_SERVER_SOURCE=$image"
    "CASSIE_SUSTAINED_CLIENTS=$clients" CASSIE_SUSTAINED_SECONDS=30
  )
  run_driver "$directory/live/sustained" env "${settings[@]}" "CASSIE_SUSTAINED_REMOTE=$pg_address" \
    "$work/tier4_projection_sustained" || return 1
  jq -ce --argjson clients "$clients" '
    select(.record == "verification" and .valid and .clients == $clients and
      (.initial_progress | length == $clients and all(.[]; .matches and .exact_sequences_and_payloads)))
  ' "$directory/live/sustained.jsonl" > "$directory/live/verified.json" || return 1
  stop_server "$directory/live" || return 1
  start_server "$resource-reopened" sustained-benchmark "$directory/reopened" || return 1
  run_driver "$directory/reopened/sustained" env "${settings[@]}" "CASSIE_SUSTAINED_REMOTE=$pg_address" \
    "CASSIE_SUSTAINED_VERIFY_FROM=$directory/live/verified.json" "$work/tier4_projection_sustained" || return 1
  jq -e --argjson clients "$clients" '
    .record == "reopened_verification" and .valid and .clients == $clients and
    (.recovered_progress | length == $clients and all(.[]; .matches and .exact_sequences_and_payloads)) and
    (.replayed_next_event | length == $clients and all(.[]; .matches and .exact_sequences_and_payloads))
  ' "$directory/reopened/sustained.jsonl" > /dev/null || return 1
  stop_server "$directory/reopened" || return 1
  jq -c '{clients, acknowledged, closed_loop_acknowledged_per_second_including_start_barrier_and_drain}' \
    "$directory/live/verified.json" >> "$evidence/sustained-summary.jsonl"
}

observe_native_commits() {
  local directory="$evidence/in-process-observation"
  mkdir -p "$directory" || return 1
  run_driver "$directory/serial" env TMPDIR="$work" "CASSIE_PROJECTION_BENCH_SOURCE=$observer_source" \
    CASSIE_PROJECTION_BENCH_WARMUPS=20 CASSIE_PROJECTION_BENCH_SAMPLES=100 \
    CASSIE_PROJECTION_BENCH_INSTRUMENT=yes CASSIE_PROJECTION_BENCH_WORKER_OBSERVATIONS=yes \
    "$work/projection-observer" || return 1
  jq -e '
    def total($snapshot; $key):
      reduce $snapshot[] as $worker (0; . + ($worker[$key] | numbers // error("missing worker counter: " + $key)));
    def difference($before; $after; $key):
      (total($after; $key) - total($before; $key)) |
      if . < 0 then error("worker counter regressed: " + $key) else . end;
    def observation:
      .[0] as $before | .[5] as $after |
      {primary_attempts: difference($before; $after; "native_primary_attempts"),
        native_attempts: difference($before; $after; "native_attempts"),
        native_successes: difference($before; $after; "native_successes"),
        workers_without_observation: difference($before; $after; "workers_without_observation")};
    if .status != "valid" or .errors != 0 or .storage != "local" or .workload != "transaction"
      or (.worker_observations_enabled | not) or .server_source != null
      or .verified_row_count != 120 or .verified_checkpoint != 120 or .samples != 100
      or (.worker_observation_samples | length != 100 or any(.[]; length != 6))
      or (.native_before.wal_append_count | type != "number")
      or (.native_after.wal_append_count | type != "number") then error("incomplete observation receipt")
    else . end |
    (.native_after.wal_append_count - .native_before.wal_append_count) as $wal |
    [.worker_observation_samples[] | observation] as $commits |
    if $wal < 0 or any($commits[]; .native_attempts != .native_successes or .workers_without_observation != 0)
    then error("incomplete native commit or WAL observations") else . end |
    {samples: .samples, primary_commits: ($commits | map(.primary_attempts) | add),
      primary_commits_by_transaction: ($commits | map(.primary_attempts)), midge_wal_appends: $wal,
      native_scope: "completed request workers, primary is outside named maintenance scopes",
      wal_scope: "whole engine during measured interval, including background work"}
  ' "$directory/serial.jsonl" > "$directory/primary-commits-and-wal.json"
}

prepare_evidence() {
  [[ $(uname -m) == aarch64 ]]
  [[ $(git rev-parse HEAD) == "$revision" ]]
  local expected_id=''
  if [[ $image_origin == runner-build ]]; then
    git ls-tree HEAD -- Dockerfile Cargo.lock Cargo.toml crates rust-toolchain.toml ui \
      > "$evidence/docker-source-tree.txt"
    sha256sum Dockerfile Cargo.lock > "$evidence/docker-build-inputs.sha256"
    (git archive HEAD | docker buildx build --platform linux/arm64 --load --provenance=false \
      --progress plain --build-arg "CASSIE_BUILD_REVISION=$revision" \
      --label "org.opencontainers.image.revision=$revision" --iidfile "$work/runner-image-id" -) \
      > "$evidence/docker-build.log" 2>&1
    image=$(< "$work/runner-image-id")
    [[ $image =~ ^sha256:[0-9a-f]{64}$ ]]
    expected_id=$image
    printf '%s\n' "$image" > "$evidence/runner-image-id.txt"
  else
    docker pull --platform linux/arm64 "$image" > "$evidence/docker-pull.log" 2>&1
  fi
  docker image inspect "$image" > "$evidence/image.json"
  check_image_report "$evidence/image.json" "$revision" "$expected_id"
  {
    git show --no-patch --format='commit=%H%ntree=%T' HEAD
    printf 'image=%s\nimage_origin=%s\ntokio_postgres=%s\nrunner_image=%s %s\n' \
      "$image" "$image_origin" "$client_version" "${ImageOS:-}" "${ImageVersion:-}"
    cat rust-toolchain.toml
    uname -a
    lscpu
    free -m
    docker version
    docker info --format 'CPUs={{.NCPU}} memory_bytes={{.MemTotal}} storage_driver={{.Driver}}'
  } > "$evidence/environment.txt"
}

run_serial_pairs() {
  local block workload directory status=0 status_file="$evidence/latency-status.txt"
  local -a forward=(transaction no_write) reverse=(no_write transaction) order
  if [[ $verification_mode == exchange-timing ]]; then
    status_file="$evidence/exchange-timing-status.txt"
  fi
  : > "$evidence/serial-summary.jsonl"
  for block in "$@"; do
    if (( block % 2 )); then order=("${forward[@]}"); else order=("${reverse[@]}"); fi
    for workload in "${order[@]}"; do
      directory="$evidence/serial-$block-$workload"
      if serial_arm "$block" "$workload" "$directory"; then
        printf 'verified\n' > "$directory/status.txt"
      else
        printf 'invalid_or_incomplete\n' > "$directory/status.txt"
        status=1
      fi
      cleanup "$directory"
    done
  done
  jq -s '
    sort_by(.block) | group_by(.block) |
    map({block: .[0].block, write: map(select(.workload == "transaction")) | first,
      no_write: map(select(.workload == "no_write")) | first})
  ' "$evidence/serial-summary.jsonl" > "$evidence/serial-pairs.json" || return 1
  if (( status != 0 )); then
    printf 'incomplete_measurements\n' > "$status_file"
    return 1
  fi
  if [[ $verification_mode == exchange-timing ]]; then
    printf 'instrumented_write_and_no_write_verified\n' > "$status_file"
    return
  fi
  if jq -e 'length == 3 and all(.[]; .write != null and .no_write != null and (.write.p50_ns | tonumber < 1000000))' \
    "$evidence/serial-pairs.json" > /dev/null; then
    printf 'all_three_write_medians_below_1ms\n' > "$status_file"
  else
    printf 'write_median_target_missed\n' > "$status_file"
    return 1
  fi
}

if [[ ${1:-} == --check-validator ]]; then
  check_serial_receipt_validator
  should_require_five_exchanges_per_instrumented_sample
  should_require_an_idle_empty_query_witness
  should_limit_empty_query_to_runner_build
  should_require_a_matching_dispatch_checkout_for_runner_images
  should_reject_mixed_image_origins
  should_validate_the_runner_image_identity
  echo 'Projection input, image and serial receipt validator fixtures passed'
  exit 0
fi

revision=${PROJECTION_SOURCE_REVISION:?}
digest=${PROJECTION_IMAGE_DIGEST:-}
image_origin=${PROJECTION_IMAGE_ORIGIN:-ghcr}
verification_mode=${PROJECTION_VERIFICATION_MODE:-qualification}
check_dispatch_inputs "$revision" "$digest" "$verification_mode" "$image_origin" "${GITHUB_SHA:-}"
if [[ ${1:-} == --check-inputs ]]; then
  exit 0
fi

evidence=${1:?expected workflow artifact directory}
image=''
if [[ $image_origin == ghcr ]]; then
  image="ghcr.io/cntryl/cassie@$digest"
fi
run_id="cassie-projection-${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"
work=$(mktemp -d "${RUNNER_TEMP:?}/projection-work.XXXXXX")
mkdir -p "$evidence"
trap 'cleanup "$evidence"' EXIT
client_version=$(awk '/^name = "tokio-postgres"$/ { getline; gsub(/"/, "", $3); print $3; exit }' Cargo.lock)
[[ -n $client_version ]]
prepare_evidence
build_drivers
serial_source=$(driver_source "$work/tier4_projection_write")
if [[ $verification_mode == exchange-timing ]]; then
  printf '%s\n' BEGIN 'SET LOCAL' 'Payload insert or prepared echo' 'Checkpoint update or prepared echo' COMMIT \
    > "$evidence/exchange-order.txt"
  outcome=0
  if ! run_serial_pairs 1; then outcome=1; fi
  if runs_empty_query_control "$verification_mode" "$image_origin"; then
    directory="$evidence/empty-query-control"
    if serial_arm 1 empty_query "$directory" "$directory/summary.jsonl"; then
      printf 'verified\n' > "$directory/status.txt"
    else
      printf 'invalid_or_incomplete\n' > "$directory/status.txt"
      outcome=1
    fi
    cleanup "$directory"
  fi
  exit "$outcome"
fi
sustained_source=$(driver_source "$work/tier4_projection_sustained")
observer_source=$(driver_source "$work/projection-observer")

outcome=0
if ! run_serial_pairs 1 2 3; then outcome=1; fi
: > "$evidence/sustained-summary.jsonl"
for clients in 1 4 16; do
  directory="$evidence/sustained-$clients"
  if sustained_arm "$clients" "$directory"; then
    printf 'verified\n' > "$directory/status.txt"
  else
    printf 'invalid_or_incomplete\n' > "$directory/status.txt"
    outcome=1
  fi
  cleanup "$directory"
done
if ! observe_native_commits; then
  printf 'invalid_or_incomplete\n' > "$evidence/in-process-observation/status.txt"
  outcome=1
fi
exit "$outcome"
