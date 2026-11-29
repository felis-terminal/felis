//! The `felis-daemon` command line. `serve [--socket PATH]` binds the
//! IPC socket and runs the accept loop until interrupted.

use std::{path::PathBuf, sync::Arc};

use crate::{ServeError, SessionPool, relay::run_stdio_relay, serve::DaemonCaps, serve_unix};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use felis_transport::{
    logging::{self, Console, LogFile},
    socket::default_socket_path,
};
use tokio::sync::Mutex;
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "felis-daemon", version = crate::version())]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run the IPC server. Runs until the process is killed: there is
    /// no signal handling, and an abrupt death closes the PTY masters,
    /// which SIGHUPs the children (the documented v1 lifecycle posture,
    /// docs/explanation/architecture/session-lifecycle.md).
    Serve {
        /// Override the socket path. When omitted, the endpoint is
        /// `/tmp/felis.<uid>/daemon.sock`, derived from the uid alone
        /// and no environment variable. A path given here must sit in
        /// a directory you own with mode `0700`; the daemon creates
        /// that directory, but nothing above it.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Raise the daemon's hot-path spans to trace so perf events
        /// fire (`compose_diffs` cycle stats, graphics dispatcher
        /// timing).
        /// Only overrides the default `info,felis_daemon=debug` filter
        /// when `RUST_LOG` is unset; otherwise `RUST_LOG` wins.
        #[arg(long)]
        trace_perf: bool,
        /// The descriptor of the dump an in-place upgrade carried
        /// across `execve`; set only by the predecessor daemon.
        #[cfg(unix)]
        #[arg(long, hide = true)]
        resume_fd: Option<i32>,
        /// The pipe an in-place upgrade's predecessor hands over on;
        /// set only by the predecessor daemon.
        #[cfg(windows)]
        #[arg(long, hide = true)]
        resume: Option<String>,
    },
    /// Asked by a running daemon before an in-place upgrade: whether
    /// this binary can take over. Answers by exit code.
    #[command(hide = true)]
    UpgradeProbe {
        #[arg(long)]
        dump_version: u32,
        /// The protocol majors the running daemon serves, `MIN-MAX`.
        #[arg(long, value_parser = parse_majors)]
        majors: (u16, u16),
        /// Read the dump from stdin and validate it.
        #[cfg(unix)]
        #[arg(long)]
        check_dump: bool,
    },
    /// Bridge stdin/stdout to the persistent per-UID daemon (the cross-host SSH
    /// relay: `ssh user@host felis-daemon relay`).
    ///
    /// The remote session lives in that persistent daemon (autospawned if
    /// absent) and survives SSH disconnect (docs/reference/ipc.md).
    Relay {
        /// Override the socket path of the daemon to bridge to. Same
        /// default as `serve`, which derives it from the uid, so a login
        /// that exports no runtime variable still reaches this host's
        /// daemon.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Fail when the persistent daemon is not up instead of
        /// autospawning it: the headless verbs' no-silent-resurrection
        /// posture, carried across the SSH hop by the client appending
        /// this flag for read/drive dials.
        #[arg(long)]
        no_spawn: bool,
    },
}

fn build_runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")
}

/// The `felis-daemon` command line, `argv` from the program name on: a
/// bundling client routes here before its own logging (a second subscriber panics).
///
/// # Errors
/// The subcommand's; `--help`, `--version` and a usage error exit.
pub fn run_from<I, T>(argv: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = Cli::parse_from(argv);
    match cli.cmd {
        Cmd::Serve {
            socket,
            trace_perf,
            #[cfg(unix)]
            resume_fd,
            #[cfg(windows)]
            resume,
        } => {
            // Only `serve` tees into the log file: a relay teeing into the same
            // file would race the serving daemon's rotation.
            let log_socket = socket.clone().or_else(|| default_socket_path().ok());
            logging::init(
                Console::Stderr,
                Some(LogFile {
                    name: "daemon.log",
                    socket: log_socket.as_deref(),
                }),
                log_filter_directive(trace_perf),
            );
            #[cfg(unix)]
            if let Some(resume_fd) = resume_fd {
                return build_runtime()?.block_on(run_resumed(socket, resume_fd));
            }
            #[cfg(windows)]
            if let Some(channel) = resume {
                return build_runtime()?.block_on(run_taken_over(socket, &channel));
            }
            build_runtime()?.block_on(run_serve_unix(socket))
        }
        Cmd::UpgradeProbe {
            dump_version,
            majors,
            #[cfg(unix)]
            check_dump,
        } => std::process::exit(crate::upgrade::probe::answer(
            dump_version,
            majors,
            #[cfg(unix)]
            check_dump,
            #[cfg(not(unix))]
            false,
        )),
        Cmd::Relay { socket, no_spawn } => {
            logging::init(Console::Stderr, None, log_filter_directive(false));
            let socket = socket_or_default(socket)?;
            build_runtime()?
                .block_on(run_stdio_relay(socket, no_spawn))
                .context("run stdio relay")
        }
    }
}

