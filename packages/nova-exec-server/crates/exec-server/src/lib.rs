mod arg0_exec_helper;
mod client;
mod client_api;
// 对位 codex 39f4277087 lib.rs `mod client_error;`
mod client_error;
// 对位 codex 39f4277087 lib.rs `mod client_telemetry;`（调用方侧 RPC 计数）
mod client_telemetry;
mod client_transport;
mod connection;
mod environment;
mod environment_bootstrap;
mod environment_config;
mod environment_provider;
mod environment_registry;
mod environment_toml;
mod file_handle;
mod forward;
mod fs_helper;
mod fs_helper_main;
mod fs_sandbox;
mod install_context;
mod local_file_system;
// 对位 codex f2b2e5b2a9：有界可取消的 blocking 文件读
mod local_file_system_read;
mod local_process;
mod network_policy_decisions;
mod no_follow;
mod noise_channel;
mod noise_relay;
mod process;
mod process_sandbox;
// 对位 codex 39f4277087：进程生命周期遥测（launch 身份捕获 + 事件发出）
mod process_telemetry;
mod registry_auth;
mod regular_file;
mod relay;
mod relay_proto;
mod relay_writer;
mod remote;
mod remote_file_system;
mod remote_process;
mod rpc;
mod rpc_server_requests;
// 对位 codex 39f4277087 lib.rs `mod rpc_timing;`（响应接收计时 trace_safe 事件）
mod rpc_timing;
mod runtime_paths;
mod sandbox_selection;
// 对位 codex 3342ee8c07 / d9960e12bb / b5c37c35fd / c2eb1f42a0：沙箱完整性模块
// （runner 于 c2eb1f42a0 落地，expect dead_code 同步移除）
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod sandbox_integrity;
mod sandboxed_file_open;
mod sandboxed_file_system;
mod server;
#[cfg(unix)]
mod shell_snapshot;
// 对位 codex 39f4277087：快照文件回放传输物化 + 捕获进程组守卫
#[cfg(unix)]
mod shell_snapshot_file;
#[cfg(unix)]
mod shell_snapshot_process;
mod telemetry;
mod trace_context;
// 对位 codex origin/main `websocket_pong_watchdog.rs`：pong 看门狗。
// 生产接线位于 noise_relay/harness.rs、relay.rs、relay_writer.rs。
mod websocket_pong_watchdog;

// Shared limits for inbound executor messages across all transports.
mod client_inbound_request_limit;

use nova_exec_server_protocol as protocol;

/// Process-local opt-in for tying a remote executor to its parent's stdin pipe.
pub const NOVA_EXEC_SERVER_EXIT_ON_STDIN_CLOSE_ENV_VAR: &str =
    "NOVA_EXEC_SERVER_EXIT_ON_STDIN_CLOSE";

