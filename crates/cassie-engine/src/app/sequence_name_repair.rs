//! Earlier versions stored the sequence of a `SERIAL` or identity column of a
//! table in the default schema as `"Tab"_id_seq` when the table name needed
//! quotes: a text that no SQL name reads back. Startup stores such a sequence
//! under the name a new table gets, `"Tab_id_seq"`, with its numbers, and
//! points every column default that names it there.

use super::Cassie;
use crate::catalog::{
    canonical_identifier_component, canonical_nextval_expression, parse_name, SequenceMeta,
};
use cassie_runtime::CassieError;

impl Cassie {
    /// Stores `sequence` under a name that reads back, if its name does not.
    /// The new record is written first and the old one deleted last, so a
    /// startup that stopped in between finishes the next time.
    pub(super) fn repair_sequence_name(
        &self,
        sequence: SequenceMeta,
    ) -> Result<SequenceMeta, CassieError> {
        let Some(local) = readable_local_name(&sequence.name) else {
            return Ok(sequence);
        };
        let reference = canonical_identifier_component(&local);
        let mut renamed = sequence.clone();
        renamed.name = self.midge.canonical_collection_name(&reference);
        // Another relation may have taken the name since.
        let taken = self.catalog.get_collection(&renamed.name).is_some()
            || self
                .midge
                .get_sequence(&renamed.name)?
                .is_some_and(|existing| {
                    existing.object_id != sequence.object_id
                        || existing.owned_by != sequence.owned_by
                });
        if taken {
            return Ok(sequence);
        }
        self.midge.put_sequence(&renamed)?;
        self.point_defaults_at(&sequence.name, &reference)?;
        self.midge.delete_sequence(&sequence.name)?;
        Ok(renamed)
    }

    /// Makes every column default that names the sequence `stored` name it as
    /// `reference`.
    fn point_defaults_at(&self, stored: &str, reference: &str) -> Result<(), CassieError> {
        for collection in self.catalog.list_collections_canonical() {
            let mut constraints = crate::catalog::constraints::attach_storage_constraints(
                self.midge.load_constraints(&collection.name)?,
            );
            let mut changed = false;
            for constraint in &mut constraints {
                if constraint.default_sequence.as_deref() == Some(stored) {
                    constraint.default_sequence = Some(reference.to_owned());
                    constraint.default_expression = Some(canonical_nextval_expression(reference));
                    changed = true;
                }
            }
            if changed {
                self.midge
                    .save_constraints(&collection.name, &constraints)?;
                self.catalog
                    .register_constraints(&collection.name, constraints);
            }
        }
        Ok(())
    }
}

/// The name a sequence stored as SQL cannot read should have: the quoted table
/// name it starts with is unquoted, so `"Tab"_id_seq` is `Tab_id_seq`. `None`
/// for a name that reads back.
fn readable_local_name(stored: &str) -> Option<String> {
    if !stored.ends_with("_seq") || parse_name(stored).is_ok() {
        return None;
    }
    let Some(body) = stored.strip_prefix('"') else {
        return Some(stored.to_owned());
    };
    let mut table = String::new();
    let mut characters = body.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character != '"' {
            table.push(character);
        } else if characters.next_if(|(_, next)| *next == '"').is_some() {
            table.push('"');
        } else {
            return Some(table + &body[index + 1..]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::readable_local_name;

    #[test]
    fn should_read_only_the_names_that_sql_cannot() {
        // Arrange
        let stored = [
            "\"Tab\"_id_seq",
            "\"a\"\"b\"_id_seq",
            "postgres.public.\"Tab_id_seq\"",
            "t_id_seq",
        ];

        // Act
        let readable = stored.map(readable_local_name);

        // Assert
        let expected = [Some("Tab_id_seq"), Some("a\"b_id_seq"), None, None];
        assert_eq!(readable, expected.map(|name| name.map(str::to_owned)));
    }
}
