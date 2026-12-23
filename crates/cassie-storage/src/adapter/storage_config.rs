use std::env;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::time::Duration;

use cntryl_midge::{
    AzureBlobConfig, AzureCredentialSource, CloudProviderConfig, CloudStorageLocation, GcsConfig,
    GcsCredentialSource, OpenOptions, S3CompatibleConfig, S3CredentialSource, WriteOptions,
};

use crate::adapter::CassieError;

mod cloud_wal_recovery;

const DEFAULT_CLOUD_CACHE_PATH: &str = "./.cassie-cloud-cache";
const DEFAULT_SQRZL_ENDPOINT: &str = "http://127.0.0.1:9000";
const DEFAULT_SQRZL_ACCESS_KEY: &str = "admin";
const DEFAULT_SQRZL_SECRET_KEY: &str = "sqrzl-secret";
const DEFAULT_SQRZL_BUCKET: &str = "cassie";
const ENV_WRITER_GENERATION: &str = "CASSIE_STORAGE_WRITER_GENERATION";
const ENV_WRITER_DRAIN_GRACE_MS: &str = "CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StorageWriterHandoff {
    pub(super) generation: NonZeroU64,
    pub(super) transaction_drain_grace: Option<Duration>,
}

impl StorageWriterHandoff {
    pub(super) fn midge_config(self) -> cntryl_midge::WriterHandoffConfig {
        let config = cntryl_midge::WriterHandoffConfig::new(self.generation.get());
        match self.transaction_drain_grace {
            Some(grace) => config.transaction_drain_grace(grace),
            None => config,
        }
    }
}

#[derive(Debug)]
pub(super) struct StorageConfig {
    pub(super) open_options: OpenOptions,
    pub(super) write_policy: WritePolicy,
    pub(super) writer_handoff: Option<StorageWriterHandoff>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WritePolicy {
    Local,
    CloudBackground,
}

impl WritePolicy {
    #[must_use]
    pub(super) fn compatibility_upgrade(self) -> WriteOptions {
        self.buffered()
    }

    #[must_use]
    pub(super) fn replayable(self) -> WriteOptions {
        self.buffered()
    }

