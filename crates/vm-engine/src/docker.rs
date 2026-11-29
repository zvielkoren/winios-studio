//! Pure helpers for the `docker` CLI: argument builders and output parsers.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;
use winios_core::{CoreError, VmConfig, VmPhase, VmState};

use crate::volume::{
    docker_desktop_path, virtfs_qemu_args, CONTAINER_RECOVERY_DIR, CONTAINER_SHARE_DIR,
};

/// Port the Docker-OSX guest's sshd listens on inside the container.
pub const GUEST_SSH_PORT: u16 = 10022;

/// QEMU VNC display used for the headless guest console (`-vnc 0.0.0.0:99` → TCP 5999).
pub const GUEST_VNC_DISPLAY: u16 = 99;

/// Port of the guest console inside the container (`5900 + GUEST_VNC_DISPLAY`).
pub const GUEST_VNC_PORT: u16 = 5900 + GUEST_VNC_DISPLAY;

/// Host port the guest console is published on — bound to `127.0.0.1` only, because
/// QEMU's VNC server is unauthenticated. Needed to finish the first-boot macOS install.
pub const HOST_VNC_PORT: u16 = 5999;

/// `localhost:port` address to point a VNC viewer at.
pub fn vnc_address() -> String {
    format!("localhost:{HOST_VNC_PORT}")
}

/// Label attached to containers created by WinIOS Studio.
pub const MANAGED_LABEL: &str = "io.winios.managed=true";

/// `State` object of `docker inspect` (subset).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ContainerState {
    /// `created`, `running`, `paused`, `restarting`, `removing`, `exited` or `dead`.
    pub status: String,
    pub running: bool,
    pub paused: bool,
    pub restarting: bool,
    #[serde(rename = "OOMKilled")]
    pub oom_killed: bool,
    pub dead: bool,
    pub exit_code: i64,
    pub error: String,
    pub started_at: String,
    pub finished_at: String,
}

/// Parse the output of `docker inspect --format "{{json .State}}" <name>`.
pub fn parse_inspect_state(stdout: &str) -> Result<ContainerState, CoreError> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| CoreError::parse("docker inspect state", "empty output"))?;
    if !line.starts_with('{') {
        return Err(CoreError::parse(
            "docker inspect state",
            format!("expected a JSON object, got {line:?}"),
        ));
    }
    serde_json::from_str(line).map_err(|e| CoreError::parse("docker inspect state", e.to_string()))
}

/// Map a container state (+ SSH reachability, only meaningful while running) to a
/// [`VmState`].
pub fn vm_state_for(state: &ContainerState, ssh_reachable: bool) -> VmState {
    let status = state.status.to_ascii_lowercase();
    let (phase, message) = if state.dead || status == "dead" {
        (
            VmPhase::Error,
            Some(non_empty_or(&state.error, "container is dead")),
        )
    } else if state.restarting || status == "restarting" {
        (
            VmPhase::Starting,
            Some("container is restarting".to_string()),
        )
    } else if status == "removing" {
        (
            VmPhase::Stopping,
            Some("container is being removed".to_string()),
        )
    } else if state.paused || status == "paused" {
        (VmPhase::Stopped, Some("container is paused".to_string()))
    } else if state.running || status == "running" {
        if ssh_reachable {
            (VmPhase::Running, None)
        } else {
            (
                VmPhase::Booting,
                Some("container running, waiting for macOS SSH".to_string()),
            )
        }
    } else if !state.error.trim().is_empty() {
        (VmPhase::Error, Some(state.error.trim().to_string()))
    } else if state.oom_killed {
        (
            VmPhase::Error,
            Some(format!(
                "container was killed (out of memory, exit code {})",
                state.exit_code
            )),
        )
    } else if status == "created" {
        (
            VmPhase::Stopped,
            Some("container created, never started".to_string()),
        )
    } else if state.exit_code != 0 {
        (
            VmPhase::Stopped,
            Some(format!("container exited with code {}", state.exit_code)),
        )
    } else {
        (VmPhase::Stopped, None)
    };
    VmState { phase, message }
}

fn non_empty_or(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

/// Classification of a failed `docker` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerFailure {
    /// The named container / object does not exist.
    NoSuchContainer,
    /// The Docker daemon (Docker Desktop) is not running or unreachable.
    DaemonUnavailable,
    /// Anything else.
    Other,
}

