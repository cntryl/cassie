//! The explicit hosted loopback provider witness runs after ordinary Tier 2 measurements.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[path = "sqrzl_hosted/contract.rs"]
mod contract;

const IMAGE_INDEX: &str = "sha256:559bf87a48e47823830f1569267f21e3350d89d9a6001e829005a0bee9a171a1";
const IMAGE: &str = "ghcr.io/sqrzl/sqrzl-emulator@sha256:2c4f70173717a2e93d8461c3b7331ac7e91132cb44aebad6b48fb8090566da26";
const INSPECT_IMAGE: &str = r#"{"id":{{json .Id}},"os":{{json .Os}},"arch":{{json .Architecture}},"digests":{{json .RepoDigests}}}"#;

pub(super) fn run_if_selected() {
    if std::env::consts::ARCH != "aarch64"
        || std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("GITHUB_WORKFLOW").as_deref() != Ok("Bench Tiers 1–3")
        || std::env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
        || std::env::var("GITHUB_REF").as_deref() != Ok("refs/heads/main")
        || std::env::var("BENCH_OWNER").as_deref() != Ok("tier2_subsystem_storage")
        || std::env::var("BENCH_PROFILE").as_deref() != Ok("full")
    {
        return;
    }
    let event = std::env::var_os("GITHUB_EVENT_PATH").expect("GitHub dispatch event path");
    let event = fs::read(event).expect("read GitHub dispatch event");
    if !contract::selected(&serde_json::from_slice(&event).expect("decode GitHub dispatch event")) {
        return;
    }
    let directory =
        PathBuf::from(std::env::var_os("STRESS_OUTPUT_DIR").expect("hosted evidence directory"))
            .join("networked-scratch-1674");
    fs::create_dir_all(&directory).expect("create hosted Sqrzl evidence directory");
    let mut receipt = json!({
        "source_revision": std::env::var("GITHUB_SHA").expect("GitHub source revision"),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").expect("GitHub run identity"),
        "runner_os": std::env::consts::OS,
        "runner_arch": std::env::consts::ARCH,
        "emulator_index_digest": IMAGE_INDEX,
        "emulator_platform_image": IMAGE,
        "probe_command": "cargo run --quiet --locked --release -p cassie-storage --features sqrzl-scratch-probe --example sqrzl_scratch",
        "probe_timeout_seconds": 1500,
        "commands": {},
    });
    let result = run(&directory, &mut receipt);
    receipt["status"] = json!(if result.is_ok() { "verified" } else { "failed" });
    receipt["failure_stage"] = json!(result.err());
    fs::write(
        directory.join("hosted-sqrzl.json"),
        serde_json::to_vec_pretty(&receipt).expect("encode hosted Sqrzl receipt"),
    )
    .expect("write hosted Sqrzl receipt");
    if let Err(stage) = result {
        panic!("hosted Sqrzl scratch witness failed at {stage}");
    }
}

fn run(directory: &Path, receipt: &mut Value) -> Result<(), &'static str> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("Cargo workspace directory");
    let head = checked(
        bounded("15s", "git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(workspace),
        "checkout_head",
        receipt,
    )?;
    let head = std::str::from_utf8(&head)
        .map_err(|_| "checkout_identity")?
        .trim();
    if !contract::hex_width(head, 40) || receipt["source_revision"].as_str() != Some(head) {
        return Err("checkout_identity");
    }

    checked(
        bounded("2m", "docker").args(["pull", "--platform", "linux/arm64", IMAGE]),
        "image_pull",
        receipt,
    )?;
    let image = resolve_image(receipt)?;
    let scratch = ScratchDirectory::new()?;
    let mut container = create_container(&image, receipt)?;
    let result = container
        .start(&image, receipt)
        .and_then(|()| run_probe(workspace, directory, &scratch.0, &container.id, receipt));
    let cleanup = container.remove(receipt);
    result.and(cleanup)
}

fn resolve_image(receipt: &mut Value) -> Result<String, &'static str> {
    let output = checked(
        bounded("20s", "docker").args(["image", "inspect", "--format", INSPECT_IMAGE, IMAGE]),
        "image_inspect",
        receipt,
    )?;
    let image: Value = serde_json::from_slice(&output).map_err(|_| "image_identity")?;
    let id = image["id"].as_str().ok_or("image_identity")?;
    if image["os"].as_str() != Some("linux")
        || image["arch"].as_str() != Some("arm64")
        || !id
            .strip_prefix("sha256:")
            .is_some_and(|digest| contract::hex_width(digest, 64))
        || !image["digests"]
            .as_array()
            .is_some_and(|digests| digests.iter().any(|digest| digest.as_str() == Some(IMAGE)))
    {
        return Err("image_identity");
    }
    receipt["emulator_local_image_id"] = json!(id);
    Ok(id.to_owned())
}

