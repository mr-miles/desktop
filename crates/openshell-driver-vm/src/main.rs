// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

use clap::Parser;
use miette::{IntoDiagnostic, Result};
use openshell_core::VERSION;
use openshell_core::proto::compute::v1::compute_driver_server::ComputeDriverServer;
use openshell_core::sandbox_env::SupervisorOtlpArgs;
use openshell_driver_vm::{
    VmBackend, VmDriver, VmDriverConfig, VmLaunchConfig, VsockPortMap, procguard, run_vm,
};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::UnixListener;
use tracing::info;

pub mod listener;
mod serve;
use listener::{
    AuthenticatedUnixIncoming, prepare_compute_driver_socket, restrict_socket_permissions,
    shutdown_signal,
};

/// The VM driver's command line.
#[derive(Parser, Debug)]
#[command(name = "openshell-driver-vm")]
#[command(version = VERSION)]
#[allow(clippy::struct_excessive_bools)]
pub struct Args {
    /// Operator-owned JSON policy; omitted means driver config disabled and labels required.
    #[arg(
        long,
        env = "OPENSHELL_DRIVER_ADMISSION_CONFIG_JSON",
        default_value = "{}"
    )]
    admission_config_json: openshell_core::resource_admission::DriverAdmissionConfig,
    #[arg(long, hide = true, default_value_t = false)]
    internal_run_vm: bool,

    #[arg(long, hide = true)]
    internal_prepare_image: Option<PathBuf>,

    #[arg(long = "vm-root-disk", hide = true, alias = "vm-rootfs")]
    vm_root_disk: Option<PathBuf>,

    #[arg(long = "vm-overlay-disk", hide = true)]
    vm_overlay_disk: Option<PathBuf>,

    #[arg(long = "vm-image-disk", hide = true)]
    vm_image_disk: Option<PathBuf>,

    #[arg(long = "vm-kernel-image", hide = true)]
    vm_kernel_image: Option<PathBuf>,

    #[arg(long, hide = true)]
    vm_exec: Option<String>,

    #[arg(long = "vm-arg", hide = true)]
    vm_arg: Vec<String>,

    #[arg(long, hide = true)]
    vm_env: Vec<String>,

    #[arg(long, hide = true)]
    vm_console_output: Option<PathBuf>,

    #[arg(long, hide = true, default_value_t = 2)]
    vm_vcpus: u8,

    #[arg(long, hide = true, default_value_t = 2048)]
    vm_mem_mib: u32,

    #[arg(long, hide = true, default_value_t = 1)]
    vm_krun_log_level: u32,

    #[arg(long, env = "OPENSHELL_COMPUTE_DRIVER_BIND")]
    bind_address: Option<SocketAddr>,

    #[arg(long, env = "OPENSHELL_COMPUTE_DRIVER_SOCKET")]
    bind_socket: Option<PathBuf>,

    #[arg(long, hide = true)]
    expected_peer_pid: Option<u32>,

    #[arg(
        long,
        env = "OPENSHELL_COMPUTE_DRIVER_ALLOW_UNAUTHENTICATED_TCP",
        default_value_t = false
    )]
    allow_unauthenticated_tcp: bool,

    #[arg(
        long,
        env = "OPENSHELL_COMPUTE_DRIVER_ALLOW_SAME_UID_PEER",
        default_value_t = false
    )]
    allow_same_uid_peer: bool,

    #[arg(long, env = "OPENSHELL_LOG_LEVEL", default_value = "info")]
    log_level: String,

    #[command(flatten)]
    otlp: SupervisorOtlpArgs,

    #[arg(long, env = "OPENSHELL_GATEWAY_NAME")]
    gateway_name: Option<String>,

    #[arg(long = "grpc-endpoint", env = "OPENSHELL_GRPC_ENDPOINT")]
    grpc_endpoint: Option<String>,

    #[arg(long, env = "OPENSHELL_SANDBOX_IMAGE", default_value = "")]
    default_image: String,

    #[arg(long, env = "OPENSHELL_VM_BOOTSTRAP_IMAGE", default_value = "")]
    bootstrap_image: String,

    /// Directory a workload starts in when its image declares none; the path
    /// linked to the image's directory when it declares another.
    #[arg(long, env = "OPENSHELL_VM_DEFAULT_WORKDIR", default_value = "/sandbox")]
    default_workdir: String,

    #[arg(long)]
    kernel_path: Option<PathBuf>,
    /// Host path to the static Linux `openshell-sandbox` binary installed in
    /// every guest. Required to run the driver.
    #[arg(long)]
    sandbox_runtime_path: Option<PathBuf>,

    #[arg(long, env = "OPENSHELL_VM_BOOTSTRAP_EXTRACTION_MAX_BYTES")]
    bootstrap_extraction_max_bytes: Option<std::num::NonZeroU64>,

    #[arg(
        long,
        env = "OPENSHELL_VM_DRIVER_STATE_DIR",
        default_value = "target/openshell-vm-driver"
    )]
    state_dir: PathBuf,

    #[arg(long = "guest-tls-ca", env = "OPENSHELL_VM_TLS_CA")]
    guest_tls_ca: Option<PathBuf>,

    /// Deprecated; client certificates are rejected.
    #[arg(long = "guest-tls-cert", env = "OPENSHELL_VM_TLS_CERT")]
    guest_tls_cert: Option<PathBuf>,

    /// Deprecated; client private keys are rejected.
    #[arg(long = "guest-tls-key", env = "OPENSHELL_VM_TLS_KEY")]
    guest_tls_key: Option<PathBuf>,

    /// Gateway-owned normalized destination trust artifact. This hidden option
    /// is supplied only by the in-process gateway VM factory.
    #[arg(long, hide = true)]
    additional_ca_bundle: Option<PathBuf>,

    /// Expected SHA-256 generation of the gateway-owned destination trust
    /// artifact. Supplied with the path so the child can authenticate its
    /// one-time startup read without receiving CA bytes on argv or in env.
    #[arg(long, hide = true)]
    additional_ca_digest: Option<String>,

    /// Expected certificate count in the gateway-normalized destination trust
    /// artifact.
    #[arg(long, hide = true)]
    additional_ca_certificate_count: Option<usize>,

    /// Corporate forward proxy for supervisor TLS egress.
    #[arg(long, env = "OPENSHELL_VM_UPSTREAM_PROXY")]
    upstream_proxy: Option<String>,

    #[arg(long, env = "OPENSHELL_VM_UPSTREAM_NO_PROXY")]
    upstream_no_proxy: Option<String>,

    /// Root-owned gateway-host file containing `user:pass` proxy credentials.
    #[arg(long, env = "OPENSHELL_VM_UPSTREAM_PROXY_AUTH_FILE")]
    upstream_proxy_auth_file: Option<PathBuf>,

    /// Explicitly acknowledge cleartext Basic authentication to an http proxy.
    #[arg(
        long,
        env = "OPENSHELL_VM_UPSTREAM_PROXY_AUTH_ALLOW_INSECURE",
        default_value_t = false
    )]
    upstream_proxy_auth_allow_insecure: bool,

    #[arg(
        long,
        env = "OPENSHELL_VM_UPSTREAM_PROXY_CONNECT_BY_HOSTNAME",
        default_value_t = false
    )]
    upstream_proxy_connect_by_hostname: bool,

    /// Gateway-host PEM CA bundle trusted for the corporate proxy and for
    /// server certificates re-signed by a TLS-intercepting proxy.
    #[arg(long, env = "OPENSHELL_VM_UPSTREAM_PROXY_CA_BUNDLE")]
    upstream_proxy_ca_bundle: Option<PathBuf>,

    /// AAAA handling for the host supervisors' mediated policy DNS: `auto`,
    /// `enabled` or `disabled`.
    #[arg(long, env = "OPENSHELL_VM_POLICY_DNS_IPV6_EGRESS")]
    policy_dns_ipv6_egress: Option<openshell_core::PolicyDnsIpv6Egress>,

    /// NAT64 prefix (RFC 6052 CIDR) of the host network. Repeatable.
    #[arg(
        long = "nat64-prefix",
        env = "OPENSHELL_VM_NAT64_PREFIXES",
        value_delimiter = ','
    )]
    nat64_prefixes: Vec<String>,

    /// Guest-reachable SPIFFE Workload API endpoint (`tcp:IP:port`).
    #[arg(
        long = "provider-spiffe-workload-api-tcp-endpoint",
        env = "OPENSHELL_PROVIDER_SPIFFE_WORKLOAD_API_TCP_ENDPOINT"
    )]
    provider_spiffe_workload_api_tcp_endpoint: Option<String>,

    /// Explicit acknowledgement that the configured Workload API listener is exposed to VM guests.
    #[arg(
        long,
        env = "OPENSHELL_PROVIDER_SPIFFE_ALLOW_GUEST_TCP",
        default_value_t = false
    )]
    provider_spiffe_allow_guest_tcp: bool,

    #[arg(long, env = "OPENSHELL_VM_KRUN_LOG_LEVEL", default_value_t = 1)]
    krun_log_level: u32,

    #[arg(long, env = "OPENSHELL_VM_DRIVER_VCPUS", default_value_t = 2)]
    vcpus: u8,

    #[arg(long, env = "OPENSHELL_VM_DRIVER_MEM_MIB", default_value_t = 2048)]
    mem_mib: u32,

    #[arg(long, env = "OPENSHELL_VM_OVERLAY_DISK_MIB", default_value_t = 4096)]
    overlay_disk_mib: u64,

    #[arg(long, env = "OPENSHELL_VM_GPU")]
    gpu: bool,

    #[arg(long, env = "OPENSHELL_VM_GPU_MEM_MIB", default_value_t = 8192)]
    gpu_mem_mib: u32,

    #[arg(long, env = "OPENSHELL_VM_GPU_VCPUS", default_value_t = 4)]
    gpu_vcpus: u8,

    #[arg(long, env = "OPENSHELL_VM_SANDBOX_UID")]
    sandbox_uid: Option<u32>,

    #[arg(long, env = "OPENSHELL_VM_SANDBOX_GID")]
    sandbox_gid: Option<u32>,

    // Corporate forward proxy for sandbox egress. Operator-owned: these reach
    // the host supervisor on its argv, which the sandbox image and the
    // user-supplied environment cannot influence.
    #[arg(long, env = "OPENSHELL_VM_HTTPS_PROXY")]
    https_proxy: Option<String>,

    #[arg(long, env = "OPENSHELL_VM_NO_PROXY")]
    no_proxy: Option<String>,

    #[arg(long, env = "OPENSHELL_VM_PROXY_AUTH_FILE")]
    proxy_auth_file: Option<String>,

    // Value-taking rather than a presence flag so an explicit `false` in
    // `[openshell.drivers.vm]` survives the gateway -> driver hop and still
    // trips the "acknowledgement without a credential" check.
    #[arg(long, env = "OPENSHELL_VM_PROXY_AUTH_ALLOW_INSECURE")]
    proxy_auth_allow_insecure: Option<bool>,

    #[arg(long, env = "OPENSHELL_VM_PROXY_CONNECT_BY_HOSTNAME")]
    proxy_connect_by_hostname: Option<bool>,

    #[arg(long, env = "OPENSHELL_VM_PROXY_CA_BUNDLE")]
    proxy_ca_bundle: Option<String>,

    #[arg(long, env = "OPENSHELL_VM_ENABLE_BIND_MOUNTS", default_value_t = false)]
    enable_bind_mounts: bool,

    #[arg(long, env = "OPENSHELL_VM_ROOTFS_TAR_STAGING_DIR")]
    rootfs_tar_staging_dir: Option<PathBuf>,

    #[arg(long, env = "OPENSHELL_VM_ROOTFS_TAR_MAX_BYTES")]
    rootfs_tar_max_bytes: Option<u64>,

    #[arg(long, hide = true)]
    vm_backend: Option<String>,

    #[arg(long, hide = true)]
    vm_gpu_bdf: Option<String>,

    #[arg(long, hide = true)]
    vm_vsock_cid: Option<u32>,

    #[arg(long, hide = true)]
    vm_vsock_control_port: Option<u32>,

    #[arg(long, hide = true)]
    vm_vsock_control_socket: Option<PathBuf>,

    #[arg(long, hide = true)]
    vm_vsock_runtime_initiated: bool,

    #[arg(long, hide = true)]
    vm_mount: Vec<String>,

    /// Program the driver runs for every VM and for image preparation, in
    /// place of its own executable. It receives the same `--internal-run-vm`
    /// and `--internal-prepare-image` arguments the driver passes itself.
    #[arg(long, env = "OPENSHELL_VM_LAUNCHER_BIN")]
    pub launcher_bin: Option<PathBuf>,

    /// Which local container engine to ask for images: `auto` (Docker's
    /// default socket, then Podman's), `docker`, `podman` or `off`.
    #[arg(long, env = "OPENSHELL_VM_LOCAL_IMAGE_SOURCE", default_value = "auto")]
    local_image_source: String,

    /// Socket of the local container engine (a path or `unix://` URL),
    /// replacing the mode's defaults.
    #[arg(long, env = "OPENSHELL_VM_LOCAL_IMAGE_SOURCE_SOCKET")]
    local_image_source_socket: Option<String>,

    /// Route an image by its name: one with a registry host always comes from
    /// that registry, one without only from the local engine. Without this, the
    /// local engine is asked first for every name and the registry is the fallback.
    #[arg(long, env = "OPENSHELL_VM_LOCAL_IMAGE_SOURCE_STRICT")]
    local_image_source_strict: bool,

    /// Hours an unused image cache entry of this driver build is kept before
    /// it is removed; entries of other builds that no sandbox uses go at once.
    /// 0 removes nothing.
    #[arg(
        long,
        env = "OPENSHELL_VM_IMAGE_CACHE_MAX_IDLE_HOURS",
        default_value_t = 0
    )]
    image_cache_max_idle_hours: u64,

    /// Largest overlay disk a sandbox may request with
    /// `driver_config.overlay_disk_mib`.
    #[arg(
        long,
        env = "OPENSHELL_VM_MAX_OVERLAY_DISK_MIB",
        default_value_t = openshell_driver_vm::sandbox_storage::DEFAULT_MAX_OVERLAY_DISK_MIB
    )]
    max_overlay_disk_mib: u64,

    /// Host directory that `driver_config.files` sources are read from. Unset,
    /// sandboxes cannot request files.
    #[arg(long, env = "OPENSHELL_VM_FILES_ROOT")]
    files_root: Option<PathBuf>,

    /// Total bytes of files one sandbox may provision.
    #[arg(
        long,
        env = "OPENSHELL_VM_FILES_MAX_BYTES",
        default_value_t = openshell_driver_vm::sandbox_storage::DEFAULT_MAX_FILES_BYTES
    )]
    files_max_bytes: u64,

    /// Most virtual CPUs a sandbox may request with `cpu_limit`. Unset, a
    /// sandbox may not ask for more than `--vcpus`.
    #[arg(long, env = "OPENSHELL_VM_MAX_VCPUS")]
    max_vcpus: Option<u8>,

    /// Most memory, in MiB, a sandbox may request with `memory_limit`. Unset, a
    /// sandbox may not ask for more than `--mem-mib`.
    #[arg(long, env = "OPENSHELL_VM_MAX_MEM_MIB")]
    max_mem_mib: Option<u32>,
}

