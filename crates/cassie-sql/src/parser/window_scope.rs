//! Where a window function may stand.
//!
//! `f(...) OVER ...` means something only in the list of a `SELECT`, in its
//! `ORDER BY` and in its `DISTINCT ON`. While one of these is parsed, the
//! expression holds a placeholder column in the place of the call, and the call
//! is kept here for [`super::window_rows`]. Everywhere else the call is an error.

use std::cell::RefCell;
use std::rc::Rc;

use super::clauses::split_top_level;
use super::lexical;
use super::query::{parse_window_function_with_named_windows, NamedWindows};
use super::{Expr, SqlError, WindowFunctionCall};

enum Scope {
    /// Holds the end of the message, as in "not allowed in WHERE".
    Refused(&'static str),
    /// Within the arguments or the window of another window function.
    Nested,
    Accepted {
        windows: Rc<NamedWindows>,
        calls: Vec<WindowFunctionCall>,
    },
}

thread_local! {
    static SCOPE: RefCell<Scope> = const { RefCell::new(Scope::Refused("here")) };
}

/// Puts the scope around it back when it is dropped.
struct Entered(Scope);

impl Drop for Entered {
    fn drop(&mut self) {
        SCOPE.with_borrow_mut(|scope| std::mem::swap(scope, &mut self.0));
    }
}

fn enter(scope: Scope) -> Entered {
    Entered(SCOPE.replace(scope))
}

/// Runs `parse` for a clause that takes no window function. `place` ends the
/// message, as in `in WHERE`.
pub(super) fn refused<T>(place: &'static str, parse: impl FnOnce() -> T) -> T {
    let _entered = enter(Scope::Refused(place));
    parse()
}

/// Runs `parse` for clauses that take window functions, which can name the
/// windows `windows`. Also returns the calls that the placeholders stand for.
pub(super) fn accepted<T>(
    windows: NamedWindows,
    parse: impl FnOnce() -> Result<T, SqlError>,
) -> Result<(T, Vec<WindowFunctionCall>), SqlError> {
    let _entered = enter(Scope::Accepted {
        windows: Rc::new(windows),
        calls: Vec::new(),
    });
    let parsed = parse()?;
    let calls = SCOPE.with_borrow_mut(|scope| match scope {
        Scope::Accepted { calls, .. } => std::mem::take(calls),
        Scope::Refused(_) | Scope::Nested => Vec::new(),
    });
    Ok((parsed, calls))
}

/// Reads `raw`, which is no plain function call because of `error`, as the call
/// of a window function. Returns the column that stands for it.
pub(super) fn read_call(raw: &str, error: SqlError) -> Result<Expr, SqlError> {
    let Some((function, _)) = split_top_level(raw, " over") else {
        return Err(error);
    };
    if !lexical::trim_separators(function).ends_with(')') {
        return Err(error);
    }
    let windows = SCOPE.with_borrow(|scope| match scope {
        Scope::Accepted { windows, .. } => Ok(Rc::clone(windows)),
        Scope::Refused(place) => Err(SqlError::diagnostic(
            "42P20",
            format!("window functions are not allowed {place}"),
        )),
        Scope::Nested => Err(SqlError::diagnostic(
            "42P20",
            "window function calls cannot be nested".into(),
        )),
    })?;
    let call = {
        let _entered = enter(Scope::Nested);
        parse_window_function_with_named_windows(raw, &windows)?
    };
    let call = call.ok_or(error)?;
    Ok(Expr::Column(placeholder(keep(call))))
}

/// The place of `call` among the calls read so far. Equal calls share one.
fn keep(call: WindowFunctionCall) -> usize {
    SCOPE.with_borrow_mut(|scope| {
        let Scope::Accepted { calls, .. } = scope else {
            return 0;
        };
        let known = calls.iter().position(|known| known.structurally_eq(&call));
        known.unwrap_or_else(|| {
            calls.push(call);
            calls.len() - 1
        })
    })
}

const PLACEHOLDER: &str = "__cassie_window_call_";

fn placeholder(index: usize) -> String {
    format!("{PLACEHOLDER}{index}")
}

/// The call that the column `name` stands for, when it is a placeholder.
pub(super) fn call_index(name: &str) -> Option<usize> {
    name.strip_prefix(PLACEHOLDER)?.parse().ok()
}
