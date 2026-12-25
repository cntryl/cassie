//! The settings of the columns that a write searches. A write evaluates its
//! expressions in many places, which pass no search context; each finds here
//! the settings of the column that it searches. A correlated query inherits
//! only the qualified names it can see from the enclosing row.

use super::SearchContext;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Each searched column, as written, with the settings of its table.
pub(crate) type ColumnSettings = HashMap<String, Rc<SearchContext>>;

thread_local! {
    static ACTIVE: RefCell<Option<ColumnSettings>> = const { RefCell::new(None) };
}

/// The settings of the running write, until dropped.
#[must_use]
pub(crate) struct SearchScope {
    enclosing: Option<ColumnSettings>,
}

impl SearchScope {
    /// A query inside a write can see its qualified outer columns.
    pub(crate) fn nested(correlated: bool) -> Self {
        let enclosing = ACTIVE.take();
        if let Some(settings) = enclosing.as_ref().filter(|_| correlated) {
            let inherited = settings
                .iter()
                .filter(|(name, _)| {
                    crate::sql::ColumnIdentifierPath::parse(name)
                        .is_ok_and(|path| path.is_qualified())
                })
                .map(|(name, context)| (name.clone(), Rc::clone(context)))
                .collect();
            ACTIVE.set(Some(inherited));
        }
        Self { enclosing }
    }
}

impl SearchScope {
    pub(crate) fn enter(settings: ColumnSettings) -> Self {
        Self {
            enclosing: ACTIVE.replace(Some(settings)),
        }
    }

    pub(crate) fn enter_enclosing(mut settings: ColumnSettings) -> Self {
        ACTIVE.with_borrow(|active| {
            if let Some(active) = active {
                for (name, context) in active {
                    settings
                        .entry(name.clone())
                        .or_insert_with(|| Rc::clone(context));
                }
            }
        });
        Self::enter(settings)
    }

    /// A derived source has already run once. Score against precisely those
    /// rows without evaluating its volatile expressions a second time.
    pub(crate) fn use_source_rows(
        fields: &[crate::sql::ast::MutationSourceField],
        rows: &[Vec<crate::types::Value>],
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<(), cassie_runtime::CassieError> {
        use crate::sql::ColumnIdentifierPath;
        ACTIVE.with_borrow_mut(|scope| {
            let Some(settings) = scope else {
                return Ok(());
            };
            for (reference, context) in settings {
                let Some(position) = fields.iter().position(|field| {
                    ColumnIdentifierPath::reference_matches_stored(reference, &field.column)
                        && ColumnIdentifierPath::parse(reference).is_ok_and(|path| {
                            !path.is_qualified()
                                || path.namespace_prefix_keys().contains(&field.qualifier)
                        })
                }) else {
                    continue;
                };
                let values = rows.iter().filter_map(|row| row.get(position));
                *context = Rc::new(context.for_source_values(reference, values, controls)?);
            }
            Ok(())
        })
    }
}

impl Drop for SearchScope {
    fn drop(&mut self) {
        ACTIVE.set(self.enclosing.take());
    }
}

/// The settings of the column `field` in the running write.
pub(super) fn settings_of(field: &str) -> Option<Rc<SearchContext>> {
    ACTIVE.with_borrow(|settings| settings.as_ref()?.get(field).cloned())
}