impl Args {
    /// Whether this process is a worker the driver started (image preparation
    /// or a VM launch), not the driver.
    ///
    /// The driver runs its own binary as the worker, so a crate built on this
    /// one must not start its own services (listeners, cgroup setup) there.
    #[must_use]
    pub fn is_internal_worker(&self) -> bool {
        self.internal_prepare_image.is_some() || self.internal_run_vm
    }

    /// The driver's configuration from these arguments.
    pub fn driver_config(&self) -> std::result::Result<VmDriverConfig, String> {
        Ok(VmDriverConfig {
            shared_supervisor: None,
            allow_driver_config: self.admission_config_json.allow_driver_config,
            resource_admission: self.admission_config_json.resource_admission.clone(),
            grpc_endpoint: self
                .grpc_endpoint
                .clone()
                .ok_or_else(|| "OPENSHELL_GRPC_ENDPOINT is required".to_string())?,
            supervisor_otlp: self.otlp.supervisor_otlp(),
            supervisor_gateway_name: self.gateway_name.clone(),
            state_dir: self.state_dir.clone(),
            sandbox_storage: openshell_driver_vm::sandbox_storage::SandboxStorageConfig {
                max_overlay_disk_mib: self.max_overlay_disk_mib,
                files_root: self.files_root.clone(),
                max_files_bytes: self.files_max_bytes,
            },
            image_cache_max_idle_hours: self.image_cache_max_idle_hours,
            default_workdir: self.default_workdir.clone(),
            launcher_bin: self.launcher_bin.clone(),
            local_image_source: openshell_driver_vm::local_images::LocalImageSourceConfig::parse(
                &self.local_image_source,
                self.local_image_source_socket.as_deref(),
            )?
            .with_strict(self.local_image_source_strict),
            default_image: self.default_image.clone(),
            bootstrap_image: self.bootstrap_image.clone(),
            kernel_path: self.kernel_path.clone(),
            sandbox_runtime_path: self
                .sandbox_runtime_path
                .clone()
                .filter(|path| !path.as_os_str().is_empty()),
            bootstrap_extraction_max_bytes: self.bootstrap_extraction_max_bytes,
            log_level: self.log_level.clone(),
            krun_log_level: self.krun_log_level,
            vcpus: self.vcpus,
            mem_mib: self.mem_mib,
            max_vcpus: self.max_vcpus,
            max_mem_mib: self.max_mem_mib,
            overlay_disk_mib: self.overlay_disk_mib,
            guest_tls_ca: self.guest_tls_ca.clone(),
            guest_tls_cert: self.guest_tls_cert.clone(),
            guest_tls_key: self.guest_tls_key.clone(),
            additional_ca_bundle: self.additional_ca_bundle.clone(),
            additional_ca_digest: self.additional_ca_digest.clone(),
            additional_ca_certificate_count: self.additional_ca_certificate_count,
            additional_ca_snapshot: None,
            upstream_proxy: openshell_core::UpstreamProxyConfig {
                https_proxy: self.upstream_proxy.clone(),
                no_proxy: self.upstream_no_proxy.clone(),
                proxy_auth_file: self.upstream_proxy_auth_file.clone(),
                proxy_auth_allow_insecure: self.upstream_proxy_auth_allow_insecure.then_some(true),
                proxy_connect_by_hostname: self.upstream_proxy_connect_by_hostname.then_some(true),
            },
            proxy_ca_bundle: self.upstream_proxy_ca_bundle.clone(),
            ipv6_egress: openshell_core::SupervisorIpv6EgressConfig {
                policy_dns_ipv6_egress: self.policy_dns_ipv6_egress,
                nat64_prefixes: self.nat64_prefixes.clone(),
            },
            provider_spiffe_workload_api_tcp_endpoint: self
                .provider_spiffe_workload_api_tcp_endpoint
                .clone(),
            provider_spiffe_allow_guest_tcp: self.provider_spiffe_allow_guest_tcp,
            gpu_enabled: self.gpu,
            gpu_mem_mib: self.gpu_mem_mib,
            gpu_vcpus: self.gpu_vcpus,
            sandbox_uid: self.sandbox_uid,
            sandbox_gid: self.sandbox_gid,
            rootfs_tar_staging_dir: self.rootfs_tar_staging_dir.clone(),
            rootfs_tar_max_bytes: self.rootfs_tar_max_bytes,
            enable_bind_mounts: self.enable_bind_mounts,
        })
    }

