//! The functions that a plan calls and the dependencies of its result, read in
//! one walk. A walk parses every view that the plan reads.

use super::{probe_plan, PlanProbe, ResultCacheBypassDependency};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, FunctionCall, IdentifierPath};

/// Every dependency with its result-cache bypass reason; the first one found
/// names the reason of a plan.
const DEPENDENCIES: [(ResultCacheBypassDependency, &str); 4] = [
    (
        ResultCacheBypassDependency::VirtualCatalog,
        "virtual_catalog",
    ),
    (ResultCacheBypassDependency::Volatile, "volatile_builtin"),
    (
        ResultCacheBypassDependency::ClockDependent,
        "clock_dependent_builtin",
    ),
    (
        ResultCacheBypassDependency::Connection,
        "connection_dependent_function",
    ),
];

/// What a plan calls, in the views it reads too.
#[derive(Default)]
pub(crate) struct PlanCalls {
    functions: Vec<String>,
    dependencies: [bool; DEPENDENCIES.len()],
}

impl PlanCalls {
    pub(crate) fn of(plan: &LogicalPlan, catalog: &crate::catalog::Catalog) -> Self {
        let mut calls = Self::default();
        probe_plan(plan, catalog, &mut calls);
        calls
    }

    /// Whether the plan calls the function stored or built in as `name`.
    pub(crate) fn contains(&self, name: &str) -> bool {
        // Catalog names are qualified after startup, while calls may be unqualified.
        self.functions
            .iter()
            .any(|called| crate::catalog::scope::name_matches(name, called))
    }

    /// The first dependency that makes the result unfit for another statement,
    /// as its result-cache bypass reason.
    pub(crate) fn dependence(&self) -> Option<&'static str> {
        DEPENDENCIES
            .iter()
            .zip(self.dependencies)
            .find_map(|((_, reason), found)| found.then_some(*reason))
    }

    fn record(&mut self, name: &str) {
        if !self.functions.iter().any(|known| known == name) {
            self.functions.push(name.to_owned());
        }
    }

    /// Asks every dependency and lets the walk go on.
    fn ask(&mut self, mut question: impl FnMut(&mut ResultCacheBypassDependency) -> bool) -> bool {
        for (found, (mut dependency, _)) in self.dependencies.iter_mut().zip(DEPENDENCIES) {
            *found = *found || question(&mut dependency);
        }
        false
    }
}

impl PlanProbe for PlanCalls {
    fn function(&mut self, function: &FunctionCall) -> bool {
        self.record(&function.name);
        self.ask(|dependency| dependency.function(function))
    }

    fn expression(&mut self, expression: &Expr) -> bool {
        self.ask(|dependency| dependency.expression(expression))
    }

    fn relation(&mut self, name: &IdentifierPath) -> bool {
        self.ask(|dependency| dependency.relation(name))
    }

    fn table_function(&mut self, function: &FunctionCall) -> bool {
        self.record(&function.name);
        self.ask(|dependency| dependency.table_function(function))
    }

    fn window_function(&mut self, name: &str) -> bool {
        self.record(name);
        false
    }

    fn unseeded_sample(&mut self) -> bool {
        self.ask(PlanProbe::unseeded_sample)
    }
}

#[cfg(test)]
mod tests {
    use super::{probe_plan, FunctionCall, IdentifierPath, PlanCalls, PlanProbe};
    use crate::catalog::{Catalog, ViewMeta};
    use crate::types::{DataType, Schema};

    fn calls(catalog: &Catalog, sql: &str) -> PlanCalls {
        let parsed = crate::sql::parse_statement(sql).expect("query");
        let bound = crate::sql::bind(parsed, catalog).expect("bound query");
        PlanCalls::of(
            &crate::planner::logical::plan(&bound).expect("plan"),
            catalog,
        )
    }

    /// Refs #2780.
    #[test]
    fn should_find_every_call_of_a_plan_in_one_walk() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_view(ViewMeta::new(
            "called",
            "SELECT upper(lower('A')) AS value, now() AS at",
            Schema::from_iter([
                (String::from("value"), DataType::Text),
                (String::from("at"), DataType::Timestamp),
            ]),
        ));

        // Act
        let found = calls(
            &catalog,
            "SELECT row_number() OVER (ORDER BY abs(1)), length(value) FROM called \
             WHERE EXISTS (SELECT 1 FROM generate_series(1, 2) WHERE set_config('a.b', 'c', true) = 'c')",
        );

        // Assert
        let names = [
            "upper",
            "lower",
            "now",
            "row_number",
            "abs",
            "length",
            "generate_series",
            "pg_catalog.set_config",
            "current_query",
        ];
        assert_eq!(
            names.map(|name| found.contains(name)),
            [true, true, true, true, true, true, true, true, false]
        );
    }

    /// Refs #2780.
    #[test]
    fn should_walk_a_view_that_other_views_repeat_once() {
        // Arrange
        struct Relations(Vec<String>);
        impl PlanProbe for Relations {
            fn function(&mut self, _function: &FunctionCall) -> bool {
                false
            }
            fn relation(&mut self, name: &IdentifierPath) -> bool {
                self.0.push(name.to_string());
                false
            }
        }
        let catalog = Catalog::new();
        let register = |name: &str, body: &str| {
            let schema = Schema::from_iter([(String::from("a"), DataType::Int)]);
            catalog.register_view(ViewMeta::new(name, body, schema));
        };
        register("x0", "SELECT 1 AS a");
        for level in 1..=4 {
            let below = level - 1;
            let body = format!("SELECT p.a FROM x{below} p CROSS JOIN x{below} q");
            register(&format!("x{level}"), &body);
        }
        let parsed = crate::sql::parse_statement("SELECT a FROM x4").expect("query");
        let bound = crate::sql::bind(parsed, &catalog).expect("bound query");
        let plan = crate::planner::logical::plan(&bound).expect("plan");
        let mut relations = Relations(Vec::new());

        // Act
        probe_plan(&plan, &catalog, &mut relations);

        // Assert
        assert_eq!(
            relations.0,
            ["x4", "x3", "x2", "x1", "x0", "x0", "x1", "x2", "x3"]
        );
    }

    /// Refs #2780.
    #[test]
    fn should_name_the_first_dependency_of_a_plan() {
        // Arrange
        let catalog = Catalog::new();
        let queries = [
            "SELECT now(), random(), pg_backend_pid()",
            "SELECT pg_backend_pid(), now()",
            "SELECT pg_backend_pid()",
            "SELECT random() FROM pg_catalog.pg_class",
            "SELECT abs(1)",
        ];

        // Act
        let reasons = queries.map(|sql| calls(&catalog, sql).dependence());

        // Assert
        assert_eq!(
            reasons,
            [
                Some("volatile_builtin"),
                Some("clock_dependent_builtin"),
                Some("connection_dependent_function"),
                Some("virtual_catalog"),
                None,
            ]
        );
    }
}