/// Classify a docker CLI error message (stderr).
pub fn classify_docker_error(stderr: &str) -> DockerFailure {
    let s = stderr.to_ascii_lowercase();
    if s.contains("no such object") || s.contains("no such container") {
        DockerFailure::NoSuchContainer
    } else if s.contains("cannot connect to the docker daemon")
        || s.contains("error during connect")
        || s.contains("is the docker daemon running")
        || s.contains("docker daemon is not running")
        || s.contains("docker desktop is not running")
        || s.contains("dockerdesktoplinuxengine")
        || s.contains("the system cannot find the file specified")
    {
        DockerFailure::DaemonUnavailable
    } else {
        DockerFailure::Other
    }
}

/// `docker inspect` arguments for the container state.
pub fn inspect_args(container: &str) -> Vec<String> {
    [
        "inspect",
        "--type",
        "container",
        "--format",
        "{{json .State}}",
        container,
    ]
    .map(String::from)
    .to_vec()
}

/// `docker stats` arguments for a single JSON sample.
pub fn stats_args(container: &str) -> Vec<String> {
    ["stats", "--no-stream", "--format", "{{json .}}", container]
        .map(String::from)
        .to_vec()
}

/// Extra knobs for [`create_args`] that are not part of [`VmConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOptions {
    /// Host directory with `BaseSystem.dmg` + `BaseSystem.chunklist`, mounted
    /// read-only at [`CONTAINER_RECOVERY_DIR`].
    pub recovery_dir: Option<PathBuf>,
    /// Run QEMU without a display (`-display none`), exposing the console over VNC on
    /// `127.0.0.1:`[`HOST_VNC_PORT`] instead.
    pub headless: bool,
    /// Additional `KEY=VALUE` environment variables.
    pub extra_env: Vec<(String, String)>,
    /// Keep the macOS disk (and the converted recovery image) in the named volume
    /// [`disk_volume_name`] instead of inside the container, so recreating the
    /// container keeps the installed macOS. The volume is prepared by
    /// [`prepare_disk_args`] before `docker create`.
    pub persistent_disk: bool,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            recovery_dir: None,
            headless: true,
            extra_env: Vec::new(),
            persistent_disk: true,
        }
    }
}

/// Mount point of the persistent disk volume inside the container.
pub const CONTAINER_DISK_DIR: &str = "/winios/disk";
/// File name of the macOS system disk (qcow2) in the disk volume.
pub const DISK_IMAGE_FILE: &str = "mac_hdd_ng.img";
/// File name of the converted recovery image (qcow2) in the disk volume.
pub const BASESYSTEM_IMAGE_FILE: &str = "BaseSystem.img";
/// UID/GID of the `arch` user QEMU runs as inside Docker-OSX.
const DOCKER_OSX_UID: u32 = 1000;

/// Name of the Docker volume that holds the macOS disk of `container`.
pub fn disk_volume_name(container: &str) -> String {
    format!("{container}-disk")
}

/// Where Docker-OSX's `Launch.sh` reads the recovery image from (hard-coded there;
/// `BASESYSTEM_IMAGE` only controls its download check).
pub const DOCKER_OSX_BASESYSTEM_PATH: &str = "/home/arch/OSX-KVM/BaseSystem.img";

/// Shell script run (as root) by [`prepare_disk_args`]: creates the macOS disk at the
/// configured size unless it exists, converts the cached `BaseSystem.dmg` (when the
/// cache is mounted at [`CONTAINER_RECOVERY_DIR`]) so Docker-OSX does not download it
/// again, and hands the files to the `arch` user. Fails when the cache is mounted
/// but holds no `BaseSystem.dmg`, because the container would then not start.
///
/// Docker-OSX itself ignores `SIZE` (its disk is baked into the image), which is why
/// the disk is created here.
pub fn disk_prepare_script(disk_gb: u32) -> String {
    format!(
        "set -e; cd {CONTAINER_DISK_DIR}; \
         [ -s {DISK_IMAGE_FILE} ] || qemu-img create -f qcow2 {DISK_IMAGE_FILE} {disk_gb}G; \
         if [ ! -s {BASESYSTEM_IMAGE_FILE} ] && [ -d {CONTAINER_RECOVERY_DIR} ]; then \
         qemu-img convert {CONTAINER_RECOVERY_DIR}/BaseSystem.dmg -O qcow2 -c {BASESYSTEM_IMAGE_FILE}.part \
         && mv {BASESYSTEM_IMAGE_FILE}.part {BASESYSTEM_IMAGE_FILE}; fi; \
         chown -R {DOCKER_OSX_UID}:{DOCKER_OSX_UID} {CONTAINER_DISK_DIR}"
    )
}

