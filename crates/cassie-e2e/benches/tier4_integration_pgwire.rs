use std::cell::Cell;

const BENCHMARK: &str = "tier4_integration_pgwire";
const FIXTURE_SCALE: &str = "10k";
const FIXTURE_ROWS: usize = 10_000;
const SIMPLE_QUERY_INVOCATIONS_PER_SAMPLE: u64 = 64;
const EXTENDED_INVOCATIONS_PER_SAMPLE: u64 = 64;
const PORTAL_INVOCATIONS_PER_SAMPLE: u64 = 64;
const CANCELLATION_INVOCATIONS_PER_SAMPLE: u64 = 8;
const MULTI_STATEMENT_INVOCATIONS_PER_SAMPLE: u64 = 64;
const BINARY_EXTENDED_INVOCATIONS_PER_SAMPLE: u64 = 64;

#[path = "tier4_integration_pgwire/mixed_admission.rs"]
mod mixed_admission;
#[path = "tier4_integration_pgwire/plan_cache/mod.rs"]
mod plan_cache;
#[path = "support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "support/stress.rs"]
pub mod stress;
#[path = "support/workloads.rs"]
mod workloads;

fn main() {
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier4, BENCHMARK);
    measure_single_client_cases(&mut runner);
    let mixed = mixed_admission::declared_case();
    if runner.is_enabled(&mixed) {
        mixed_admission::measure(&mut runner, mixed);
    }
    runner.finish();
    plan_cache::run_if_selected();
}

fn measure_single_client_cases(runner: &mut stress::CassieStressRunner) {
    let simple = declared_case("simple_query", stress::OperationUnit::Query);
    let extended = declared_case("extended_query", stress::OperationUnit::Query);
    let portal = declared_case("portal_fetch", stress::OperationUnit::Fetch);
    let cancellation = declared_case("cancellation", stress::OperationUnit::Cancel);
    let multi_statement = declared_case("multi_statement", stress::OperationUnit::Query);
    let binary_extended = declared_case("binary_extended_query", stress::OperationUnit::Query);
    let enabled = [
        runner.is_enabled(&simple),
        runner.is_enabled(&extended),
        runner.is_enabled(&portal),
        runner.is_enabled(&cancellation),
        runner.is_enabled(&multi_statement),
        runner.is_enabled(&binary_extended),
    ];
    if !enabled.iter().any(|selected| *selected) {
        return;
    }

    let setup_started = std::time::Instant::now();
    let runtime = workloads::runtime();
    let (fixture, config) = workloads::tier4_network_fixture(
        "tier4-pgwire-10k",
        FIXTURE_ROWS,
        workloads::Tier4NetworkFixture::Pgwire,
    )
    .expect("Tier 4 pgwire fixture");
    let preflights = PgwireQueryPreflights::new(&fixture, enabled);
    let context = runtime
        .block_on(workloads::pgwire_transport_for_context_with_config(
            &fixture, &config,
        ))
        .expect("Tier 4 pgwire transport context");
    let setup_time_ns = setup_started.elapsed().as_nanos().to_string();

    let PgwireQueryPreflights {
        simple: simple_preflight,
        extended: extended_preflight,
        multi_statement: multi_statement_preflight,
        binary_extended: binary_extended_preflight,
    } = preflights;
    let benchmark = PgwireBenchmark {
        runtime: &runtime,
        fixture: &fixture,
        transport: &context,
        setup_time_ns: &setup_time_ns,
    };
    if enabled[0] {
        benchmark.simple(
            runner,
            simple,
            simple_preflight.expect("enabled simple-query preflight"),
        );
    }
    if enabled[1] {
        benchmark.extended(
            runner,
            extended,
            extended_preflight.expect("enabled extended-query preflight"),
        );
    }
    if enabled[2] {
        benchmark.portal(runner, portal);
    }
    if enabled[3] {
        benchmark.cancellation(runner, cancellation);
    }
    if enabled[4] {
        benchmark.multi_statement(
            runner,
            multi_statement,
            multi_statement_preflight.expect("enabled multi-statement preflight"),
        );
    }
    if enabled[5] {
        benchmark.binary_extended(
            runner,
            binary_extended,
            binary_extended_preflight.expect("enabled binary-query preflight"),
        );
    }
    runtime
        .block_on(context.shutdown())
        .expect("graceful pgwire benchmark shutdown");
}

