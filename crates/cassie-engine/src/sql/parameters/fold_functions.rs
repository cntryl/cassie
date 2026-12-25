//! Apply borrowed input signatures to already transformed argument occurrences.

use crate::sql::functions::FunctionInputSignature;
use crate::sql::{ast, functions};
use crate::types::DataType;
use cassie_runtime::CassieError;

use super::check_controls;
use super::expressions::{common, oid};
use super::{Fold, Frame, ParameterAdmissionError, Summary};

#[path = "fold_functions/bytea_overloads.rs"]
mod bytea_overloads;
#[path = "fold_functions/digest.rs"]
mod digest;
#[path = "fold_functions/width_bucket.rs"]
mod width_bucket;
#[cfg(test)]
use width_bucket::{
    all_unknown_bucket_parameters, mixed_bucket_targets, unknown_bucket_literal_operands,
};

/// The result type of a call whose type does not depend on its arguments:
/// `ROW(...)` is an anonymous `record`, and the hashing builtins are fixed.
fn fixed_result_oid(name: &str) -> Option<i32> {
    if name == ast::ROW_CONSTRUCTOR_FUNCTION || name == ast::NAMED_ROW_FUNCTION {
        return Some(2249);
    }
    functions::hashing::return_type(name).and_then(|kind| i32::try_from(kind.type_oid()).ok())
}

/// The result of a call without an input signature: a catalog function keeps
/// its declared type, so that a function taking the result resolves.
fn declared_output(metadata: Option<&functions::ScalarFunction>) -> Summary {
    metadata
        .and_then(|metadata| functions::catalog::result_type(metadata.id))
        .map_or_else(Summary::unqualified, |kind| Summary::known(oid(&kind)))
}

impl Fold<'_, '_> {
    pub(super) fn function(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        if let Some(summary) = self.early_function_summary(function, frame)? {
            return Ok(summary);
        }
        if let Some(oid) = fixed_result_oid(&function.name) {
            return Ok(Summary::known(oid));
        }
        if functions::function(&function.name).is_some_and(|metadata| {
            functions::is_bytea_function(metadata.id) || metadata.id == functions::FunctionId::Lower
        }) {
            if let Some(summary) = self.declared_function_summary(function, frame)? {
                Self::reject_nonaggregate_modifier(function, self.controls)?;
                return Ok(summary);
            }
        }
        if let Some(summary) = self.fixed_bytea_function(function, frame)? {
            Self::reject_nonaggregate_modifier(function, self.controls)?;
            return Ok(summary);
        }
        let common_parent = self.common_function_parent()?;
        let boolean_metadata = functions::function(&function.name).filter(|metadata| {
            matches!(
                functions::input_signature(metadata.id),
                Some(FunctionInputSignature::Boolean)
            )
        });
        if let Some(summary) = self.catalog_arity(function)? {
            return Ok(summary);
        }
        let bitwise_metadata = functions::function(&function.name).filter(|metadata| {
            metadata.arity.matches(function.args.len())
                && matches!(
                    functions::input_signature(metadata.id),
                    Some(FunctionInputSignature::BitwiseInteger)
                )
        });
        if function.args.len() == 1
            && self
                .summaries
                .values
                .get(frame.start)
                .is_some_and(|summary| matches!(summary.oid, 0 | 705))
        {
            if let Some(metadata) = bitwise_metadata {
                self.occurrences.ambiguous_function(metadata.name)?;
                return Ok(Summary::unqualified());
            }
        }
        if function.args.is_empty()
            && !common_parent
            && boolean_metadata.is_none()
            && !function.has_modifiers()
        {
            return Ok(Self::zero_argument_output(function));
        }
        let declared = self.declared_function_summary(function, frame)?;
        if let Some(summary) = declared {
            Self::reject_nonaggregate_modifier(function, self.controls)?;
            if !summary.qualified {
                self.occurrences
                    .unqualify_since(frame.occurrence_start, self.controls)?;
            }
            return Ok(summary);
        }
        if self.reject_timetz_to_char(function, frame)? {
            return Ok(Summary::known(25));
        }
        if let Some(metadata) = boolean_metadata {
            let star = matches!(function.args.as_slice(), [ast::Expr::Column(name)] if name == "*");
            if function.args.len() != 1 || star {
                self.occurrences.undefined_function(
                    metadata.name,
                    if star { 0 } else { function.args.len() },
                    None,
                )?;
                return Ok(Summary::known(16));
            }
        }
        if let Some(summary) = self.type_function_summary(function, frame)? {
            return Ok(summary);
        }
        let metadata = functions::function(&function.name)
            .filter(|metadata| metadata.arity.matches(function.args.len()));
        if metadata.is_some_and(|metadata| !metadata.is_aggregate) {
            Self::reject_nonaggregate_modifier(function, self.controls)?;
        }
        self.validate_distinct_function_order(function, metadata)?;
        if let Some(metadata) = metadata.filter(|metadata| metadata.is_aggregate) {
            self.validate_aggregate_inputs(function, metadata, frame)?;
        }
        if let Some(summary) = self.catalog_input(function, metadata, frame)? {
            return Ok(summary);
        }
        self.apply_input_signature(function, metadata, frame)
    }

