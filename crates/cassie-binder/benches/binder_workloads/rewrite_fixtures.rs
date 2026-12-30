use std::collections::HashSet;

use cassie_binder::aliases::{rewrite_expression, AliasResolutionError, Namespace};
use cassie_binder::ast::{
    BinaryOp, Expr, FunctionCall, RowComparison, RowComparisonOp, NAMED_ROW_FUNCTION,
};
use cassie_binder::parser::parse_statement;

use super::namespace_fixtures::{namespace, wide_namespace};

const PROJECTION_SLOT: &str = "__projected_0";

pub struct RewriteFixture {
    namespaces: Vec<Namespace>,
    single: bool,
    outer: HashSet<String>,
    cases: [(Expr, Result<Expr, AliasResolutionError>, usize); 4],
}

impl RewriteFixture {
    pub fn new(scale: &str) -> Self {
        match scale {
            "mixed-join" => Self::mixed_join(),
            "wide-join" => Self::wide_join(),
            "correlated" => Self::correlated(),
            "reject" => Self::reject(),
            _ => panic!("unexpected rewrite scale {scale}"),
        }
    }

    fn join_namespaces() -> Vec<Namespace> {
        vec![
            namespace(
                "l",
                "left_row",
                &[("key", "left_key"), ("label", "caption")],
                false,
            ),
            namespace(
                "r",
                "right_row",
                &[("key", "right_key"), ("rank", "score")],
                false,
            ),
        ]
    }

    fn mixed_join() -> Self {
        Self {
            namespaces: Self::join_namespaces(),
            single: false,
            outer: HashSet::new(),
            cases: [
                success(
                    pair("l.key", BinaryOp::Eq, "r.key"),
                    pair("left_row.left_key", BinaryOp::Eq, "right_row.right_key"),
                ),
                success(
                    call("coalesce", [column("label"), column(PROJECTION_SLOT)]),
                    call(
                        "coalesce",
                        [column("left_row.caption"), column(PROJECTION_SLOT)],
                    ),
                ),
                success(
                    pair("l", BinaryOp::IsNotDistinctFrom, "r"),
                    binary(
                        named_row([("key", "left_row.left_key"), ("label", "left_row.caption")]),
                        BinaryOp::IsNotDistinctFrom,
                        named_row([("key", "right_row.right_key"), ("rank", "right_row.score")]),
                    ),
                ),
                success(
                    call("row", [column("l"), column("r.rank")]),
                    call(
                        "row",
                        [
                            named_row([
                                ("key", "left_row.left_key"),
                                ("label", "left_row.caption"),
                            ]),
                            column("right_row.score"),
                        ],
                    ),
                ),
            ],
        }
    }

    fn wide_join() -> Self {
        let namespaces = vec![
            wide_namespace("l", "left_row", "x", 64),
            wide_namespace("r", "right_row", "y", 64),
        ];
        let range = |carrier: &str| {
            (0..64)
                .map(|i| format!("{carrier}.field_{i}"))
                .collect::<Vec<_>>()
        };
        let left = range("left_row");
        let right = range("right_row");
        let expected = row_comparison(
            left.iter().map(String::as_str),
            right.iter().map(String::as_str),
        );
        Self {
            namespaces,
            single: false,
            outer: HashSet::new(),
            cases: [
                success(
                    pair("l", BinaryOp::IsNotDistinctFrom, "r"),
                    binary(
                        named_row(
                            left.iter()
                                .enumerate()
                                .map(|(i, value)| (format!("x_{i}"), value)),
                        ),
                        BinaryOp::IsNotDistinctFrom,
                        named_row(
                            right
                                .iter()
                                .enumerate()
                                .map(|(i, value)| (format!("y_{i}"), value)),
                        ),
                    ),
                ),
                success(row_comparison(["l.*"], ["r.*"]), expected),
                success(
                    pair("x_63", BinaryOp::Gt, "r.y_0"),
                    pair("left_row.field_63", BinaryOp::Gt, "right_row.field_0"),
                ),
                success(
                    call(
                        "row",
                        ["l.x_0", "y_63", PROJECTION_SLOT, "r.y_31"].map(column),
                    ),
                    call(
                        "row",
                        [
                            "left_row.field_0",
                            "right_row.field_63",
                            PROJECTION_SLOT,
                            "right_row.field_31",
                        ]
                        .map(column),
                    ),
                ),
            ],
        }
    }

