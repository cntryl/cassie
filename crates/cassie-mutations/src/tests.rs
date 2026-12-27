use super::*;
use cassie_core::types::{DataType, Value};
use cassie_sql::ast::InsertConflictAction;
use std::collections::{HashMap, HashSet};

struct TestField {
    name: String,
    data_type: DataType,
}

#[test]
fn should_omit_always_generated_identity_for_user_override() {
    // Arrange
    let columns = vec!["id", "note"];
    let rows = vec![vec![1, 2]];

    // Act
    let result = apply_identity_policy(
        Some(InsertOverriding::User),
        columns,
        rows,
        |field| {
            if *field == "id" {
                Some(ColumnGeneration::Identity(IdentityGeneration::Always))
            } else {
                None
            }
        },
        |field| *field,
        |_| false,
    );

    // Assert
    assert_eq!(result, Ok((vec!["note"], vec![vec![2]])));
}

#[test]
fn should_distinguish_default_from_explicit_json_null_during_payload_building() {
    // Arrange
    let fields = vec![
        TestField {
            name: "defaulted".into(),
            data_type: DataType::Text,
        },
        TestField {
            name: "document".into(),
            data_type: DataType::Jsonb,
        },
        TestField {
            name: "label".into(),
            data_type: DataType::Text,
        },
    ];
    let cells = vec![
        InsertValue::Default,
        InsertValue::Value(Value::Null),
        InsertValue::UnknownLiteral(Value::String("plain text".into())),
    ];
    let mut converted_unknown_literal = false;
    let mut explicit_json_nulls = Vec::new();

    // Act
    let inputs = cells.iter().map(InsertValue::as_value).collect::<Vec<_>>();
    let payload = build_insert_payload(
        &fields,
        &cells,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |field, value, kind| {
            if kind == InsertValueKind::UnknownLiteral {
                converted_unknown_literal = true;
                assert_eq!(field.name, "label");
            }
            let json = match value {
                Value::Null => serde_json::Value::Null,
                Value::String(value) => serde_json::Value::String(value.clone()),
                _ => unreachable!("test input only has null and string values"),
            };
            Ok::<_, ()>(json)
        },
        |payload, null_fields| {
            explicit_json_nulls.extend(null_fields.iter().map(|field| (*field).to_owned()));
            let mut object = payload.as_object().cloned().expect("object payload");
            assert!(!object.contains_key("defaulted"));
            assert_eq!(object.get("document"), Some(&serde_json::Value::Null));
            object.insert("defaulted".into(), serde_json::json!("column default"));
            Ok::<_, ()>(serde_json::Value::Object(object))
        },
    )
    .expect("payload is valid");

    // Assert
    assert_eq!(
        inputs,
        [
            None,
            Some(&Value::Null),
            Some(&Value::String("plain text".into()))
        ]
    );
    assert_eq!(explicit_json_nulls, ["document"]);
    assert!(converted_unknown_literal);
    assert_eq!(payload["defaulted"], "column default");
    assert_eq!(payload["document"], serde_json::Value::Null);
    assert_eq!(payload["label"], "plain text");
}

#[test]
fn should_materialize_missing_excluded_columns_as_sql_null() {
    // Arrange
    let fields = vec![
        TestField {
            name: "present".into(),
            data_type: DataType::Text,
        },
        TestField {
            name: "missing".into(),
            data_type: DataType::Text,
        },
    ];
    let payload = serde_json::json!({"present": "proposal"});

    // Act
    let values = build_excluded_arguments(
        &payload,
        &fields,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |value, data_type| {
            assert_eq!(data_type, Some(&DataType::Text));
            match value {
                serde_json::Value::String(value) => Value::String(value.clone()),
                _ => Value::Null,
            }
        },
    );

    // Assert
    assert_eq!(
        values.get("excluded.present"),
        Some(&Value::String("proposal".into()))
    );
    assert_eq!(values.get("excluded.missing"), Some(&Value::Null));
}

#[test]
fn should_skip_unresolved_unique_conflict_for_untargeted_do_nothing() {
    // Arrange
    let action = InsertConflictAction::<()>::DoNothing;
    let affected = HashSet::new();

    // Act
    let decision = decide_insert_conflict(Some(&action), false, None, true, &affected);

    // Assert
    assert_eq!(decision, Ok(InsertConflictDecision::DoNothing));
}

#[test]
fn should_keep_targeted_do_nothing_unique_violation() {
    // Arrange
    let action = InsertConflictAction::<()>::DoNothing;
    let affected = HashSet::new();

    // Act
    let decision = decide_insert_conflict(Some(&action), true, None, true, &affected);

    // Assert
    assert_eq!(
        decision,
        Ok(InsertConflictDecision::PropagateUniqueViolation)
    );
}

#[test]
fn should_update_the_first_row_conflicting_with_a_do_update_insert() {
    // Arrange
    let action = InsertConflictAction::<()>::DoUpdate {
        assignments: Vec::new(),
        filter: None,
    };
    let affected = HashSet::new();

    // Act
    let decision = decide_insert_conflict(Some(&action), true, Some("row-1"), true, &affected);

    // Assert
    assert_eq!(decision, Ok(InsertConflictDecision::DoUpdate("row-1")));
}