/// `docker run` arguments that prepare the persistent disk volume (see
/// [`disk_prepare_script`]). Safe to run repeatedly: existing files are kept.
pub fn prepare_disk_args(config: &VmConfig, recovery_dir: Option<&std::path::Path>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "run".into(),
        "--rm".into(),
        "--user".into(),
        "root".into(),
        "--entrypoint".into(),
        "/bin/bash".into(),
        "-v".into(),
        format!(
            "{}:{CONTAINER_DISK_DIR}",
            disk_volume_name(&config.container_name)
        ),
    ];
    if let Some(dir) = recovery_dir {
        args.push("-v".into());
        args.push(format!(
            "{}:{CONTAINER_RECOVERY_DIR}:ro",
            docker_desktop_path(dir)
        ));
    }
    args.push(config.image.clone());
    args.push("-c".into());
    args.push(disk_prepare_script(config.disk_gb));
    args
}

/// OpenCore config with serial generation, used by Monterey and Ventura.
pub const MASTER_PLIST_DEFAULT: &str =
    "https://raw.githubusercontent.com/sickcodes/osx-serial-generator/master/config-custom.plist";
/// OpenCore config for Sonoma and later (Docker-OSX README).
pub const MASTER_PLIST_SONOMA: &str =
    "https://raw.githubusercontent.com/sickcodes/osx-serial-generator/master/config-custom-sonoma.plist";
/// QEMU CPU model Docker-OSX requires for Sonoma and later.
pub const CPU_SONOMA: &str = "Haswell-noTSX";
/// CPUID flags Docker-OSX requires for Sonoma and later.
pub const CPUID_FLAGS_SONOMA: &str = "kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on";

/// QEMU network card for Sonoma and later. Docker-OSX defaults to an e1000, which
/// these releases have no driver for (no network, so "Reinstall macOS" fails).
pub const NETWORKING_SONOMA: &str = "vmxnet3";

/// Release-specific Docker-OSX environment (from the Docker-OSX README).
///
/// Sonoma, Sequoia and Tahoe hang at boot (right after the cryptex graft) with
/// the image's default `Penryn` CPU and generic OpenCore config, so they get
/// `CPU=Haswell-noTSX`, matching `CPUID_FLAGS` and the Sonoma config, plus a
/// vmxnet3 network card. Monterey and
/// Ventura only need the serial-generating config. Older releases use the defaults.
pub fn release_env(shortname: &str) -> Vec<(&'static str, String)> {
    match shortname.trim().to_ascii_lowercase().as_str() {
        "sonoma" | "sequoia" | "tahoe" => vec![
            ("CPU", CPU_SONOMA.into()),
            ("CPUID_FLAGS", CPUID_FLAGS_SONOMA.into()),
            ("MASTER_PLIST_URL", MASTER_PLIST_SONOMA.into()),
            ("NETWORKING", NETWORKING_SONOMA.into()),
        ],
        "monterey" | "ventura" => vec![("MASTER_PLIST_URL", MASTER_PLIST_DEFAULT.into())],
        _ => Vec::new(),
    }
}

