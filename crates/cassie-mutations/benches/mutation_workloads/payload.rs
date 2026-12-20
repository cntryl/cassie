use std::cell::RefCell;
use std::collections::HashMap;

use cassie_core::types::{DataType, SqlArray, Value};
use cassie_mutations::{
    build_excluded_arguments, build_insert_payload, InsertValue, InsertValueKind,
};
use serde_json::{json, Map, Value as Json};

#[derive(Clone)]
pub(super) struct Field {
    pub(super) name: String,
    pub(super) data_type: DataType,
    default: Option<Json>,
}

impl Field {
    pub(super) fn new(name: impl Into<String>, data_type: DataType) -> Self {
        Self {
            name: name.into(),
            data_type,
            default: None,
        }
    }

    fn defaulted(mut self, default: Json) -> Self {
        self.default = Some(default);
        self
    }
}

pub(super) fn schema(width: usize) -> Vec<Field> {
    let mut fields = vec![
        Field::new("id", DataType::BigInt),
        Field::new("body", DataType::Jsonb).defaulted(json!({"kind": "default"})),
        Field::new("amount", DataType::BigInt),
        Field::new("title", DataType::Text).defaulted(json!("untitled")),
        Field::new("Quoted.Dot", DataType::Text),
        Field::new("a\"b", DataType::Boolean),
        Field::new("lanes", DataType::Array(Box::new(DataType::BigInt))),
        Field::new("body_json", DataType::Jsonb),
    ];
    fields.extend(
        (fields.len()..width)
            .map(|index| Field::new(format!("field_{index:03}"), DataType::BigInt)),
    );
    fields
}

pub(super) fn row(width: usize, ordinal: usize, dense: bool) -> Vec<InsertValue> {
    let number = i64::try_from(ordinal).expect("bounded fixture");
    let body = if ordinal.is_multiple_of(2) {
        InsertValue::Value(Value::Null)
    } else {
        InsertValue::Default
    };
    let mut cells = vec![
        InsertValue::Value(Value::Int64(number)),
        body,
        InsertValue::UnknownLiteral(Value::String((100 + number).to_string())),
        InsertValue::Default,
        InsertValue::Value(Value::String(format!("row {ordinal}"))),
        InsertValue::Value(Value::Bool(ordinal.is_multiple_of(2))),
        InsertValue::Value(Value::Array(
            SqlArray::from_nested_json(&json!([number, null, number + 1]), false).unwrap(),
        )),
        InsertValue::Value(Value::Json(Json::Null)),
    ];
    cells.extend((cells.len()..width).map(|index| {
        if dense || index % 4 == ordinal % 4 {
            InsertValue::Value(Value::Int64(
                number + i64::try_from(index).expect("bounded field index"),
            ))
        } else {
            InsertValue::Default
        }
    }));
    cells
}

fn encode(field: &Field, value: &Value, kind: InsertValueKind) -> Result<Json, &'static str> {
    if kind == InsertValueKind::UnknownLiteral && field.data_type == DataType::BigInt {
        return value
            .as_str()
            .and_then(|literal| literal.parse::<i64>().ok())
            .map(Json::from)
            .ok_or("integer encoding failed");
    }
    match value {
        Value::Int64(value) => Ok(Json::from(*value)),
        Value::Bool(value) => Ok(Json::from(*value)),
        Value::String(value) => Ok(Json::String(value.clone())),
        Value::Null => Ok(Json::Null),
        Value::Json(value) => Ok(value.clone()),
        Value::Array(value) => Ok(value.to_storage_json()),
        _ => Err("unexpected fixture carrier"),
    }
}

fn apply_defaults(fields: &[Field], mut payload: Json, explicit_json_nulls: &[&str]) -> Json {
    let object = payload.as_object_mut().expect("builder emits an object");
    for field in fields {
        if let Some(default) = &field.default {
            if !explicit_json_nulls.contains(&field.name.as_str())
                && object.get(&field.name).is_none_or(Json::is_null)
            {
                object.insert(field.name.clone(), default.clone());
            }
        }
    }
    for field in explicit_json_nulls {
        object.remove(*field);
    }
    payload
}

pub(super) fn build(fields: &[Field], cells: &[InsertValue]) -> Result<Json, &'static str> {
    build_insert_payload(
        fields,
        cells,
        |field| field.name.as_str(),
        |field| &field.data_type,
        encode,
        |payload, explicit| Ok(apply_defaults(fields, payload, explicit)),
    )
}

pub(super) fn excluded(payload: &Json, fields: &[Field]) -> HashMap<String, Value> {
    build_excluded_arguments(
        payload,
        fields,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |value, data_type| match (value, data_type) {
            (_, Some(DataType::Json | DataType::Jsonb))
                if cassie_core::types::json::requires_document_carrier(value) =>
            {
                Value::Json(value.clone())
            }
            (Json::Object(_), Some(DataType::Array(_))) => {
                Value::Array(SqlArray::from_storage_json(value).unwrap())
            }
            (Json::Array(_) | Json::Object(_), Some(DataType::Json | DataType::Jsonb)) => {
                Value::Json(value.clone())
            }
            (Json::String(value), _) => Value::String(value.clone()),
            (Json::Bool(value), _) => Value::Bool(*value),
            (Json::Number(value), _) => Value::Int64(value.as_i64().unwrap()),
            (Json::Null, _) => Value::Null,
            _ => Value::Json(value.clone()),
        },
    )
}

pub(super) fn payload_with_extra(fields: &[Field], cells: &[InsertValue], ordinal: usize) -> Json {
    let mut payload = build(fields, cells).expect("typed fixture");
    payload["extension.key"] = json!(ordinal);
    payload
}