#[test]
fn should_reject_updating_the_same_conflicting_row_twice() {
    // Arrange
    let action = InsertConflictAction::<()>::DoUpdate {
        assignments: Vec::new(),
        filter: None,
    };
    let affected = HashSet::from(["row-1".to_string()]);

    // Act
    let decision = decide_insert_conflict(Some(&action), true, Some("row-1"), false, &affected);

    // Assert
    assert_eq!(decision, Err(ConflictDecisionError::CardinalityViolation));
}

#[test]
fn should_preserve_callback_order_on_encoder_failure() {
    // Arrange
    let fields = [TestField {
        name: "doc".into(),
        data_type: DataType::Jsonb,
    }];
    let cells = [InsertValue::Value(Value::Null)];
    let trace = std::cell::RefCell::new(Vec::new());
    // Act
    let result = build_insert_payload(
        &fields,
        &cells,
        |field| {
            trace.borrow_mut().push("name");
            &field.name
        },
        |field| {
            trace.borrow_mut().push("type");
            &field.data_type
        },
        |_, _, _| {
            trace.borrow_mut().push("encode");
            Err("conversion")
        },
        |_, _| panic!("defaults cannot follow failed encoding"),
    );
    // Assert
    assert_eq!(result, Err("conversion"));
    assert_eq!(trace.into_inner(), ["type", "name", "name", "encode"]);
}

#[test]
fn should_treat_each_excluded_name_as_one_delimited_component() {
    // Arrange
    use cassie_sql::column_identifier::ColumnIdentifierPath;
    let fields = ["Missing.Name", "A\"B"].map(|name| TestField {
        name: name.to_owned(),
        data_type: DataType::Text,
    });
    let payload = serde_json::json!({"A\"B": "proposal"});
    let expected_key = |name| {
        format!(
            "excluded.{}",
            ColumnIdentifierPath::from_field_name(name).lookup_key()
        )
    };
    // Act
    let excluded = build_excluded_arguments(
        &payload,
        &fields,
        |field| &field.name,
        |field| &field.data_type,
        |_, _| Value::String("proposal".into()),
    );
    // Assert
    assert_eq!(excluded.len(), 2);
    assert_eq!(excluded[&expected_key("Missing.Name")], Value::Null);
    assert_eq!(
        excluded[&expected_key("A\"B")],
        Value::String("proposal".into())
    );
}

#[test]
fn should_skip_excluded_callbacks_for_non_object_payload() {
    // Arrange
    let payload = serde_json::json!([1, 2]);
    let fields = ["missing"];

    // Act
    let excluded = build_excluded_arguments(
        &payload,
        &fields,
        |_| panic!("non-object payload must not inspect a field name"),
        |_| panic!("non-object payload must not inspect a field type"),
        |_, _| panic!("non-object payload must not decode a value"),
    );

    // Assert
    assert_eq!(excluded, HashMap::new());
}

#[test]
fn should_materialize_unique_excluded_names_for_empty_object() {
    // Arrange
    let payload = serde_json::json!({});
    let fields = ["Missing.Name", "Missing.Name", "other"];

    // Act
    let excluded = build_excluded_arguments(
        &payload,
        &fields,
        |field| field,
        |_| panic!("absent payload field must not inspect a declared type"),
        |_, _| panic!("empty payload must not decode a value"),
    );

    // Assert
    assert_eq!(
        excluded,
        HashMap::from([
            ("excluded.\"Missing.Name\"".into(), Value::Null),
            ("excluded.other".into(), Value::Null),
        ])
    );
}

#[test]
fn should_preserve_excluded_callback_order() {
    #[derive(Debug, PartialEq)]
    enum Call {
        Name(usize),
        Type(usize),
        Decode(i64),
    }
    use Call::{Decode, Name, Type};

    // Arrange
    let payload = serde_json::json!({"known": 7, "unknown.key": 11});
    let fields = [
        (0, "Missing.Name", DataType::Text),
        (1, "known", DataType::BigInt),
        (2, "Missing.Name", DataType::Boolean),
        (3, "known", DataType::Text),
    ];
    let trace = std::cell::RefCell::new(Vec::new());

    // Act
    let excluded = build_excluded_arguments(
        &payload,
        &fields,
        |field| {
            trace.borrow_mut().push(Name(field.0));
            field.1
        },
        |field| {
            trace.borrow_mut().push(Type(field.0));
            &field.2
        },
        |value, declared| {
            let number = value.as_i64().expect("fixture contains only integers");
            trace.borrow_mut().push(Decode(number));
            match declared {
                Some(DataType::BigInt) => Value::Int64(number),
                None => Value::Json(value.clone()),
                _ => panic!("fixture must use the first exact field match"),
            }
        },
    );

    // Assert
    assert_eq!(
        trace.into_inner(),
        [
            Name(0),
            Name(0),
            Name(1),
            Name(2),
            Name(2),
            Name(3),
            Name(0),
            Name(1),
            Type(1),
            Decode(7),
            Name(0),
            Name(1),
            Name(2),
            Name(3),
            Decode(11),
        ]
    );
    assert_eq!(
        excluded,
        HashMap::from([
            ("excluded.\"Missing.Name\"".into(), Value::Null),
            ("excluded.known".into(), Value::Int64(7)),
            (
                "excluded.\"unknown.key\"".into(),
                Value::Json(serde_json::json!(11))
            ),
        ])
    );
}
