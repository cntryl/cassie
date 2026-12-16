//! Isolated local storage for unit tests of behavior that memory storage
//! omits, such as the CF2 plan cache (#1910).

use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;

use super::Cassie;
use crate::config::CassieRuntimeConfig;

/// A started Cassie on its own local data directory, removed on drop.
pub(crate) struct LocalTestCassie {
    cassie: Option<Arc<Cassie>>,
    path: PathBuf,
}

impl LocalTestCassie {
    pub(crate) fn start(label: &str, config: CassieRuntimeConfig) -> Self {
        let path = std::env::temp_dir().join(format!("cassie-{label}-{}", uuid::Uuid::new_v4()));
        let cassie =
            Cassie::new_local_with_data_dir_and_config(&path, config).expect("local fixture");
        cassie.startup().expect("start local fixture");
        Self {
            cassie: Some(Arc::new(cassie)),
            path,
        }
    }
}

impl Deref for LocalTestCassie {
    type Target = Arc<Cassie>;

    fn deref(&self) -> &Self::Target {
        self.cassie.as_ref().expect("open fixture")
    }
}

impl Drop for LocalTestCassie {
    fn drop(&mut self) {
        drop(self.cassie.take());
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
