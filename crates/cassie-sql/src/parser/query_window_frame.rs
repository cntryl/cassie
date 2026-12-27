//! Parse explicit frame clauses and validate their effective order.

use super::super::clauses::{find_top_level_keyword, split_top_level};
use super::super::expr::{parse_expression, parse_order_by, split_csv};
use super::super::lexical;
use super::WindowSpec;
use crate::ast::{
    Expr, RangeOffset, RangeOffsets, WindowFrame, WindowFrameBound, WindowFrameExclusion,
    WindowFrameUnit,
};
use crate::parser::SqlError;
use cassie_core::types::extended::numeric;
use cassie_core::types::extended::temporal::{parse_interval, TemporalSession};
use cassie_core::types::extended::ExtendedType;
use cassie_core::types::DataType;

pub(super) fn require_groups_order(spec: WindowSpec) -> Result<WindowSpec, SqlError> {
    let (_, order, frame) = &spec;
    if order.is_empty()
        && frame
            .as_ref()
            .is_some_and(|frame| frame.unit == WindowFrameUnit::Groups)
    {
        return Err(SqlError::diagnostic(
            "42P20",
            "GROUPS mode requires an ORDER BY clause".into(),
        ));
    }
    Ok(spec)
}

pub(super) fn parse_window_spec(raw: &str) -> Result<WindowSpec, SqlError> {
    let raw = lexical::trim_separators(raw);
    if raw.is_empty() {
        return Ok((Vec::new(), Vec::new(), None));
    }

    let frame_start = [
        ("rows", WindowFrameUnit::Rows),
        ("range", WindowFrameUnit::Range),
        ("groups", WindowFrameUnit::Groups),
    ]
    .into_iter()
    .filter_map(|(keyword, unit)| {
        find_top_level_keyword(raw, 0, keyword).map(|position| (position, keyword, unit))
    })
    .min_by_key(|(position, _, _)| *position);

    let (spec_raw, frame) = if let Some((position, keyword, unit)) = frame_start {
        let frame_raw = lexical::trim_separators(&raw[position + keyword.len()..]);
        if frame_raw.is_empty() {
            return Err(SqlError::unsupported("window frame requires bounds".into()));
        }
        (&raw[..position], Some(parse_window_frame(frame_raw, unit)?))
    } else {
        (raw, None)
    };
    let spec_raw = lexical::trim_separators(spec_raw);
    if spec_raw.is_empty() {
        return Ok((Vec::new(), Vec::new(), frame));
    }
    if let Some(end) = lexical::pattern_end(spec_raw, 0, "partition by") {
        let rest = lexical::trim_separators(&spec_raw[end..]);
        if let Some((partition_raw, order_raw)) = split_top_level(rest, " order by ") {
            let partition_by = split_csv(partition_raw)
                .into_iter()
                .map(parse_expression)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok((partition_by, parse_order_by(order_raw)?, frame));
        }
        let partition_by = split_csv(rest)
            .into_iter()
            .map(parse_expression)
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((partition_by, Vec::new(), frame));
    }

    if let Some(end) = lexical::pattern_end(spec_raw, 0, "order by") {
        return Ok((Vec::new(), parse_order_by(&spec_raw[end..])?, frame));
    }

    Err(SqlError::unsupported(
        "unsupported window function syntax".into(),
    ))
}

fn parse_window_frame(raw: &str, unit: WindowFrameUnit) -> Result<WindowFrame, SqlError> {
    let (bounds, exclusion) = split_window_exclusion(raw)?;
    let bounds = lexical::trim_separators(bounds);
    let (start_raw, end_raw) = if let Some(end) = lexical::pattern_end(bounds, 0, "between") {
        let body = lexical::trim_separators(&bounds[end..]);
        let (start, end) = split_top_level(body, " and ").ok_or_else(|| {
            SqlError::unsupported("ROWS BETWEEN requires start and end bounds".into())
        })?;
        (start.trim(), end.trim())
    } else {
        (bounds.trim(), "current row")
    };
    let (start, start_offset) = parse_window_bound(start_raw, "starting", unit)?;
    let (end, end_offset) = parse_window_bound(end_raw, "ending", unit)?;
    validate_window_bound_order(start, end)?;
    Ok(WindowFrame {
        unit,
        start,
        end,
        exclusion,
        offsets: (start_offset.is_some() || end_offset.is_some()).then(|| {
            Box::new(RangeOffsets {
                start: start_offset,
                end: end_offset,
            })
        }),
    })
}

fn split_window_exclusion(raw: &str) -> Result<(&str, WindowFrameExclusion), SqlError> {
    let Some(position) = find_top_level_keyword(raw, 0, "exclude") else {
        return Ok((raw, WindowFrameExclusion::NoOthers));
    };
    let keyword = lexical::without_comments(&raw[position + "exclude".len()..])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let exclusion = match keyword.as_str() {
        "no others" => WindowFrameExclusion::NoOthers,
        "current row" => WindowFrameExclusion::CurrentRow,
        "group" => WindowFrameExclusion::Group,
        "ties" => WindowFrameExclusion::Ties,
        value => {
            return Err(SqlError::unsupported(format!(
                "invalid window frame exclusion '{value}'"
            )));
        }
    };
    Ok((raw[..position].trim(), exclusion))
}

