//! Parameter counts and current scalar inference; private implementation modules.

use crate::sql::{ast, binder, ParsedStatement};
use crate::types::DataType;
use cassie_binder::BindingContext;

mod admission;
mod array_elements;
mod calculation_types;
pub(crate) use calculation_types::constant_beside_time;
mod compared_types;
mod diagnostics;
mod fold;
mod function_diagnostics;
mod function_inputs;
mod inference;
mod literal_input;
mod merge;
mod mutation_sources;
#[cfg(test)]
mod occurrence_tests;
mod occurrences;
mod with_queries;
mod writes;

use admission::{check_controls, checked_parameter_count, reserve_vector};
#[doc(hidden)]
pub use admission::{AdmittedParameterTypes, ParameterAdmissionError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
#[doc(hidden)]
pub use diagnostics::{BooleanConstruct, ParameterSemanticDiagnostic, ScalarLiteralDiagnostic};
pub(crate) use occurrences::PrivateParameterTypeInput;

pub use cassie_sql::parameter_count;
use inference::infer_parameter_type_oids_query;

const UNKNOWN_PARAMETER_TYPE_OID: i32 = 705;

struct ParameterInference<'a> {
    oids: Vec<i32>,
    context_demands: Vec<u8>,
    record_context_demands: bool,
    /// An embedded NULL without a declared type can still take the write target's type.
    default_source_parameters: bool,
    catalog: Option<&'a crate::catalog::Catalog>,
    scope: Option<&'a crate::catalog::FunctionInputScope<'a>>,
    controls: Option<&'a QueryExecutionControls>,
    failure: Option<ParameterAdmissionError>,
    /// The `WITH` queries in scope, outer ones first.
    with_queries: Vec<ast::CommonTableExpression>,
    /// The types that array constructors give their open parameters once every
    /// other context has been read.
    array_elements: Vec<(usize, DataType)>,
    /// Parameters of arrays that are text arrays where no element gives a type.
    text_array_elements: Vec<usize>,
}

impl ParameterInference<'_> {
    fn new(oids: Vec<i32>) -> Self {
        Self {
            context_demands: vec![0; oids.len()],
            oids,
            record_context_demands: true,
            default_source_parameters: true,
            catalog: None,
            scope: None,
            controls: None,
            failure: None,
            with_queries: Vec::new(),
            array_elements: Vec::new(),
            text_array_elements: Vec::new(),
        }
    }

    fn check(&mut self) -> bool {
        if self.failure.is_some() {
            return false;
        }
        if let Some(controls) = self.controls {
            if let Err(error) = check_controls(controls) {
                self.failure = Some(error);
                return false;
            }
        }
        true
    }

    fn type_array_elements(&mut self) {
        let mut elements = std::mem::take(&mut self.array_elements);
        let texts = std::mem::take(&mut self.text_array_elements);
        elements.extend(texts.into_iter().map(|index| (index, DataType::Text)));
        self.without_context_demands(|oids| {
            for (index, data_type) in elements {
                inference::infer_parameter_type_from_expected_expr(
                    &ast::Expr::Param(index),
                    &data_type,
                    oids,
                );
            }
        });
    }

    fn finish_pass(&mut self) -> Result<(), ParameterAdmissionError> {
        self.type_array_elements();
        self.check();
        self.failure.take().map_or(Ok(()), Err)
    }

    fn is_empty(&self) -> bool {
        self.oids.is_empty()
    }

    fn record_type_demand(&mut self, index: usize, data_type: &DataType) {
        if !self.record_context_demands {
            return;
        }
        let demand = match data_type {
            DataType::Boolean => 1,
            DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float => 2,
            _ => return,
        };
        if let Some(contexts) = self.context_demands.get_mut(index) {
            *contexts |= demand;
        }
    }

    fn record_expression_demand(&mut self, expr: &ast::Expr, data_type: &DataType) {
        if let ast::Expr::Param(index) = expr {
            self.record_type_demand(*index, data_type);
        }
    }

    fn data_type_for_oid(&self, oid: i32) -> Option<DataType> {
        match (self.catalog, self.scope) {
            (Some(catalog), Some(scope)) => {
                crate::sql::binder::parameter_data_type_for_oid_in_database(
                    oid,
                    catalog,
                    scope.database,
                )
            }
            _ => crate::sql::binder::parameter_data_type_for_oid(oid),
        }
    }

    fn mutation_target_schema(
        &self,
        catalog: &crate::catalog::Catalog,
        target: &ast::IdentifierPath,
    ) -> Option<cassie_catalog::CollectionSchema> {
        let Some(scope) = self.scope else {
            return catalog.get_schema(target);
        };
        let context = binding_context(catalog, scope);
        let table = crate::sql::binder::resolve_relation_path(target, catalog, &context).ok()?;
        catalog.get_schema(&table)
    }

    fn oid_for_data_type(&self, data_type: &DataType) -> i32 {
        match (self.catalog, self.scope) {
            (Some(catalog), Some(scope)) => crate::catalog::object_identity::type_oid_for_database(
                catalog,
                scope.database,
                data_type,
            )
            .and_then(|oid| i32::try_from(oid).ok())
            .unwrap_or_else(|| i32::try_from(data_type.type_oid()).unwrap_or(i32::MAX)),
            _ => i32::try_from(data_type.type_oid()).unwrap_or(i32::MAX),
        }
    }

    fn without_context_demands(&mut self, infer: impl FnOnce(&mut Self)) {
        let previous = std::mem::replace(&mut self.record_context_demands, false);
        infer(self);
        self.record_context_demands = previous;
    }
}

