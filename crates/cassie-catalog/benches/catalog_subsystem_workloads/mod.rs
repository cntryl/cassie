use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_catalog::catalog::{Catalog, CollectionMeta, DatabaseMeta, IndexKind, IndexMeta};
use cassie_core::types::DataType;
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

mod discovery;
mod lookup;
mod revisions;
mod snapshots;

pub(super) fn measure(runner: &mut CassieStressRunner) {
    lookup::measure(runner);
    snapshots::measure(runner);
    discovery::measure(runner);
    revisions::measure(runner);
}

const DATABASE: &str = "db_00";
const FIRST_TABLE: &str = "db_00.schema_00.item_0000";

fn case(workload: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_catalog/{workload}/{scale}"),
        ),
        unit,
    )
}

#[derive(Default)]
struct Observation {
    completed: u64,
    cardinality: u64,
    peak_bytes: Option<u64>,
}

impl Observation {
    fn counts(completed: usize, cardinality: usize) -> Self {
        Self {
            completed: count(completed),
            cardinality: count(cardinality),
            peak_bytes: None,
        }
    }

    fn peak(mut self, peak: usize) -> Self {
        self.peak_bytes = Some(count(peak));
        self
    }
}

impl CountedObservation for Observation {
    fn completed_operations(&self) -> u64 {
        self.completed
    }

    fn result_cardinality(&self) -> u64 {
        self.cardinality
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        self.peak_bytes
    }

    fn finish_sample(self) {}
}

fn measure_observed(
    runner: &mut CassieStressRunner,
    case: StressCase,
    setup_started: Instant,
    invocations: usize,
    mut run: impl FnMut() -> Observation,
) {
    let case = case
        .metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        )
        .parameter("fixture_invocations_per_sample", invocations.to_string());
    runner.measure_counted(case, || {
        let mut total = Observation::default();
        for _ in 0..invocations {
            let observation = run();
            total.completed += observation.completed;
            total.cardinality += observation.cardinality;
            total.peak_bytes = total.peak_bytes.max(observation.peak_bytes);
        }
        total
    });
}

fn count(value: usize) -> u64 {
    u64::try_from(value).expect("bounded fixture count fits u64")
}

fn limits(budget: usize) -> ExecutionSettings {
    ExecutionSettings {
        query_memory_budget_bytes: budget,
        query_timeout_ms: 0,
        ..ExecutionSettings::default()
    }
}

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(limits(budget), Instant::now())
}

fn database(index: usize) -> DatabaseMeta {
    DatabaseMeta::with_physical_family(
        format!("db_{index:02}"),
        Some(format!("Synthetic database {index}")),
        format!("family_{index:02}"),
    )
}

fn table_name(index: usize, databases: usize) -> String {
    format!(
        "db_{:02}.schema_{:02}.item_{index:04}",
        index % databases,
        index / databases % 8,
    )
}

fn register_table(catalog: &Catalog, name: &str, id: u64, fields: usize) {
    let mut metadata = CollectionMeta::new(name, None);
    metadata.storage_id = id;
    catalog.register_collection_meta_with_constraints(
        metadata,
        (0..fields)
            .map(|field| {
                let data_type = if field % 2 == 0 {
                    DataType::BigInt
                } else {
                    DataType::Text
                };
                (format!("field_{field:03}"), data_type)
            })
            .collect(),
        Vec::new(),
    );
}

fn seed_catalog(tables: usize, fields: usize, databases: usize) -> Catalog {
    let catalog = Catalog::new();
    for index in 0..databases {
        catalog.register_database_metadata(database(index));
        for schema in 0..8 {
            catalog.register_namespace(&format!("db_{index:02}.schema_{schema:02}"), None);
        }
    }
    for index in 0..tables {
        register_table(
            &catalog,
            &table_name(index, databases),
            count(index) + 1,
            fields,
        );
    }
    catalog
}

fn scalar_index(table: &str, name: &str, field: &str, oid: u32) -> IndexMeta {
    let mut index = IndexMeta {
        definition_semantics_version: 0,
        collection: table.to_owned(),
        name: name.to_owned(),
        field: field.to_owned(),
        fields: vec![field.to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    };
    index.set_catalog_oid_if_missing(oid);
    index
}