    /// Where the driver serves the gateway, from these arguments.
    pub fn listen_mode(&self) -> std::result::Result<ListenMode, String> {
        if let Some(socket_path) = self.bind_socket.clone() {
            if self.expected_peer_pid.is_none() && !self.allow_same_uid_peer {
                return Err(
                    "--expected-peer-pid is required with --bind-socket; use --allow-same-uid-peer only for local development"
                        .to_string(),
                );
            }
            return Ok(ListenMode::Unix {
                socket_path,
                expected_peer_pid: self.expected_peer_pid,
            });
        }

        if !self.allow_unauthenticated_tcp {
            return Err(
                "--bind-socket is required; unauthenticated TCP mode is disabled unless --allow-unauthenticated-tcp is set for local development"
                    .to_string(),
            );
        }

        let Some(bind_address) = self.bind_address else {
            return Err("--bind-address is required with --allow-unauthenticated-tcp".to_string());
        };

        Ok(ListenMode::Tcp(bind_address))
    }

    /// Start the driver's tracing and logging. Keep the result alive for as
    /// long as the process runs.
    #[must_use]
    pub fn install_tracing(&self) -> impl Sized {
        let guard = openshell_otel::install_driver_tracing(
            openshell_driver_vm::otel_tracing::TRACING,
            openshell_otel::DriverTracingConfig {
                endpoint: self.otlp.endpoint.as_deref(),
                protocol: self.otlp.protocol.into(),
                ca_file: self.otlp.ca_file.as_deref(),
                cert_file: self.otlp.cert_file.as_deref(),
                key_file: self.otlp.key_file.as_deref(),
                tls_reload_interval: self.otlp.tls_reload_interval(),
                gateway_name: self.gateway_name.as_deref(),
                service_version: VERSION,
                log_level: &self.log_level,
                ansi: openshell_core::color::stdout_ansi(),
            },
        );
        self.otlp.warn_deprecated();
        guard
    }
}