pub(super) fn should_preserve_insert_payload_shape(
    fields: &[Field],
    cells: &[InsertValue],
    ordinal: usize,
    dense: bool,
) {
    // Arrange
    let number = i64::try_from(ordinal).unwrap();
    let lanes = match &cells[6] {
        InsertValue::Value(Value::Array(value)) => value.to_storage_json(),
        _ => panic!("array cell"),
    };
    let expected_body = (!ordinal.is_multiple_of(2)).then(|| json!({"kind": "default"}));
    let expected_present = (8..fields.len())
        .filter(|index| dense || index % 4 == ordinal % 4)
        .count();
    // Act
    let actual = build(fields, cells).unwrap();
    // Assert
    assert_eq!(
        actual.as_object().unwrap().len(),
        7 + usize::from(expected_body.is_some()) + expected_present
    );
    assert_eq!(actual["id"], json!(number));
    assert_eq!(actual.get("body"), expected_body.as_ref());
    assert_eq!(actual["amount"], json!(number + 100));
    assert_eq!(actual["title"], json!("untitled"));
    assert_eq!(actual["Quoted.Dot"], json!(format!("row {ordinal}")));
    assert_eq!(actual["a\"b"], json!(ordinal.is_multiple_of(2)));
    assert_eq!(actual["lanes"], lanes);
    assert_eq!(actual["body_json"], Json::Null);
    for index in 8..fields.len() {
        let name = format!("field_{index:03}");
        let expected = (dense || index % 4 == ordinal % 4)
            .then(|| json!(number + i64::try_from(index).unwrap()));
        assert_eq!(actual.get(&name), expected.as_ref());
    }
}

pub(super) fn should_preserve_payload_callback_order_on_refusal() {
    // Arrange
    let fields = [
        Field::new("body", DataType::Jsonb),
        Field::new("amount", DataType::BigInt),
    ];
    let row = [
        InsertValue::Value(Value::Null),
        InsertValue::UnknownLiteral(Value::String("invalid".into())),
    ];
    let trace = RefCell::new(Vec::new());
    // Act
    let actual = build_insert_payload(
        &fields,
        &row,
        |field| {
            trace.borrow_mut().push(("name", field.name.clone()));
            field.name.as_str()
        },
        |field| {
            trace.borrow_mut().push(("type", field.name.clone()));
            &field.data_type
        },
        |field, value, kind| {
            trace.borrow_mut().push(("encode", field.name.clone()));
            encode(field, value, kind)
        },
        |_, _| panic!("default application followed a rejected cell"),
    );
    // Assert
    assert_eq!(actual, Err("integer encoding failed"));
    assert_eq!(
        trace.into_inner(),
        [
            ("type", "body"),
            ("name", "body"),
            ("name", "body"),
            ("encode", "body"),
            ("type", "amount"),
            ("name", "amount"),
            ("encode", "amount"),
        ]
        .map(|(event, name)| (event, name.to_owned()))
    );
}

pub(super) fn should_preserve_exact_excluded_names(
    fields: &[Field],
    payload: &Json,
    ordinal: usize,
    dense: bool,
    has_extra: bool,
) {
    // Arrange
    let number = i64::try_from(ordinal).unwrap();
    let expected_array =
        SqlArray::from_nested_json(&json!([number, null, number + 1]), false).unwrap();
    // Act
    let actual = excluded(payload, fields);
    // Assert
    assert_eq!(actual.len(), fields.len() + usize::from(has_extra));
    assert_eq!(actual["excluded.id"], Value::Int64(number));
    assert_eq!(
        actual["excluded.body"],
        if ordinal.is_multiple_of(2) {
            Value::Null
        } else {
            Value::Json(json!({"kind": "default"}))
        }
    );
    assert_eq!(actual["excluded.amount"], Value::Int64(number + 100));
    assert_eq!(actual["excluded.title"], Value::from("untitled"));
    assert_eq!(
        actual["excluded.\"Quoted.Dot\""],
        Value::String(format!("row {ordinal}"))
    );
    assert_eq!(
        actual["excluded.\"a\"\"b\""],
        Value::Bool(ordinal.is_multiple_of(2))
    );
    assert_eq!(actual["excluded.lanes"], Value::Array(expected_array));
    assert_eq!(actual["excluded.body_json"], Value::Json(Json::Null));
    assert_eq!(
        actual.get("excluded.\"extension.key\""),
        has_extra.then_some(&Value::Int64(number)),
    );
    for index in 8..fields.len() {
        let expected = if dense || index % 4 == ordinal % 4 {
            Value::Int64(number + i64::try_from(index).unwrap())
        } else {
            Value::Null
        };
        assert_eq!(actual[&format!("excluded.field_{index:03}")], expected);
    }
}

pub(super) fn should_decode_the_first_exact_excluded_field() {
    // Arrange
    let fields = [
        Field::new("Missing.Name", DataType::Text),
        Field::new("note", DataType::Jsonb),
        Field::new("note", DataType::Text),
    ];
    let payload = Json::Object(Map::from_iter([("note".into(), json!({"v": 3}))]));
    // Act
    let types = RefCell::new(Vec::new());
    let values = build_excluded_arguments(
        &payload,
        &fields,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |value, data_type| {
            types.borrow_mut().push(data_type.cloned());
            Value::Json(value.clone())
        },
    );
    let scalar = excluded(&json!("non-object"), &fields);
    // Assert
    assert_eq!(types.into_inner(), [Some(DataType::Jsonb)]);
    assert_eq!(values.len(), 2);
    assert_eq!(values["excluded.\"Missing.Name\""], Value::Null);
    assert_eq!(values["excluded.note"], Value::Json(json!({"v": 3})));
    assert_eq!(scalar, HashMap::new());
}
