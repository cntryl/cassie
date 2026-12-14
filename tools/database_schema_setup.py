#!/usr/bin/env python3
"""Run a representative database setup workload against an idle, memory-mode image."""
import argparse
import concurrent.futures
import contextlib
import json
import os
import re
import secrets
import subprocess
import threading
import time


GRAPH = '''CREATE PROPERTY GRAPH {name}
    VERTEX TABLES (person AS p KEY (id) LABEL person PROPERTIES (id))
    EDGE TABLES (knows AS k KEY (id) SOURCE KEY (a) REFERENCES p (id)
    DESTINATION KEY (b) REFERENCES p (id) LABEL knows PROPERTIES (id))'''
TABLES = [('person', 'id BIGINT PRIMARY KEY'),
          ('knows', 'id BIGINT PRIMARY KEY, a BIGINT NOT NULL, b BIGINT NOT NULL')]
TABLES += [(f'projection_{number:03d}', 'id BIGINT PRIMARY KEY, tenant BIGINT NOT NULL, label TEXT')
           for number in range(158)]
GRAPHS = ('social', 'review_graph', 'audit_graph')
INDEXES = ('projection_000', 'projection_010', 'projection_020', 'projection_030')
SETUP = [f'CREATE TABLE IF NOT EXISTS {name} ({columns})' + (
         ' WITH (storage = column_store)' if i >= 156 else '')
         for i, (name, columns) in enumerate(TABLES)]
SETUP += [f'CREATE INDEX IF NOT EXISTS {name}_tenant_idx ON {name} (tenant)' for name in INDEXES]
SETUP += [GRAPH.format(name=name) for name in GRAPHS]
TEARDOWN = [f'DROP PROPERTY GRAPH {name}' for name in GRAPHS]
TEARDOWN += [f'DROP TABLE {name}' for name, _ in reversed(TABLES)]
WITNESS = [
    'INSERT INTO person VALUES (1), (2)',
    'INSERT INTO knows VALUES (1, 1, 2)',
    'INSERT INTO projection_157 VALUES (1, 5, \'witness\')',
    'SELECT * FROM GRAPH_TABLE (social MATCH (s IS person WHERE s.id = 1) '
    '-[IS knows]-> (t IS person) COLUMNS (t.id AS id)) AS g',
    'SELECT count(*) FROM projection_157',
]
OUTPUT = threading.Lock()
DROP_TIMEOUT_SECONDS = 20
DROP_RETRY_INTERVAL_SECONDS = 0.05
DROP_BUSY_SQLSTATE = re.compile(r"^psql:<stdin>:\d+: ERROR:\s+55P03:", re.MULTILINE)


def report(**fields):
    with OUTPUT:
        print(json.dumps(fields, sort_keys=True), flush=True)


def command(args, **options):
    return subprocess.run(args, text=True, capture_output=True, check=True, **options).stdout.strip()


@contextlib.contextmanager
def server(image, auth_workers):
    password = secrets.token_urlsafe(24)
    docker_env = dict(os.environ, CASSIE_ROOT_PASSWORD=password)
    container = command([
        'docker', 'run', '--pull', 'never', '-d', '--rm', '--tmpfs', '/data',
        '-p', '127.0.0.1::5432', '-e', 'CASSIE_ROOT_PASSWORD',
        '-e', 'CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN=1', '-e', 'CASSIE_STORAGE_MODE=memory',
        '-e', 'CASSIE_REST_LISTEN=127.0.0.1:8080', '-e', 'RUST_LOG=error',
        '-e', f'CASSIE_MAX_PASSWORD_AUTH_WORKERS={auth_workers}', image,
    ], env=docker_env, timeout=25)
    try:
        port = command(['docker', 'port', container, '5432/tcp'], timeout=10).rsplit(':', 1)[1]
        pg_env = dict(os.environ, PGHOST='127.0.0.1', PGPORT=port, PGUSER='root',
                      PGPASSWORD=password, PGSSLMODE='disable', PGCONNECT_TIMEOUT='2')
        deadline = time.monotonic() + 15
        while True:
            try:
                assert psql(pg_env, 'postgres', ('SELECT 1',)) == '1'
                break
            except subprocess.CalledProcessError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.10)
        report(event='server_ready', bound_port=int(port))
        yield pg_env
    finally:
        command(['docker', 'stop', '-t', '2', container], timeout=15)


def psql(env, database, statements, timeout=120):
    return command(['psql', '-X', '-w', '-qAt', '-v', 'ON_ERROR_STOP=1', '-v', 'VERBOSITY=verbose',
                    '-d', database, '-f', '-'], input=';\n'.join(statements) + ';\n', env=env, timeout=timeout)


def timed(operation):
    started = time.perf_counter_ns()
    value = operation()
    return value, round((time.perf_counter_ns() - started) / 1e6, 3)


