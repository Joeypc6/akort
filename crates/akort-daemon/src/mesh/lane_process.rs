//! S7 per-run cgroup launcher; B0 replaces this seam stub with the shim, gate and exit proof.

use std::process::ExitCode;

/// Entry for `akortd __lane-shim <cgroup> <ready_fd> <gate_fd> -- <argv>`; never execs until B0 lands.
pub fn shim_main(_args: impl Iterator<Item = String>) -> ExitCode {
    eprintln!("akortd __lane-shim: containment launcher not built into this binary");
    ExitCode::from(70)
}