    fn correlated() -> Self {
        let mut local = namespace(
            "l",
            "left_row",
            &[("key", "left_key"), ("label", "caption")],
            false,
        );
        local.hidden.push("old".to_owned());
        Self {
            namespaces: vec![local],
            single: true,
            outer: ["remote.key", "old.key", "left_key"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            cases: [
                success(
                    pair("l.key", BinaryOp::Eq, "remote.key"),
                    pair("left_key", BinaryOp::Eq, "remote.key"),
                ),
                success(
                    call(
                        "row",
                        ["key", "left_key", "old.key", PROJECTION_SLOT].map(column),
                    ),
                    call(
                        "row",
                        ["left_key", "left_key", "old.key", PROJECTION_SLOT].map(column),
                    ),
                ),
                (
                    call("coalesce", [exists("SELECT 1", false), column("l.label")]),
                    Ok(call(
                        "coalesce",
                        [exists("SELECT 1", true), column("caption")],
                    )),
                    1,
                ),
                (
                    call(
                        "row",
                        [exists("SELECT 1", false), exists("SELECT 2", false)],
                    ),
                    Ok(call(
                        "row",
                        [exists("SELECT 1", true), exists("SELECT 2", true)],
                    )),
                    2,
                ),
            ],
        }
    }

    fn reject() -> Self {
        Self {
            namespaces: Self::join_namespaces(),
            single: false,
            outer: HashSet::new(),
            cases: [
                (
                    call("coalesce", [column("key"), column("r.rank")]),
                    Err(AliasResolutionError::AmbiguousColumn("key".to_owned())),
                    0,
                ),
                (
                    pair("l.missing", BinaryOp::Eq, "r.key"),
                    Err(AliasResolutionError::UndefinedColumn(
                        "l.missing".to_owned(),
                    )),
                    0,
                ),
                (
                    row_comparison(["missing.*"], ["r.*"]),
                    Err(AliasResolutionError::Planner(
                        "unknown relation qualifier 'missing'".to_owned(),
                    )),
                    0,
                ),
                (
                    column("r."),
                    Err(AliasResolutionError::InvalidReference(
                        "invalid column reference 'r.'".to_owned(),
                    )),
                    0,
                ),
            ],
        }
    }

    pub fn scope_fields(&self) -> usize {
        self.namespaces
            .iter()
            .map(|namespace| namespace.fields.len())
            .sum()
    }

    pub fn inputs(&self) -> impl Iterator<Item = &Expr> {
        self.cases.iter().map(|(input, _, _)| input)
    }

    pub fn rewrite(&self, mut expression: Expr) -> (Result<Expr, AliasResolutionError>, usize) {
        let mut nested_calls = 0;
        let result = rewrite_expression(
            &mut expression,
            &self.namespaces,
            self.single,
            &self.outer,
            &|name| name == PROJECTION_SLOT,
            &mut |query, scope| {
                nested_calls += 1;
                assert_eq!(scope.len(), self.namespaces.len());
                query.raw_sql.push_str(" /* bound */");
                Ok(())
            },
            &std::convert::identity,
        );
        (result.map(|()| expression), nested_calls)
    }

    pub fn should_rewrite_exact_expressions_and_leave_queries_to_their_scope_owner(&self) {
        // Arrange
        for (input, expected, nested_calls) in &self.cases {
            // Act
            let (actual, calls) = self.rewrite(input.clone());
            // Assert
            assert_eq!(calls, *nested_calls);
            match (actual, expected) {
                (Ok(actual), Ok(expected)) => assert_eq!(
                    serde_json::to_value(actual).expect("serialized rewrite"),
                    serde_json::to_value(expected).expect("serialized expectation"),
                ),
                (Err(actual), Err(expected)) => assert_eq!(&actual, expected),
                (actual, expected) => panic!("result {actual:?} did not match {expected:?}"),
            }
        }
    }
}

fn success(input: Expr, expected: Expr) -> (Expr, Result<Expr, AliasResolutionError>, usize) {
    (input, Ok(expected), 0)
}

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn pair(left: &str, op: BinaryOp, right: &str) -> Expr {
    binary(column(left), op, column(right))
}

fn binary(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn named_row<N, C>(fields: impl IntoIterator<Item = (N, C)>) -> Expr
where
    N: Into<String>,
    C: AsRef<str>,
{
    call(
        NAMED_ROW_FUNCTION,
        fields
            .into_iter()
            .flat_map(|(name, value)| [Expr::StringLiteral(name.into()), column(value.as_ref())]),
    )
}

fn call(name: &str, args: impl IntoIterator<Item = Expr>) -> Expr {
    Expr::Function(Box::new(FunctionCall {
        name: name.to_owned(),
        args: args.into_iter().collect(),
        ..FunctionCall::default()
    }))
}

fn row_comparison<'a>(
    left: impl IntoIterator<Item = &'a str>,
    right: impl IntoIterator<Item = &'a str>,
) -> Expr {
    Expr::RowCompare(Box::new(RowComparison {
        left: left.into_iter().map(column).collect(),
        op: RowComparisonOp::IsNotDistinctFrom,
        right: right.into_iter().map(column).collect(),
    }))
}

fn exists(sql: &str, bound: bool) -> Expr {
    let mut query = parse_statement(sql).expect("nested query parses");
    if bound {
        query.raw_sql.push_str(" /* bound */");
    }
    Expr::Exists(Box::new(query))
}