    fn early_function_summary(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if let Some(summary) = self.graph_function(function, frame)? {
            return Ok(Some(summary));
        }
        if let Some(summary) = self.generated_function(function, frame)? {
            return Ok(Some(summary));
        }
        if let Some(summary) = self.array_function_output(function, frame)? {
            return Ok(Some(summary));
        }
        self.contextual_array_function_output(function, frame)
    }

    fn validate_distinct_function_order(
        &mut self,
        function: &ast::FunctionCall,
        metadata: Option<&functions::ScalarFunction>,
    ) -> Result<(), ParameterAdmissionError> {
        if metadata.is_some_and(|metadata| metadata.is_aggregate)
            && function.is_distinct()
            && function.order_by.iter().any(|order| {
                !function
                    .args
                    .iter()
                    .any(|argument| argument.structurally_eq(&order.expr))
            })
        {
            self.occurrences.invalid_distinct_order()?;
        }
        Ok(())
    }

    fn zero_argument_output(function: &ast::FunctionCall) -> Summary {
        functions::function(&function.name)
            .filter(|metadata| metadata.arity.matches(0))
            .and_then(|metadata| metadata.return_type.fixed_type())
            .map_or_else(Summary::unqualified, |kind| Summary::known(oid(&kind)))
    }

    fn contextual_array_function_output(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if !function.name.eq_ignore_ascii_case("coalesce") {
            return Ok(None);
        }
        let nested_candidate = self.summaries.values[frame.start..]
            .iter()
            .find(|summary| {
                summary.qualified
                    && crate::sql::binder::parameter_data_type_for_oid(summary.oid)
                        .is_some_and(|data_type| matches!(data_type, DataType::Array(_)))
            })
            .map(|summary| summary.oid);
        let candidate = nested_candidate.or_else(|| {
            self.frames.values.iter().rev().find_map(|parent| {
                let super::Node::Expr(ast::Expr::Binary { left, right, .. }) = parent.node else {
                    return None;
                };
                self.known_operand_oid(left, frame.context)
                    .or_else(|| self.known_operand_oid(right, frame.context))
                    .filter(|oid| {
                        crate::sql::binder::parameter_data_type_for_oid(*oid)
                            .is_some_and(|data_type| matches!(data_type, DataType::Array(_)))
                    })
            })
        });
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        for summary in &mut self.summaries.values[frame.start..] {
            self.occurrences.coerce(summary, candidate, true)?;
            if summary.oid != candidate {
                return Ok(None);
            }
        }
        let mut result = Summary::known(candidate);
        result.qualified = true;
        Ok(Some(result))
    }

    fn type_function_summary(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let Some(cast) = functions::primitive_casts::candidate(function) else {
            return Ok(None);
        };
        if let ast::Expr::StringLiteral(input) = &function.args[0] {
            self.validate_type_function_literal(input, &cast.data_type)?;
        }

        let source = self.summaries.values[frame.start].oid;
        // Unknown constants invoke type coercion; unresolved parameters still
        // participate in native overload selection.
        if !matches!(function.args[0], ast::Expr::Param(_)) {
            return Ok(Some(Summary::known(oid(&cast.data_type))));
        }
        if matches!(source, 0 | 705) {
            match cast.data_type {
                DataType::Uuid => self
                    .occurrences
                    .undefined_function(cast.name, 1, Some(705))?,
                DataType::Date | DataType::Timestamp => {
                    self.occurrences.pending_type_function_input()?;
                }
                DataType::Text | DataType::Varchar { .. } => {
                    self.occurrences.coerce(
                        &mut self.summaries.values[frame.start],
                        oid(&cast.data_type),
                        true,
                    )?;
                }
                _ => self.occurrences.ambiguous_function(cast.name)?,
            }
        }
        Ok(Some(Summary::known(oid(&cast.data_type))))
    }

