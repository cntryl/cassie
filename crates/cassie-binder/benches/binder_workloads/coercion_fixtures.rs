use cassie_binder::ast::{CastIdentity, Expr, FunctionCall};
use cassie_binder::conditional::{coerce_coalesce, coerce_function};
use cassie_core::types::{extended::ExtendedType, DataType};

const NUMERIC: DataType = DataType::Extended(ExtendedType::Numeric(None));

#[derive(Clone, Copy)]
enum Rebind {
    Conditional,
    Coalesce { domains_resolved: bool },
}

pub struct Coercion {
    apply: Rebind,
    fixture: FunctionCall,
    expected: FunctionCall,
    inferred: usize,
}

impl Coercion {
    fn new(
        apply: Rebind,
        name: &str,
        args: Vec<Expr>,
        expected: Vec<Expr>,
        inferred: usize,
    ) -> Self {
        Self {
            apply,
            fixture: function(name, args),
            expected: function(name, expected),
            inferred,
        }
    }

    pub fn coerce(&self) -> (FunctionCall, usize) {
        let mut output = self.fixture.clone();
        let mut calls = 0;
        let infer = |argument: &Expr| {
            calls += 1;
            match argument {
                Expr::IntegerLiteral(_) => Some(DataType::Int),
                Expr::NumberLiteral(_) => Some(DataType::Float),
                Expr::NumericLiteral(_) => Some(NUMERIC),
                Expr::BoolLiteral(_) => Some(DataType::Boolean),
                Expr::Null => Some(DataType::Null),
                _ => None,
            }
        };
        match self.apply {
            Rebind::Conditional => coerce_function(&mut output, infer),
            Rebind::Coalesce { domains_resolved } => {
                coerce_coalesce(&mut output, domains_resolved, infer);
            }
        }
        (output, calls)
    }

    pub fn should_coerce_exact_arguments_with_the_required_inference_calls(&self) {
        // Arrange
        let expected = serde_json::to_value(&self.expected).expect("expected function serializes");
        // Act
        let (actual, inference_calls) = self.coerce();
        // Assert
        assert_eq!(inference_calls, self.inferred);
        assert_eq!(
            serde_json::to_value(actual).expect("coerced function serializes"),
            expected
        );
    }
}

pub fn coercion_cases() -> [Coercion; 8] {
    let conditional = Rebind::Conditional;
    let coalesce = Rebind::Coalesce {
        domains_resolved: true,
    };
    let floating = vec![Expr::IntegerLiteral(3), Expr::NumberLiteral(2.5)];
    let incompatible = vec![Expr::IntegerLiteral(3), Expr::BoolLiteral(true), Expr::Null];
    let float_anchor = cast_to(
        Expr::Case {
            operand: None,
            branches: Vec::new(),
            else_expr: Some(Box::new(Expr::Null)),
        },
        DataType::Float,
    );
    let anchored = vec![floating[0].clone(), floating[1].clone(), float_anchor];
    let exact = vec![
        Expr::IntegerLiteral(1),
        Expr::NumericLiteral("2.250".to_owned()),
    ];
    [
        Coercion::new(
            conditional,
            "GREATEST",
            floating.clone(),
            floating.iter().cloned().map(float_wrap).collect(),
            2,
        ),
        Coercion::new(
            conditional,
            "least",
            incompatible.clone(),
            incompatible.clone(),
            3,
        ),
        Coercion::new(conditional, "abs", floating.clone(), floating.clone(), 0),
        Coercion::new(coalesce, "coalesce", floating.clone(), anchored.clone(), 2),
        Coercion::new(coalesce, "COALESCE", anchored.clone(), anchored, 0),
        Coercion::new(coalesce, "coalesce", incompatible.clone(), incompatible, 2),
        Coercion::new(
            coalesce,
            "coalesce",
            exact.clone(),
            vec![cast_to(exact[0].clone(), NUMERIC), exact[1].clone()],
            4,
        ),
        Coercion::new(
            Rebind::Coalesce {
                domains_resolved: false,
            },
            "coalesce",
            floating.clone(),
            floating,
            0,
        ),
    ]
}

fn function(name: &str, args: Vec<Expr>) -> FunctionCall {
    FunctionCall {
        name: name.to_owned(),
        args,
        ..FunctionCall::default()
    }
}

fn float_wrap(operand: Expr) -> Expr {
    cast_to(
        Expr::Case {
            operand: None,
            branches: Vec::new(),
            else_expr: Some(Box::new(operand)),
        },
        DataType::Float,
    )
}

fn cast_to(expr: Expr, data_type: DataType) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}
