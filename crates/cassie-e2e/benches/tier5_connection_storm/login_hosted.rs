//! The manual full Endurance owner runs the existing login fixture under an
//! isolated combined client/server Linux quota after its ordinary run.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

use super::{login, login_quota, OWNER};

pub(super) const CHILD_ARGUMENT: &str = "--hosted-login-profile";
const RUNTIME_IMAGE: &str = "ubuntu:24.04";

pub(super) fn selected() -> bool {
    std::env::consts::ARCH == "aarch64"
        && std::env::var("GITHUB_WORKFLOW").is_ok_and(|value| value == "Bench Endurance")
        && std::env::var("GITHUB_EVENT_NAME").is_ok_and(|value| value == "workflow_dispatch")
        && std::env::var("BENCH_OWNER").is_ok_and(|value| value == OWNER)
        && std::env::var("BENCH_PROFILE").is_ok_and(|value| value == "full")
}

pub(super) fn run() {
    let directory =
        PathBuf::from(std::env::var_os("STRESS_OUTPUT_DIR").expect("hosted output directory"))
            .join("password-login-2072");
    std::fs::create_dir_all(&directory).expect("create password-login evidence directory");
    let executable = std::env::current_exe().expect("exact connection-storm executable");
    let identity = json!({
        "source_revision": std::env::var("GITHUB_SHA").ok(),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").ok(),
        "runner_image": std::env::var("ImageOS").ok(),
        "runner_image_version": std::env::var("ImageVersion").ok(),
        "runtime_image_tag": RUNTIME_IMAGE,
        "cpu_scope": "combined_benchmark_client_and_cassie_server",
    });
    std::fs::write(
        directory.join("hosted-profile.json"),
        serde_json::to_vec_pretty(&identity).expect("encode hosted login provenance"),
    )
    .expect("write hosted login provenance");
    capture(
        Command::new("sha256sum").arg(&executable),
        &directory,
        "executable-sha256",
    );
    require_symbols(&executable, &directory);

    capture(
        Command::new("docker").args(["pull", "--platform", "linux/arm64", RUNTIME_IMAGE]),
        &directory,
        "docker-pull",
    );
    let image = capture(
        Command::new("docker").args(["image", "inspect", RUNTIME_IMAGE]),
        &directory,
        "runtime-image",
    );
    let image: serde_json::Value =
        serde_json::from_str(&image).expect("parse Docker image identity");
    let image = &image[0];
    assert!(image["Architecture"] == "arm64" && image["Os"] == "linux");
    let image_id = image["Id"].as_str().expect("immutable runtime image ID");
    let container = create_container(&executable, image_id, &directory);
    let profile =
        File::create(directory.join("login-profile.jsonl")).expect("create login samples artifact");
    let log =
        File::create(directory.join("login-profile.log")).expect("create login stderr artifact");
    let status = Command::new("timeout")
        .args([
            "--kill-after=5s",
            "5m",
            "docker",
            "start",
            "--attach",
            &container.0,
        ])
        .stdin(Stdio::null())
        .stdout(profile)
        .stderr(log)
        .status()
        .expect("run isolated password-login profiler");
    std::fs::write(directory.join("exit-status.txt"), format!("{status}\n"))
        .expect("write password-login exit status");
    assert!(
        status.success(),
        "isolated password-login profile failed: {status}"
    );
}

fn create_container(executable: &Path, image_id: &str, directory: &Path) -> OwnedContainer {
    let mount = format!(
        "type=bind,source={},target=/bench-login,readonly",
        executable.display()
    );
    let created = Command::new("docker")
        .args([
            "create",
            "--pull",
            "never",
            "--platform",
            "linux/arm64",
            "--network",
            "none",
            "--cgroupns",
            "private",
            "--cpus",
            "1",
            "--memory",
            "2g",
            "--memory-swap",
            "2g",
            "--read-only",
            "--user",
            "65532:65532",
            "--tmpfs",
            "/tmp:mode=1777",
            "--workdir",
            "/tmp",
            "--mount",
            &mount,
            "--env",
            "CASSIE_STORAGE_MODE=memory",
            image_id,
            "/bench-login",
            CHILD_ARGUMENT,
        ])
        .output()
        .expect("create isolated password-login container");
    let container = created.status.success().then(|| {
        let id = std::str::from_utf8(&created.stdout).expect("container ID encoding");
        OwnedContainer(id.trim().to_owned())
    });
    record_output(&created, directory, "container-create");
    container.expect("created password-login container")
}

fn capture(command: &mut Command, directory: &Path, label: &str) -> String {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("start {label}: {error}"));
    record_output(&output, directory, label);
    String::from_utf8(output.stdout).expect("UTF-8 command output")
}

fn record_output(output: &std::process::Output, directory: &Path, label: &str) {
    std::fs::write(directory.join(format!("{label}.txt")), &output.stdout)
        .expect("write command output");
    std::fs::write(directory.join(format!("{label}.log")), &output.stderr)
        .expect("write command errors");
    assert!(output.status.success(), "{label} failed: {}", output.status);
}

fn require_symbols(executable: &Path, directory: &Path) {
    let output = Command::new("nm")
        .args(["--demangle", "--defined-only"])
        .arg(executable)
        .output()
        .expect("inspect exact benchmark symbols");
    std::fs::write(directory.join("symbols.log"), &output.stderr)
        .expect("write symbol inspection errors");
    assert!(output.status.success(), "inspect exact benchmark symbols");
    let symbols = String::from_utf8_lossy(&output.stdout);
    let matches: Vec<_> = symbols
        .lines()
        .filter(|line| {
            line.contains("cassie_engine::app::auth::verify_password") || line.contains("argon2::")
        })
        .collect();
    std::fs::write(
        directory.join("verification-symbols.txt"),
        matches.join("\n"),
    )
    .expect("write login symbol evidence");
    assert!(
        !matches.is_empty(),
        "the benchmark executable has no verification symbols"
    );
}

struct OwnedContainer(String);

impl Drop for OwnedContainer {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.0])
            .output();
    }
}

pub(super) fn run_child() {
    let read = |name| std::fs::read_to_string(format!("/sys/fs/cgroup/{name}"));
    let cpu = read("cpu.max");
    let memory = read("memory.max");
    let swap = read("memory.swap.max");
    println!(
        "{}",
        json!({
            "event": "hosted_password_login_quota",
            "cpu_scope": "combined_benchmark_client_and_cassie_server",
            "cpu_max": cpu.as_deref().ok().map(str::trim),
            "memory_max": memory.as_deref().ok().map(str::trim),
            "memory_swap_max": swap.as_deref().ok().map(str::trim),
        })
    );
    assert!(
        login_quota::is_hosted_quota(
            &cpu.expect("read effective CPU quota"),
            &memory.expect("read effective memory limit"),
            &swap.expect("read effective swap limit"),
        ),
        "hosted profile requires one CPU, 2 GiB RAM and zero swap"
    );
    login::run();
}