/// Where the driver serves the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenMode {
    /// A private Unix socket whose peer is checked.
    Unix {
        socket_path: PathBuf,
        expected_peer_pid: Option<u32>,
    },
    /// Unauthenticated TCP, for local development.
    Tcp(SocketAddr),
}

/// Run the job a worker process was started for: image preparation or a VM
/// launch. `None` when `args` ask for neither, that is, when this process is
/// the driver.
pub async fn run_internal_mode(args: &Args) -> Option<Result<()>> {
    if let Some(request) = &args.internal_prepare_image {
        return Some(
            openshell_driver_vm::driver::run_image_preparation_worker(request)
                .await
                .map_err(|error| miette::miette!("{error}")),
        );
    }
    if args.internal_run_vm {
        return Some(
            build_vm_launch_config(args)
                .and_then(|config| run_vm(&config).map_err(|err| err.to_string()))
                .map_err(|err| miette::miette!("{err}")),
        );
    }
    None
}

/// Run the `openshell-driver-vm` executable: the launched mode (`serve`,
/// `preflight`) when the command line asks for it, else [`run`] with the
/// arguments parsed from the command line.
pub async fn main() -> Result<()> {
    if let Some(code) = serve::dispatch().await {
        std::process::exit(code);
    }
    run(Args::parse()).await
}