#[must_use]
pub fn parameter_type_oids(statement: &ParsedStatement, provided: &[i32]) -> Vec<i32> {
    let count = parameter_count(statement);
    let mut oids = provided.iter().copied().take(count).collect::<Vec<_>>();
    if oids.len() < count {
        oids.extend(std::iter::repeat_n(
            UNKNOWN_PARAMETER_TYPE_OID,
            count - oids.len(),
        ));
    }
    oids
}

#[must_use]
pub fn parameter_type_oids_with_catalog(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
) -> Vec<i32> {
    let outer = typed_outer_refs(statement, catalog, None);
    let statement = outer.as_ref().unwrap_or(statement);
    if uses_occurrence_fold(&statement.statement) {
        if let Some(occurrences) = public_fold(statement, provided, catalog) {
            let mut oids = occurrences.into_slots().values;
            for (oid, supplied) in oids.iter_mut().zip(provided) {
                if *supplied == 0 {
                    *oid = 0;
                }
            }
            return oids;
        }
        return parameter_type_oids(statement, provided);
    }
    infer_parameter_types_with_catalog(statement, provided, catalog).oids
}

/// Returns the original contextual targets for bound-string normalization.
///
/// UUID and temporal normalization need inferred coercion targets rather than
/// the declared input identity. This legacy normalization boundary keeps its
/// original inference and allocations; it must not start a fresh uncontrolled
/// occurrence fold after checked request admission.
#[must_use]
pub(crate) fn contextual_string_parameter_type_oids(
    statement: &ParsedStatement,
    catalog: &crate::catalog::Catalog,
    scope: &crate::catalog::FunctionInputScope<'_>,
) -> Vec<i32> {
    let outer = typed_outer_refs(statement, catalog, Some(scope));
    let statement = outer.as_ref().unwrap_or(statement);
    let mut inference = ParameterInference::new(parameter_type_oids(statement, &[]));
    inference.scope = Some(scope);
    infer_parameter_type_oids_query(&statement.statement, catalog, &mut inference);
    inference.type_array_elements();
    inference.oids
}

fn infer_parameter_types_with_catalog(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
) -> ParameterInference<'static> {
    let mut inference = ParameterInference::new(parameter_type_oids(statement, provided));
    infer_parameter_type_oids_query(&statement.statement, catalog, &mut inference);
    inference.type_array_elements();
    inference
}

