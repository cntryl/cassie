use super::{array_of, of, Use};
use crate::sql::ast::Expr;
use crate::types::extended::ExtendedType;
use crate::types::DataType;

const fn varchar(length: Option<u32>) -> DataType {
    DataType::Varchar { length }
}

const fn character(length: Option<u32>) -> DataType {
    DataType::Char { length }
}

const fn timestamp(precision: Option<u8>) -> DataType {
    DataType::Extended(ExtendedType::Timestamp { precision })
}

/// The common type of columns of the types `kinds`, beside a literal when
/// `has_literal` is set.
fn common(kinds: &[DataType], has_literal: bool, usage: Use) -> Option<DataType> {
    let mut elements = (0..kinds.len())
        .map(|index| Expr::Column(index.to_string()))
        .collect::<Vec<_>>();
    if has_literal {
        elements.push(Expr::StringLiteral("a long literal".into()));
    }
    of(&elements, usage, |element| match element {
        Expr::Column(name) => name
            .parse::<usize>()
            .map(|index| kinds[index].clone())
            .map_err(|error| error.to_string()),
        other => Err(format!("asked for the type of {other:?}")),
    })
    .expect("only columns are asked for")
}

#[test]
fn should_keep_the_length_that_all_elements_have() {
    // Arrange
    let same = [varchar(Some(3)), varchar(Some(3))];
    let nested = [array_of(varchar(Some(3)))];

    // Act
    let found = [
        common(&same, false, Use::Elements),
        common(&same, true, Use::Elements),
        common(&nested, true, Use::Elements),
    ];

    // Assert
    assert_eq!(
        found,
        [
            Some(varchar(Some(3))),
            Some(varchar(None)),
            Some(array_of(varchar(None))),
        ]
    );
}

#[test]
fn should_give_two_lengths_the_type_without_one() {
    // Arrange
    let bit = |length| DataType::Extended(ExtendedType::Bit { length });
    let varbit = |length| DataType::Extended(ExtendedType::VarBit { length });
    let network = DataType::Extended;
    let pairs = [
        [timestamp(Some(3)), DataType::Timestamp],
        [bit(Some(3)), bit(Some(4))],
        [bit(Some(3)), varbit(Some(9))],
        [varbit(Some(9)), bit(Some(3))],
        [network(ExtendedType::Cidr), network(ExtendedType::Inet)],
        [DataType::Boolean, DataType::Int],
    ];

    // Act
    let found = pairs.map(|pair| common(&pair, false, Use::Elements));

    // Assert
    assert_eq!(
        found,
        [
            Some(DataType::Timestamp),
            Some(bit(None)),
            Some(bit(None)),
            Some(varbit(None)),
            Some(network(ExtendedType::Inet)),
            None,
        ]
    );
}

#[test]
fn should_keep_the_blanks_of_a_char_value_only_in_an_array_that_is_written() {
    // Arrange
    let first = [character(Some(5)), DataType::Text];
    let last = [DataType::Text, character(Some(5))];

    // Act
    let read = common(&first, false, Use::Elements);
    let written = [
        common(&first, false, Use::Text),
        common(&last, false, Use::Text),
    ];

    // Assert
    assert_eq!(read, Some(DataType::Text));
    assert_eq!(written, [Some(character(None)), Some(DataType::Text)]);
}

#[test]
fn should_keep_the_length_of_char_or_bit_beside_a_value_that_fits() {
    // Arrange
    let bit = |length| DataType::Extended(ExtendedType::Bit { length });
    let literal = |text: &str| Expr::StringLiteral(text.into());
    let type_with = |kind: DataType, other: Expr| {
        let elements = [Expr::Column("c".into()), other];
        of(&elements, Use::Elements, |_| Ok::<_, String>(kind.clone())).expect("a known type")
    };

    // Act
    let kept = [
        type_with(character(Some(3)), Expr::Null),
        type_with(character(Some(3)), literal("abc")),
        type_with(bit(Some(4)), Expr::Null),
        type_with(bit(Some(4)), literal("0101")),
        type_with(array_of(character(Some(3))), Expr::Null),
    ];
    let dropped = [
        type_with(character(Some(3)), literal("a")),
        type_with(character(Some(3)), literal("abcd")),
        type_with(bit(Some(4)), literal("01")),
        type_with(varchar(Some(3)), Expr::Null),
    ];

    // Assert
    assert_eq!(
        kept,
        [
            Some(character(Some(3))),
            Some(character(Some(3))),
            Some(bit(Some(4))),
            Some(bit(Some(4))),
            Some(array_of(character(Some(3)))),
        ]
    );
    assert_eq!(
        dropped,
        [
            Some(character(None)),
            Some(character(None)),
            Some(bit(None)),
            Some(varchar(None)),
        ]
    );
}

#[test]
fn should_measure_the_elements_of_an_array_literal() {
    // Arrange
    let nested = array_of(character(Some(5)));
    let literals = [
        ("{abcde,fghij}", true),
        ("{abcde,NULL}", true),
        ("{x,y}", false),
        ("{abcde,x}", false),
        ("abcde", false),
    ];

    // Act
    let found = literals.map(|(literal, _)| {
        let elements = [
            Expr::Column("c".into()),
            Expr::StringLiteral(literal.into()),
        ];
        let common = of(&elements, Use::Elements, |_| {
            Ok::<_, String>(nested.clone())
        });
        (literal, common == Ok(Some(nested.clone())))
    });

    // Assert
    assert_eq!(found, literals);
}