/// Build the full `docker create` argument list for the Docker-OSX container.
pub fn create_args(config: &VmConfig, opts: &CreateOptions) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "create".into(),
        "--name".into(),
        config.container_name.clone(),
        "--label".into(),
        MANAGED_LABEL.into(),
        "--device".into(),
        "/dev/kvm".into(),
        "-p".into(),
        format!("{}:{GUEST_SSH_PORT}", config.ssh_port),
    ];
    if opts.headless {
        args.push("-p".into());
        args.push(format!("127.0.0.1:{HOST_VNC_PORT}:{GUEST_VNC_PORT}"));
    }
    let mut env = |k: &str, v: String| {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    };
    env("RAM", config.ram_gb.to_string());
    env("SMP", config.cpus.to_string());
    env("CORES", config.cpus.to_string());
    env("SIZE", format!("{}G", config.disk_gb));
    env("GENERATE_UNIQUE", "true".into());
    env("SHORTNAME", config.macos_version.clone());
    for (k, v) in release_env(&config.macos_version) {
        env(k, v);
    }
    if opts.persistent_disk {
        env(
            "IMAGE_PATH",
            format!("{CONTAINER_DISK_DIR}/{DISK_IMAGE_FILE}"),
        );
    }

    let mut extra = Vec::new();
    if opts.headless {
        extra.push(format!("-display none -vnc 0.0.0.0:{GUEST_VNC_DISPLAY}"));
    }
    if config.shared_host_dir.is_some() {
        extra.push(virtfs_qemu_args());
    }
    if !extra.is_empty() {
        env("EXTRA", extra.join(" "));
    }
    for (k, v) in &opts.extra_env {
        env(k, v.clone());
    }

    if let Some(host) = &config.shared_host_dir {
        args.push("-v".into());
        args.push(format!(
            "{}:{CONTAINER_SHARE_DIR}",
            docker_desktop_path(host)
        ));
    }
    if let Some(dir) = &opts.recovery_dir {
        args.push("-v".into());
        args.push(format!(
            "{}:{CONTAINER_RECOVERY_DIR}:ro",
            docker_desktop_path(dir)
        ));
    }
    if opts.persistent_disk {
        let volume = disk_volume_name(&config.container_name);
        args.push("-v".into());
        args.push(format!("{volume}:{CONTAINER_DISK_DIR}"));
        if opts.recovery_dir.is_some() {
            // prepare_disk_args converted the cached recovery image into the volume;
            // put it where Launch.sh expects it (also skips Docker-OSX's download).
            args.push("--mount".into());
            args.push(format!(
                "type=volume,src={volume},dst={DOCKER_OSX_BASESYSTEM_PATH},volume-subpath={BASESYSTEM_IMAGE_FILE}"
            ));
        }
    }
    args.push(config.image.clone());
    args
}

/// Tracks `docker pull` (non-TTY) output and derives an overall percentage from
/// the number of completed layers.
#[derive(Debug, Default, Clone)]
pub struct PullProgress {
    layers: HashMap<String, LayerState>,
    order: Vec<String>,
    up_to_date: bool,
    finished: bool,
    /// Highest percentage reported so far (progress never goes backwards even
    /// though new layers keep appearing while docker lists them).
    high_water: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerState {
    Pending,
    Downloaded,
    Complete,
}

/// Summary returned after each observed `docker pull` line.
#[derive(Debug, Clone, PartialEq)]
pub struct PullUpdate {
    /// Overall progress 0..=100 when at least one layer is known.
    pub percent: Option<f32>,
    /// Human readable status for the line.
    pub message: String,
}

impl PullProgress {
    /// New tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one stdout line; returns an update when the line was meaningful.
    pub fn observe(&mut self, line: &str) -> Option<PullUpdate> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        if let Some(rest) = line.strip_prefix("Status:") {
            let rest = rest.trim();
            self.finished = true;
            self.update_high_water();
            if rest.to_ascii_lowercase().contains("up to date") {
                self.up_to_date = true;
            }
            return Some(PullUpdate {
                percent: Some(100.0),
                message: rest.to_string(),
            });
        }
        if line.starts_with("Digest:") {
            return None;
        }
        let (id, status) = line.split_once(": ")?;
        let id = id.trim();
        if !is_layer_id(id) {
            // e.g. "latest: Pulling from sickcodes/docker-osx"
            return Some(PullUpdate {
                percent: self.percent(),
                message: line.to_string(),
            });
        }
        let status_l = status.trim().to_ascii_lowercase();
        let new_state =
            if status_l.starts_with("pull complete") || status_l.starts_with("already exists") {
                LayerState::Complete
            } else if status_l.starts_with("download complete")
                || status_l.starts_with("extracting")
                || status_l.starts_with("verifying checksum")
            {
                LayerState::Downloaded
            } else {
                LayerState::Pending
            };
        match self.layers.get_mut(id) {
            Some(existing) => {
                if rank(new_state) > rank(*existing) {
                    *existing = new_state;
                }
            }
            None => {
                self.order.push(id.to_string());
                self.layers.insert(id.to_string(), new_state);
            }
        }
        self.update_high_water();
        Some(PullUpdate {
            percent: self.percent(),
            message: format!("{id}: {}", status.trim()),
        })
    }

