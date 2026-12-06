//! Parse explicit frame clauses and validate their effective order.

use super::super::clauses::{find_top_level_keyword, split_top_level};
use super::super::expr::{parse_expression, parse_order_by, split_csv};
use super::super::lexical;
use super::WindowSpec;
use crate::ast::{WindowFrame, WindowFrameBound, WindowFrameExclusion, WindowFrameUnit};
use crate::parser::SqlError;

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
    let lower = raw.to_ascii_lowercase();
    let (bounds, exclusion) = split_window_exclusion(&lower)?;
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
    let start = parse_window_bound(start_raw, "starting")?;
    let end = parse_window_bound(end_raw, "ending")?;
    validate_window_bound_order(start, end)?;
    Ok(WindowFrame {
        unit,
        start,
        end,
        exclusion,
    })
}

fn split_window_exclusion(raw: &str) -> Result<(&str, WindowFrameExclusion), SqlError> {
    let Some(position) = find_top_level_keyword(raw, 0, "exclude") else {
        return Ok((raw, WindowFrameExclusion::NoOthers));
    };
    let keyword = lexical::without_comments(&raw[position + "exclude".len()..])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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

fn parse_window_bound(raw: &str, position: &str) -> Result<WindowFrameBound, SqlError> {
    let keyword = lexical::without_comments(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let raw = keyword.as_str();
    match raw {
        "unbounded preceding" => Ok(WindowFrameBound::UnboundedPreceding),
        "current row" => Ok(WindowFrameBound::CurrentRow),
        "unbounded following" => Ok(WindowFrameBound::UnboundedFollowing),
        _ => {
            let (value, bound) = if let Some(value) = raw.strip_suffix(" preceding") {
                (value, true)
            } else if let Some(value) = raw.strip_suffix(" following") {
                (value, false)
            } else {
                return Err(SqlError::unsupported(format!(
                    "invalid window frame bound '{raw}'"
                )));
            };
            if value.trim_start().starts_with('-') {
                return Err(SqlError::diagnostic(
                    "22013",
                    format!("frame {position} offset must not be negative"),
                ));
            }
            if value.trim() == "null" {
                return Err(SqlError::diagnostic(
                    "22004",
                    format!("frame {position} offset must not be null"),
                ));
            }
            let value = value.trim().parse::<u64>().map_err(|_| {
                SqlError::unsupported(format!("invalid window frame offset '{value}'"))
            })?;
            Ok(if bound {
                WindowFrameBound::Preceding(value)
            } else {
                WindowFrameBound::Following(value)
            })
        }
    }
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