    #[must_use]
    pub(super) fn buffered(self) -> WriteOptions {
        match self {
            Self::Local => WriteOptions::buffered(),
            Self::CloudBackground => WriteOptions::cloud_async(),
        }
    }
}

pub(super) fn open_config(data_dir: &Path) -> Result<StorageConfig, CassieError> {
    open_config_from(data_dir, &|key| env::var(key).ok())
}

pub(super) fn open_config_from(
    data_dir: &Path,
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<StorageConfig, CassieError> {
    open_config_from_with_memory_limits(data_dir, read_env, None, None)
}

pub(super) fn open_config_with_environment_memory_limits(
    data_dir: &Path,
    budget: Option<usize>,
    memtable: Option<usize>,
    cloud_flush_cap: Option<NonZeroUsize>,
    on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
) -> Result<StorageConfig, CassieError> {
    open_config_from_with_lease_loss(
        data_dir,
        &|key| env::var(key).ok(),
        budget,
        memtable,
        cloud_flush_cap,
        on_lease_loss,
    )
}

pub(super) fn open_config_with_memory_limits(
    data_dir: &Path,
    budget: Option<usize>,
    memtable: Option<usize>,
    cloud_wal_recovery: Option<usize>,
    cloud_flush_cap: Option<NonZeroUsize>,
    on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
) -> Result<StorageConfig, CassieError> {
    open_config_from_with_cloud_wal_recovery(
        data_dir,
        &|key| env::var(key).ok(),
        budget,
        memtable,
        cloud_wal_recovery,
        cloud_flush_cap,
        on_lease_loss,
    )
}

fn open_config_from_with_memory_limits(
    data_dir: &Path,
    read_env: &impl Fn(&str) -> Option<String>,
    budget: Option<usize>,
    memtable: Option<usize>,
) -> Result<StorageConfig, CassieError> {
    open_config_from_with_lease_loss(data_dir, read_env, budget, memtable, None, None)
}

fn open_config_from_with_lease_loss(
    data_dir: &Path,
    read_env: &impl Fn(&str) -> Option<String>,
    budget: Option<usize>,
    memtable: Option<usize>,
    cloud_flush_cap: Option<NonZeroUsize>,
    on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
) -> Result<StorageConfig, CassieError> {
    let (budget, recovery) = cloud_wal_recovery::environment_limits(read_env, budget)?;
    open_config_from_with_cloud_wal_recovery(
        data_dir,
        read_env,
        budget,
        memtable,
        recovery,
        cloud_flush_cap,
        on_lease_loss,
    )
}

fn open_config_from_with_cloud_wal_recovery(
    data_dir: &Path,
    read_env: &impl Fn(&str) -> Option<String>,
    budget: Option<usize>,
    memtable: Option<usize>,
    cloud_wal_recovery: Option<usize>,
    cloud_flush_cap: Option<NonZeroUsize>,
    on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
) -> Result<StorageConfig, CassieError> {
    let writer_handoff = writer_handoff_from_env(read_env)?;
    let mode = storage_mode_from(read_env);
    let (builder, write_policy) = match mode.as_str() {
        "memory" => {
            if writer_handoff.is_some() {
                return Err(unsupported(
                    "Midge writer handoff requires local or cloud storage; memory storage does not support it".to_string(),
                ));
            }
            (memory_open_options(), WritePolicy::Local)
        }
        "local" => (OpenOptions::local(data_dir), WritePolicy::Local),
        "cloud" => {
            let provider_name = required_env(read_env, "CASSIE_STORAGE_PROVIDER")?;
            let provider =
                build_cloud_provider_config(read_env, &provider_name.to_ascii_lowercase())?;
            let cache_path = env_non_empty(read_env, "CASSIE_STORAGE_CACHE_PATH")
                .unwrap_or_else(|| DEFAULT_CLOUD_CACHE_PATH.to_string());
            let prefix = env_non_empty(read_env, "CASSIE_STORAGE_PREFIX").unwrap_or_default();
            let write_policy = cloud_write_policy(read_env)?;
            (
                OpenOptions::cloud(cache_path, CloudStorageLocation::new(provider, prefix)),
                write_policy,
            )
        }
        _ => {
            return Err(unsupported(format!(
                "unsupported CASSIE_STORAGE_MODE='{mode}'; expected memory, local, or cloud"
            )))
        }
    };
    // A directed replacement can also retire the incumbent's native lease.
    // Its deployment generation remains owned by the operator.
    let builder = match (writer_handoff, on_lease_loss) {
        (Some(handoff), _) => builder.writer_handoff(handoff.midge_config()),
        (None, Some(notify)) if write_policy == WritePolicy::CloudBackground => {
            builder.on_lease_loss(notify)
        }
        _ => builder,
    };
    let open_options = cloud_wal_recovery::build_options(
        builder,
        write_policy,
        budget,
        memtable,
        cloud_wal_recovery,
        cloud_flush_cap,
    )?;
    Ok(StorageConfig {
        open_options,
        write_policy,
        writer_handoff,
    })
}

pub(super) fn storage_mode_from(read_env: &impl Fn(&str) -> Option<String>) -> String {
    env_non_empty(read_env, "CASSIE_STORAGE_MODE")
        .unwrap_or_else(|| "local".to_string())
        .to_ascii_lowercase()
}

fn writer_handoff_from_env(
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<Option<StorageWriterHandoff>, CassieError> {
    let generation = optional_env_value(read_env, ENV_WRITER_GENERATION)?;
    let drain_grace_ms = optional_env_value(read_env, ENV_WRITER_DRAIN_GRACE_MS)?;
    match (generation, drain_grace_ms) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(unsupported(format!(
            "{ENV_WRITER_DRAIN_GRACE_MS} requires {ENV_WRITER_GENERATION}"
        ))),
        (Some(generation), drain_grace_ms) => {
            let generation = generation
                .parse::<u64>()
                .ok()
                .and_then(NonZeroU64::new)
                .ok_or_else(|| {
                    unsupported(format!(
                        "{ENV_WRITER_GENERATION} must be a positive unsigned integer"
                    ))
                })?;
            let transaction_drain_grace = drain_grace_ms
                .map(|value| {
                    value
                        .parse::<u64>()
                        .map(Duration::from_millis)
                        .map_err(|_| {
                            unsupported(format!(
                                "{ENV_WRITER_DRAIN_GRACE_MS} must be an unsigned millisecond count"
                            ))
                        })
                })
                .transpose()?;
            Ok(Some(StorageWriterHandoff {
                generation,
                transaction_drain_grace,
            }))
        }
    }
}

/// Memory storage shares no files and has no other writer to fence against,
/// so its primary lease only guards this process. Midge fences a writer whose
/// renewal completes more than two thirds of a TTL late, and nothing lifts the
/// fence, so a host stalled past the default TTL would refuse writes until a
/// restart. The memory lease outlives any stall a running server survives.
pub(super) const MEMORY_LEASE_TTL: Duration = Duration::from_hours(365 * 24);

/// Options for an in-memory engine, with the [`MEMORY_LEASE_TTL`] lease.
pub(super) fn memory_open_options() -> cntryl_midge::OpenOptionsBuilder {
    OpenOptions::in_memory().lease_ttl(MEMORY_LEASE_TTL)
}

pub(super) fn reject_handoff_for_memory_storage() -> Result<(), CassieError> {
    reject_handoff_for_memory_storage_from(&|key| env::var(key).ok())
}

pub(super) fn writer_handoff_from_process_env() -> Result<Option<StorageWriterHandoff>, CassieError>
{
    writer_handoff_from_env(&|key| env::var(key).ok())
}

fn reject_handoff_for_memory_storage_from(
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<(), CassieError> {
    let writer_handoff = writer_handoff_from_env(read_env)?;
    if writer_handoff.is_some() {
        return Err(unsupported(
            "Midge writer handoff requires local or cloud storage; memory storage does not support it".to_string(),
        ));
    }
    Ok(())
}

fn optional_env_value(
    read_env: &impl Fn(&str) -> Option<String>,
    key: &str,
) -> Result<Option<String>, CassieError> {
    read_env(key)
        .map(|value| {
            let value = value.trim();
            if value.is_empty() {
                return Err(unsupported(format!("{key} must not be empty when set")));
            }
            Ok(value.to_string())
        })
        .transpose()
}

fn cloud_write_policy(
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<WritePolicy, CassieError> {
    match env_non_empty(read_env, "CASSIE_STORAGE_CLOUD_DURABILITY")
        .unwrap_or_else(|| "background".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "background" => Ok(WritePolicy::CloudBackground),
        "strict" => Err(unsupported(
            "strict cloud durability is unavailable under Cassie's buffered WAL policy".to_owned(),
        )),
        other => Err(unsupported(format!(
            "unsupported CASSIE_STORAGE_CLOUD_DURABILITY='{other}'; expected background"
        ))),
    }
}

/// Resolves the endpoint for a `sqrzl-*` development-emulator provider and
/// rejects anything but a loopback address. These providers always
/// authenticate with the compiled-in `admin`/`sqrzl-secret` credentials, so
/// pointing one at a real, non-loopback endpoint would silently leak those
/// credentials to whatever is listening there.
fn sqrzl_loopback_endpoint(
    read_env: &impl Fn(&str) -> Option<String>,
    provider: &str,
) -> Result<String, CassieError> {
    let endpoint = env_non_empty(read_env, "CASSIE_STORAGE_ENDPOINT")
        .unwrap_or_else(|| DEFAULT_SQRZL_ENDPOINT.to_string());
    if !endpoint_is_loopback(&endpoint) {
        return Err(unsupported(format!(
            "{provider} is a development emulator and only accepts a loopback \
             CASSIE_STORAGE_ENDPOINT (127.0.0.1, localhost, or ::1); received '{endpoint}'"
        )));
    }
    Ok(endpoint)
}

/// Accepts only `http`/`https` endpoints whose host is exactly `localhost`,
/// an address in `127.0.0.0/8`, or `[::1]`. The URL is parsed with the same
/// WHATWG parser the storage clients use, so the host checked here is the
/// host they connect to. Any userinfo (`user@host`) or percent-encoding in
/// the authority is rejected outright: both let a string that looks like a
/// loopback address resolve to a remote host.
fn endpoint_is_loopback(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some((_, rest)) = endpoint.split_once("://") else {
        return false;
    };
    let raw_authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or(rest);
    if raw_authority.contains(['@', '%']) {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

fn build_cloud_provider_config(
    read_env: &impl Fn(&str) -> Option<String>,
    provider: &str,
) -> Result<CloudProviderConfig, CassieError> {
    match provider {
        "sqrzl-s3" => Ok(CloudProviderConfig::s3_compatible_static(
            env_non_empty(read_env, "CASSIE_STORAGE_BUCKET")
                .unwrap_or_else(|| DEFAULT_SQRZL_BUCKET.to_string()),
            sqrzl_loopback_endpoint(read_env, provider)?,
            DEFAULT_SQRZL_ACCESS_KEY,
            DEFAULT_SQRZL_SECRET_KEY,
        )),
        "sqrzl-azure" => Ok(AzureBlobConfig::new(
            DEFAULT_SQRZL_ACCESS_KEY,
            env_non_empty(read_env, "CASSIE_STORAGE_CONTAINER")
                .unwrap_or_else(|| DEFAULT_SQRZL_BUCKET.to_string()),
        )
        .with_endpoint(sqrzl_loopback_endpoint(read_env, provider)?)
        .with_credentials(AzureCredentialSource::shared_key(
            DEFAULT_SQRZL_SECRET_KEY,
        ))
        .into()),
        "sqrzl-gcs" => Ok(GcsConfig::new(
            env_non_empty(read_env, "CASSIE_STORAGE_BUCKET")
                .unwrap_or_else(|| DEFAULT_SQRZL_BUCKET.to_string()),
        )
        .with_project_id("sqrzl")
        .with_endpoint(sqrzl_loopback_endpoint(read_env, provider)?)
        .with_credentials(GcsCredentialSource::hmac_key(
            DEFAULT_SQRZL_ACCESS_KEY,
            DEFAULT_SQRZL_SECRET_KEY,
        ))
        .into()),
        "aws-s3" => Ok(CloudProviderConfig::aws_s3(
            required_env(read_env, "CASSIE_STORAGE_BUCKET")?,
            required_region(read_env)?,
        )),
        "s3-compatible" => Ok(S3CompatibleConfig::new(
            required_env(read_env, "CASSIE_STORAGE_BUCKET")?,
            env_non_empty(read_env, "CASSIE_STORAGE_REGION")
                .unwrap_or_else(|| "us-east-1".to_string()),
            required_env(read_env, "CASSIE_STORAGE_ENDPOINT")?,
            S3CredentialSource::environment(),
        )
        .with_path_style(env_bool(
            read_env,
            "CASSIE_STORAGE_FORCE_PATH_STYLE",
            true,
        )?)
        .into()),
        "minio" => Ok(CloudProviderConfig::s3_compatible_env(
            required_env(read_env, "CASSIE_STORAGE_BUCKET")?,
            required_env(read_env, "CASSIE_STORAGE_ENDPOINT")?,
        )),
        "wasabi" => {
            let bucket = required_env(read_env, "CASSIE_STORAGE_BUCKET")?;
            let region = required_env(read_env, "CASSIE_STORAGE_REGION")?;
            let endpoint = env_non_empty(read_env, "CASSIE_STORAGE_ENDPOINT")
                .unwrap_or_else(|| format!("https://s3.{region}.wasabisys.com"));
            Ok(S3CompatibleConfig::new(
                bucket,
                region,
                endpoint,
                S3CredentialSource::environment(),
            )
            .with_path_style(true)
            .into())
        }
        "oci-s3" => {
            let bucket = required_env(read_env, "CASSIE_STORAGE_BUCKET")?;
            let namespace = required_env(read_env, "CASSIE_STORAGE_NAMESPACE")?;
            let region = required_env(read_env, "CASSIE_STORAGE_REGION")?;
            let endpoint = env_non_empty(read_env, "CASSIE_STORAGE_ENDPOINT").unwrap_or_else(|| {
                format!("https://{namespace}.compat.objectstorage.{region}.oraclecloud.com")
            });
            Ok(S3CompatibleConfig::new(
                bucket,
                region,
                endpoint,
                S3CredentialSource::environment(),
            )
            .with_path_style(env_bool(
                read_env,
                "CASSIE_STORAGE_FORCE_PATH_STYLE",
                false,
            )?)
            .into())
        }
        "azure-blob" => build_azure_blob_provider(read_env),
        "gcs" => build_gcs_provider(read_env),
        other => Err(unsupported(format!(
            "unsupported CASSIE_STORAGE_PROVIDER='{other}'; expected sqrzl-s3, sqrzl-azure, sqrzl-gcs, aws-s3, s3-compatible, minio, wasabi, oci-s3, azure-blob, or gcs"
        ))),
    }
}

fn build_azure_blob_provider(
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<CloudProviderConfig, CassieError> {
    let container = required_env(read_env, "CASSIE_STORAGE_CONTAINER").map_err(|_| {
        unsupported("azure-blob storage requires CASSIE_STORAGE_CONTAINER".to_string())
    })?;
    let mut provider = if let Some(connection_string) =
        env_non_empty(read_env, "AZURE_STORAGE_CONNECTION_STRING")
    {
        CloudProviderConfig::azure_blob_connection_string(container, connection_string)
    } else {
        let account = env_non_empty(read_env, "AZURE_STORAGE_ACCOUNT_NAME").ok_or_else(|| {
                unsupported(
                    "azure-blob storage requires AZURE_STORAGE_ACCOUNT_NAME or AZURE_STORAGE_CONNECTION_STRING"
                        .to_string(),
                )
            })?;
        if let Some(account_key) = env_non_empty(read_env, "AZURE_STORAGE_ACCOUNT_KEY") {
            CloudProviderConfig::azure_blob_shared_key(account, container, account_key)
        } else if let Some(sas_token) = env_non_empty(read_env, "AZURE_STORAGE_SAS_TOKEN") {
            CloudProviderConfig::azure_blob_sas(account, container, sas_token)
        } else {
            CloudProviderConfig::azure_blob(account, container)
        }
    };

    if let Some(endpoint) = env_non_empty(read_env, "CASSIE_STORAGE_ENDPOINT") {
        provider = provider
            .with_endpoint(endpoint)
            .map_err(|error| unsupported(error.to_string()))?;
    }
    Ok(provider)
}

fn build_gcs_provider(
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<CloudProviderConfig, CassieError> {
    let bucket = required_env(read_env, "CASSIE_STORAGE_BUCKET")?;
    let mut provider = match (
        env_non_empty(read_env, "GCS_HMAC_ACCESS_ID"),
        env_non_empty(read_env, "GCS_HMAC_SECRET"),
    ) {
        (Some(access_id), Some(secret)) => CloudProviderConfig::gcs_hmac(bucket, access_id, secret),
        (Some(_), None) | (None, Some(_)) => {
            return Err(unsupported(
                "gcs HMAC storage requires both GCS_HMAC_ACCESS_ID and GCS_HMAC_SECRET".to_string(),
            ))
        }
        (None, None) => {
            if let Some(path) = env_non_empty(read_env, "GOOGLE_APPLICATION_CREDENTIALS") {
                CloudProviderConfig::gcs_service_account_file(bucket, path)
            } else {
                CloudProviderConfig::gcs(bucket)
            }
        }
    };
    if let Some(project_id) = env_non_empty(read_env, "GOOGLE_CLOUD_PROJECT") {
        provider = provider
            .with_gcs_project_id(project_id)
            .map_err(|error| unsupported(error.to_string()))?;
    }
    if let Some(endpoint) = env_non_empty(read_env, "CASSIE_STORAGE_ENDPOINT") {
        provider = provider
            .with_endpoint(endpoint)
            .map_err(|error| unsupported(error.to_string()))?;
    }
    Ok(provider)
}

fn required_region(read_env: &impl Fn(&str) -> Option<String>) -> Result<String, CassieError> {
    env_non_empty(read_env, "CASSIE_STORAGE_REGION")
        .or_else(|| env_non_empty(read_env, "AWS_REGION"))
        .or_else(|| env_non_empty(read_env, "AWS_DEFAULT_REGION"))
        .ok_or_else(|| {
            unsupported(
                "aws-s3 storage requires CASSIE_STORAGE_REGION, AWS_REGION, or AWS_DEFAULT_REGION"
                    .to_string(),
            )
        })
}

fn required_env(
    read_env: &impl Fn(&str) -> Option<String>,
    key: &str,
) -> Result<String, CassieError> {
    env_non_empty(read_env, key).ok_or_else(|| unsupported(format!("cloud storage requires {key}")))
}

fn env_non_empty(read_env: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    read_env(key).and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn env_bool(
    read_env: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: bool,
) -> Result<bool, CassieError> {
    let Some(value) = env_non_empty(read_env, key) else {
        return Ok(default);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(unsupported(format!(
            "{key} must be true or false; received '{value}'"
        ))),
    }
}

fn unsupported(message: String) -> CassieError {
    CassieError::Unsupported(message)
}

#[cfg(test)]
#[path = "storage_config/cloud_flush_tests.rs"]
mod cloud_flush_tests;

#[cfg(test)]
#[path = "storage_config/cloud_replay_tests.rs"]
mod cloud_replay_tests;

#[cfg(test)]
#[path = "storage_config/writer_handoff_tests.rs"]
mod writer_handoff_tests;

#[cfg(test)]
#[path = "storage_config/memory_lease_tests.rs"]
mod memory_lease_tests;

#[cfg(test)]
#[path = "storage_config/tests.rs"]
mod tests;
