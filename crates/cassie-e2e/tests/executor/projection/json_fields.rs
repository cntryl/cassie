//! Several fields of one JSON document in a statement (#2056): the values, and memory that
//! does not grow with the document for each field.
use super::support_read_equivalence::{sql, with_fixture_config};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;

const FIELDS: usize = 64;

/// A document of about 4 KB with the fields `f0` to `f63`.
fn wide_document() -> String {
    let fields = (0..FIELDS)
        .map(|field| format!("\"f{field}\": \"{}\"", format!("{field:02}").repeat(26)))
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(", "))
}

/// The largest accounted memory of `statement`, and its rows.
fn measured(cassie: &Cassie, session: &CassieSession, statement: &str) -> (usize, Vec<Vec<Value>>) {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            statement,
            vec![],
            &QueryCancellationHandle::new(),
            |result, controls| Ok((controls.peak_query_memory_bytes(), result.rows().to_vec())),
        )
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
}

#[test]
fn should_not_copy_the_document_for_each_field_of_a_sorted_row() {
    // Arrange: a sort keeps what each projected row holds. In a plain scan, the memory for
    // reading the page is larger than that and would hide it.
    let select = |fields: usize| {
        let list = (0..fields)
            .map(|field| format!("doc ->> 'f{field}'"))
            .collect::<Vec<_>>();
        format!(
            "SELECT {} FROM wide WHERE doc ->> 'f63' <> '' ORDER BY id",
            list.join(", ")
        )
    };
    with_fixture_config(
        "json_fields_memory",
        |_| {},
        |cassie, session| {
            sql(cassie, session, "CREATE TABLE wide (id BIGINT, doc JSONB)");
            let insert = format!("INSERT INTO wide VALUES (1, '{}')", wide_document());
            sql(cassie, session, &insert);

            // Act
            let (one, _) = measured(cassie, session, &select(1));
            let (ten, rows) = measured(cassie, session, &select(10));

            // Assert
            let expected = (0..10).map(|field| Value::String(format!("{field:02}").repeat(26)));
            assert_eq!(rows, vec![expected.collect::<Vec<_>>()]);
            let growth = ten.saturating_sub(one);
            assert!(growth < wide_document().len(), "{one} to {ten} bytes");
        },
    );
}

#[test]
fn should_extract_like_postgresql_from_stored_documents() {
    // Arrange
    let documents = [
        (
            1,
            r#"'{"n":1.50,"e":1e3,"a":{"b":[1,null,"x"]},"z":null,"d":1,"d":2}'"#,
        ),
        (2, r#"'[10, {"k": "v"}, null]'"#),
        (3, "'\"text\"'"),
        (4, "NULL"),
    ];
    let select = "SELECT doc -> 'n', doc ->> 'e', doc -> 'a' -> 'b' ->> 2, doc #>> '{a,b,0}', \
                  doc -> 'a' -> 'b' ->> 1, doc ->> 'z', doc ->> 'd', doc -> 1 ->> 'k', \
                  doc ->> -3, doc -> 'a' FROM docs ORDER BY id";
    let text = |value: &str| Value::String(value.to_owned());
    with_fixture_config(
        "json_fields_values",
        |_| {},
        |cassie, session| {
            sql(cassie, session, "CREATE TABLE docs (id BIGINT, doc JSONB)");
            for (id, document) in documents {
                let insert = format!("INSERT INTO docs VALUES ({id}, {document})");
                sql(cassie, session, &insert);
            }

            // Act
            let (_, rows) = measured(cassie, session, select);

            // Assert
            let mut object = vec![Value::Null; 10];
            object[0] = text("1.50");
            object[1] = text("1000");
            object[2] = text("x");
            object[3] = text("1");
            object[6] = text("2");
            object[9] = text(r#"{"b": [1, null, "x"]}"#);
            let mut array = vec![Value::Null; 10];
            array[7] = text("v");
            array[8] = text("10");
            let none = vec![Value::Null; 10];
            assert_eq!(rows, vec![object, array, none.clone(), none]);
        },
    );
}