/// Returns a planner error message when a client-declared parameter type
/// cannot be compared with, or assigned to, the `BOOLEAN` operand it meets.
///
/// Literals of other families are rejected against `BOOLEAN` operands by
/// operand-family validation; a declared parameter type is held to the same
/// rule, as PostgreSQL does, instead of being compared by truthiness.
/// Explicit CAST result types do not create implicit Boolean input demands.
#[must_use]
pub fn declared_parameter_type_conflict(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
) -> Option<String> {
    let outer = typed_outer_refs(statement, catalog, None);
    let statement = outer.as_ref().unwrap_or(statement);
    if uses_occurrence_fold(&statement.statement) {
        let occurrences = public_fold(statement, &[], catalog)?;
        return declared_conflict_for_demands(provided, &occurrences.demands.values);
    }
    let inference = infer_parameter_types_with_catalog(statement, &[], catalog);
    declared_conflict_for_demands(provided, &inference.context_demands)
}

fn declared_conflict_for_demands(provided: &[i32], demands: &[u8]) -> Option<String> {
    let boolean_oid = i32::try_from(DataType::Boolean.type_oid()).ok()?;
    if let Some(index) = demands.iter().position(|demand| demand & 3 == 3) {
        return Some(format!(
            "parameter ${} has incompatible boolean and numeric contexts",
            index + 1
        ));
    }
    provided.iter().zip(demands).find_map(|(declared, demand)| {
        if demand & 1 == 0
            || matches!(*declared, 0 | UNKNOWN_PARAMETER_TYPE_OID)
            || *declared == boolean_oid
        {
            return None;
        }
        let family = match *declared {
            20 | 21 | 23 | 700 | 701 | 1700 => "numeric",
            _ => "text",
        };
        Some(format!(
            "incompatible comparison operands: boolean and {family}"
        ))
    })
}

// Private Parse admission shares the original inference visitor and conflict
// projection. Public callers retain their existing Vec/Option contracts.
#[cfg(test)]
pub(crate) fn checked_parse_parameter_types(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    checked_parse_parameter_types_in_scope(statement, provided, catalog, controls, None)
}

#[cfg(test)]
pub(crate) fn checked_parse_parameter_types_in_scope(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    checked_parameter_types_in_scope(
        statement,
        PrivateParameterTypeInput::Wire(provided),
        catalog,
        controls,
        scope,
    )
}

#[doc(hidden)]
pub fn checked_wire_parse_parameter_types_in_scope(
    statement: &ParsedStatement,
    provided: &[i32],
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    checked_parameter_types_in_scope_with_wire_contract(
        statement,
        PrivateParameterTypeInput::Wire(provided),
        catalog,
        controls,
        scope,
        true,
    )
}

pub(crate) fn checked_parameter_types_in_scope(
    statement: &ParsedStatement,
    input: PrivateParameterTypeInput<'_>,
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    checked_parameter_types_in_scope_with_wire_contract(
        statement, input, catalog, controls, scope, false,
    )
}

#[doc(hidden)]
pub fn validate_wire_parse_parameter_slots(
    oids: &[i32],
    controls: &QueryExecutionControls,
) -> Result<(), ParameterAdmissionError> {
    for (slot, oid) in oids.iter().enumerate() {
        if slot % 256 == 0 {
            check_controls(controls)?;
        }
        if matches!(*oid, 0 | UNKNOWN_PARAMETER_TYPE_OID) {
            return Err(ParameterAdmissionError::Semantic(
                ParameterSemanticDiagnostic::Unresolved { slot },
            ));
        }
    }
    check_controls(controls)
}