def drop_database(env, name, outcome):
    deadline = time.monotonic() + DROP_TIMEOUT_SECONDS
    outcome['drop_retries'] = 0
    while True:
        try:
            return psql(env, 'postgres', (f'DROP DATABASE {name}',),
                        timeout=max(0.001, deadline - time.monotonic()))
        except subprocess.CalledProcessError as error:
            if not DROP_BUSY_SQLSTATE.search(error.stderr):
                raise
            outcome.setdefault('drop_initial_rejection', error.stderr.strip())
            remaining = deadline - time.monotonic()
            if remaining <= DROP_RETRY_INTERVAL_SECONDS:
                raise
            time.sleep(DROP_RETRY_INTERVAL_SECONDS)
            outcome['drop_retries'] += 1


def database_run(env, case, number, *, empty=False, keep=False, barrier=None, precreated=False):
    name = f'fixture_{number:02d}'
    outcome = {'case': case, 'step': number}
    phase = 'create'
    try:
        if not precreated:
            _, outcome['create_ms'] = timed(lambda: psql(env, 'postgres', (f'CREATE DATABASE {name}',)))
        if barrier:
            phase = 'start_barrier'
            barrier.wait(timeout=12)
        if not empty:
            phase = 'schema'
            _, outcome['schema_ms'] = timed(lambda: psql(env, name, SETUP))
            phase = 'read_write'
            output, outcome['read_write_ms'] = timed(lambda: psql(env, name, WITNESS))
            if output.splitlines() != ['2', '1']:
                raise AssertionError(f'unexpected read/write witness {output!r}')
            if not keep:
                phase = 'cleanup_schema'
                _, outcome['cleanup_schema_ms'] = timed(lambda: psql(env, name, TEARDOWN))
        if not keep:
            phase = 'drop'
            _, outcome['drop_ms'] = timed(lambda: drop_database(env, name, outcome))
        outcome['status'] = 'kept_live' if keep else 'dropped'
    except subprocess.CalledProcessError as error:
        outcome.update(status='failed', phase=phase, detail=error.stderr.strip())
    except (AssertionError, subprocess.TimeoutExpired) as error:
        outcome.update(status='failed', phase=phase, detail=str(error))
    except threading.BrokenBarrierError:
        outcome.update(status='failed', phase=phase, detail='workers did not reach the setup barrier')
    if barrier and phase == 'create' and outcome['status'] == 'failed':
        barrier.abort()
    report(**outcome)
    return outcome


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', required=True, help='local Cassie image tag or digest')
    parser.add_argument('--auth-workers', default=16, type=int)
    parser.add_argument('--count', default=10, type=int)
    parser.add_argument('--workers', type=int, nargs='+', default=(4, 9))
    parser.add_argument('--precreate-parallel', action='store_true')
    parser.add_argument('--cases', nargs='+', default=('empty', 'churn', 'retained', 'parallel'),
                        choices=('empty', 'churn', 'retained', 'parallel'))
    args = parser.parse_args()
    if min(args.count, args.auth_workers, *args.workers) < 1:
        parser.error('counts and worker limits must be positive')
    image_info = json.loads(command(['docker', 'image', 'inspect', args.image]))[0]
    report(event='setup', image=args.image, image_id=image_info['Id'],
           revision=(image_info['Config']['Labels'] or {}).get('org.opencontainers.image.revision'),
           platform=f"{image_info['Os']}/{image_info['Architecture']}",
           psql=command(['psql', '--version']), storage='memory', tables=len(TABLES),
           column_tables=4, indexes=len(INDEXES), graphs=len(GRAPHS),
           password_auth_workers=args.auth_workers,
           docker_engine=command(['docker', 'info', '--format', '{{.Architecture}}/{{.OSType}} {{.NCPU}} CPUs {{.MemTotal}} bytes']))
    failed = False
    for case in args.cases:
        if case == 'parallel':
            for workers in args.workers:
                with server(args.image, args.auth_workers) as env:
                    if args.precreate_parallel:
                        for number in range(workers):
                            psql(env, 'postgres', (f'CREATE DATABASE fixture_{number:02d}',))
                    barrier = threading.Barrier(workers)
                    started = time.perf_counter_ns()
                    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
                        results = [pool.submit(database_run, env, f'parallel_{workers}', number, barrier=barrier,
                                               precreated=args.precreate_parallel)
                                   for number in range(workers)]
                        outcomes = [result.result() for result in results]
                    dropped = sum(row['status'] == 'dropped' for row in outcomes)
                    failed |= dropped != workers
                    report(event='case_summary', case=f'parallel_{workers}', dropped=dropped,
                           workers=workers, precreated=args.precreate_parallel,
                           batch_ms=round((time.perf_counter_ns() - started) / 1e6, 3))
        else:
            with server(args.image, args.auth_workers) as env:
                outcomes = []
                for number in range(args.count):
                    result = database_run(env, case, number, empty=case == 'empty', keep=case == 'retained')
                    outcomes.append(result)
                    if result['status'] == 'failed':
                        failed = True
                        break
                report(event='case_summary', case=case, successful=sum(row['status'] != 'failed' for row in outcomes),
                       attempted=len(outcomes))
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
