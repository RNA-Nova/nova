#[cfg(target_os = "linux")]
mod bwrap;
mod denial;
// CLI 与旧测试仍共用 Linux helper 名称及参数构造的兼容入口。
pub mod landlock;
pub mod linux;
mod linux_pid_namespace;
mod manager;
pub mod policy_transforms;
mod sandbox_integrity;
#[cfg(target_os = "macos")]
pub mod seatbelt;
#[cfg(unix)]
#[path = "seatbelt_daemon.rs"]
mod seatbelt_daemon;
mod spawn;
mod terminal_queries;
mod violation;
mod windows;
mod windows_mxc;

#[cfg(target_os = "linux")]
pub use bwrap::find_executable_in_search_paths;
#[cfg(target_os = "linux")]
pub use bwrap::find_pre_sandbox_executable_in_path;
#[cfg(target_os = "linux")]
pub use bwrap::find_system_bwrap_in_path;
#[cfg(target_os = "linux")]
pub use bwrap::system_bwrap_warning;
pub use denial::is_likely_executor_managed_sandbox_denied;
pub use denial::is_likely_sandbox_denied;
pub use linux_pid_namespace::LinuxSandboxPidNamespace;
pub use manager::SandboxCommand;
pub use manager::SandboxExecRequest;
pub use manager::SandboxExecutables;
pub use manager::SandboxManager;
pub use manager::SandboxNetwork;
pub use manager::SandboxSelection;
pub use manager::SandboxTransformError;
pub use manager::SandboxTransformRequest;
pub use manager::SandboxType;
pub use manager::SandboxablePreference;
pub use manager::get_platform_sandbox;
pub use manager::launch::WrappedSandboxCommand;
pub use manager::with_managed_mitm_ca_readable_root;
pub use nova_exec_server_mxc_sandbox::NOVA_EXEC_SERVER_WINDOWS_MXC_ARG1;
pub use nova_exec_server_mxc_sandbox::is_available as windows_mxc_available;
pub use nova_exec_server_mxc_sandbox::run_main as run_windows_mxc_main;
pub use nova_exec_server_protocol_core::permissions::compatibility_sandbox_policy_for_permission_profile;
pub use nova_exec_server_windows_sandbox::WindowsSandboxProxySettingsMode;
pub use sandbox_integrity::FileContentsChecker;
pub use sandbox_integrity::IntegrityFinding;
pub use sandbox_integrity::IntegrityFindingDetails;
pub use sandbox_integrity::SandboxIntegrityRequest;
pub use spawn::SpawnOptions;
pub use spawn::SpawnRequest;
pub use spawn::WindowsSandboxSpawnRequest;
pub use spawn::spawn_process;
pub use violation::FileSystemSandboxViolation;
pub use violation::FileSystemSandboxViolationReason;
pub use violation::NetworkSandboxViolation;
pub use violation::SandboxViolationBackend;
pub use violation::SandboxViolationEvent;
pub use violation::record_filesystem_sandbox_violation;
pub use violation::record_network_sandbox_violation;
pub use violation::record_sandbox_violation;
pub use windows::WindowsSandboxFilesystemOverrides;
pub use windows::executor_managed_proxy_routing;
pub use windows::managed_proxy_routing_for_windows_sandbox;
pub use windows::permission_profile_supports_windows_restricted_token_sandbox;
pub use windows::resolve_windows_elevated_filesystem_overrides;
pub use windows::resolve_windows_restricted_token_filesystem_overrides;
pub use windows::windows_sandbox_uses_elevated_backend;

use nova_exec_server_protocol_core::error::ExecErr;

#[cfg(not(target_os = "linux"))]
pub fn system_bwrap_warning(
    _permission_profile: &nova_exec_server_protocol_core::models::PermissionProfile,
    _sandbox_policy_cwd: &std::path::Path,
) -> Option<String> {
    None
}

impl From<SandboxTransformError> for ExecErr {
    fn from(err: SandboxTransformError) -> Self {
        match err {
            error @ SandboxTransformError::InvalidPolicy(_)
            | error @ SandboxTransformError::InvalidCommandCwd { .. }
            | error @ SandboxTransformError::InvalidSandboxPolicyCwd { .. } => {
                ExecErr::InvalidRequest(error.to_string())
            }
            error @ SandboxTransformError::SandboxUnavailable => {
                ExecErr::UnsupportedOperation(error.to_string())
            }
            SandboxTransformError::MissingLinuxSandboxExecutable => {
                ExecErr::LandlockSandboxExecutableNotProvided
            }
            SandboxTransformError::EnvironmentNetworkProxy(message) => {
                ExecErr::UnsupportedOperation(message)
            }
            SandboxTransformError::WindowsMxcPreparation(message) => {
                ExecErr::UnsupportedOperation(message)
            }
            #[cfg(target_os = "macos")]
            SandboxTransformError::SeatbeltPreparation(message) => {
                ExecErr::UnsupportedOperation(message)
            }
            #[cfg(target_os = "linux")]
            SandboxTransformError::Wsl1UnsupportedForBubblewrap => {
                ExecErr::UnsupportedOperation(crate::bwrap::WSL1_BWRAP_WARNING.to_string())
            }
            #[cfg(not(target_os = "macos"))]
            SandboxTransformError::SeatbeltUnavailable => ExecErr::UnsupportedOperation(
                "seatbelt sandbox is only available on macOS".to_string(),
            ),
            #[cfg(target_os = "windows")]
            SandboxTransformError::WindowsSandboxPreparation(message) => {
                ExecErr::UnsupportedOperation(message)
            }
        }
    }
}