pub use arg0_exec_helper::NOVA_EXEC_SERVER_ARG0_EXEC_HELPER_ARG1;
pub use arg0_exec_helper::main as run_arg0_exec_helper_main;
pub use client::ExecServerClient;
pub use client::ExecServerError;
pub use client::LazyRemoteExecServerClient;
pub use client::http_client::HttpResponseBodyStream;
pub use client::http_client::RouteAwareHttpClient;
pub use client_api::DEFAULT_REMOTE_EXEC_SERVER_CONNECT_TIMEOUT;
pub use client_api::ExecServerClientConnectOptions;
pub use client_api::ExecServerTransportParams;
pub use client_api::HttpClient;
pub use client_api::NoiseRendezvousConnectArgs;
pub use client_api::NoiseRendezvousConnectBundle;
pub use client_api::NoiseRendezvousConnectProvider;
pub use client_api::RemoteExecServerConnectArgs;
pub use client_api::StdioExecServerCommand;
pub use connection::CHANNEL_CAPACITY;
pub use connection::JsonRpcConnection;
pub use connection::JsonRpcConnectionEvent;
pub use connection::JsonRpcTransport;
pub use connection::WEBSOCKET_KEEPALIVE_INTERVAL;
pub use environment::ConnectionAttemptOutcome;
pub use environment::Environment;
pub use environment::EnvironmentConnectionState;
pub use environment::EnvironmentManager;
pub use environment::EnvironmentObservedStatus;
pub use environment::EnvironmentReadyInfo;
pub use environment::LOCAL_ENVIRONMENT_ID;
pub use environment::NOVA_EXEC_SERVER_NOISE_AUTH_TOKEN_ENV_VAR;
pub use environment::NOVA_EXEC_SERVER_NOISE_ENVIRONMENT_ID_ENV_VAR;
pub use environment::NOVA_EXEC_SERVER_NOISE_REGISTRY_URL_ENV_VAR;
pub use environment::NOVA_EXEC_SERVER_NOISE_TENANT_ID_ENV_VAR;
pub use environment::NOVA_EXEC_SERVER_URL_ENV_VAR;
pub use environment::REMOTE_ENVIRONMENT_ID;
pub use environment::RemoteEnvironmentOptions;
pub use environment_bootstrap::PreparedEnvironmentManager;
pub(crate) use environment_bootstrap::PreparedEnvironmentSource;
pub use environment_provider::DefaultEnvironmentProvider;
pub use environment_provider::EnvironmentDefault;
pub use environment_provider::EnvironmentProvider;
pub use environment_provider::EnvironmentProviderFuture;
pub use environment_provider::EnvironmentProviderSnapshot;
pub use environment_registry::EnvironmentRegistryConnectRequest;
pub use environment_registry::EnvironmentRegistryConnectResponse;
pub use environment_registry::EnvironmentRegistryHarnessKeyValidationRequest;
pub use environment_registry::EnvironmentRegistryHarnessKeyValidationResponse;
pub use environment_registry::EnvironmentRegistryRegistrationRequest;
pub use environment_registry::EnvironmentRegistryRegistrationResponse;
pub use fs_helper::NOVA_EXEC_SERVER_FS_HELPER_ARG1;
pub use fs_helper_main::main as run_fs_helper_main;
pub use local_file_system::LOCAL_FS;
pub use local_file_system::LocalFileSystem;
pub use local_process::LocalProcess;
pub use no_follow::BoundOutput;
pub use noise_channel::NoiseChannelError;
pub use noise_channel::NoiseChannelIdentity;
pub use nova_exec_server_file_system::CopyOptions;
pub use nova_exec_server_file_system::CreateDirectoryOptions;
pub use nova_exec_server_file_system::ExecutorFileSystem;
pub use nova_exec_server_file_system::ExecutorFileSystemFuture;
pub use nova_exec_server_file_system::FILE_READ_CHUNK_SIZE;
pub use nova_exec_server_file_system::FILE_WRITE_CHUNK_SIZE;
pub use nova_exec_server_file_system::FileMetadata;
pub use nova_exec_server_file_system::FileSystemReadStream;
pub use nova_exec_server_file_system::FileSystemResult;
pub use nova_exec_server_file_system::FileSystemSandboxContext;
pub use nova_exec_server_file_system::GetMetadataOptions;
pub use nova_exec_server_file_system::ReadDirectoryEntry;
pub use nova_exec_server_file_system::ReadFileOptions;
pub use nova_exec_server_file_system::RemoveOptions;
pub use nova_exec_server_file_system::WalkEntry;
pub use nova_exec_server_file_system::WalkEntryKind;
pub use nova_exec_server_file_system::WalkError;
pub use nova_exec_server_file_system::WalkOptions;
pub use nova_exec_server_file_system::WalkOutcome;
pub use nova_exec_server_file_system::WindowsSandboxSelection;
pub use nova_exec_server_file_system::WriteFileOptions;
pub use nova_exec_server_file_system::metadata_batch_fits;
pub use nova_exec_server_file_system::resolve_metadata_batch;
pub use nova_exec_server_network_proxy::TcpUpstreamProxy;
pub use nova_exec_server_protocol::ProcessId;
pub use nova_exec_server_relay_protocol::NoiseChannelPublicKey;
pub use process::ExecBackend;
pub use process::ExecBackendFuture;
pub use process::ExecProcess;
pub use process::ExecProcessEvent;
pub use process::ExecProcessEventReceiver;
pub use process::ExecProcessFuture;
pub use process::StartedExecProcess;
pub use protocol::ByteChunk;
pub use protocol::EnvironmentCapabilities;
pub use protocol::EnvironmentConfigLayer;
pub use protocol::EnvironmentConfigLayerFormat;
pub use protocol::EnvironmentConfigLayerStack;
pub use protocol::EnvironmentConfigReadParams;
pub use protocol::EnvironmentConfigReadResponse;
pub use protocol::EnvironmentInfo;
pub use protocol::EnvironmentStatus;
pub use protocol::EnvironmentStatusKind;
pub use protocol::ExecClosedNotification;
pub use protocol::ExecEnvPolicy;
pub use protocol::ExecExitedNotification;
pub use protocol::ExecMetadata;
pub use protocol::ExecOutputDeltaNotification;
pub use protocol::ExecOutputStream;
pub use protocol::ExecParams;
pub use protocol::ExecResponse;
pub use protocol::ExecServerNetworkPolicyDecision;
pub use protocol::ExecServerNetworkPolicyRequest;
pub use protocol::ExecServerNetworkProtocol;
pub use protocol::FsCanonicalizeParams;
pub use protocol::FsCanonicalizeResponse;
pub use protocol::FsCloseParams;
pub use protocol::FsCloseResponse;
pub use protocol::FsCopyParams;
pub use protocol::FsCopyResponse;
pub use protocol::FsCreateDirectoryParams;
pub use protocol::FsCreateDirectoryResponse;
pub use protocol::FsGetMetadataParams;
pub use protocol::FsGetMetadataResponse;
pub use protocol::FsOpenMode;
pub use protocol::FsOpenParams;
pub use protocol::FsOpenResponse;
pub use protocol::FsReadBlockParams;
pub use protocol::FsReadBlockResponse;
pub use protocol::FsReadDirectoryEntry;
pub use protocol::FsReadDirectoryParams;
pub use protocol::FsReadDirectoryResponse;
pub use protocol::FsReadFileParams;
pub use protocol::FsReadFileResponse;
pub use protocol::FsRemoveParams;
pub use protocol::FsRemoveResponse;
pub use protocol::FsWalkParams;
pub use protocol::FsWalkResponse;
pub use protocol::FsWriteBlockParams;
pub use protocol::FsWriteBlockResponse;
pub use protocol::FsWriteFileParams;
pub use protocol::FsWriteFileResponse;
pub use protocol::HttpHeader;
pub use protocol::HttpRedirectPolicy;
pub use protocol::HttpRequestBodyDeltaNotification;
pub use protocol::HttpRequestParams;
pub use protocol::HttpRequestResponse;
pub use protocol::InitializeParams;
pub use protocol::InitializeResponse;
pub use protocol::NetworkPolicyRequestParams;
pub use protocol::NetworkPolicyRequestResponse;
pub use protocol::ProcessOutputChunk;
pub use protocol::ProcessSignal;
pub use protocol::ReadParams;
pub use protocol::ReadResponse;
pub use protocol::ShellInfo;
pub use protocol::ShellSnapshotRequest;
pub use protocol::SignalParams;
pub use protocol::SignalResponse;
pub use protocol::TerminateParams;
pub use protocol::TerminateResponse;
pub use protocol::WriteParams;
pub use protocol::WriteResponse;
pub use protocol::WriteStatus;
pub use registry_auth::AuthError;
pub use registry_auth::AuthHeadersFuture;
pub use registry_auth::AuthProvider;
pub use registry_auth::AuthProviderFuture;
pub use registry_auth::AuthRefreshFuture;
pub use registry_auth::RegistryBearerAuth;
pub use registry_auth::SharedAuthProvider;
pub use regular_file::read_sensitive_file_to_string;
pub use remote::NoiseRendezvousEnvironmentConfig;
pub use remote::RemoteEnvironmentConfig;
pub use remote::RemoteEnvironmentTransport;
pub use remote::require_registry_credentials_secure_transport;
pub use remote::run_remote_environment;
pub use remote::run_remote_environment_forward_until_shutdown;
pub use remote::run_remote_environment_until_shutdown;
pub use remote_file_system::RemoteFileSystem;
pub use remote_process::RemoteProcess;
pub use runtime_paths::ExecServerRuntimePaths;
pub use server::ConcurrentRequestLimit;
pub use server::ConnectionProcessor;
pub use server::DEFAULT_LISTEN_URL;
pub use server::ExecServerListenUrlParseError;
pub use server::RequestDispatchMode;
// build_id / BUILD_COMMIT：集成测试（安装布局 initialize 场景）按同一算法
// 构造期望 providerId（对位上游公共 build-info）。
pub use server::BUILD_COMMIT;
pub use server::build_id;
pub use server::run_main;
pub use server::run_main_with_telemetry;
pub use telemetry::ConnectionTransport;
pub use telemetry::ExecServerTelemetry;

// 对位 codex c2eb1f42a0：完整性检查入口（纯观测，不影响执行）
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use sandbox_integrity::run_integrity_checks;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub async fn run_integrity_checks(_request: &nova_exec_server_sandboxing::SandboxExecRequest) {}

// 测试内全局遥测锁：subscriber/callsite 兴趣缓存是进程级状态，凡会切换
// subscriber 的测试必须串行，避免后台任务的 span 被并发测试缓存为禁用。
#[cfg(test)]
pub(crate) static TRACING_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