fn checked_parameter_types_in_scope_with_wire_contract(
    statement: &ParsedStatement,
    input: PrivateParameterTypeInput<'_>,
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
    enforce_wire_parse_contract: bool,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    let count = if enforce_wire_parse_contract {
        checked_effective_parameter_count(statement, input, controls)?
    } else {
        checked_parameter_count(statement, controls)?
    };
    let outer = (count > 0)
        .then(|| typed_outer_refs(statement, catalog, scope))
        .flatten();
    let statement = outer.as_ref().unwrap_or(statement);
    if !uses_occurrence_fold(&statement.statement) {
        return checked_legacy_parameter_types(statement, input, count, catalog, controls, scope);
    }
    let typed = binder::typed_before_binding(statement, catalog, || {
        scope.map_or_else(BindingContext::default, |scope| {
            binding_context(catalog, scope)
        })
    });
    let statement = typed.as_ref().unwrap_or(statement);
    let result =
        fold::Fold::new(count, input, catalog, controls, scope, true)?.run(&statement.statement)?;
    let binding_required = result.binding_required;
    if let Some(message) = (!binding_required)
        .then(|| {
            declared_conflict_for_demands(occurrences::input_oids(input), &result.demands.values)
        })
        .flatten()
    {
        return Err(ParameterAdmissionError::LegacyConflict(message));
    }
    let mut slots = result.into_slots();
    with_queries::fill_open_slots(
        &statement.statement,
        &mut slots.values,
        catalog,
        controls,
        scope,
    )?;
    check_controls(controls)?;
    Ok(
        AdmittedParameterTypes::new(slots.values, slots.reservation, controls)
            .with_binding_boundary(binding_required),
    )
}

/// A copy of `statement` in which what a subquery reads from an enclosing query
/// is typed as that column, where binding decides what is meant, so that a
/// parameter beside it takes the type.
fn typed_outer_refs(
    statement: &ParsedStatement,
    catalog: &crate::catalog::Catalog,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
) -> Option<ParsedStatement> {
    if parameter_count(statement) == 0 {
        return None;
    }
    let context = scope.map_or_else(BindingContext::default, |scope| {
        binding_context(catalog, scope)
    });
    binder::typed_outer_refs(statement, catalog, &context)
}

fn binding_context(
    catalog: &crate::catalog::Catalog,
    scope: &crate::catalog::FunctionInputScope<'_>,
) -> BindingContext {
    let search_path =
        binder::effective_search_path(catalog, scope.database, scope.user, scope.search_path);
    let database = scope.database.to_owned();
    if scope.enforce_database_scope {
        BindingContext::scoped(database, search_path)
    } else {
        BindingContext::unscoped(database, search_path)
    }
}

fn checked_legacy_parameter_types(
    statement: &ParsedStatement,
    input: PrivateParameterTypeInput<'_>,
    count: usize,
    catalog: &crate::catalog::Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&crate::catalog::FunctionInputScope<'_>>,
) -> Result<AdmittedParameterTypes, ParameterAdmissionError> {
    let provided = occurrences::input_oids(input);
    let mut normalized = reserve_vector::<i32>(controls, provided.len())?;
    for (index, oid) in provided.iter().enumerate() {
        if index % 256 == 0 {
            check_controls(controls)?;
        }
        let contextual_json = matches!(
            input,
            PrivateParameterTypeInput::Embedded { values, .. }
                if values
                    .get(index)
                    .is_some_and(|value| matches!(value, crate::types::Value::Json(_)))
        );
        normalized.values.push(if *oid == 0 || contextual_json {
            UNKNOWN_PARAMETER_TYPE_OID
        } else {
            *oid
        });
    }
    {
        // The conflict pass deliberately starts UNKNOWN, independently of
        // supplied OIDs. Both its vectors drop before the second pass begins.
        let mut first = AccountedInference::new(count, &[], catalog, controls, scope)?;
        check_controls(controls)?;
        infer_parameter_type_oids_query(&statement.statement, catalog, &mut first.value);
        first.value.finish_pass()?;
        if let Some(message) =
            declared_conflict_for_demands(&normalized.values, &first.value.context_demands)
        {
            return Err(ParameterAdmissionError::LegacyConflict(message));
        }
    }
    let mut actual = AccountedInference::new(count, &normalized.values, catalog, controls, scope)?;
    check_controls(controls)?;
    actual.value.default_source_parameters = matches!(input, PrivateParameterTypeInput::Wire(_));
    infer_parameter_type_oids_query(&statement.statement, catalog, &mut actual.value);
    actual.value.finish_pass()?;
    let AccountedInference {
        value,
        oid_memory,
        demand_memory,
    } = actual;
    let ParameterInference {
        oids,
        context_demands,
        record_context_demands: _,
        default_source_parameters: _,
        catalog: _,
        scope: _,
        controls: _,
        failure: _,
        with_queries: _,
        array_elements: _,
        text_array_elements: _,
    } = value;
    drop(context_demands);
    drop(demand_memory);
    Ok(AdmittedParameterTypes::new(oids, oid_memory, controls))
}

