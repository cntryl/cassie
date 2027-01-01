//! The sizes of the files that Midge stores, without reading what is in them.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{CassieError, Midge, DEFAULT_FAMILY_NAME};

const FAMILY_SCHEMA: &str = "schema";
const FAMILY_DATA: &str = "data";
const FAMILY_TEMP: &str = "temp";
const FAMILY_DEFAULT: &str = "default";
/// Files of a family that no current database owns, such as one being created.
const FAMILY_OTHER: &str = "other";

/// File sizes differ from the size of the live rows: files are compressed, can
/// hold superseded versions, and do not hold writes that wait for a flush.
/// Memory storage has no files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FileSizeReport {
    /// Whether the sizes could be read. All of them are 0 otherwise.
    pub supported: bool,
    pub file_bytes: u64,
    pub files: u64,
    pub families: BTreeMap<String, FileSizes>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FileSizes {
    pub file_bytes: u64,
    pub files: u64,
}

impl FileSizes {
    fn add(&mut self, bytes: u64) {
        self.file_bytes = self.file_bytes.saturating_add(bytes);
        self.files = self.files.saturating_add(1);
    }
}

impl FileSizeReport {
    /// A report without sizes, and the reason for it.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            errors: vec![reason.into()],
            families: empty_families(),
            ..Self::default()
        }
    }
}

fn empty_families() -> BTreeMap<String, FileSizes> {
    [
        FAMILY_SCHEMA,
        FAMILY_DATA,
        FAMILY_TEMP,
        FAMILY_DEFAULT,
        FAMILY_OTHER,
    ]
    .into_iter()
    .map(|family| (family.to_owned(), FileSizes::default()))
    .collect()
}

impl Midge {
    /// The stored files of each family and database. This asks Midge for its
    /// file list and reads no keys or values.
    pub fn file_size_report(&self) -> FileSizeReport {
        self.read_file_sizes()
            .unwrap_or_else(|error| FileSizeReport::unavailable(error.to_string()))
    }

    fn read_file_sizes(&self) -> Result<FileSizeReport, CassieError> {
        let layout = self.storage_layout().ok_or_else(|| {
            CassieError::StorageBootstrap("storage families are not ready".to_owned())
        })?;
        let mut families = empty_families();
        let mut owners = BTreeMap::from([
            (layout.schema.id(), FAMILY_SCHEMA.to_owned()),
            (layout.temp.id(), FAMILY_TEMP.to_owned()),
        ]);
        if let Some(family) = self.engine.get_column_family(DEFAULT_FAMILY_NAME) {
            owners.insert(family.id(), FAMILY_DEFAULT.to_owned());
        }
        for (name, family) in &layout.database_families {
            let name = format!("database:{name}");
            families.insert(name.clone(), FileSizes::default());
            owners.insert(family.id(), name);
        }

        let mut total = FileSizes::default();
        let stored = self.engine.metrics().get_storage_layout()?;
        for file in stored.levels.iter().flat_map(|level| &level.files) {
            let owner = owners.get(&file.cf_id).map_or(FAMILY_OTHER, String::as_str);
            total.add(file.size_bytes);
            families
                .entry(owner.to_owned())
                .or_default()
                .add(file.size_bytes);
            if owner.starts_with("database:") {
                families
                    .entry(FAMILY_DATA.to_owned())
                    .or_default()
                    .add(file.size_bytes);
            }
        }
        Ok(FileSizeReport {
            supported: true,
            file_bytes: total.file_bytes,
            files: total.files,
            families,
            errors: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::StorageFamily;

    /// Refs #2760.
    #[test]
    fn should_report_file_sizes_for_each_database_after_a_flush() {
        // Arrange
        let directory =
            std::env::temp_dir().join(format!("cassie-file-sizes-{}", uuid::Uuid::new_v4()));
        let midge = Midge::new_with_data_dir(&directory).expect("local fixture");
        midge.ensure_families_ready().expect("families");
        midge
            .create_database("empty", None)
            .expect("empty database");
        let database = midge.default_database.clone();
        midge
            .raw_put(StorageFamily::Data, b"key", b"value")
            .expect("write a row");
        let before = midge.file_size_report();
        let family = midge.database_family(&database).expect("database family");

        // Act
        midge.engine.flush_cf(&family).expect("flush");
        let after = midge.file_size_report();

        // Assert
        let stored = after.families[&format!("database:{database}")];
        assert!(before.supported && after.supported);
        assert!(stored.files > before.families[FAMILY_DATA].files);
        assert!(stored.file_bytes > 0);
        assert_eq!(after.families[FAMILY_DATA], stored);
        assert_eq!(after.families["database:empty"], FileSizes::default());
        assert_eq!(after.families[FAMILY_OTHER], FileSizes::default());
        let physical = [FAMILY_SCHEMA, FAMILY_DATA, FAMILY_TEMP, FAMILY_DEFAULT];
        assert_eq!(
            after.file_bytes,
            physical
                .map(|name| after.families[name].file_bytes)
                .iter()
                .sum::<u64>()
        );
        assert_eq!(
            after.files,
            physical
                .map(|name| after.families[name].files)
                .iter()
                .sum::<u64>()
        );

        drop(midge);
        std::fs::remove_dir_all(directory).expect("remove fixture");
    }

    /// Refs #2760.
    #[test]
    fn should_report_no_files_for_memory_storage() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory fixture");
        midge
            .raw_put(StorageFamily::Data, b"key", b"value")
            .expect("write a row");
        let family = midge.database_family("postgres").expect("database family");
        midge.engine.flush_cf(&family).expect("flush");

        // Act
        let report = midge.file_size_report();

        // Assert
        assert!(report.supported);
        assert_eq!((report.files, report.file_bytes), (0, 0));
    }
}