    fn boolean_signature_output(
        &mut self,
        function: &ast::FunctionCall,
        metadata: &functions::ScalarFunction,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        for (argument, summary) in function
            .args
            .iter()
            .zip(&mut self.summaries.values[frame.start..])
        {
            check_controls(self.controls)?;
            self.occurrences.coerce(summary, 16, true)?;
            self.occurrences
                .boolean_aggregate_input(metadata.name, *summary)?;
            if summary.oid == 705 {
                if let ast::Expr::StringLiteral(input) = argument {
                    self.occurrences
                        .boolean_aggregate_literal(input, self.controls)?;
                }
            }
        }
        Ok(Summary::known(16))
    }

    fn bitwise_signature_output(
        &mut self,
        function: &ast::FunctionCall,
        metadata: &functions::ScalarFunction,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let summary = &mut self.summaries.values[frame.start];
        match summary.oid {
            0 | 705 => {
                self.occurrences.ambiguous_function(metadata.name)?;
                Ok(Summary::unqualified())
            }
            oid @ (20 | 21 | 23) => Ok(Summary::known(oid)),
            oid => {
                self.occurrences.undefined_function(
                    metadata.name,
                    function.args.len(),
                    Some(oid),
                )?;
                Ok(Summary::unqualified())
            }
        }
    }

    fn apply_input_signature(
        &mut self,
        function: &ast::FunctionCall,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        if let Some(summary) = self.width_bucket_input_signature(function, metadata, frame)? {
            return Ok(summary);
        }
        let signature = self.qualified_input_signature(function, metadata, frame);
        match signature {
            Some(
                signature @ (FunctionInputSignature::Positional(_)
                | FunctionInputSignature::VariadicTail { .. }),
            ) => {
                let variadic_array =
                    matches!(signature, FunctionInputSignature::VariadicTail { .. })
                        && function
                            .args
                            .get(1)
                            .is_some_and(functions::json::is_variadic_array_argument);
                self.positional_function(
                    function,
                    metadata.expect("positional metadata"),
                    (0..function.args.len()).filter_map(|index| {
                        if variadic_array && index == 1 {
                            Some(1009)
                        } else {
                            signature.argument_oid(index)
                        }
                    }),
                    frame,
                )
            }
            Some(FunctionInputSignature::RegexpReplace) => {
                let oids = self.regexp_replace_oids(function.args.len(), frame);
                self.positional_function(
                    function,
                    metadata.expect("regexp_replace metadata"),
                    oids.iter().copied(),
                    frame,
                )
            }
            Some(FunctionInputSignature::Boolean) => self.boolean_signature_output(
                function,
                metadata.expect("Boolean signature metadata"),
                frame,
            ),
            Some(FunctionInputSignature::AnyElement) => self.any_element_output(metadata, frame),
            Some(FunctionInputSignature::BitwiseInteger) => self.bitwise_signature_output(
                function,
                metadata.expect("bitwise aggregate signature metadata"),
                frame,
            ),
            Some(FunctionInputSignature::Text) => {
                if metadata.is_some_and(|metadata| metadata.id == functions::FunctionId::ConcatWs)
                {
                    return Ok(Summary::known(25));
                }
                for summary in &mut self.summaries.values[frame.start..] {
                    check_controls(self.controls)?;
                    self.occurrences.coerce(summary, 25, true)?;
                }
                Ok(Summary::known(25))
            }
            Some(FunctionInputSignature::Digest) => self.digest_signature_output(function, frame),
            Some(FunctionInputSignature::PercentileFraction) => {
                for summary in &mut self.summaries.values[frame.start..] {
                    check_controls(self.controls)?;
                    if summary.oid != 1022 {
                        self.occurrences.coerce(summary, 701, true)?;
                    }
                }
                Ok(Summary::unqualified())
            }
            Some(FunctionInputSignature::CommonArguments) => self.common_function(frame),
            Some(FunctionInputSignature::OrderedSetOrderKey) => {
                Ok(self.ordered_set_order_key(function, frame))
            }
            Some(FunctionInputSignature::HypotheticalSetArguments) => {
                self.hypothetical_set_arguments(function, metadata, frame)
            }
            None => {
                self.aggregated_string_inputs(metadata, function.args.len(), frame)?;
                self.aggregate_output(metadata, frame)
            }
        }
    }

