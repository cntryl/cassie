use super::PredicateResult;

pub(in crate::executor) fn bool_to_predicate(value: bool) -> PredicateResult {
    if value {
        PredicateResult::True
    } else {
        PredicateResult::False
    }
}