/// Run the VM compute driver with `args` until it is shut down: the
/// executable's whole job, built from the pieces this module exports.
pub async fn run(args: Args) -> Result<()> {
    if let Some(result) = run_internal_mode(&args).await {
        return result;
    }

    let _tracing = args.install_tracing();
    let listen_mode = args.listen_mode().map_err(|err| miette::miette!("{err}"))?;

    // Arm procguard so that if the gateway is killed (SIGKILL or crash)
    // we also die. Without this the driver is reparented to init and
    // keeps its per-sandbox VM launchers alive forever. Launchers have
    // their own procguards (armed in `run_vm`) which cascade cleanup of
    // the libkrun worker the moment this driver exits.
    if let Err(err) = procguard::die_with_parent() {
        tracing::warn!(
            error = %err,
            "procguard arm failed; gateway crashes may orphan this driver"
        );
    }

    // The standalone driver has no supervisor of its own, so refuse to start
    // rather than fail the first sandbox launch.
    let host_supervisor = openshell_driver_vm::driver::require_host_supervisor_from_env()
        .map_err(|err| miette::miette!("{err}"))?;

    let driver = VmDriver::new(
        args.driver_config()
            .map_err(|err| miette::miette!("{err}"))?,
    )
    .await
    .map_err(|err| miette::miette!("{err}"))?
    .with_host_supervisor_command(host_supervisor, Vec::new());

    let socket_cleanup = driver.clone();
    let result = match listen_mode {
        ListenMode::Unix {
            socket_path,
            expected_peer_pid,
        } => {
            prepare_compute_driver_socket(&socket_path).map_err(|err| miette::miette!("{err}"))?;

            info!(socket = %socket_path.display(), "Starting vm compute driver");
            let listener = UnixListener::bind(&socket_path).into_diagnostic()?;
            restrict_socket_permissions(&socket_path).map_err(|err| miette::miette!("{err}"))?;
            let result = tonic::transport::Server::builder()
                .layer(openshell_otel::compute_driver_rpc_layer())
                .add_service(ComputeDriverServer::new(driver))
                .serve_with_incoming_shutdown(
                    AuthenticatedUnixIncoming::new(listener, expected_peer_pid),
                    shutdown_signal(),
                )
                .await
                .into_diagnostic();
            let _ = std::fs::remove_file(&socket_path);
            result
        }
        ListenMode::Tcp(bind_address) => {
            info!(address = %bind_address, "Starting unauthenticated dev vm compute driver");
            tonic::transport::Server::builder()
                .layer(openshell_otel::compute_driver_rpc_layer())
                .add_service(ComputeDriverServer::new(driver))
                .serve_with_shutdown(bind_address, shutdown_signal())
                .await
                .into_diagnostic()
        }
    };
    socket_cleanup.remove_socket_root();
    result
}

