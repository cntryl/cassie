use std::collections::BTreeSet;
use std::fmt::Write;

use cassie_core::types::{DataType, Schema};
use cassie_maintenance::projections::analytical_columns::{collect_expr_columns, covers_columns};
use cassie_maintenance::projections::index_eligibility::is_eligible_unique_index;
use cassie_maintenance::projections::output_names::apply_column_names;
use cassie_maintenance::projections::references::{functions_in_select, source_collections};
use cassie_sql::ast::{Expr, QueryStatement, SelectStatement};
use cassie_sql::parser::{parse_expression, parse_statement};

pub struct ReferenceFixture {
    select: SelectStatement,
    expression: Expr,
    available: Schema,
    missing: Schema,
}

pub struct ReferenceResult {
    pub sources: Vec<String>,
    pub functions: Vec<String>,
    pub columns: BTreeSet<String>,
    pub covered: bool,
    pub missing: bool,
}

impl ReferenceFixture {
    pub fn new(fields: usize) -> Self {
        let mut projection = String::new();
        let mut expression = String::from("a.\"Exact\" IN (");
        for index in 0..fields - 1 {
            if index != 0 {
                projection.push_str(", ");
                expression.push_str(", ");
            }
            write!(projection, "abs(a.c{index})").expect("write query");
            write!(expression, "a.c{index}").expect("write expression");
        }
        expression.push(')');
        let sql = format!(
            "SELECT {projection} FROM west AS a JOIN east AS b ON a.c0 = b.c0 \
             JOIN west AS c ON b.c0 = c.c0 WHERE EXISTS (SELECT 1 FROM north WHERE lower(code) = 'a') \
             UNION ALL SELECT {projection} FROM west AS a"
        );
        let QueryStatement::Select(select) = parse_statement(&sql)
            .expect("projection query parses")
            .statement
        else {
            panic!("expected SELECT");
        };
        let expression = parse_expression(&expression).expect("projection expression parses");
        let available = (0..fields - 1)
            .map(|index| (format!("c{index}"), DataType::Int))
            .chain([("Exact".to_owned(), DataType::Int)])
            .collect::<Schema>();
        let mut missing = available.clone();
        "exact".clone_into(&mut missing.fields.last_mut().expect("quoted field").name);
        Self {
            select: *select,
            expression,
            available,
            missing,
        }
    }

    pub fn analyze(&self) -> ReferenceResult {
        let sources = source_collections(&self.select.source);
        let functions = functions_in_select(&self.select);
        let mut columns = BTreeSet::new();
        collect_expr_columns(&self.expression, &mut columns);
        ReferenceResult {
            sources,
            functions,
            covered: covers_columns(&self.available, &columns),
            missing: covers_columns(&self.missing, &columns),
            columns,
        }
    }

    pub fn should_find_nested_functions_deduplicated_sources_and_exact_columns(
        &self,
        fields: usize,
    ) {
        // Arrange
        let column_keys = (0..fields - 1)
            .map(|index| format!("c{index}"))
            .chain([r#""Exact""#.to_owned()])
            .collect::<BTreeSet<_>>();
        let functions = std::iter::repeat_n("abs", fields - 1)
            .chain(["lower"])
            .chain(std::iter::repeat_n("abs", fields - 1))
            .collect::<Vec<_>>();
        // Act
        let found = self.analyze();
        // Assert
        assert_eq!(found.sources, ["east", "west"]);
        assert_eq!(found.functions, functions);
        assert_eq!(found.columns, column_keys);
        assert!(found.covered);
        assert!(!found.missing);
    }
}

pub struct OutputFixture {
    source: Schema,
    names: Vec<String>,
    duplicates: Vec<String>,
}

impl OutputFixture {
    pub fn new(fields: usize) -> Self {
        let source = (0..fields)
            .map(|index| (format!("column{index}"), DataType::Int))
            .collect();
        let names = (0..fields)
            .map(|index| format!("Output{index}"))
            .collect::<Vec<_>>();
        let mut duplicates = names.clone();
        names[0].clone_into(&mut duplicates[fields - 1]);
        Self {
            source,
            names,
            duplicates,
        }
    }

    pub fn rename(&self, duplicate: bool) -> Result<Schema, String> {
        let mut schema = self.source.clone();
        let names = if duplicate {
            &self.duplicates
        } else {
            &self.names
        };
        apply_column_names(&mut schema, names)?;
        Ok(schema)
    }

    /// Refs #2008
    pub fn should_preserve_output_names_and_refuse_duplicate_or_ineligible_keys(&self) {
        // Arrange
        let mut schema = self.source.clone();
        let mut case_distinct = self.source.clone();
        let mut case_distinct_names = self.names.clone();
        "output0".clone_into(case_distinct_names.last_mut().expect("output column"));
        // Act
        let renamed = self.rename(false).expect("valid output names");
        let duplicate = self.rename(true);
        let distinct = apply_column_names(&mut case_distinct, &case_distinct_names);
        let short = apply_column_names(&mut schema, &self.names[..1]);
        // Assert
        assert_eq!(
            renamed
                .fields
                .iter()
                .map(|field| &field.name)
                .collect::<Vec<_>>(),
            self.names.iter().collect::<Vec<_>>()
        );
        assert!(renamed
            .fields
            .iter()
            .all(|field| field.nullable && field.data_type == DataType::Int));
        distinct.expect("case-distinct resolved output names");
        assert!(case_distinct
            .fields
            .iter()
            .map(|field| &field.name)
            .eq(&case_distinct_names));
        assert_eq!(
            duplicate.unwrap_err(),
            "materialized-view column 'Output0' specified more than once"
        );
        assert_eq!(
            short.unwrap_err(),
            format!(
                "materialized-view column list has 1 names for {} query columns",
                self.names.len()
            )
        );
        assert!(is_eligible_unique_index(true, true, 2, 0, false));
        assert!(!is_eligible_unique_index(true, false, 2, 0, false));
        assert!(!is_eligible_unique_index(true, true, 0, 0, false));
        assert!(!is_eligible_unique_index(true, true, 2, 1, false));
        assert!(!is_eligible_unique_index(true, true, 2, 0, true));
        assert!(!is_eligible_unique_index(false, true, 2, 0, false));
    }
}
