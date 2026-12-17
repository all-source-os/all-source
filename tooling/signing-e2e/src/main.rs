//! Approval-gated signing (ADR-026) end to end, against a real Core and a
//! real control plane that this driver starts and stops itself.
//!
//! Needs a multi-tenant Core binary and a control-plane binary:
//!
//! ```text
//! cargo build --manifest-path apps/core/Cargo.toml --features multi-tenant --bin allsource-core
//! (cd apps/control-plane && go build -o ../../target/e2e-control-plane .)
//! cargo run --manifest-path tooling/signing-e2e/Cargo.toml
//! ```
//!
//! `E2E_CORE_BIN` and `E2E_CP_BIN` override those paths. Every check prints
//! PASS or FAIL with the status and code it saw; the run exits non-zero on the
//! first failure. Checks named by the Spec's acceptance numbers.

mod checks;
mod stack;

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let started = std::time::Instant::now();
    let result = checks::run().await;
    println!("run took {:.1}s", started.elapsed().as_secs_f64());
    match result {
        Ok(passed) => {
            println!("ALL PASS ({passed} checks)");
            ExitCode::SUCCESS
        }
        Err(failure) => {
            println!("FAIL {failure}");
            ExitCode::FAILURE
        }
    }
}
