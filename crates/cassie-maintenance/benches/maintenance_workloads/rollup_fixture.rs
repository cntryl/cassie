use cassie_catalog::catalog::{RollupAggregateMeta, RollupDefinition, RollupMeta};
use cassie_core::types::DataType;

pub const AGGREGATES: [(&str, &str, &str); 4] = [
    ("n", "count", "count(*)"),
    ("total", "sum", "sum(amount)"),
    ("low", "min", "min(amount)"),
    ("high", "max", "max(amount)"),
];

pub fn rollup() -> RollupMeta {
    RollupMeta::new(RollupDefinition {
        name: "daily".to_owned(),
        source_collection: "public.activity".to_owned(),
        timestamp_field: "at".to_owned(),
        bucket_width: "1 day".to_owned(),
        origin: None,
        bucket_expr: "bucket".to_owned(),
        group_keys: vec!["partition".to_owned()],
        aggregates: AGGREGATES
            .map(|(alias, function, expression)| RollupAggregateMeta {
                alias: alias.to_owned(),
                function: function.to_owned(),
                expression: expression.to_owned(),
                data_type: DataType::BigInt,
            })
            .into(),
        filter_expr: None,
    })
}