fn socket_or_default(socket: Option<PathBuf>) -> Result<PathBuf> {
    match socket {
        Some(path) => Ok(path),
        None => default_socket_path().context("resolve socket path"),
    }
}

async fn run_serve_unix(socket_override: Option<PathBuf>) -> Result<()> {
    let socket = socket_or_default(socket_override)?;
    info!(path = %socket.display(), "starting felis-daemon");
    let pool = Arc::new(Mutex::new(SessionPool::new()));
    serve_outcome(serve_unix(&socket, daemon_caps(), pool).await)
}

#[cfg(unix)]
async fn run_resumed(socket_override: Option<PathBuf>, resume_fd: i32) -> Result<()> {
    let socket = socket_or_default(socket_override)?;
    info!(path = %socket.display(), "felis-daemon taking over after an upgrade");
    let pool = Arc::new(Mutex::new(SessionPool::new()));
    let caps = daemon_caps();
    let listener = crate::upgrade::restore::restore(resume_fd, &socket, &pool, caps.idle)
        .await
        .context("restore after an in-place upgrade")?;
    serve_outcome(
        crate::serve::serve_resumed(
            listener,
            felis_transport::Endpoint::unix(socket),
            caps,
            pool,
            crate::serve::default_session_factory(),
        )
        .await,
    )
}

#[cfg(windows)]
async fn run_taken_over(socket_override: Option<PathBuf>, channel: &str) -> Result<()> {
    let socket = socket_or_default(socket_override)?;
    info!(pipe = %socket.display(), "felis-daemon taking over after an upgrade");
    let pool = Arc::new(Mutex::new(SessionPool::new()));
    let caps = daemon_caps();
    let listener =
        crate::upgrade::takeover::take_over(channel, &socket, &pool, caps.idle, &caps.upgrade)
            .await
            .context("take over after an in-place upgrade")?;
    serve_outcome(
        crate::serve::serve_resumed(
            listener,
            felis_transport::Endpoint::from(socket),
            caps,
            pool,
            crate::serve::default_session_factory(),
        )
        .await,
    )
}

fn daemon_caps() -> DaemonCaps {
    DaemonCaps {
        upgrade: crate::upgrade::UpgradeState::replaceable(),
        ..DaemonCaps::default()
    }
}

fn parse_majors(text: &str) -> Result<(u16, u16), String> {
    let (min, max) = text.split_once('-').ok_or("expected MIN-MAX")?;
    let min = min.parse().map_err(|err| format!("{err}"))?;
    let max = max.parse().map_err(|err| format!("{err}"))?;
    if min > max {
        return Err("MIN exceeds MAX".to_owned());
    }
    Ok((min, max))
}

fn serve_outcome(outcome: Result<(), ServeError>) -> Result<()> {
    match outcome {
        Ok(()) => Ok(()),
        Err(ServeError::Bind(e)) => Err(anyhow::Error::new(e).context("bind daemon socket")),
        Err(ServeError::Accept(e)) => Err(anyhow::Error::new(e).context("accept connection")),
        Err(ServeError::Io(e)) => Err(anyhow::Error::new(e).context("daemon io error")),
        Err(e @ ServeError::Endpoint(_)) => {
            Err(anyhow::Error::new(e).context("resolve daemon endpoint"))
        }
    }
}

/// The filter directive used when `RUST_LOG` is unset.
const fn log_filter_directive(trace_perf: bool) -> &'static str {
    if trace_perf {
        "info,felis_daemon=debug,felis_daemon::serve=trace,felis_daemon::graphics=trace"
    } else {
        "info,felis_daemon=debug"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bundling client hands its own argv, program name first.
    #[test]
    fn a_routed_argv_parses_as_the_binary_would() {
        let cli = Cli::try_parse_from(["app", "serve", "--socket", "/tmp/felis.1000/daemon.sock"])
            .unwrap();
        let Cmd::Serve { socket, .. } = cli.cmd else {
            panic!("parsed a serve");
        };
        assert_eq!(socket, Some(PathBuf::from("/tmp/felis.1000/daemon.sock")));
    }

    /// `log_filter_directive(true)` widens hot-path targets to trace
    /// without bumping every other crate. An event's target is its
    /// module path, so the directive names this crate's.
    #[test]
    fn perf_trace_directive_includes_hot_path_targets() {
        let root = module_path!().split("::").next().unwrap();
        let perf = log_filter_directive(true);
        assert!(perf.contains(&format!("{root}::serve=trace")), "{perf}");
        assert!(perf.contains(&format!("{root}::graphics=trace")), "{perf}");
        let normal = log_filter_directive(false);
        assert!(
            !normal.contains("=trace"),
            "default filter must not include trace: {normal}"
        );
        assert!(normal.contains("felis_daemon=debug"));
    }
}
