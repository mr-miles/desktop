// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! A crate that owns its own process (a different executable around the VM
//! driver) builds the driver from the command line's settings and serves it
//! itself, using the pieces the driver's own executable is made of.

use std::path::{Path, PathBuf};

use clap::Parser;
use openshell_driver_vm::cli::listener::{AuthenticatedUnixIncoming, shutdown_signal};
use openshell_driver_vm::cli::{Args, ListenMode, run_internal_mode};

fn args(extra: &[&str]) -> Args {
    let mut argv = vec!["openshell-driver-vm"];
    argv.extend_from_slice(extra);
    Args::parse_from(argv)
}

#[test]
fn the_command_line_names_the_vm_launcher() {
    let parsed = args(&["--launcher-bin", "/bin/launcher"]);
    assert_eq!(
        parsed.launcher_bin.as_deref(),
        Some(Path::new("/bin/launcher"))
    );
    assert_eq!(args(&[]).launcher_bin, None, "the driver launches itself");
}

#[test]
fn the_driver_is_configured_from_the_command_line() {
    let config = args(&[
        "--grpc-endpoint",
        "https://gateway.example:8080",
        "--state-dir",
        "/var/lib/vm-driver",
        "--launcher-bin",
        "/bin/launcher",
        "--vcpus",
        "4",
        "--mem-mib",
        "4096",
        "--overlay-disk-mib",
        "8192",
    ])
    .driver_config()
    .unwrap();

    assert_eq!(config.grpc_endpoint, "https://gateway.example:8080");
    assert_eq!(config.state_dir, PathBuf::from("/var/lib/vm-driver"));
    assert_eq!(
        config.launcher_bin.as_deref(),
        Some(Path::new("/bin/launcher"))
    );
    assert_eq!(
        (config.vcpus, config.mem_mib, config.overlay_disk_mib),
        (4, 4096, 8192)
    );
}

#[test]
fn the_proxy_flags_reach_the_driver_configuration() {
    let config = args(&[
        "--grpc-endpoint",
        "https://gateway.example:8080",
        "--upstream-proxy",
        "http://proxy.corp.com:8080",
        "--upstream-no-proxy",
        "10.0.0.0/8",
    ])
    .driver_config()
    .unwrap();
    assert_eq!(
        config.upstream_proxy.https_proxy.as_deref(),
        Some("http://proxy.corp.com:8080")
    );
    assert_eq!(
        config.upstream_proxy.no_proxy.as_deref(),
        Some("10.0.0.0/8")
    );
}

#[test]
fn a_driver_cannot_be_configured_without_a_gateway_endpoint() {
    let error = args(&[]).driver_config().unwrap_err();
    assert!(error.contains("OPENSHELL_GRPC_ENDPOINT"), "{error}");
}

#[test]
fn the_gateways_socket_needs_a_peer_to_check() {
    assert_eq!(
        args(&[
            "--bind-socket",
            "/run/driver.sock",
            "--expected-peer-pid",
            "42"
        ])
        .listen_mode()
        .unwrap(),
        ListenMode::Unix {
            socket_path: PathBuf::from("/run/driver.sock"),
            expected_peer_pid: Some(42),
        }
    );
    assert_eq!(
        args(&["--bind-socket", "/run/driver.sock", "--allow-same-uid-peer"])
            .listen_mode()
            .unwrap(),
        ListenMode::Unix {
            socket_path: PathBuf::from("/run/driver.sock"),
            expected_peer_pid: None,
        }
    );
    let error = args(&["--bind-socket", "/run/driver.sock"])
        .listen_mode()
        .unwrap_err();
    assert!(error.contains("--expected-peer-pid"), "{error}");
}

#[test]
fn unauthenticated_tcp_is_for_local_development_only() {
    assert!(args(&[]).listen_mode().is_err(), "a listener is required");
    assert!(
        args(&["--bind-address", "127.0.0.1:9000"])
            .listen_mode()
            .is_err(),
        "an address alone is not enough"
    );
    assert_eq!(
        args(&[
            "--allow-unauthenticated-tcp",
            "--bind-address",
            "127.0.0.1:9000"
        ])
        .listen_mode()
        .unwrap(),
        ListenMode::Tcp("127.0.0.1:9000".parse().unwrap())
    );
    assert!(
        args(&["--allow-unauthenticated-tcp"])
            .listen_mode()
            .is_err(),
        "the address is required with it"
    );
}

#[tokio::test]
async fn an_ordinary_run_is_not_an_internal_worker_run() {
    assert!(
        run_internal_mode(&args(&["--grpc-endpoint", "https://g:1"]))
            .await
            .is_none(),
        "the driver serves; it does not run a worker job"
    );
    assert!(!args(&[]).is_internal_worker());
    assert!(args(&["--internal-prepare-image", "/tmp/request.json"]).is_internal_worker());
}

#[test]
fn the_pieces_to_serve_the_driver_are_public() {
    // Compile-time check: the Unix listener that checks the gateway's pid and the
    // shutdown signal can be used from another crate.
    fn _serve(listener: tokio::net::UnixListener) {
        let _incoming = AuthenticatedUnixIncoming::new(listener, Some(1));
        let _signal = shutdown_signal();
    }
}
