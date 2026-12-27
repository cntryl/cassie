use super::validate_force_columns;
use crate::app::transport::copy::CopyForceSelection;
use crate::sql::ast::{CopyFormat, CopyStatement};
use crate::types::DataType;
use cassie_catalog::catalog::Catalog;
use cassie_catalog::FieldMeta;
use cassie_runtime::CassieError;

fn field(name: &str) -> FieldMeta {
    FieldMeta {
        name: name.to_owned(),
        data_type: DataType::Text,
        domain: None,
        is_indexed: false,
        boost: None,
    }
}

fn failure(columns: &[&str], forced: &str) -> (String, String) {
    let statement = CopyStatement {
        table: "t".to_owned(),
        columns: columns.iter().map(|name| (*name).to_owned()).collect(),
        format: CopyFormat::Csv,
        header: false,
    };
    let fields = [field("a"), field("b")];
    let selection = CopyForceSelection::Columns(vec![forced.to_owned()]);
    let error: CassieError = validate_force_columns(
        &Catalog::new(),
        &statement,
        &fields,
        &selection,
        "FORCE_NOT_NULL",
    )
    .expect_err("rejected column");
    let descriptor = error.descriptor();
    (descriptor.sql_state.to_owned(), descriptor.message)
}

#[test]
fn should_name_the_relation_for_an_unknown_force_column() {
    // Arrange
    let columns = ["a", "b"];

    // Act
    let result = failure(&columns, "zz");

    // Assert
    assert_eq!(
        result,
        (
            "42703".into(),
            "column \"zz\" of relation \"t\" does not exist".into()
        )
    );
}

#[test]
fn should_report_force_column_missing_from_the_copy_list() {
    // Arrange
    let columns = ["a"];

    // Act
    let result = failure(&columns, "b");

    // Assert
    assert_eq!(
        result,
        (
            "42P10".into(),
            "FORCE_NOT_NULL column \"b\" not referenced by COPY".into()
        )
    );
}

#[test]
fn should_report_the_unqualified_relation_name() {
    // Arrange
    let statement = CopyStatement {
        table: "postgres.public.t".to_owned(),
        columns: Vec::new(),
        format: CopyFormat::Csv,
        header: false,
    };
    let fields = [field("a")];
    let selection = CopyForceSelection::Columns(vec!["zz".to_owned()]);

    // Act
    let error = validate_force_columns(
        &Catalog::new(),
        &statement,
        &fields,
        &selection,
        "FORCE_NULL",
    )
    .expect_err("unknown column");

    // Assert
    assert_eq!(
        error.descriptor().message,
        "column \"zz\" of relation \"t\" does not exist"
    );
}