    /// Overall percent (complete layers count 1, downloaded layers 0.75),
    /// monotonically non-decreasing. `None` until a layer needs downloading.
    pub fn percent(&self) -> Option<f32> {
        self.high_water
    }

    fn update_high_water(&mut self) {
        let current = self.compute_percent();
        self.high_water = match (self.high_water, current) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => b.or(a),
        };
    }

    fn compute_percent(&self) -> Option<f32> {
        if self.finished {
            return Some(100.0);
        }
        if !self.layers.values().any(|s| *s != LayerState::Complete) && self.high_water.is_none() {
            // Only "Already exists" layers so far: nothing to download yet.
            return None;
        }
        let score: f32 = self
            .layers
            .values()
            .map(|s| match s {
                LayerState::Pending => 0.0,
                LayerState::Downloaded => 0.75,
                LayerState::Complete => 1.0,
            })
            .sum();
        Some((score / self.layers.len() as f32 * 100.0).clamp(0.0, 100.0))
    }

    /// Number of distinct layers seen.
    pub fn layer_count(&self) -> usize {
        self.order.len()
    }

    /// Whether docker reported the image as already up to date.
    pub fn up_to_date(&self) -> bool {
        self.up_to_date
    }
}

fn rank(s: LayerState) -> u8 {
    match s {
        LayerState::Pending => 0,
        LayerState::Downloaded => 1,
        LayerState::Complete => 2,
    }
}

