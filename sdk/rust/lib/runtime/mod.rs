//! Sandbox process management.
//!
//! Provides [`ProcessHandle`] for interacting with a running sandbox
//! process and [`spawn_sandbox`] for starting one from a
//! [`crate::sandbox::SandboxConfig`].

pub(crate) mod handle;
pub(crate) mod launch_contract;
mod launch_input;
mod lifecycle;
#[cfg(feature = "net")]
mod network_slot;
pub(crate) mod owned_volumes;
#[cfg(windows)]
pub(crate) mod ownership;
mod sockets;
// The pure identity helpers stay compiled (and unit-tested) on every platform.
// Every platform checks a run's PID with the creation-time rule; the other
// helpers have call sites only on Windows.
pub(crate) mod protected_state;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod reap;
pub(crate) mod spawn;
pub(crate) mod storage_aliases;

//--------------------------------------------------------------------------------------------------
// Re-Exports
//--------------------------------------------------------------------------------------------------

pub use handle::ProcessHandle;
pub(crate) use lifecycle::acquire_sandbox_lifecycle_guard;
pub(crate) use sockets::{
    default_agent_socket_paths, remove_socket_artifacts_at, resolve_agent_socket_path,
};
pub use spawn::{SpawnMode, spawn_sandbox};

/// Resolve the host-side path of a sandbox's agentd relay socket by name.
///
/// Returns the same path the runtime dials internally: the canonical
/// per-sandbox path under the run directory, an existing legacy flat path for
/// an older runtime, or the retained in-sandbox fallback for deep homes.
///
/// Use this when you need to talk to agentd over a *raw byte transport* rather
/// than the frame-protocol client in [`crate::agent`] — for example a
/// transparent relay that splices bytes between a WebSocket and this socket.
/// The path is derived from `name` and the configured home; the sandbox need
/// not be running.
pub fn agent_socket_path(name: &str) -> crate::MicrosandboxResult<std::path::PathBuf> {
    resolve_agent_socket_path(name)
}

/// Check that the runtime `global` selects can expose hardware virtualization to a sandbox on
/// this host, as [`SandboxBuilder::nested_virt`](crate::sandbox::SandboxBuilder::nested_virt)
/// needs. The installed runtime answers, as it does when a sandbox with nesting starts.
///
/// # Errors
///
/// [`RuntimeNotInstalled`](crate::MicrosandboxError::RuntimeNotInstalled) when no runtime is
/// installed, [`Unsupported`](crate::MicrosandboxError::Unsupported) when the host or backend
/// cannot nest, and a runtime error when the runtime predates the nesting policy.
pub async fn nested_virt_host_support(
    global: &crate::config::GlobalConfig,
) -> crate::MicrosandboxResult<()> {
    launch_contract::nested_virt_host_support(global).await
}

/// Return whether both canonical Unix socket endpoints fit the host limit.
#[cfg(unix)]
pub fn run_directory_fits(run_dir: &std::path::Path) -> bool {
    microsandbox_runtime::ipc::validate_socket_pair(
        &microsandbox_runtime::ipc::canonical_agent_endpoint(run_dir, "x"),
    )
    .is_ok()
}