fn declared_case(workload: &str, operation_unit: stress::OperationUnit) -> stress::StressCase {
    stress::StressCase::new(workload, FIXTURE_SCALE).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Integration,
            FIXTURE_ROWS,
            "tier4_integration_pgwire/10k",
        ),
        operation_unit,
    )
}

struct PgwireBenchmark<'a> {
    runtime: &'a tokio::runtime::Runtime,
    fixture: &'a workloads::BenchContext,
    transport: &'a workloads::PgwireTransportBenchContext,
    setup_time_ns: &'a str,
}

impl PgwireBenchmark<'_> {
    fn simple(
        &self,
        runner: &mut stress::CassieStressRunner,
        case: stress::StressCase,
        preflight: workloads::QueryPreflightEvidence,
    ) {
        runner.measure_batch(
            query_evidenced(case, self.setup_time_ns, 20, self.fixture, preflight),
            SIMPLE_QUERY_INVOCATIONS_PER_SAMPLE,
            || {
                for _ in 0..SIMPLE_QUERY_INVOCATIONS_PER_SAMPLE {
                    let rows = self
                        .runtime
                        .block_on(workloads::pgwire_transport_simple_query(
                            self.transport,
                            workloads::TIER4_TRANSPORT_QUERY,
                        ));
                    assert_eq!(rows, 20, "simple query result cardinality");
                }
                20_u64
            },
        );
    }

    fn extended(
        &self,
        runner: &mut stress::CassieStressRunner,
        case: stress::StressCase,
        preflight: workloads::QueryPreflightEvidence,
    ) {
        runner.measure_batch(
            query_evidenced(case, self.setup_time_ns, 20, self.fixture, preflight),
            EXTENDED_INVOCATIONS_PER_SAMPLE,
            || {
                for _ in 0..EXTENDED_INVOCATIONS_PER_SAMPLE {
                    let rows = self
                        .runtime
                        .block_on(workloads::pgwire_transport_extended_query(self.transport));
                    assert_eq!(rows, 20, "extended query result cardinality");
                }
                20_u64
            },
        );
    }

    fn portal(&self, runner: &mut stress::CassieStressRunner, case: stress::StressCase) {
        let before = self.fixture.cassie.metrics();
        let completed_fetches = Cell::new(0_u64);
        runner.measure_batch(
            evidenced(case, self.setup_time_ns, 20, self.fixture),
            PORTAL_INVOCATIONS_PER_SAMPLE * 2,
            || {
                for _ in 0..PORTAL_INVOCATIONS_PER_SAMPLE {
                    let fetches = u64::try_from(
                        self.runtime
                            .block_on(workloads::pgwire_transport_portal_fetch(self.transport)),
                    )
                    .expect("portal fetch count should fit u64");
                    assert_eq!(fetches, 2, "portal operation count");
                    completed_fetches.set(
                        completed_fetches
                            .get()
                            .checked_add(fetches)
                            .expect("portal fetch count should not overflow"),
                    );
                }
                20_u64
            },
        );
        let completed_fetches = completed_fetches.get();
        assert!(completed_fetches > 0, "portal evidence operation count");
        assert_eq!(completed_fetches % 2, 0, "portal fetch pairs");
        workloads::assert_pgwire_transport_evidence(self.transport, &before, completed_fetches / 2);
    }

    fn cancellation(&self, runner: &mut stress::CassieStressRunner, case: stress::StressCase) {
        let before = self.fixture.cassie.metrics();
        let completed_cancellations = Cell::new(0_u64);
        runner.measure_batch(
            evidenced(case, self.setup_time_ns, 1, self.fixture),
            CANCELLATION_INVOCATIONS_PER_SAMPLE,
            || {
                for _ in 0..CANCELLATION_INVOCATIONS_PER_SAMPLE {
                    let cancellations = self
                        .runtime
                        .block_on(workloads::pgwire_transport_cancellation(self.transport));
                    assert_eq!(cancellations, 1, "cancellation operation count");
                    let cancellations =
                        u64::try_from(cancellations).expect("cancellation count should fit u64");
                    completed_cancellations.set(
                        completed_cancellations
                            .get()
                            .checked_add(cancellations)
                            .expect("cancellation count should not overflow"),
                    );
                }
                1_u64
            },
        );
        let completed_cancellations = completed_cancellations.get();
        assert!(
            completed_cancellations > 0,
            "cancellation evidence operation count"
        );
        workloads::assert_pgwire_transport_evidence(
            self.transport,
            &before,
            completed_cancellations,
        );
    }

    fn multi_statement(
        &self,
        runner: &mut stress::CassieStressRunner,
        case: stress::StressCase,
        preflight: workloads::QueryPreflightEvidence,
    ) {
        runner.measure_batch(
            query_evidenced(case, self.setup_time_ns, 2, self.fixture, preflight),
            MULTI_STATEMENT_INVOCATIONS_PER_SAMPLE * 2,
            || {
                for _ in 0..MULTI_STATEMENT_INVOCATIONS_PER_SAMPLE {
                    let queries = u64::try_from(self.runtime.block_on(
                        workloads::pgwire_transport_tier4_multi_statement(self.transport),
                    ))
                    .expect("multi-statement query count should fit u64");
                    assert_eq!(queries, 2, "multi-statement query count");
                }
                2_u64
            },
        );
    }

    fn binary_extended(
        &self,
        runner: &mut stress::CassieStressRunner,
        case: stress::StressCase,
        preflight: workloads::QueryPreflightEvidence,
    ) {
        runner.measure_batch(
            query_evidenced(case, self.setup_time_ns, 20, self.fixture, preflight),
            BINARY_EXTENDED_INVOCATIONS_PER_SAMPLE,
            || {
                for _ in 0..BINARY_EXTENDED_INVOCATIONS_PER_SAMPLE {
                    let rows = self
                        .runtime
                        .block_on(workloads::pgwire_transport_binary_query(self.transport));
                    assert_eq!(rows, 20, "binary extended query result cardinality");
                }
                20_u64
            },
        );
    }
}

