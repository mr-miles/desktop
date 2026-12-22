// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! A crate built on the VM driver runs the driver's command line through the
//! library, with services of its own beside it.

use clap::Parser;
use openshell_driver_vm::cli::{Args, ExtraService, run};

#[test]
fn the_driver_command_line_is_available_to_other_crates() {
    let args = Args::parse_from(["openshell-driver-vm", "--launcher-bin", "/bin/launcher"]);
    assert_eq!(
        args.launcher_bin.as_deref(),
        Some(std::path::Path::new("/bin/launcher"))
    );
}

#[test]
fn run_takes_extra_services_that_receive_the_driver() {
    // Compile-time check: `run` accepts the arguments and the services, and
    // each service is handed the driver it runs beside.
    let service: ExtraService = Box::new(|driver| {
        Box::pin(async move {
            let _ = driver.sandbox_views().await;
        })
    });
    let _run = |args: Args| run(args, vec![service]);
}

#[test]
fn an_image_preparation_worker_is_told_from_the_driver() {
    let worker = Args::parse_from([
        "openshell-driver-vm",
        "--internal-prepare-image",
        "/tmp/request.json",
    ]);
    assert!(worker.is_internal_worker());
    assert!(!Args::parse_from(["openshell-driver-vm"]).is_internal_worker());
}