    fn regexp_replace_oids(&self, arity: usize, frame: &Frame<'_>) -> &'static [i32] {
        match arity {
            3 => &[25, 25, 25],
            4 if matches!(self.summaries.values[frame.start + 3].oid, 21 | 23) => &[25, 25, 25, 23],
            4 => &[25, 25, 25, 25],
            5 => &[25, 25, 25, 23, 23],
            6 => &[25, 25, 25, 23, 23, 25],
            _ => &[],
        }
    }

    fn any_element_output(
        &mut self,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let input = self.any_element_input(frame)?;
        Ok(metadata
            .and_then(|metadata| metadata.return_type.fixed_type())
            .map_or(input, |kind| Summary::known(oid(&kind))))
    }

    fn any_element_input(&mut self, frame: &Frame<'_>) -> Result<Summary, ParameterAdmissionError> {
        let summary = self.summaries.values[frame.start];
        if matches!(summary.oid, 0 | 705) {
            self.occurrences.polymorphic_unknown_input()?;
            return Ok(Summary::unqualified());
        }
        Ok(Summary::known(summary.oid))
    }

    fn ordered_set_order_key(&self, function: &ast::FunctionCall, frame: &Frame<'_>) -> Summary {
        let Some(order) = function.order_by.first() else {
            return Summary::unqualified();
        };
        let Some(oid) = self.ordered_set_order_key_oid(&order.expr, frame) else {
            return Summary::unqualified();
        };
        if oid == 0 || oid == 705 {
            Summary::unqualified()
        } else {
            Summary::known(oid)
        }
    }

    fn hypothetical_set_arguments(
        &mut self,
        function: &ast::FunctionCall,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        if function.args.len() == function.order_by.len() {
            for (index, order) in function.order_by.iter().enumerate() {
                check_controls(self.controls)?;
                let Some(oid) = self.ordered_set_order_key_oid(&order.expr, frame) else {
                    continue;
                };
                if oid == 0 || oid == 705 {
                    continue;
                }
                let Some(direct) = self.summaries.values.get_mut(frame.start + index) else {
                    continue;
                };
                self.occurrences.coerce(direct, oid, true)?;
            }
        }
        Ok(match metadata.map(|metadata| metadata.return_type) {
            Some(functions::FunctionReturnType::BigInt) => Summary::known(20),
            Some(functions::FunctionReturnType::Float) => Summary::known(701),
            _ => Summary::unqualified(),
        })
    }

    fn ordered_set_order_key_oid(&self, expression: &ast::Expr, frame: &Frame<'_>) -> Option<i32> {
        let context = self.contexts.values.get(frame.context)?;
        crate::sql::binder::known_expr_type(expression, &context.fields)
            .map(|data_type| oid(&data_type))
    }

    fn catalog_arity(
        &mut self,
        function: &ast::FunctionCall,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if let Some(metadata) = functions::function(&function.name).filter(|metadata| {
            functions::is_runtime_helper(metadata.id)
                || functions::is_bytea_function(metadata.id)
                || matches!(
                    metadata.id,
                    functions::FunctionId::PgSizeBytes
                        | functions::FunctionId::PgSizePretty
                        | functions::FunctionId::PgCharToEncoding
                )
        }) {
            if !metadata.arity.matches(function.args.len()) {
                self.occurrences
                    .undefined_function(metadata.name, function.args.len(), None)?;
                return Ok(Some(Summary::unqualified()));
            }
        }
        Ok(None)
    }

    fn catalog_input(
        &mut self,
        function: &ast::FunctionCall,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if let Some((metadata, target)) =
            metadata.and_then(|m| functions::catalog_oid_input(m.id).map(|kind| (m, kind)))
        {
            let argument = &mut self.summaries.values[frame.start];
            if matches!(argument.oid, 0 | 705) {
                self.occurrences.coerce(
                    argument,
                    i32::try_from(target.type_oid()).expect("built-in OID"),
                    false,
                )?;
            } else if argument.qualified
                && crate::sql::binder::parameter_data_type_for_oid(argument.oid)
                    .is_some_and(|kind| !crate::sql::binder::oid_arguments::accepts(&kind, target))
            {
                self.occurrences
                    .undefined_function(metadata.name, 1, Some(argument.oid))?;
            }
            let result = if target == crate::types::ObjectIdKind::RegClass {
                16
            } else {
                25
            };
            return Ok(Some(Summary::known(result)));
        }
        if metadata.is_some_and(|value| {
            matches!(
                value.id,
                functions::FunctionId::PgColumnCompression | functions::FunctionId::PgColumnSize
            )
        }) {
            if let Some(ast::Expr::Param(slot)) = function.args.first() {
                if matches!(self.summaries.values[frame.start].oid, 0 | 705) {
                    self.occurrences.unresolved_parameter(*slot)?;
                    return Ok(Some(Summary::unqualified()));
                }
                if metadata.is_some_and(|value| value.id == functions::FunctionId::PgColumnSize) {
                    self.occurrences.pending_datum_input()?;
                    return Ok(Some(Summary::unqualified()));
                }
            }
        }
        if metadata.is_some_and(|value| value.id == functions::FunctionId::PgCharToEncoding)
            && matches!(function.args.first(), Some(ast::Expr::Param(_)))
            && matches!(self.summaries.values[frame.start].oid, 0 | 705)
        {
            // Native inference chooses NAME (OID19), whose carrier is pending.
            // Do not advertise TEXT as a substitute parameter identity.
            self.occurrences.pending_name_input()?;
            return Ok(Some(Summary::unqualified()));
        }
        if let Some(metadata) =
            metadata.filter(|value| value.id == functions::FunctionId::PgSizePretty)
        {
            let argument = self.summaries.values[frame.start];
            if argument.oid == 705 || argument.oid == 0 {
                self.occurrences.ambiguous_function(metadata.name)?;
                return Ok(Some(Summary::unqualified()));
            }
            // The NUMERIC overload awaits its actual runtime carrier. Do not
            // coerce that accepted native signature into an integer overload.
            if argument.oid == 1700 {
                self.occurrences
                    .unqualify_since(frame.occurrence_start, self.controls)?;
                return Ok(Some(declared_output(Some(metadata))));
            }
        }
        Ok(None)
    }

    fn qualified_input_signature(
        &self,
        function: &ast::FunctionCall,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Option<FunctionInputSignature> {
        if function
            .name
            .rsplit('.')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("substring"))
            && metadata.is_some()
            && function.args.len() >= 2
            && !self.summaries.values[frame.start + 1..]
                .iter()
                .any(|summary| {
                    matches!(summary.oid, 21 | 23)
                        || summary.oid == 20 && self.occurrences.embedded_int4_carrier(*summary)
                })
        {
            Some(FunctionInputSignature::Positional(&[25, 25, 25]))
        } else if let Some(functions::FunctionId::Math(math)) = metadata.map(|metadata| metadata.id)
        {
            functions::math::input_oids(math, function.args.len())
                .map(FunctionInputSignature::Positional)
        } else {
            metadata.and_then(|metadata| functions::input_signature(metadata.id))
        }
    }

    fn positional_function(
        &mut self,
        function: &ast::FunctionCall,
        metadata: &functions::ScalarFunction,
        oids: impl IntoIterator<Item = i32>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        if metadata.id == functions::FunctionId::Power && function.args.len() == 2 {
            return self.power_inputs(frame, "power");
        }
        if let Some(summary) = self.bytea_overload(function, metadata, frame)? {
            return Ok(summary);
        }
        for (summary, oid) in self.summaries.values[frame.start..].iter_mut().zip(oids) {
            check_controls(self.controls)?;
            let accepted = match oid {
                17 => matches!(summary.oid, 0 | 17 | 705),
                // `name` has an implicit cast to `text`, as in PostgreSQL.
                25 => matches!(summary.oid, 0 | 19 | 25 | 1042 | 1043 | 705),
                20 => matches!(summary.oid, 0 | 20 | 21 | 23 | 705),
                701 => matches!(summary.oid, 0 | 20 | 21 | 23 | 700 | 701 | 705 | 1700),
                // Float arguments reach the binder, which names the full
                // undefined `numeric` overload signature.
                1700 => matches!(summary.oid, 0 | 20 | 21 | 23 | 700 | 701 | 705 | 1700),
                // The binder names the full undefined overload signature for
                // a non-INT4 `round`/`trunc` scale.
                23 if matches!(
                    metadata.id,
                    functions::FunctionId::Math(
                        functions::math::MathFunction::Round | functions::math::MathFunction::Trunc
                    )
                ) && matches!(summary.oid, 20 | 701 | 1700) =>
                {
                    true
                }
                23 => {
                    matches!(summary.oid, 0 | 21 | 23 | 705)
                        || summary.oid == 20 && self.occurrences.embedded_int4_carrier(*summary)
                }
                expected => matches!(summary.oid, 0 | 705) || summary.oid == expected,
            };
            if !accepted && summary.qualified {
                self.occurrences.undefined_function(
                    metadata.name,
                    function.args.len(),
                    Some(summary.oid),
                )?;
            }
            self.occurrences.coerce(summary, oid, true)?;
        }
        if let functions::FunctionId::Math(math) = metadata.id {
            let arguments = self.summaries.values[frame.start..]
                .iter()
                .take(function.args.len())
                .map(|summary| {
                    u32::try_from(summary.oid)
                        .ok()
                        .and_then(crate::types::builtin::parameter_builtin_for_oid)
                        .map_or(DataType::Null, |metadata| metadata.kind.data_type())
                })
                .collect::<Vec<_>>();
            let result = functions::math::result_type(math, &arguments);
            return Ok(Summary::known(
                i32::try_from(result.type_oid()).unwrap_or_default(),
            ));
        }
        if metadata.id == functions::FunctionId::Json(functions::json::JsonFunction::VariadicArray)
        {
            return Ok(Summary::known(1009));
        }
        if let Some(kind) = functions::catalog::result_type(metadata.id) {
            return Ok(Summary::known(oid(&kind)));
        }
        Ok(Summary::known(match metadata.return_type {
            functions::FunctionReturnType::Float => 701,
            functions::FunctionReturnType::Int => 23,
            functions::FunctionReturnType::IntArray => 1007,
            functions::FunctionReturnType::BigInt => 20,
            functions::FunctionReturnType::Boolean => 16,
            functions::FunctionReturnType::Json => 114,
            functions::FunctionReturnType::Jsonb => 3802,
            functions::FunctionReturnType::Bytea => 17,
            _ => 25,
        }))
    }

    fn window_output_summary(
        &mut self,
        window: &ast::WindowFunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let name = window.name.to_ascii_lowercase();
        let local = name.rsplit('.').next().unwrap_or(name.as_str());
        let oid = match local {
            "row_number" | "rank" | "dense_rank" | "count" | "ntile" => 20,
            "percent_rank" | "cume_dist" => 701,
            "lag" | "lead" | "first_value" | "last_value" | "nth_value" => self
                .summaries
                .values
                .get(frame.start)
                .copied()
                .map_or_else(Summary::unqualified, |summary| Summary::known(summary.oid))
                .oid,
            _ => {
                if let Some(metadata) =
                    functions::aggregate_window_function(window.name.as_str())
                {
                    return self.aggregate_output(Some(metadata), frame);
                }
                self.summaries
                    .values
                    .get(frame.start)
                    .copied()
                    .unwrap_or_else(Summary::unqualified)
                    .oid
            }
        };
        Ok(Summary::known(oid))
    }

    fn aggregate_output(
        &mut self,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let Some(metadata) = metadata.filter(|metadata| metadata.is_aggregate) else {
            self.occurrences
                .unqualify_since(frame.occurrence_start, self.controls)?;
            return Ok(declared_output(metadata));
        };
        let first = self.summaries.values.get(frame.start).copied();
        let output = match metadata.id {
            functions::FunctionId::Count | functions::FunctionId::Grouping => Some(20),
            functions::FunctionId::BoolAnd | functions::FunctionId::BoolOr => Some(16),
            functions::FunctionId::Min | functions::FunctionId::Max => first.map(|summary| summary.oid),
            functions::FunctionId::Sum => first.and_then(|summary| {
                let data_type = u32::try_from(summary.oid)
                    .ok()
                    .and_then(crate::types::builtin::parameter_builtin_for_oid)
                    .map(|builtin| builtin.kind.data_type());
                data_type.map(|data_type| {
                    match data_type {
                        DataType::SmallInt | DataType::Int => 20,
                        DataType::BigInt | DataType::Extended(crate::types::extended::ExtendedType::Numeric(_)) => 1700,
                        DataType::Float => 701,
                        DataType::Extended(crate::types::extended::ExtendedType::Real) => 700,
                        _ => summary.oid,
                    }
                })
            }),
            functions::FunctionId::Avg => first.and_then(|summary| {
                let data_type = u32::try_from(summary.oid)
                    .ok()
                    .and_then(crate::types::builtin::parameter_builtin_for_oid)
                    .map(|builtin| builtin.kind.data_type());
                data_type.map(|data_type| match data_type {
                    DataType::SmallInt
                    | DataType::Int
                    | DataType::BigInt
                    | DataType::Extended(crate::types::extended::ExtendedType::Numeric(_)) => 1700,
                    _ => 701,
                })
            }),
            _ => metadata
                .return_type
                .fixed_type()
                .and_then(|kind| i32::try_from(kind.type_oid()).ok()),
        };
        if let Some(oid) = output {
            Ok(Summary::known(oid))
        } else {
            self.occurrences
                .unqualify_since(frame.occurrence_start, self.controls)?;
            Ok(Summary::unqualified())
        }
    }

    fn validate_aggregate_inputs(
        &mut self,
        function: &ast::FunctionCall,
        metadata: &functions::ScalarFunction,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        for summary in &self.summaries.values[frame.start..] {
            if summary.oid == 0 || summary.oid == 705 {
                continue;
            }
            let Some(data_type) = u32::try_from(summary.oid)
                .ok()
                .and_then(crate::types::builtin::parameter_builtin_for_oid)
                .map(|metadata| metadata.kind.data_type())
            else {
                continue;
            };
            if !functions::aggregate_accepts_input(metadata.id, &data_type) {
                self.occurrences.undefined_function(
                    metadata.name,
                    function.args.len(),
                    Some(summary.oid),
                )?;
            }
            if function.is_distinct() && !functions::has_distinct_equality(&data_type) {
                self.occurrences.missing_equality(summary.oid)?;
            }
        }
        Ok(())
    }

    fn common_function_parent(&self) -> Result<bool, ParameterAdmissionError> {
        let mut common_parent = false;
        for frame in self.frames.values.iter().rev() {
            check_controls(self.controls)?;
            match frame.node {
                super::Node::Expr(ast::Expr::Function(_)) => continue,
                super::Node::Function(function) => {
                    common_parent = functions::function(&function.name).is_some_and(|metadata| {
                        matches!(
                            functions::input_signature(metadata.id),
                            Some(FunctionInputSignature::CommonArguments)
                        )
                    });
                }
                _ => {}
            }
            break;
        }
        Ok(common_parent)
    }

    fn declared_function_summary(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let occurrences = &mut self.occurrences;
        let summaries = &mut self.summaries.values[frame.start..];
        self.catalog
            .with_function_signature(
                &function.name,
                self.scope,
                Some(self.controls),
                |signature| {
                    let Some((arguments, result)) = signature else {
                        return Ok(None);
                    };
                    if functions::has_distinct_builtin_arity(
                        &function.name,
                        function.args.len(),
                        arguments.len(),
                    ) {
                        return Ok(None);
                    }
                    if let Some(cast) = functions::primitive_casts::candidate(function) {
                        if arguments.len() == 1 && summaries.len() == 1 {
                            let source = summaries[0].oid;
                            if !matches!(source, 0 | 705) && source != oid(&arguments[0].data_type)
                            {
                                return Ok(None);
                            }
                            if matches!(source, 0 | 705)
                                && cast.data_type != DataType::Uuid
                                && !matches!(
                                    arguments[0].data_type,
                                    DataType::Text
                                        | DataType::Varchar { .. }
                                        | DataType::Char { .. }
                                )
                            {
                                occurrences.pending_type_function_input()?;
                                return Ok(Some(Summary::unqualified()));
                            }
                        }
                    }
                    let mut qualified = arguments.len() == summaries.len();
                    for argument in arguments {
                        check_controls(self.controls)?;
                        qualified &= primitive(&argument.data_type);
                    }
                    if qualified {
                        for (summary, argument) in summaries.iter_mut().zip(arguments) {
                            check_controls(self.controls)?;
                            occurrences.coerce(summary, oid(&argument.data_type), true)?;
                        }
                    }
                    Ok(Some(if qualified && primitive(result) {
                        Summary::known(oid(result))
                    } else {
                        Summary::unqualified()
                    }))
                },
            )
            .map_err(admission_error)?
    }

    fn reject_nonaggregate_modifier(
        function: &ast::FunctionCall,
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<(), ParameterAdmissionError> {
        let modifier = if function.is_distinct() {
            Some("DISTINCT")
        } else if !function.order_by.is_empty() {
            Some("ORDER BY")
        } else if function.filter.is_some() {
            Some("FILTER")
        } else {
            None
        };
        if let Some(modifier) = modifier {
            return Err(super::super::admission::admit_nonaggregate_modifier(
                &function.name,
                modifier,
                controls,
            )?);
        }
        Ok(())
    }

    pub(super) fn invalid_boolean_function_literals(
        &self,
        function: &ast::FunctionCall,
        summary: Summary,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        if summary.oid != 16
            || !functions::function(&function.name).is_some_and(|metadata| {
                matches!(
                    functions::input_signature(metadata.id),
                    Some(FunctionInputSignature::CommonArguments)
                )
            })
        {
            return Ok(());
        }
        for (argument, argument_summary) in function
            .args
            .iter()
            .zip(&self.summaries.values[frame.start..])
        {
            check_controls(self.controls)?;
            if argument_summary.oid == 705 {
                if let ast::Expr::StringLiteral(input) = argument {
                    self.occurrences
                        .invalid_boolean_literal(input, self.controls)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn values_columns(
        &mut self,
        rows: &[Vec<ast::Expr>],
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        let width = rows.first().map_or(0, Vec::len);
        // Transform every row before selecting common column types. In
        // particular, repeated unknown parameters retain their creation OID
        // until column coercion reports a conflicting demand as 42P08.
        for column in 0..width {
            let mut result = Summary::literal();
            for row in 0..rows.len() {
                check_controls(self.controls)?;
                let summary = self.summaries.values[frame.start + row * width + column];
                if !summary.qualified {
                    result = Summary::unqualified();
                    break;
                }
                let next = if matches!(result.oid, 25 | 1042 | 1043)
                    && matches!(summary.oid, 25 | 1042 | 1043)
                {
                    Some(result.oid)
                } else {
                    common(result, summary)
                };
                let Some(next) = next else {
                    self.occurrences.values_types(result.oid, summary.oid)?;
                    result = Summary::unqualified();
                    break;
                };
                result = Summary::known(next);
            }
            if !result.qualified {
                continue;
            }
            if matches!(result.oid, 0 | 705) {
                result = Summary::known(25);
            }
            for row in 0..rows.len() {
                check_controls(self.controls)?;
                let summary = &mut self.summaries.values[frame.start + row * width + column];
                self.occurrences.coerce(summary, result.oid, true)?;
            }
        }
        Ok(())
    }

    fn common_function(&mut self, frame: &Frame<'_>) -> Result<Summary, ParameterAdmissionError> {
        let mut result = Summary::literal();
        for summary in &self.summaries.values[frame.start..] {
            check_controls(self.controls)?;
            if !summary.qualified {
                self.occurrences
                    .unqualify_since(frame.occurrence_start, self.controls)?;
                return Ok(Summary::unqualified());
            }
            let qualified = result.qualified && summary.qualified;
            let Some(next) = common(result, *summary) else {
                self.occurrences
                    .unqualify_since(frame.occurrence_start, self.controls)?;
                return Ok(Summary::unqualified());
            };
            result = Summary::known(next);
            result.qualified |= qualified;
        }
        if result.oid == 705 || result.oid == 0 {
            result = Summary::known(25);
        }
        for summary in &mut self.summaries.values[frame.start..] {
            check_controls(self.controls)?;
            self.occurrences.coerce(summary, result.oid, true)?;
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "fold_functions_tests.rs"]
mod tests;

fn primitive(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Null
            | DataType::Boolean
            | DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
    )
}

fn admission_error(error: CassieError) -> ParameterAdmissionError {
    match error {
        CassieError::QueryCanceled => ParameterAdmissionError::Canceled,
        CassieError::DeadlineExceeded | CassieError::RestDeadlineExceeded => {
            ParameterAdmissionError::Deadline
        }
        CassieError::ResourceLimit(message) => ParameterAdmissionError::Memory(message),
        other => ParameterAdmissionError::Memory(other.to_string()),
    }
}
