use super::{identity, log_filter, subscriber_test_lock, Arc, ExportStatus, Mutex, TraceConfig};
use tracing_subscriber::prelude::*;

fn environment<'a>(
    variables: &'a [(&'a str, &'a str)],
) -> impl Fn(&str) -> Option<String> + Copy + 'a {
    move |key| {
        variables
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn startup_log(variables: &[(&str, &str)]) -> String {
    let output = Captured::default();
    let writer = output.clone();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_filter(log_filter()),
    );
    let read = environment(variables);
    tracing::subscriber::with_default(subscriber, || {
        let configured = TraceConfig::from_env_reader(read).map(|config| config.is_some());
        ExportStatus::new(read, configured).report();
    });
    let bytes = output.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn should_warn_naming_the_switch_when_an_endpoint_is_set_but_export_is_off() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let variables = [(
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "http://private-collector:4317",
    )];

    // Act
    let log = startup_log(&variables);

    // Assert
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("export=\"disabled\""));
    assert!(log.contains("OTEL_ENABLED is not set"));
    assert!(log
        .lines()
        .any(|line| line.contains("WARN") && line.contains("OTEL_ENABLED=true")));
    assert!(!log.contains("private-collector"));
}

#[test]
fn should_report_the_export_state_once_without_a_warning() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let variables = [("OTEL_ENABLED", "true")];

    // Act
    let (enabled, unset) = (startup_log(&variables), startup_log(&[]));

    // Assert
    assert_eq!(enabled.lines().count(), 1);
    assert!(enabled.contains("export=\"enabled\""));
    assert_eq!(unset.lines().count(), 1);
    assert!(unset.contains("export=\"disabled\""));
    assert!(!unset.contains("WARN"));
}

#[test]
fn should_reject_an_unknown_storage_span_switch() {
    // Arrange
    let variables = [("OTEL_ENABLED", "true"), ("CASSIE_OTEL_STORAGE_SPANS", "0")];

    // Act
    let config = TraceConfig::from_env_reader(environment(&variables));

    // Assert
    assert!(config.is_err());
}

#[test]
fn should_identify_this_instance_of_a_build() {
    // Arrange
    let configured =
        "deployment.environment.name=staging,service.instance.id=node%2Da,host.name=private-host";

    // Act
    let (defaults, again, overridden) = (
        identity::attributes(None),
        identity::attributes(None),
        identity::attributes(Some(configured)),
    );
    let version = identity::build_version(Some("0123abc"));

    // Assert
    assert_eq!(defaults, again);
    let value = |attributes: &[opentelemetry::KeyValue], key: &str| {
        attributes
            .iter()
            .find(|attribute| attribute.key.as_str() == key)
            .map(|attribute| attribute.value.to_string())
    };
    assert!(uuid::Uuid::parse_str(&value(&defaults, "service.instance.id").unwrap()).is_ok());
    assert_eq!(value(&defaults, "deployment.environment.name"), None);
    assert_eq!(
        value(&overridden, "service.instance.id").as_deref(),
        Some("node-a")
    );
    assert_eq!(
        value(&overridden, "deployment.environment.name").as_deref(),
        Some("staging")
    );
    assert_eq!(value(&overridden, "host.name"), None);
    assert_eq!(version, format!("{}+0123abc", env!("CARGO_PKG_VERSION")));
}
