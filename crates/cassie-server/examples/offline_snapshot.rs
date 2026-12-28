#[cfg(test)]
mod tests {
    use super::rehearse;
    use cassie::{Cassie, CassieRuntimeConfig};
    use std::path::Path;

    struct Fixture(std::path::PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn open(path: &Path) -> Cassie {
        let engine = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
            .expect("open local storage");
        engine.startup().expect("start engine");
        engine
    }

    /// Refs #1753
    #[test]
    fn should_reopen_a_restored_quiescent_store() {
        // Arrange
        let fixture = Fixture(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let source = fixture.0.join("source");
        let snapshot = fixture.0.join("snapshot");
        let target = fixture.0.join("target");
        let engine = open(&source);
        let session = engine.create_session("tester", None);
        for sql in [
            "CREATE TABLE orders (id INT PRIMARY KEY, score INT)",
            "CREATE INDEX orders_score ON orders (score)",
            "INSERT INTO orders VALUES (1, 10)",
        ] {
            engine.execute_sql(&session, sql, vec![]).unwrap();
        }
        engine.shutdown();
        drop(session);
        drop(engine);

        // Act
        let receipt = rehearse(&source, &snapshot, &target).unwrap();
        let restored = open(&target);
        let session = restored.create_session("tester", None);
        let result = restored.execute_sql(&session, "SELECT score FROM orders WHERE score = 10", vec![]).unwrap();

        // Assert
        assert_eq!(result.rows(), &[vec![cassie::types::Value::Int64(10)]]);
        assert!(receipt.manifest.data_epoch > 0);
        restored.shutdown();
    }

    /// Refs #1753
    #[test]
    fn should_refuse_a_nonempty_target_before_creating_a_snapshot() {
        // Arrange
        let fixture = Fixture(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let source = fixture.0.join("source");
        let snapshot = fixture.0.join("snapshot");
        let target = fixture.0.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep"), b"existing").unwrap();

        // Act
        let result = rehearse(&source, &snapshot, &target);

        // Assert
        assert!(result.unwrap_err().to_string().contains("empty"));
        assert!(!snapshot.exists());
        assert_eq!(std::fs::read(target.join("keep")).unwrap(), b"existing");
    }

    /// Refs #1753
    #[test]
    fn should_refuse_a_restore_target_inside_the_source() {
        // Arrange
        let fixture = Fixture(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let source = fixture.0.join("source");
        let snapshot = fixture.0.join("snapshot");
        let target = source.join("nested");
        std::fs::create_dir_all(&source).unwrap();

        // Act
        let result = rehearse(&source, &snapshot, &target);

        // Assert
        assert!(result.unwrap_err().to_string().contains("overlap"));
        assert!(!snapshot.exists());
        assert!(!target.exists());
    }
}
