// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

#[tokio::main]
async fn main() -> miette::Result<()> {
    // The driver's future is large; keep it on the heap, not the stack.
    Box::pin(openshell_driver_vm::cli::main(Vec::new())).await
}
