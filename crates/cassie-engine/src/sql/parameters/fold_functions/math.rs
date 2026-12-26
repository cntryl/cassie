//! Numeric overloads whose input types depend on the other arguments.

use super::{check_controls, oid, Fold, Frame, ParameterAdmissionError, Summary};
use crate::sql::functions::{self, FunctionId, MathFunction};
use crate::sql::parameters::diagnostics::ArgumentTypes;
use crate::types::DataType;

impl Fold<'_, '_> {
    pub(super) fn numeric_inputs(
        &mut self,
        metadata: &functions::ScalarFunction,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let numeric = matches!(
            metadata.id,
            FunctionId::Abs
                | FunctionId::Math(MathFunction::Mod | MathFunction::Gcd | MathFunction::Lcm)
        );
        if numeric {
            for input in &self.summaries.values[frame.start..] {
                if input.qualified && matches!(input.oid, 25 | 1042 | 1043) {
                    let arguments = ArgumentTypes::new(&self.summaries.values[frame.start..]);
                    self.occurrences.undefined_call(metadata.name, arguments)?;
                }
            }
        }
        if metadata.id == FunctionId::Abs {
            let input = &mut self.summaries.values[frame.start];
            self.occurrences.coerce(input, 701, true)?;
            return Ok(Some(Summary::known(input.oid)));
        }
        let FunctionId::Math(math @ (MathFunction::Mod | MathFunction::Gcd | MathFunction::Lcm)) =
            metadata.id
        else {
            return Ok(None);
        };
        let inputs = &mut self.summaries.values[frame.start..];
        if let Some(target) = inputs
            .iter()
            .find_map(|input| matches!(input.oid, 20 | 21 | 23 | 1700).then_some(input.oid))
        {
            for input in inputs {
                check_controls(self.controls)?;
                self.occurrences.coerce(input, target, true)?;
            }
        } else if inputs.iter().all(|input| input.oid == 705) {
            self.occurrences.ambiguous_function(metadata.name)?;
        }
        Ok(Some(self.math_output(math, frame)))
    }

    pub(super) fn math_output(&self, math: MathFunction, frame: &Frame<'_>) -> Summary {
        let arguments = self.summaries.values[frame.start..]
            .iter()
            .map(|summary| {
                crate::sql::binder::parameter_data_type_for_oid(summary.oid)
                    .unwrap_or(DataType::Null)
            })
            .collect::<Vec<_>>();
        Summary::known(oid(&functions::math::result_type(math, &arguments)))
    }
}
