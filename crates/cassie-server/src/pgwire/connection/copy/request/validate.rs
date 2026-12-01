//! Cross-option validation that mirrors PostgreSQL's `ProcessCopyOptions`
//! SQLSTATEs and messages.

use super::{
    diagnostic, ColumnSelection, CopyDirection, CopyHeader, CopyOptions, CopyWireFormat, ForceQuote,
};
use crate::app::CassieError;

fn requires_csv(name: &str) -> CassieError {
    diagnostic("0A000", format!("COPY {name} requires CSV mode"))
}

fn check_binary(options: &CopyOptions) -> Result<(), CassieError> {
    if options.delimiter.is_some() {
        return Err(diagnostic(
            "42601",
            "cannot specify DELIMITER in BINARY mode",
        ));
    }
    if options.null_marker.is_some() {
        return Err(diagnostic("42601", "cannot specify NULL in BINARY mode"));
    }
    if options.default_marker.is_some() {
        return Err(diagnostic("42601", "cannot specify DEFAULT in BINARY mode"));
    }
    if options.header != CopyHeader::None {
        return Err(diagnostic("0A000", "cannot specify HEADER in BINARY mode"));
    }
    Ok(())
}

fn check_csv_only(options: &CopyOptions) -> Result<(), CassieError> {
    if options.quote_given {
        return Err(requires_csv("QUOTE"));
    }
    if options.escape_given {
        return Err(requires_csv("ESCAPE"));
    }
    if options.force_quote != ForceQuote::None {
        return Err(requires_csv("FORCE_QUOTE"));
    }
    if options.force_not_null != ColumnSelection::None {
        return Err(requires_csv("FORCE_NOT_NULL"));
    }
    if options.force_null != ColumnSelection::None {
        return Err(requires_csv("FORCE_NULL"));
    }
    if options.header != CopyHeader::None {
        return Err(CassieError::Parse(
            "HEADER and FORCE_QUOTE require FORMAT CSV".to_string(),
        ));
    }
    Ok(())
}

fn check_markers(options: &CopyOptions, delimiter: char) -> Result<(), CassieError> {
    let csv = options.format == CopyWireFormat::Csv;
    if csv && delimiter == options.quote {
        return Err(diagnostic(
            "22023",
            "COPY delimiter and quote must be different",
        ));
    }
    let null_marker = options
        .null_marker
        .as_deref()
        .unwrap_or(if csv { "" } else { "\\N" });
    if null_marker.contains(delimiter) {
        return Err(diagnostic(
            "22023",
            "COPY delimiter character must not appear in the NULL specification",
        ));
    }
    if csv && null_marker.contains(options.quote) {
        return Err(diagnostic(
            "22023",
            "CSV quote character must not appear in the NULL specification",
        ));
    }
    Ok(())
}

pub(super) fn validate_options(
    options: &CopyOptions,
    direction: CopyDirection,
    legacy_delimiter: Option<char>,
) -> Result<(), CassieError> {
    match options.format {
        CopyWireFormat::Binary => {
            check_binary(options)?;
            check_csv_only(options)?;
        }
        CopyWireFormat::Text => check_csv_only(options)?,
        CopyWireFormat::Csv => {}
    }
    if direction == CopyDirection::FromStdin && options.force_quote != ForceQuote::None {
        return Err(diagnostic(
            "0A000",
            "COPY FORCE_QUOTE cannot be used with COPY FROM",
        ));
    }
    if direction == CopyDirection::ToStdout
        && (options.force_null != ColumnSelection::None
            || options.force_not_null != ColumnSelection::None)
    {
        return Err(diagnostic(
            "22023",
            "COPY FORCE_NULL and FORCE_NOT_NULL cannot be used with COPY TO",
        ));
    }
    if options.format != CopyWireFormat::Binary {
        let default = if options.format == CopyWireFormat::Csv {
            ','
        } else {
            '\t'
        };
        let delimiter = legacy_delimiter.or(options.delimiter).unwrap_or(default);
        check_markers(options, delimiter)?;
    }
    Ok(())
}