fn build_vm_launch_config(args: &Args) -> std::result::Result<VmLaunchConfig, String> {
    let root_disk = args
        .vm_root_disk
        .clone()
        .ok_or_else(|| "--vm-root-disk is required in internal VM mode".to_string())?;
    let overlay_disk = args
        .vm_overlay_disk
        .clone()
        .ok_or_else(|| "--vm-overlay-disk is required in internal VM mode".to_string())?;
    let image_disk = args.vm_image_disk.clone();
    let exec_path = args
        .vm_exec
        .clone()
        .ok_or_else(|| "--vm-exec is required in internal VM mode".to_string())?;
    let console_output = args
        .vm_console_output
        .clone()
        .ok_or_else(|| "--vm-console-output is required in internal VM mode".to_string())?;

    let backend = match args.vm_backend.as_deref() {
        Some("qemu") => VmBackend::Qemu,
        Some("libkrun") | None => VmBackend::Libkrun,
        Some(other) => return Err(format!("unknown VM backend: {other}")),
    };

    let mounts = args
        .vm_mount
        .iter()
        .map(|m| openshell_driver_vm::internal_worker::parse_vm_mount_arg(m))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(VmLaunchConfig {
        root_disk,
        overlay_disk,
        image_disk,
        kernel_image: args.vm_kernel_image.clone(),
        vcpus: args.vm_vcpus,
        mem_mib: args.vm_mem_mib,
        exec_path,
        args: args.vm_arg.clone(),
        env: args.vm_env.clone(),
        log_level: args.vm_krun_log_level,
        console_output,
        backend,
        gpu_bdf: args.vm_gpu_bdf.clone(),
        vsock_cid: args.vm_vsock_cid,
        vsock_port_map: match (
            args.vm_vsock_control_port,
            args.vm_vsock_control_socket.clone(),
        ) {
            (Some(guest_port), Some(host_socket)) => Some(VsockPortMap {
                guest_port,
                host_socket,
                host_initiated: !args.vm_vsock_runtime_initiated,
            }),
            (None, None) => None,
            _ => {
                return Err(
                    "--vm-vsock-control-port and --vm-vsock-control-socket must be set together"
                        .to_string(),
                );
            }
        },
        mounts,
    })
}

#[cfg(test)]
mod tests {
    use super::{Args, ListenMode};
    use clap::Parser;
    use openshell_driver_vm::internal_worker::parse_vm_mount_arg;
    use std::path::PathBuf;