fn create_container(image: &str, receipt: &mut Value) -> Result<OwnedContainer, &'static str> {
    let output = checked(
        bounded("30s", "docker").args([
            "create",
            "--pull",
            "never",
            "--platform",
            "linux/arm64",
            "--publish",
            "127.0.0.1::9000/tcp",
            image,
        ]),
        "container_create",
        receipt,
    )?;
    let id = std::str::from_utf8(&output)
        .map_err(|_| "container_identity")?
        .trim();
    if !contract::hex_width(id, 64) {
        return Err("container_identity");
    }
    let container = OwnedContainer {
        id: id.to_owned(),
        removed: false,
    };
    receipt["container_id"] = json!(id);
    Ok(container)
}

fn run_probe(
    workspace: &Path,
    directory: &Path,
    scratch: &Path,
    container: &str,
    receipt: &mut Value,
) -> Result<(), &'static str> {
    let port = checked(
        bounded("20s", "docker").args(["port", container, "9000/tcp"]),
        "provider_port",
        receipt,
    )?;
    let socket = std::str::from_utf8(&port)
        .ok()
        .and_then(|value| value.trim().parse::<SocketAddrV4>().ok())
        .filter(|socket| *socket.ip() == Ipv4Addr::LOCALHOST && socket.port() != 0)
        .ok_or("loopback_binding")?;
    wait_for_listener(socket)?;
    let endpoint = format!("http://{socket}");
    receipt["provider_endpoint"] = json!(endpoint);

    let mut probe = bounded("25m", env!("CARGO"));
    probe.env_clear();
    for name in ["PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME"] {
        if let Some(value) = std::env::var_os(name) {
            probe.env(name, value);
        }
    }
    probe
        .env("CASSIE_STORAGE_ENDPOINT", endpoint)
        .env("SQRZL_SECRET_ACCESS_KEY", "sqrzl-secret")
        .env("TMPDIR", scratch)
        .current_dir(workspace)
        .args(["run", "--quiet", "--locked", "--release", "--target-dir"])
        .arg(scratch.join("target"))
        .args([
            "-p",
            "cassie-storage",
            "--features",
            "sqrzl-scratch-probe",
            "--example",
            "sqrzl_scratch",
        ]);
    let output = execution(&mut probe, "probe", receipt)?;
    let evidence = contract::collect(&output.stdout);
    let file = File::create(directory.join("sqrzl-scratch.jsonl")).map_err(|_| "probe_artifact")?;
    let mut file = BufWriter::new(file);
    for record in evidence.records {
        serde_json::to_writer(&mut file, &record).map_err(|_| "probe_artifact")?;
        file.write_all(b"\n").map_err(|_| "probe_artifact")?;
    }
    file.flush().map_err(|_| "probe_artifact")?;
    if !output.status.success() {
        return Err("probe_exit");
    }
    if !evidence.complete {
        return Err("probe_evidence");
    }
    Ok(())
}

fn wait_for_listener(socket: SocketAddrV4) -> Result<(), &'static str> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&socket.into(), Duration::from_millis(200)).is_ok() {
            return Ok(());
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
    Err("provider_readiness")
}

fn bounded(duration: &str, program: &str) -> Command {
    let mut command = Command::new("timeout");
    command
        .args(["--kill-after=5s", duration, program])
        .stdin(Stdio::null());
    command
}

fn execution(
    command: &mut Command,
    stage: &'static str,
    receipt: &mut Value,
) -> Result<Output, &'static str> {
    let output = command.output().map_err(|_| stage)?;
    receipt["commands"][stage] = json!({
        "success": output.status.success(),
        "exit_code": output.status.code(),
    });
    Ok(output)
}

fn checked(
    command: &mut Command,
    stage: &'static str,
    receipt: &mut Value,
) -> Result<Vec<u8>, &'static str> {
    let output = execution(command, stage, receipt)?;
    output
        .status
        .success()
        .then_some(output.stdout)
        .ok_or(stage)
}

struct OwnedContainer {
    id: String,
    removed: bool,
}

impl OwnedContainer {
    fn start(&self, image: &str, receipt: &mut Value) -> Result<(), &'static str> {
        let output = checked(
            bounded("20s", "docker").args(["inspect", "--format", "{{.Image}}", &self.id]),
            "container_inspect",
            receipt,
        )?;
        if std::str::from_utf8(&output).map(str::trim) != Ok(image) {
            return Err("container_image_identity");
        }
        checked(
            bounded("30s", "docker").args(["start", &self.id]),
            "container_start",
            receipt,
        )?;
        Ok(())
    }

    fn remove(&mut self, receipt: &mut Value) -> Result<(), &'static str> {
        checked(
            bounded("30s", "docker").args(["rm", "--force", "--volumes", &self.id]),
            "container_remove",
            receipt,
        )?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for OwnedContainer {
    fn drop(&mut self) {
        if !self.removed {
            let _ = bounded("30s", "docker")
                .args(["rm", "--force", "--volumes", &self.id])
                .output();
        }
    }
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Result<Self, &'static str> {
        let root = std::env::var_os("RUNNER_TEMP").ok_or("runner_scratch")?;
        let directory = PathBuf::from(root).join(format!("cassie-sqrzl-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).map_err(|_| "runner_scratch")?;
        Ok(Self(directory))
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
