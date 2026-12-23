//! The per-statement temporal view of a session: zone, styles and clocks.
use std::sync::Arc;

use super::{CassieSession, SessionTransactionStatus};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[cfg(test)]
mod tests;
use crate::types::extended::temporal::session::{
    current_timestamp, parse_datestyle, DateOrder, DateOutput, IntervalStyle, TemporalSession,
};
use crate::types::extended::temporal::zone::{lookup_zone_with_origin, AbbreviationSet, Zone};

impl CassieSession {
    /// Builds the temporal session a statement starting now evaluates under.
    /// `now()` is fixed for an explicit transaction; otherwise it is the
    /// statement start.
    fn temporal_session_and_origin(&self) -> Result<(TemporalSession, bool), CassieError> {
        let statement_start = current_timestamp();
        #[cfg(test)]
        tests::before_clock_owner();
        let transaction_start = self.with_owned_temporal_transaction(|status, generation| {
            if status != SessionTransactionStatus::InTransaction {
                // Idle (including an exact own-retirement receipt) never reads
                // or writes the shared active-transaction clock.
                return Ok(statement_start);
            }
            let mut clock = self.transaction_clock.lock();
            #[cfg(test)]
            tests::observe_clock_publication(self);
            Ok(match *clock {
                Some((started, at)) if started == generation => at,
                _ => {
                    *clock = Some((generation, statement_start));
                    statement_start
                }
            })
        })?;
        let setting = |name: &str| self.setting(name).unwrap_or_default();
        let (zone, is_posix) =
            setting_zone_with_origin(&setting("timezone")).unwrap_or_else(|| (Zone::utc(), false));
        let (date_output, date_order) =
            parse_datestyle(&setting("datestyle"), (DateOutput::Iso, DateOrder::Mdy))
                .unwrap_or((DateOutput::Iso, DateOrder::Mdy));
        Ok((
            TemporalSession {
                zone,
                date_output,
                date_order,
                interval_style: IntervalStyle::parse(&setting("intervalstyle")).unwrap_or_default(),
                abbreviations: AbbreviationSet::parse(&setting("timezone_abbreviations"))
                    .unwrap_or_default(),
                transaction_start,
                statement_start,
            },
            is_posix,
        ))
    }

    /// The temporal view DDL literals resolve under while binding, or `None`
    /// when the session settings cannot be read (the binder then reads UTC).
    pub(crate) fn binding_temporal_session(&self) -> Option<Arc<TemporalSession>> {
        // A statement installs its temporal view once, when its text is
        // captured; binding that statement reads the same view instead of
        // parsing the settings again.
        if let Some(installed) = self
            .statement_execution_controls()
            .and_then(QueryExecutionControls::temporal_session)
        {
            return Some(installed);
        }
        self.temporal_session_and_origin()
            .ok()
            .map(|(session, _)| Arc::new(session))
    }

    /// Installs this session's temporal view into a statement's controls.
    ///
    /// # Errors
    ///
    /// Returns an error when the session's transaction clock cannot be read.
    #[doc(hidden)]
    pub fn install_temporal_session(
        &self,
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let (session, is_posix) = self.temporal_session_and_origin()?;
        controls.install_temporal_session(Arc::new(session), is_posix);
        Ok(())
    }
}

/// Resolves a stored `TimeZone` setting: a zone name or a POSIX-style
/// fixed offset such as `<-08>+08`.
#[must_use]
pub(crate) fn setting_zone(name: &str) -> Option<Zone> {
    setting_zone_with_origin(name).map(|(zone, _)| zone)
}

fn setting_zone_with_origin(name: &str) -> Option<(Zone, bool)> {
    if let Some(rest) = name.strip_prefix('<') {
        let (abbreviation, posix) = rest.split_once('>')?;
        let east = fixed_offset(abbreviation)?;
        if fixed_offset(posix).map(|west| -west) != Some(east) {
            return None;
        }
        return Some((
            crate::types::extended::temporal::zone::fixed_zone(east),
            false,
        ));
    }
    lookup_zone_with_origin(name)
}

fn fixed_offset(text: &str) -> Option<i32> {
    let (sign, body) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => (1, text),
    };
    let mut parts = body.split(':').map(|part| part.parse::<i32>().ok());
    let hours = parts.next()??;
    let minutes = parts.next().flatten().unwrap_or(0);
    let seconds = parts.next().flatten().unwrap_or(0);
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}