fn evidenced(
    case: stress::StressCase,
    setup_time_ns: &str,
    result_cardinality: u64,
    fixture: &workloads::BenchContext,
) -> stress::StressCase {
    case.metadata("setup_time_ns", setup_time_ns)
        .metadata("result_cardinality", result_cardinality.to_string())
        .runtime_evidence({
            let evidence_cassie = fixture.cassie.clone();
            move || evidence_cassie.metrics()
        })
}

fn query_evidenced(
    case: stress::StressCase,
    setup_time_ns: &str,
    result_cardinality: u64,
    fixture: &workloads::BenchContext,
    preflight: workloads::QueryPreflightEvidence,
) -> stress::StressCase {
    evidenced(case, setup_time_ns, result_cardinality, fixture)
        .preflight_evidence(preflight.selected_access_path, preflight.fallback_reason)
}

struct PgwireQueryPreflights {
    simple: Option<workloads::QueryPreflightEvidence>,
    extended: Option<workloads::QueryPreflightEvidence>,
    multi_statement: Option<workloads::QueryPreflightEvidence>,
    binary_extended: Option<workloads::QueryPreflightEvidence>,
}

impl PgwireQueryPreflights {
    fn new(fixture: &workloads::BenchContext, enabled: [bool; 6]) -> Self {
        Self {
            simple: enabled[0].then(|| {
                workloads::assert_explain_contains(
                    fixture,
                    workloads::TIER4_TRANSPORT_QUERY,
                    vec![],
                    "access_path=index_seek",
                )
            }),
            extended: enabled[1].then(|| {
                workloads::assert_explain_contains(
                    fixture,
                    workloads::PGWIRE_EXTENDED_QUERY,
                    vec![cassie::types::Value::String("title-1".to_string())],
                    "access_path=index_seek",
                )
            }),
            multi_statement: enabled[4].then(|| {
                workloads::assert_explain_contains(
                    fixture,
                    workloads::TIER4_MULTI_STATEMENT_COMPONENT_QUERY,
                    vec![],
                    "access_path=index_seek",
                )
            }),
            binary_extended: enabled[5].then(|| {
                workloads::assert_explain_contains(
                    fixture,
                    workloads::PGWIRE_BINARY_QUERY,
                    vec![cassie::types::Value::Int64(1)],
                    "access_path=index_seek",
                )
            }),
        }
    }
}
