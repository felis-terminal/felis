//! `felis-daemon` binary entry point.

#![cfg_attr(not(test), forbid(unsafe_code))]

fn main() -> anyhow::Result<()> {
    felis_daemon::cli::run_from(std::env::args_os())
}