fn checked_effective_parameter_count(
    statement: &ParsedStatement,
    input: PrivateParameterTypeInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<usize, ParameterAdmissionError> {
    let sql_count = checked_parameter_count(statement, controls)?;
    let supplied_count = match input {
        PrivateParameterTypeInput::Wire(oids) => oids.len(),
        PrivateParameterTypeInput::Embedded { .. } => 0,
    };
    let count = sql_count.max(supplied_count);
    if count > admission::MAX_PARAMETER_COUNT {
        return Err(ParameterAdmissionError::InvalidParam(format!(
            "parameter index exceeds PostgreSQL limit {}",
            admission::MAX_PARAMETER_COUNT
        )));
    }
    Ok(count)
}

fn uses_occurrence_fold(mut query: &crate::sql::QueryStatement) -> bool {
    while let crate::sql::QueryStatement::Explain(explain) = query {
        query = &explain.statement.statement;
    }
    matches!(query, crate::sql::QueryStatement::Select(_))
}

fn public_fold<'a>(
    statement: &'a ParsedStatement,
    provided: &'a [i32],
    catalog: &crate::catalog::Catalog,
) -> Option<occurrences::Occurrences<'a>> {
    // The compatibility facade has no error or resource-control parameter.
    // Runtime callers always use checked_parameter_types_in_scope instead.
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: usize::MAX,
            query_timeout_ms: 0,
            ..crate::config::CassieRuntimeLimits::default()
        },
        std::time::Instant::now(),
    );
    let count = checked_parameter_count(statement, &controls).ok()?;
    fold::Fold::new(
        count,
        PrivateParameterTypeInput::Wire(provided),
        catalog,
        &controls,
        None,
        false,
    )
    .ok()?
    .run(&statement.statement)
    .ok()
}

struct AccountedInference<'a> {
    value: ParameterInference<'a>,
    oid_memory: QueryMemoryReservation,
    demand_memory: QueryMemoryReservation,
}

impl<'a> AccountedInference<'a> {
    fn new(
        count: usize,
        provided: &[i32],
        catalog: &'a crate::catalog::Catalog,
        controls: &'a QueryExecutionControls,
        scope: Option<&'a crate::catalog::FunctionInputScope<'a>>,
    ) -> Result<Self, ParameterAdmissionError> {
        let mut oids = reserve_vector::<i32>(controls, count)?;
        let mut demands = reserve_vector::<u8>(controls, count)?;
        for index in 0..count {
            if index % 256 == 0 {
                check_controls(controls)?;
            }
            oids.values.push(
                provided
                    .get(index)
                    .copied()
                    .unwrap_or(UNKNOWN_PARAMETER_TYPE_OID),
            );
            demands.values.push(0);
        }
        Ok(Self {
            value: ParameterInference {
                oids: oids.values,
                context_demands: demands.values,
                record_context_demands: true,
                default_source_parameters: true,
                catalog: Some(catalog),
                scope,
                controls: Some(controls),
                failure: None,
                with_queries: Vec::new(),
                array_elements: Vec::new(),
                text_array_elements: Vec::new(),
            },
            oid_memory: oids.reservation,
            demand_memory: demands.reservation,
        })
    }
}
