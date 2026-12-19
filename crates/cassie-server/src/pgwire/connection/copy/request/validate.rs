//! Cross-option validation that mirrors PostgreSQL's `ProcessCopyOptions`
//! SQLSTATEs and messages.

use super::{
    diagnostic, ColumnSelection, CopyDirection, CopyHeader, CopyOnError, CopyOptions,
    CopyWireFormat, ForceQuote,
};
use cassie_runtime::CassieError;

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
    if options.on_error != CopyOnError::Stop {
        return Err(diagnostic(
            "42601",
            "only ON_ERROR STOP is allowed in BINARY mode",
        ));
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
    Ok(())
}

fn check_markers(options: &CopyOptions, delimiter: char) -> Result<(), CassieError> {
    let csv = options.format == CopyWireFormat::Csv;
    if delimiter == '\n' || delimiter == '\r' {
        return Err(diagnostic(
            "22023",
            "COPY delimiter cannot be newline or carriage return",
        ));
    }
    let null_marker = options
        .null_marker
        .as_deref()
        .unwrap_or(if csv { "" } else { "\\N" });
    if null_marker.contains(['\n', '\r']) {
        return Err(diagnostic(
            "22023",
            "COPY null representation cannot use newline or carriage return",
        ));
    }
    if !csv
        && options.delimiter.is_some()
        && (delimiter.is_ascii_lowercase()
            || delimiter.is_ascii_digit()
            || "\\.".contains(delimiter))
    {
        return Err(diagnostic(
            "22023",
            format!("COPY delimiter cannot be \"{delimiter}\""),
        ));
    }
    if csv && delimiter == options.quote {
        return Err(diagnostic(
            "22023",
            "COPY delimiter and quote must be different",
        ));
    }
    if null_marker.contains(delimiter) {
        return Err(diagnostic(
            "22023",
            "COPY delimiter character must not appear in the NULL specification",
        ));
    }
    if let Some(default) = options.default_marker.as_deref() {
        if default == null_marker {
            return Err(diagnostic(
                "0A000",
                "NULL specification and DEFAULT specification cannot be the same",
            ));
        }
        if default.contains(delimiter) {
            return Err(diagnostic(
                "0A000",
                "COPY delimiter character must not appear in the DEFAULT specification",
            ));
        }
        if csv && default.contains(options.quote) {
            return Err(diagnostic(
                "0A000",
                "CSV quote character must not appear in the DEFAULT specification",
            ));
        }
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
    if direction == CopyDirection::ToStdout {
        if options.freeze {
            return Err(diagnostic(
                "22023",
                "COPY FREEZE cannot be used with COPY TO",
            ));
        }
        if options.default_marker.is_some() {
            return Err(diagnostic(
                "0A000",
                "COPY DEFAULT cannot be used with COPY TO",
            ));
        }
    }
    if options.reject_limit.is_some() && options.on_error != CopyOnError::Ignore {
        return Err(diagnostic(
            "22023",
            "COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE",
        ));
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