    #[test]
    fn launcher_bin_flag_selects_the_vm_launcher() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--launcher-bin",
            "/opt/openshell/vm-launcher",
        ]);
        assert_eq!(
            args.launcher_bin.as_deref(),
            Some(PathBuf::from("/opt/openshell/vm-launcher").as_path())
        );

        let args = Args::parse_from(["openshell-driver-vm"]);
        assert_eq!(args.launcher_bin, None, "the driver launches itself");
    }

    #[test]
    fn corporate_proxy_flags_parse_into_driver_settings() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--upstream-proxy",
            "http://proxy.corp.com:8080",
            "--upstream-no-proxy",
            "10.0.0.0/8,.svc.cluster.local",
            "--upstream-proxy-auth-file",
            "/etc/openshell/secrets/proxy-auth",
            "--upstream-proxy-auth-allow-insecure",
            "--upstream-proxy-connect-by-hostname",
            "--upstream-proxy-ca-bundle",
            "/etc/openshell/tls/proxy-ca.pem",
        ]);

        assert_eq!(
            args.upstream_proxy.as_deref(),
            Some("http://proxy.corp.com:8080")
        );
        assert_eq!(
            args.upstream_no_proxy.as_deref(),
            Some("10.0.0.0/8,.svc.cluster.local")
        );
        assert_eq!(
            args.upstream_proxy_auth_file.as_deref(),
            Some(PathBuf::from("/etc/openshell/secrets/proxy-auth").as_path())
        );
        assert!(args.upstream_proxy_auth_allow_insecure);
        assert!(args.upstream_proxy_connect_by_hostname);
        assert_eq!(
            args.upstream_proxy_ca_bundle.as_deref(),
            Some(PathBuf::from("/etc/openshell/tls/proxy-ca.pem").as_path())
        );
    }

    #[test]
    fn ipv6_egress_flags_parse_with_supervisor_names() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--policy-dns-ipv6-egress",
            "enabled",
            "--nat64-prefix",
            "64:ff9b:1::/96",
            "--nat64-prefix",
            "2001:db8:64::/96",
        ]);
        assert_eq!(
            args.policy_dns_ipv6_egress,
            Some(openshell_core::PolicyDnsIpv6Egress::Enabled)
        );
        assert_eq!(args.nat64_prefixes, ["64:ff9b:1::/96", "2001:db8:64::/96"]);
        assert!(
            Args::parse_from(["openshell-driver-vm"])
                .nat64_prefixes
                .is_empty()
        );
    }

    #[test]
    fn corporate_proxy_settings_default_to_unset() {
        let args = Args::parse_from(["openshell-driver-vm"]);
        assert!(args.upstream_proxy.is_none());
        assert!(args.upstream_no_proxy.is_none());
        assert!(args.upstream_proxy_auth_file.is_none());
        assert!(!args.upstream_proxy_auth_allow_insecure);
        assert!(!args.upstream_proxy_connect_by_hostname);
        assert!(args.upstream_proxy_ca_bundle.is_none());
    }

    #[test]
    fn internal_network_trust_options_have_no_environment_aliases() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--additional-ca-bundle",
            "/var/lib/openshell/network/additional-ca.crt",
            "--additional-ca-digest",
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "--additional-ca-certificate-count",
            "2",
        ]);
        assert_eq!(
            args.additional_ca_bundle.as_deref(),
            Some(PathBuf::from("/var/lib/openshell/network/additional-ca.crt").as_path())
        );
        assert_eq!(
            args.additional_ca_digest.as_deref(),
            Some("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(args.additional_ca_certificate_count, Some(2));

        temp_env::with_vars(
            [
                (
                    "OPENSHELL_VM_ADDITIONAL_CA_BUNDLE",
                    Some("/tmp/untrusted.crt"),
                ),
                ("OPENSHELL_VM_ADDITIONAL_CA_DIGEST", Some("sha256:bad")),
                ("OPENSHELL_VM_ADDITIONAL_CA_CERTIFICATE_COUNT", Some("999")),
            ],
            || {
                let args = Args::parse_from(["openshell-driver-vm"]);
                assert!(args.additional_ca_bundle.is_none());
                assert!(args.additional_ca_digest.is_none());
                assert!(args.additional_ca_certificate_count.is_none());
            },
        );
    }

    #[test]
    fn listen_mode_rejects_default_tcp() {
        let args = Args::parse_from(["openshell-driver-vm"]);
        let err = args
            .listen_mode()
            .expect_err("default TCP should be disabled");
        assert!(err.contains("--bind-socket is required"));
    }

    #[test]
    fn accepts_canonical_grpc_endpoint_flag() {
        let args = Args::try_parse_from([
            "openshell-driver-vm",
            "--grpc-endpoint",
            "http://127.0.0.1:8080",
        ])
        .unwrap();
        assert_eq!(args.grpc_endpoint.as_deref(), Some("http://127.0.0.1:8080"));
    }

    #[test]
    fn rejects_legacy_openshell_endpoint_flag() {
        let error = Args::try_parse_from([
            "openshell-driver-vm",
            "--openshell-endpoint",
            "http://127.0.0.1:8080",
        ])
        .expect_err("legacy --openshell-endpoint must be rejected");
        assert!(error.to_string().contains("--openshell-endpoint"));
    }

    #[test]
    fn accepts_gateway_otlp_configuration() {
        let args = Args::try_parse_from([
            "openshell-driver-vm",
            "--otlp-endpoint",
            "http://127.0.0.1:4317",
            "--gateway-name",
            "production-us-west",
        ]);
        assert!(
            args.is_ok(),
            "VM driver should accept the gateway OTLP endpoint"
        );
    }

    #[test]
    fn listen_mode_rejects_bind_address_without_tcp_opt_in() {
        let args = Args::parse_from(["openshell-driver-vm", "--bind-address", "127.0.0.1:50061"]);
        let err = args
            .listen_mode()
            .expect_err("TCP bind should require explicit opt-in");
        assert!(err.contains("--allow-unauthenticated-tcp"));
    }

    #[test]
    fn listen_mode_requires_bind_address_with_tcp_opt_in() {
        let args = Args::parse_from(["openshell-driver-vm", "--allow-unauthenticated-tcp"]);
        let err = args
            .listen_mode()
            .expect_err("TCP opt-in should require an address");
        assert!(err.contains("--bind-address is required"));
    }

    #[test]
    fn listen_mode_accepts_explicit_unauthenticated_tcp() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--allow-unauthenticated-tcp",
            "--bind-address",
            "127.0.0.1:50061",
        ]);
        assert_eq!(
            args.listen_mode().unwrap(),
            ListenMode::Tcp("127.0.0.1:50061".parse().unwrap())
        );
    }

    #[test]
    fn listen_mode_requires_expected_peer_pid_for_uds() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--bind-socket",
            "/tmp/compute-driver.sock",
        ]);
        let err = args
            .listen_mode()
            .expect_err("UDS should require gateway peer pid by default");
        assert!(err.contains("--expected-peer-pid is required"));
    }

    #[test]
    fn listen_mode_accepts_uds_with_expected_peer_pid() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--bind-socket",
            "/tmp/compute-driver.sock",
            "--expected-peer-pid",
            "42",
        ]);
        assert_eq!(
            args.listen_mode().unwrap(),
            ListenMode::Unix {
                socket_path: PathBuf::from("/tmp/compute-driver.sock"),
                expected_peer_pid: Some(42),
            }
        );
    }

    #[test]
    fn listen_mode_accepts_explicit_same_uid_uds_dev_mode() {
        let args = Args::parse_from([
            "openshell-driver-vm",
            "--bind-socket",
            "/tmp/compute-driver.sock",
            "--allow-same-uid-peer",
        ]);
        assert_eq!(
            args.listen_mode().unwrap(),
            ListenMode::Unix {
                socket_path: PathBuf::from("/tmp/compute-driver.sock"),
                expected_peer_pid: None,
            }
        );
    }

    #[test]
    fn parse_vm_mount_arg_parses_readonly() {
        let m = parse_vm_mount_arg("/host/src\tosfs0\tro").unwrap();
        assert_eq!(m.host_path, PathBuf::from("/host/src"));
        assert_eq!(m.tag, "osfs0");
        assert!(m.read_only);
    }

    #[test]
    fn parse_vm_mount_arg_parses_readwrite() {
        let m = parse_vm_mount_arg("/host/src\tosfs1\trw").unwrap();
        assert!(!m.read_only);
    }

    #[test]
    fn parse_vm_mount_arg_keeps_tag_and_mode_when_source_has_tab() {
        let m = parse_vm_mount_arg("/host/src\tvfs9\trw\tosfs0\tro").unwrap();
        assert_eq!(m.host_path, PathBuf::from("/host/src\tvfs9\trw"));
        assert_eq!(m.tag, "osfs0");
        assert!(m.read_only);
    }

    #[test]
    fn parse_vm_mount_arg_rejects_unknown_mode() {
        let err = parse_vm_mount_arg("/host/src\tosfs0\treadonly").unwrap_err();
        assert!(err.contains("expected 'ro' or 'rw'"));
    }

    #[test]
    fn parse_vm_mount_arg_rejects_missing_fields() {
        assert!(parse_vm_mount_arg("/host/src\tosfs0").is_err());
        assert!(parse_vm_mount_arg("/host/src").is_err());
    }
}
