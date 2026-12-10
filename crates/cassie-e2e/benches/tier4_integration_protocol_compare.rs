const BENCHMARK: &str = "tier4_integration_protocol_compare";
const FIXTURE_SCALE: &str = "10k";
const FIXTURE_ROWS: usize = 10_000;
const QUERIES_PER_SAMPLE: u64 = 64;

#[path = "support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "support/stress.rs"]
pub mod stress;
#[path = "support/workloads.rs"]
mod workloads;

fn main() {
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier4, BENCHMARK);
    let pgwire_case = declared_case("pgwire_query");
    let http_case = declared_case("http_query");
    let pgwire_enabled = runner.is_enabled(&pgwire_case);
    let http_enabled = runner.is_enabled(&http_case);
    if !pgwire_enabled && !http_enabled {
        runner.finish();
        return;
    }

    let setup_started = std::time::Instant::now();
    let generated_http_tls = configure_generated_http_tls(http_enabled);
    let runtime = workloads::runtime();
    let (fixture, config) = workloads::tier4_network_fixture(
        "tier4-protocol-compare-10k",
        FIXTURE_ROWS,
        workloads::Tier4NetworkFixture::Comparison,
    )
    .expect("Tier 4 protocol comparison fixture");
    let pgwire_preflight = pgwire_enabled.then(|| indexed_query_preflight(&fixture));
    let http_preflight = http_enabled.then(|| indexed_query_preflight(&fixture));
    let pgwire = pgwire_enabled.then(|| {
        runtime
            .block_on(workloads::pgwire_transport_for_context_with_config(
                &fixture, &config,
            ))
            .expect("protocol comparison pgwire context")
    });
    let http = http_enabled.then(|| {
        runtime
            .block_on(workloads::http_transport_context_with_config(
                &fixture, &config,
            ))
            .expect("protocol comparison HTTP context")
    });
    let setup_time_ns = setup_started.elapsed().as_nanos().to_string();

    if pgwire_enabled {
        let context = pgwire.as_ref().expect("enabled pgwire context");
        runner.measure_batch(
            query_evidenced(
                pgwire_case,
                &setup_time_ns,
                20,
                &fixture,
                pgwire_preflight.expect("enabled comparison pgwire preflight"),
            ),
            QUERIES_PER_SAMPLE,
            || {
                for _ in 0..QUERIES_PER_SAMPLE {
                    let rows = runtime.block_on(workloads::pgwire_transport_simple_query(
                        context,
                        workloads::TIER4_TRANSPORT_QUERY,
                    ));
                    assert_eq!(rows, 20, "comparison pgwire result cardinality");
                }
                20_u64
            },
        );
    }
    if http_enabled {
        let context = http.as_ref().expect("enabled HTTP context");
        runner.measure_batch(
            query_evidenced(
                http_case,
                &setup_time_ns,
                20,
                &fixture,
                http_preflight.expect("enabled comparison HTTP preflight"),
            ),
            QUERIES_PER_SAMPLE,
            || {
                for _ in 0..QUERIES_PER_SAMPLE {
                    let completed =
                        runtime.block_on(workloads::http_transport_tier4_query(context));
                    assert_eq!(completed, 1, "comparison HTTP operation count");
                }
                20_u64
            },
        );
    }

    if let Some(context) = pgwire {
        runtime
            .block_on(context.shutdown())
            .expect("graceful comparison pgwire shutdown");
    }
    if let Some(context) = http {
        runtime
            .block_on(context.shutdown())
            .expect("graceful comparison HTTP shutdown");
    }
    cleanup_generated_http_tls(generated_http_tls);
    runner.finish();
}

fn indexed_query_preflight(fixture: &workloads::BenchContext) -> workloads::QueryPreflightEvidence {
    workloads::assert_explain_contains(
        fixture,
        workloads::TIER4_TRANSPORT_QUERY,
        vec![],
        "access_path=index_seek",
    )
}

fn configure_generated_http_tls(enabled: bool) -> Option<workloads::GeneratedHttpTlsMaterial> {
    if enabled {
        workloads::configure_http_tls().expect("configure benchmark REST TLS identity")
    } else {
        None
    }
}

fn cleanup_generated_http_tls(material: Option<workloads::GeneratedHttpTlsMaterial>) {
    if let Some(material) = material {
        material
            .cleanup()
            .expect("clean up generated REST TLS identity");
    }
}

fn declared_case(workload: &str) -> stress::StressCase {
    stress::StressCase::new(workload, FIXTURE_SCALE).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Integration,
            FIXTURE_ROWS,
            "tier4_integration_protocol_compare/10k",
        ),
        stress::OperationUnit::Query,
    )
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