fn is_layer_id(id: &str) -> bool {
    (12..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = include_str!("../tests/fixtures/inspect_running.json");
    const EXITED: &str = include_str!("../tests/fixtures/inspect_exited.json");
    const OOM: &str = include_str!("../tests/fixtures/inspect_oom.json");
    const CREATED: &str = include_str!("../tests/fixtures/inspect_created.json");
    const MISSING: &str = include_str!("../tests/fixtures/inspect_missing.stderr");
    const PULL: &str = include_str!("../tests/fixtures/docker_pull.txt");

    #[test]
    fn parses_running_state() {
        let s = parse_inspect_state(RUNNING).unwrap();
        assert_eq!(s.status, "running");
        assert!(s.running);
        assert_eq!(vm_state_for(&s, true).phase, VmPhase::Running);
        let booting = vm_state_for(&s, false);
        assert_eq!(booting.phase, VmPhase::Booting);
        assert!(booting.message.is_some());
    }

    #[test]
    fn parses_exited_and_created_states() {
        let s = parse_inspect_state(EXITED).unwrap();
        assert!(!s.running);
        assert_eq!(
            vm_state_for(&s, true),
            VmState {
                phase: VmPhase::Stopped,
                message: None
            }
        );
        let c = parse_inspect_state(CREATED).unwrap();
        assert_eq!(vm_state_for(&c, false).phase, VmPhase::Stopped);
        let o = parse_inspect_state(OOM).unwrap();
        assert!(o.oom_killed);
        let st = vm_state_for(&o, false);
        assert_eq!(st.phase, VmPhase::Error);
        assert!(st.message.unwrap().contains("137"));
    }

    #[test]
    fn parses_other_states() {
        let mk = |status: &str| ContainerState {
            status: status.into(),
            ..ContainerState::default()
        };
        assert_eq!(
            vm_state_for(&mk("restarting"), false).phase,
            VmPhase::Starting
        );
        assert_eq!(
            vm_state_for(&mk("removing"), false).phase,
            VmPhase::Stopping
        );
        assert_eq!(vm_state_for(&mk("paused"), false).phase, VmPhase::Stopped);
        assert_eq!(vm_state_for(&mk("dead"), false).phase, VmPhase::Error);
        let errored = ContainerState {
            status: "exited".into(),
            exit_code: 1,
            error: "failed to create shim task".into(),
            ..ContainerState::default()
        };
        assert_eq!(
            vm_state_for(&errored, false).message.as_deref(),
            Some("failed to create shim task")
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_inspect_state("").is_err());
        assert!(parse_inspect_state("[]\n").is_err());
        assert!(parse_inspect_state("not json").is_err());
    }

    #[test]
    fn classifies_errors() {
        assert_eq!(
            classify_docker_error(MISSING),
            DockerFailure::NoSuchContainer
        );
        assert_eq!(
            classify_docker_error("Error response from daemon: No such container: x"),
            DockerFailure::NoSuchContainer
        );
        assert_eq!(
            classify_docker_error(
                "error during connect: this error may indicate that the docker daemon is not running: Get \"http://%2F%2F.%2Fpipe%2FdockerDesktopLinuxEngine/v1.47/containers/json\""
            ),
            DockerFailure::DaemonUnavailable
        );
        assert_eq!(
            classify_docker_error("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"),
            DockerFailure::DaemonUnavailable
        );
        assert_eq!(
            classify_docker_error("permission denied"),
            DockerFailure::Other
        );
    }

    #[test]
    fn create_args_default_config() {
        let cfg = VmConfig::default();
        let args = create_args(&cfg, &CreateOptions::default());
        let expected: Vec<String> = [
            "create",
            "--name",
            "winios-macos",
            "--label",
            "io.winios.managed=true",
            "--device",
            "/dev/kvm",
            "-p",
            "50922:10022",
            "-p",
            "127.0.0.1:5999:5999",
            "-e",
            "RAM=8",
            "-e",
            "SMP=4",
            "-e",
            "CORES=4",
            "-e",
            "SIZE=128G",
            "-e",
            "GENERATE_UNIQUE=true",
            "-e",
            "SHORTNAME=sonoma",
            "-e",
            "CPU=Haswell-noTSX",
            "-e",
            "CPUID_FLAGS=kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on",
            "-e",
            "MASTER_PLIST_URL=https://raw.githubusercontent.com/sickcodes/osx-serial-generator/master/config-custom-sonoma.plist",
            "-e",
            "NETWORKING=vmxnet3",
            "-e",
            "IMAGE_PATH=/winios/disk/mac_hdd_ng.img",
            "-e",
            "EXTRA=-display none -vnc 0.0.0.0:99",
            "-v",
            "winios-macos-disk:/winios/disk",
            "sickcodes/docker-osx:latest",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(args, expected);
    }

    #[test]
    fn create_args_with_shared_folder_and_recovery() {
        let cfg = VmConfig {
            container_name: "mac".into(),
            image: "sickcodes/docker-osx:auto".into(),
            macos_version: "ventura".into(),
            cpus: 6,
            ram_gb: 12,
            ssh_port: 2222,
            shared_host_dir: Some(PathBuf::from(r"C:\Users\me\Flutter Apps")),
            ..VmConfig::default()
        };
        let opts = CreateOptions {
            recovery_dir: Some(PathBuf::from(
                r"C:\Users\me\AppData\Local\WinIOS-Studio\cache\recovery\ventura",
            )),
            headless: false,
            extra_env: vec![("NOPICKER".into(), "true".into())],
            persistent_disk: false,
        };
        let args = create_args(&cfg, &opts);
        let joined = args.join("|");
        assert!(joined.contains("--name|mac|"));
        assert!(joined.contains("-p|2222:10022|"));
        assert!(joined.contains("-e|RAM=12|"));
        assert!(joined.contains("-e|SMP=6|-e|CORES=6|"));
        assert!(joined.contains("-e|SHORTNAME=ventura|"));
        assert!(joined.contains("-e|MASTER_PLIST_URL=https://raw.githubusercontent.com/sickcodes/osx-serial-generator/master/config-custom.plist|"));
        assert!(!joined.contains("CPU="), "Ventura keeps the default CPU");
        assert!(joined.contains("-e|NOPICKER=true|"));
        assert!(!joined.contains("-display none"));
        assert!(!joined.contains("5999"), "no VNC port without headless");
        assert!(joined.contains(
            "-e|EXTRA=-virtfs local,path=/mnt/winios-shared,mount_tag=winios-shared,security_model=none,id=winios-shared|"
        ));
        assert!(
            joined.contains("-v|/run/desktop/mnt/host/c/Users/me/Flutter Apps:/mnt/winios-shared|")
        );
        assert!(joined.contains(
            "-v|/run/desktop/mnt/host/c/Users/me/AppData/Local/WinIOS-Studio/cache/recovery/ventura:/winios/recovery:ro|"
        ));
        assert!(
            !joined.contains("IMAGE_PATH"),
            "disk stays in the container"
        );
        assert!(!joined.contains("/winios/disk"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("sickcodes/docker-osx:auto")
        );
    }

    #[test]
    fn prepare_disk_creates_sized_disk_and_converts_cached_recovery() {
        let cfg = VmConfig {
            container_name: "mac".into(),
            disk_gb: 96,
            ..VmConfig::default()
        };
        let rec = PathBuf::from(r"C:\cache\recovery\sonoma");
        let args = prepare_disk_args(&cfg, Some(&rec));
        let joined = args.join("|");
        assert!(joined.starts_with("run|--rm|--user|root|--entrypoint|/bin/bash|"));
        assert!(joined.contains("|-v|mac-disk:/winios/disk|"));
        assert!(joined
            .contains("|-v|/run/desktop/mnt/host/c/cache/recovery/sonoma:/winios/recovery:ro|"));
        let script = args.last().unwrap();
        assert!(
            script.contains("[ -s mac_hdd_ng.img ] || qemu-img create -f qcow2 mac_hdd_ng.img 96G")
        );
        assert!(script.contains("qemu-img convert /winios/recovery/BaseSystem.dmg -O qcow2"));
        assert!(script.contains("chown -R 1000:1000 /winios/disk"));
        assert_eq!(args[args.len() - 2], "-c");
        assert_eq!(args[args.len() - 3], cfg.image);

        let without = prepare_disk_args(&cfg, None).join("|");
        assert!(!without.contains("/winios/recovery:ro"));
    }

    #[test]
    fn persistent_disk_mounts_cached_recovery_where_launch_sh_reads_it() {
        let opts = CreateOptions {
            recovery_dir: Some(PathBuf::from(r"C:\cache\recovery\sonoma")),
            ..CreateOptions::default()
        };
        let joined = create_args(&VmConfig::default(), &opts).join("|");
        assert!(joined.contains("|-e|IMAGE_PATH=/winios/disk/mac_hdd_ng.img|"));
        assert!(joined.contains(
            "|--mount|type=volume,src=winios-macos-disk,dst=/home/arch/OSX-KVM/BaseSystem.img,volume-subpath=BaseSystem.img|"
        ));
        // Without a cached recovery image Docker-OSX downloads it itself.
        let none = create_args(&VmConfig::default(), &CreateOptions::default()).join("|");
        assert!(!none.contains("--mount"));
    }

    #[test]
    fn pull_progress_tracks_layers() {
        let mut p = PullProgress::new();
        let mut last = None;
        let mut percents = Vec::new();
        for line in PULL.lines() {
            if let Some(u) = p.observe(line) {
                if let Some(pc) = u.percent {
                    percents.push(pc);
                }
                last = Some(u);
            }
        }
        assert_eq!(p.layer_count(), 4);
        assert!(!p.up_to_date());
        assert_eq!(p.percent(), Some(100.0));
        assert!(percents.windows(2).all(|w| w[1] >= w[0]), "{percents:?}");
        assert!(last.unwrap().message.contains("Downloaded newer image"));
    }

    #[test]
    fn pull_progress_partial_and_up_to_date() {
        let mut p = PullProgress::new();
        p.observe("aaaaaaaaaaaa: Pulling fs layer");
        p.observe("bbbbbbbbbbbb: Pulling fs layer");
        p.observe("aaaaaaaaaaaa: Pull complete");
        assert_eq!(p.percent(), Some(50.0));
        // Regressions in reported status never lower progress.
        p.observe("aaaaaaaaaaaa: Waiting");
        assert_eq!(p.percent(), Some(50.0));
        let mut q = PullProgress::new();
        let u = q
            .observe("Status: Image is up to date for sickcodes/docker-osx:latest")
            .unwrap();
        assert_eq!(u.percent, Some(100.0));
        assert!(q.up_to_date());
    }

    #[test]
    fn release_env_matches_docker_osx_readme() {
        for name in ["sonoma", "Sequoia", " tahoe "] {
            let env = release_env(name);
            assert!(env.contains(&("CPU", "Haswell-noTSX".into())), "{name}");
            assert!(
                env.contains(&("MASTER_PLIST_URL", MASTER_PLIST_SONOMA.into())),
                "{name}"
            );
            assert!(env
                .iter()
                .any(|(k, v)| *k == "CPUID_FLAGS" && v.starts_with("kvm=on")));
            assert!(
                env.contains(&("NETWORKING", "vmxnet3".into())),
                "{name}: e1000 has no driver"
            );
        }
        assert_eq!(
            release_env("ventura"),
            vec![("MASTER_PLIST_URL", MASTER_PLIST_DEFAULT.to_string())]
        );
        assert!(release_env("big-sur").is_empty());
    }
}
