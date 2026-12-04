//! Cataly's hub, owner command line, jobs, sessions and messaging integrations.
//!
//! The library target drives the same command line as the binary and can run a gateway in the
//! hub's process. The implementation modules are private.

mod cli;
mod config;
mod host;
mod hub;
mod jobs;
mod lanes;
mod log;
mod omp;
mod params;
mod proto;
mod relay;
mod store;
mod sys;
mod worker;

pub use hub::embedded::{EmbeddedHub, run_with_gateway};

/// Runs the `cataly` command line with the process arguments and returns its exit status.
pub fn run() -> std::process::ExitCode {
    cli::main()
}