fn parse_window_bound(
    raw: &str,
    position: &str,
    unit: WindowFrameUnit,
) -> Result<(WindowFrameBound, Option<RangeOffset>), SqlError> {
    let text = lexical::without_comments(raw);
    let keyword = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    match keyword.as_str() {
        "unbounded preceding" => return Ok((WindowFrameBound::UnboundedPreceding, None)),
        "current row" => return Ok((WindowFrameBound::CurrentRow, None)),
        "unbounded following" => return Ok((WindowFrameBound::UnboundedFollowing, None)),
        _ => {}
    }
    let (value, bound): (_, fn(u64) -> WindowFrameBound) =
        if let Some(value) = lexical::strip_keyword_suffix(text.trim(), " preceding") {
            (value.trim(), WindowFrameBound::Preceding)
        } else if let Some(value) = lexical::strip_keyword_suffix(text.trim(), " following") {
            (value.trim(), WindowFrameBound::Following)
        } else {
            return Err(SqlError::unsupported(format!(
                "invalid window frame bound '{keyword}'"
            )));
        };
    if value.starts_with('-') {
        return Err(negative_offset(position, unit));
    }
    if value.eq_ignore_ascii_case("null") {
        return Err(SqlError::diagnostic(
            "22004",
            format!("frame {position} offset must not be null"),
        ));
    }
    if let Ok(value) = value.parse::<u64>() {
        return Ok((bound(value), None));
    }
    let offset = range_offset(value, position, unit)?;
    match (&offset, unit) {
        (RangeOffset::Number(number), _) if number.parse::<u64>().is_ok() => {
            Ok((bound(number.parse::<u64>().unwrap_or(u64::MAX)), None))
        }
        (_, WindowFrameUnit::Range) => Ok((bound(0), Some(offset))),
        // A count of rows or groups is rounded to a whole number.
        (RangeOffset::Number(number), _) => numeric::parse_with_typmod(number, Some(WHOLE))
            .ok()
            .and_then(|number| number.to_string().parse::<u64>().ok())
            .map(|number| (bound(number), None))
            .ok_or_else(|| SqlError::diagnostic("22003", "bigint out of range".into())),
        (RangeOffset::Interval(_), unit) => {
            let mode = if unit == WindowFrameUnit::Rows {
                "ROWS"
            } else {
                "GROUPS"
            };
            Err(SqlError::diagnostic(
                "42804",
                format!("argument of {mode} must be type bigint, not type interval"),
            ))
        }
    }
}

/// `NUMERIC(20, 0)`, wide enough for each `BIGINT`.
const WHOLE: numeric::NumericTypmod = numeric::NumericTypmod {
    precision: 20,
    scale: 0,
};

fn negative_offset(position: &str, unit: WindowFrameUnit) -> SqlError {
    SqlError::diagnostic(
        "22013",
        if unit == WindowFrameUnit::Range {
            "invalid preceding or following size in window function".to_owned()
        } else {
            format!("frame {position} offset must not be negative")
        },
    )
}

/// The constant offset `raw`: a number, or an interval written as a literal, a
/// quoted text or a cast of one.
fn range_offset(raw: &str, position: &str, unit: WindowFrameUnit) -> Result<RangeOffset, SqlError> {
    let unsupported = || SqlError::unsupported(format!("invalid window frame offset '{raw}'"));
    let number = |text: &str| numeric::parse_text(text).ok().map(|_| text.to_owned());
    let (text, data_type) = match number(raw) {
        Some(text) => (text, None),
        None => match parse_expression(raw)? {
            Expr::StringLiteral(text) => (text, None),
            Expr::Cast {
                expr, data_type, ..
            } => match *expr {
                Expr::StringLiteral(text) => (text, Some(data_type)),
                Expr::IntegerLiteral(value) => (value.to_string(), Some(data_type)),
                _ => return Err(unsupported()),
            },
            _ => return Err(unsupported()),
        },
    };
    let interval = matches!(
        data_type,
        Some(DataType::Extended(ExtendedType::Interval { .. }))
    );
    if !interval {
        if let Some(text) = number(text.trim()) {
            if text.starts_with('-') {
                return Err(negative_offset(position, unit));
            }
            return Ok(RangeOffset::Number(text));
        }
        if data_type.is_some() {
            return Err(unsupported());
        }
    }
    let span = parse_interval(&text, -1, &TemporalSession::default())
        .map_err(|error| SqlError::diagnostic(error.sqlstate, error.to_string()))?;
    if span.order_key() < 0 {
        return Err(negative_offset(position, unit));
    }
    Ok(RangeOffset::Interval(text))
}

/// Applies PostgreSQL's frame-clause rules (SQLSTATE 42P20). An offset start may
/// exceed its offset end: that frame is simply empty.
fn validate_window_bound_order(
    start: WindowFrameBound,
    end: WindowFrameBound,
) -> Result<(), SqlError> {
    let message = match (start, end) {
        (WindowFrameBound::UnboundedFollowing, _) => "frame start cannot be UNBOUNDED FOLLOWING",
        (_, WindowFrameBound::UnboundedPreceding) => "frame end cannot be UNBOUNDED PRECEDING",
        (WindowFrameBound::CurrentRow, WindowFrameBound::Preceding(_)) => {
            "frame starting from current row cannot have preceding rows"
        }
        (WindowFrameBound::Following(_), WindowFrameBound::CurrentRow) => {
            "frame starting from following row cannot end with current row"
        }
        (WindowFrameBound::Following(_), WindowFrameBound::Preceding(_)) => {
            "frame starting from following row cannot have preceding rows"
        }
        _ => return Ok(()),
    };
    Err(SqlError::diagnostic("42P20", message.into()))
}
