//! managed proxy 集成套件（移植自 codex linux-sandbox/tests/suite/managed_proxy.rs）。
//! 耦合面本就最小——codex 侧驱动直调 codex-linux-sandbox 二进制 CLI；nova 侧
//! 同款直调 nova-linux-sandbox（CARGO_BIN_EXE 同包注入）。测试体逐行保留。

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use nova_exec_server_network_proxy::PROXY_ATTRIBUTION_TOKEN_ENV_KEY;
use nova_exec_server_network_proxy::write_attribution_frame;
use nova_exec_server_protocol_core::models::PermissionProfile;
use nova_exec_server_protocol_core::permissions::FileSystemAccessMode;
use nova_exec_server_protocol_core::permissions::FileSystemPath;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxEntry;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxPolicy;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxPolicyContext;
use nova_exec_server_protocol_core::permissions::FileSystemSpecialPath;
use nova_exec_server_protocol_core::permissions::NetworkSandboxPolicy;
use nova_exec_server_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;
use std::collections::HashMap;
use std::io::Read;
use std::io::Write;
use std::net::Ipv4Addr;
use std::net::Shutdown;
use std::net::TcpListener;
use std::net::TcpStream;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;
use tempfile::NamedTempFile;
use tokio::process::Command;
use url::Url;

const NETWORK_TIMEOUT_MS: u64 = 4_000;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(8);
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(60);
// bwrap 缺失/权限不足时的可跳过信号（spawn 失败或 stderr 含这些字样）
const MANAGED_PROXY_PERMISSION_ERR_SNIPPETS: &[&str] = &[
    "loopback: Failed RTM_NEWADDR",
    "loopback: Failed RTM_NEWLINK",
    "setting up uid map: Permission denied",
    "No permissions to create a new namespace",
    "error isolating Linux network namespace for proxy mode",
];

const PROXY_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "WS_PROXY",
    "WSS_PROXY",
    "ALL_PROXY",
    "FTP_PROXY",
    "YARN_HTTP_PROXY",
    "YARN_HTTPS_PROXY",
    "NPM_CONFIG_HTTP_PROXY",
    "NPM_CONFIG_HTTPS_PROXY",
    "NPM_CONFIG_PROXY",
    "BUNDLE_HTTP_PROXY",
    "BUNDLE_HTTPS_PROXY",
    "PIP_PROXY",
    "DOCKER_HTTP_PROXY",
    "DOCKER_HTTPS_PROXY",
];

fn create_env_from_core_vars() -> HashMap<String, String> {
    std::env::vars().collect()
}

fn strip_proxy_env(env: &mut HashMap<String, String>) {
    for key in PROXY_ENV_KEYS {
        env.remove(*key);
        let lower = key.to_ascii_lowercase();
        env.remove(lower.as_str());
    }
}

/// bwrap 不可用判定：stderr 含 bwrap 缺失/权限字样
fn is_bwrap_unavailable_output(output: &Output) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.contains("bwrap")
        && (stderr.contains("Operation not permitted")
            || stderr.contains("Permission denied")
            || stderr.contains("Invalid argument")
            || stderr.contains("not found")
            || stderr.contains("No such file"))
}

fn is_managed_proxy_permission_error(stderr: &str) -> bool {
    MANAGED_PROXY_PERMISSION_ERR_SNIPPETS
        .iter()
        .any(|snippet| stderr.contains(snippet))
}

async fn should_skip_bwrap_tests() -> bool {
    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);

    let output = run_linux_sandbox_direct(
        &["bash", "-c", "true"],
        &PermissionProfile::read_only(),
        /*allow_network_for_proxy*/ false,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;
    is_bwrap_unavailable_output(&output)
        || (!output.status.success()
            && is_managed_proxy_permission_error(&String::from_utf8_lossy(&output.stderr)))
}

async fn managed_proxy_skip_reason() -> Option<String> {
    managed_proxy_skip_reason_with_env(create_env_from_core_vars()).await
}

// 对位上游 managed_proxy.rs：拆出 _with_env 变体，managed_tcp 碎片按名调用。
async fn managed_proxy_skip_reason_with_env(mut env: HashMap<String, String>) -> Option<String> {
    if should_skip_bwrap_tests().await {
        return Some("bubblewrap is unavailable in this environment".to_string());
    }

    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());

    let output = run_linux_sandbox_direct(
        &["bash", "-c", "true"],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;
    if output.status.success() {
        return None;
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    if is_managed_proxy_permission_error(stderr.as_ref()) {
        return Some(format!(
            "managed proxy requires kernel namespace privileges unavailable here: {}",
            stderr.trim()
        ));
    }

    None
}

async fn run_linux_sandbox_direct(
    command: &[&str],
    permission_profile: &PermissionProfile,
    allow_network_for_proxy: bool,
    env: HashMap<String, String>,
    timeout_ms: u64,
) -> Output {
    let mut command =
        linux_sandbox_command(command, permission_profile, allow_network_for_proxy, env);
    tokio::time::timeout(Duration::from_millis(timeout_ms), command.output())
        .await
        .expect("sandbox command should not time out")
        .expect("sandbox command should execute")
}

fn linux_sandbox_command(
    command: &[&str],
    permission_profile: &PermissionProfile,
    allow_network_for_proxy: bool,
    env: HashMap<String, String>,
) -> Command {
    linux_sandbox_command_with_options(
        command,
        permission_profile,
        allow_network_for_proxy.then_some("{}"),
        env,
        &[],
    )
}

fn linux_sandbox_command_with_options(
    command: &[&str],
    permission_profile: &PermissionProfile,
    managed_network: Option<&str>,
    env: HashMap<String, String>,
    options: &[&str],
) -> Command {
    let cwd = std::env::current_dir().expect("current directory should exist");
    let mut cmd = linux_sandbox_launcher(&cwd, permission_profile, managed_network, env);
    cmd.args(options).arg("--").args(command);
    cmd
}

fn linux_sandbox_launcher(
    cwd: &Path,
    permission_profile: &PermissionProfile,
    managed_network: Option<&str>,
    env: HashMap<String, String>,
) -> Command {
    let permission_profile_json =
        serde_json::to_string(permission_profile).expect("permission profile should serialize");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nova-linux-sandbox"));
    cmd.arg("--sandbox-policy-cwd")
        .arg(cwd)
        .arg("--permission-profile")
        .arg(permission_profile_json)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(context) = managed_network {
        cmd.args(["--managed-network", context]);
    }
    cmd
}

#[tokio::test]
async fn transparent_tcp_rejects_incompatible_options_and_untrusted_proxy_ports() {
    let incompatible = "transparent TCP requires managed networking, bubblewrap, and procfs";
    let untrusted = "outside the managed sandbox context";
    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("ALL_PROXY".into(), "socks5h://127.0.0.1:32101".into());
    for (context, extra, reason) in [
        (None, None, incompatible),
        (Some("{}"), Some("--use-legacy-landlock"), incompatible),
        (Some("{}"), Some("--inherit-pid-namespace"), untrusted),
        (Some("{}"), Some("--no-proc"), incompatible),
        (Some("{}"), None, untrusted),
        (Some(r#"{"loopbackPorts":[32102]}"#), None, untrusted),
    ] {
        let mut options = vec!["--transparent-tcp"];
        options.extend(extra);
        let output = linux_sandbox_command_with_options(
            &["true"],
            &PermissionProfile::read_only(),
            context,
            env.clone(),
            &options,
        )
        .output()
        .await
        .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    }
}

#[tokio::test]
async fn sandboxed_commands_have_a_seccomp_filtered_namespace_reaper() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bubblewrap is unavailable");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);

    assert_seccomp_filtered_namespace_reaper(
        &PermissionProfile::read_only(),
        /*allow_network_for_proxy*/ false,
        env,
    )
    .await;
}

#[tokio::test]
async fn managed_proxy_commands_have_a_seccomp_filtered_namespace_reaper() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());

    for permission_profile in [PermissionProfile::read_only(), PermissionProfile::Disabled] {
        assert_seccomp_filtered_namespace_reaper(
            &permission_profile,
            /*allow_network_for_proxy*/ true,
            env.clone(),
        )
        .await;
    }
}

async fn assert_seccomp_filtered_namespace_reaper(
    permission_profile: &PermissionProfile,
    allow_network_for_proxy: bool,
    env: HashMap<String, String>,
) {
    let inherited_seccomp_filters = std::fs::read_to_string("/proc/self/status")
        .expect("test process status should be readable")
        .lines()
        .find_map(|line| line.strip_prefix("Seccomp_filters:"))
        .and_then(|count| count.trim().parse::<usize>().ok())
        .expect("test process status should expose its seccomp filter count");

    let output = run_linux_sandbox_direct(
        &[
            "bash",
            "-c",
            "if [ \"$(readlink /proc/1/ns/pid 2>/dev/null)\" != \"$(readlink /proc/self/ns/pid 2>/dev/null)\" ]; then printf 'namespace proc unavailable\\n'; exit 0; fi; printf '%s\\n' \"$PPID\"; awk '$1 == \"Seccomp:\" && FNR == NR { print $2 } $1 == \"Seccomp_filters:\" { print $2 }' /proc/1/status /proc/self/status",
        ],
        permission_profile,
        allow_network_for_proxy,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        output.status.success(),
        true,
        "sandboxed command should execute; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    if output.stdout == b"namespace proc unavailable\n" {
        eprintln!("skipping namespace reaper check: a namespaced proc mount is unavailable");
        return;
    }
    let expected_filter_count = inherited_seccomp_filters + 1;
    assert_eq!(
        output.stdout,
        format!("1\n2\n{expected_filter_count}\n{expected_filter_count}\n").as_bytes()
    );
}

#[tokio::test]
async fn namespace_reaper_collects_orphaned_descendants() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bubblewrap is unavailable");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);

    let output = run_linux_sandbox_direct(
        &[
            "bash",
            "-c",
            "if [ \"$(readlink /proc/1/ns/pid 2>/dev/null)\" != \"$(readlink /proc/self/ns/pid 2>/dev/null)\" ]; then printf 'namespace proc unavailable\\n'; exit 0; fi; orphan=$(bash -c 'sleep 0.05 </dev/null >/dev/null 2>&1 & printf \"%s\\n\" \"$!\"'); for _ in $(seq 1 100); do if [ ! -e \"/proc/$orphan\" ]; then printf 'orphan reaped\\n'; exit 0; fi; sleep 0.01; done; exit 1",
        ],
        &PermissionProfile::read_only(),
        /*allow_network_for_proxy*/ false,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        output.status.success(),
        true,
        "namespace init should reap orphaned descendants; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    if output.stdout == b"namespace proc unavailable\n" {
        eprintln!("skipping orphan reaping check: a namespaced proc mount is unavailable");
        return;
    }
    assert_eq!(output.stdout, b"orphan reaped\n");
}

// 对位 codex 3d86e43b07 `linux-sandbox/tests/suite/managed_proxy.rs`
// `proc_mount_denial_preserves_legacy_fallback_and_explicit_pid_inheritance`
// 双变体：older bubblewrap（/newroot/proc）与 bubblewrap 0.12（/proc）。
#[test_case::test_case("/newroot/proc"; "older bubblewrap")]
#[test_case::test_case("/proc"; "bubblewrap 0.12")]
#[tokio::test]
async fn proc_mount_denial_preserves_legacy_fallback_and_explicit_pid_inheritance(
    destination: &str,
) {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bubblewrap is unavailable");
        return;
    }

    let Some(system_bwrap) = nova_exec_server_sandboxing::find_system_bwrap_in_path(
        &PermissionProfile::read_only().file_system_sandbox_policy(),
        &std::env::current_dir().expect("current directory"),
    ) else {
        eprintln!("skipping PID namespace test: no system bubblewrap is available");
        return;
    };
    let tempdir = tempfile::tempdir().expect("create PID namespace fixture");
    let wrapper = tempdir.path().join("bwrap");
    nova_exec_server_utils_cargo_bin::write_executable(
        &wrapper,
        r#"#!/bin/sh
for arg in "$@"; do
    [ "$arg" = "--" ] && break
    if [ "$arg" = "--proc" ]; then
        printf '%s\n' "bwrap: Can't mount proc on $NOVA_TEST_PROC_DESTINATION: Operation not permitted" >&2
        exit 1
    fi
done
exec "$NOVA_TEST_REAL_BWRAP" "$@"
"#,
    )
    .expect("write proc-denying bubblewrap wrapper");
    let protected_file = tempdir.path().join("protected");
    std::fs::write(&protected_file, "original").expect("write protected file");
    let pid_namespace = std::fs::read_link("/proc/self/ns/pid").expect("read caller PID namespace");
    let probe = r#"
set -eu
printf 'command started\n'
IFS=' ' read -r proc_pid rest < /proc/self/stat
test "$$" = "$proc_pid"
test "$(readlink /proc/self/ns/pid)" = "$NOVA_TEST_PID_NAMESPACE"
sleep 30 &
child=$!
trap 'kill "$child"; wait "$child" || :' EXIT
IFS=' ' read -r proc_pid rest < "/proc/$child/stat"
test "$child" = "$proc_pid"
if (printf changed > "$NOVA_TEST_PROTECTED_FILE") 2>/dev/null; then exit 1; fi
test "$(readlink /proc/self/ns/user)" != "$NOVA_TEST_USER_NAMESPACE"
test "$(readlink /proc/self/ns/ipc)" != "$NOVA_TEST_IPC_NAMESPACE"
test "$(readlink /proc/self/ns/net)" != "$NOVA_TEST_NET_NAMESPACE"
while read -r key value rest; do
    case "$key" in
        CapEff:) test "$value" = 0000000000000000 ;;
        NoNewPrivs:) test "$value" = 1 ;;
        Seccomp:) test "$value" = 2 ;;
    esac
done < /proc/self/status
printf 'consistent PIDs; restrictions preserved\n'
"#;

    let legacy_probe = r#"
set -eu
printf 'command started\n'
IFS=' ' read -r proc_pid rest < /proc/self/stat
test "$$" != "$proc_pid"
printf 'legacy proc fallback\n'
"#;

    // Both modes still run when proc mounts are denied. Only explicit inheritance
    // makes process IDs match the inherited proc view.
    for inherit_pid_namespace in [false, true] {
        let mut env = create_env_from_core_vars();
        strip_proxy_env(&mut env);
        let original_path = env.get("PATH").cloned().unwrap_or_default();
        env.insert(
            "PATH".to_string(),
            format!("{}:{original_path}", tempdir.path().display()),
        );
        env.insert(
            "NOVA_TEST_REAL_BWRAP".to_string(),
            system_bwrap.display().to_string(),
        );
        env.insert(
            "NOVA_TEST_PROC_DESTINATION".to_string(),
            destination.to_string(),
        );
        env.insert(
            "NOVA_TEST_PID_NAMESPACE".to_string(),
            pid_namespace.display().to_string(),
        );
        env.insert(
            "NOVA_TEST_PROTECTED_FILE".to_string(),
            protected_file.display().to_string(),
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_nova-linux-sandbox"));
        command
            .arg("--sandbox-policy-cwd")
            .arg(std::env::current_dir().expect("current directory should exist"))
            .arg("--permission-profile")
            .arg(serde_json::to_string(&PermissionProfile::read_only()).unwrap());
        for namespace in ["user", "ipc", "net"] {
            env.insert(
                format!("NOVA_TEST_{}_NAMESPACE", namespace.to_uppercase()),
                std::fs::read_link(format!("/proc/self/ns/{namespace}"))
                    .unwrap()
                    .display()
                    .to_string(),
            );
        }
        if inherit_pid_namespace {
            command.arg("--inherit-pid-namespace");
        }
        let probe = if inherit_pid_namespace {
            probe
        } else {
            legacy_probe
        };
        command
            .args(["--", "/bin/sh", "-c", probe])
            .env_clear()
            .envs(env)
            .kill_on_drop(true);
        let output =
            tokio::time::timeout(Duration::from_millis(NETWORK_TIMEOUT_MS), command.output())
                .await
                .expect("proc probe should not time out")
                .expect("proc probe should execute");
        assert!(
            output.status.success(),
            "stdout={}; stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.stdout,
            if inherit_pid_namespace {
                b"command started\nconsistent PIDs; restrictions preserved\n".as_slice()
            } else {
                b"command started\nlegacy proc fallback\n".as_slice()
            }
        );
        assert_eq!(
            std::fs::read_to_string(&protected_file).unwrap(),
            "original"
        );
    }
}

#[tokio::test]
async fn unsupported_system_bwrap_falls_back_to_bundled_bwrap() {
    if option_env!("NOVA_EXEC_SERVER_BWRAP_SHA256")
        .is_some_and(|digest| digest.chars().any(|character| character != '0'))
    {
        eprintln!("skipping system bwrap fallback test: bundled binaries require a release digest");
        return;
    }

    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bubblewrap is unavailable");
        return;
    }

    // 对位 codex 7aa8f51049：`find_system_bwrap_in_path` 需要策略与 cwd 两参。
    let Some(system_bwrap) = nova_exec_server_sandboxing::find_system_bwrap_in_path(
        &PermissionProfile::read_only().file_system_sandbox_policy(),
        &std::env::current_dir().expect("current directory"),
    ) else {
        eprintln!("skipping system bwrap fallback test: no system bubblewrap is available");
        return;
    };

    let tempdir = tempfile::tempdir().expect("create isolated sandbox installation");
    let sandbox_executable = tempdir.path().join("nova-linux-sandbox");
    let original_executable = env!("CARGO_BIN_EXE_nova-linux-sandbox");
    if std::fs::hard_link(original_executable, &sandbox_executable).is_err() {
        std::fs::copy(original_executable, &sandbox_executable).expect("copy sandbox executable");
    }

    let resources_dir = tempdir.path().join("nova-resources");
    std::fs::create_dir(&resources_dir).expect("create bundled resource directory");
    std::os::unix::fs::symlink(&system_bwrap, resources_dir.join("bwrap"))
        .expect("install bundled bubblewrap");

    let system_dir = tempdir.path().join("system");
    std::fs::create_dir(&system_dir).expect("create fake system binary directory");
    let unsupported_bwrap = system_dir.join("bwrap");
    std::fs::write(
        &unsupported_bwrap,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then printf '%s\\n' '--perms'; exit 0; fi\nexit 91\n",
    )
    .expect("write unsupported system bubblewrap");
    std::fs::set_permissions(&unsupported_bwrap, std::fs::Permissions::from_mode(0o755))
        .expect("make unsupported system bubblewrap executable");

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    let original_path = env.get("PATH").cloned().unwrap_or_default();
    env.insert(
        "PATH".to_string(),
        format!("{}:{original_path}", system_dir.display()),
    );

    let cwd = std::env::current_dir().expect("current directory should exist");
    let permission_profile =
        serde_json::to_string(&PermissionProfile::read_only()).expect("serialize profile");
    let output = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        Command::new(&sandbox_executable)
            .args([
                "--sandbox-policy-cwd",
                cwd.to_str().expect("UTF-8 current directory"),
                "--permission-profile",
                &permission_profile,
                "--",
                "bash",
                "-c",
                "printf 'bundled fallback\\n'",
            ])
            .current_dir(&cwd)
            .env_clear()
            .envs(env)
            .output(),
    )
    .await
    .expect("bundled bubblewrap should not time out")
    .expect("sandbox command should execute");

    assert_eq!(
        output.status.success(),
        true,
        "unsupported system bubblewrap should fall back to bundled bubblewrap; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"bundled fallback\n");
}

#[tokio::test]
async fn managed_proxy_full_filesystem_uses_minimal_dev_nodes() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let host_dev = std::fs::metadata("/dev").expect("host /dev should exist");
    let host_dev_id = format!("{}:{}", host_dev.dev(), host_dev.ino());
    let shared_memory_file = match NamedTempFile::new_in("/dev/shm") {
        Ok(file) => {
            std::fs::write(file.path(), "host-before").expect("seed /dev/shm file");
            Some(file)
        }
        Err(err) => {
            eprintln!("skipping /dev/shm interoperability check: {err}");
            None
        }
    };

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());
    if let Some(file) = &shared_memory_file {
        env.insert(
            "NOVA_TEST_SHM_PATH".to_string(),
            file.path().to_string_lossy().into_owned(),
        );
    }

    let output = run_linux_sandbox_direct(
        &[
            "bash",
            "-c",
            concat!(
                "set -e; ",
                "for node in null zero urandom; do test -c \"/dev/$node\"; done; ",
                "printf test >/dev/null; ",
                "head -c 1 /dev/zero >/dev/null; ",
                "head -c 1 /dev/urandom >/dev/null; ",
                "if command -v python3 >/dev/null 2>&1; then ",
                "python3 -c 'import os; assert len(os.urandom(16)) == 16'; ",
                "fi; ",
                "if [ -n \"${NOVA_TEST_SHM_PATH:-}\" ]; then ",
                "test \"$(cat \"$NOVA_TEST_SHM_PATH\")\" = host-before; ",
                "printf sandbox-after >\"$NOVA_TEST_SHM_PATH\"; ",
                "fi; ",
                "stat -c '%d:%i' /dev",
            ),
        ],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        output.status.success(),
        true,
        "standard devices should be usable; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(
        String::from_utf8_lossy(&output.stdout).trim(),
        host_dev_id,
        "/dev should be synthetic rather than inherited from the host"
    );
    if let Some(file) = shared_memory_file {
        assert_eq!(
            std::fs::read_to_string(file.path()).expect("read /dev/shm file"),
            "sandbox-after"
        );
    }
}

#[tokio::test]
async fn managed_proxy_bridges_release_command_output_after_exit() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());

    let output = run_linux_sandbox_direct(
        &["bash", "-c", "printf 'bridge output closed\\n'"],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(output.status.success(), true);
    assert_eq!(output.stdout, b"bridge output closed\n");
}

/// 对位 codex 645b683a9e `approved_command_with_denied_reads_preserves_standard_devices`。
#[tokio::test]
async fn approved_command_with_denied_reads_preserves_standard_devices() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bubblewrap is unavailable");
        return;
    }
    let files = tempfile::tempdir().unwrap();
    let denied = files.path().join("secret");
    let output_file = files.path().join("output");
    std::fs::write(&denied, "secret").unwrap();
    let mut filesystem = FileSystemSandboxPolicy::read_only();
    filesystem.entries.push(FileSystemSandboxEntry::new(
        AbsolutePathBuf::try_from(denied.clone()).unwrap().into(),
        FileSystemAccessMode::Deny,
    ));
    let cwd = AbsolutePathBuf::try_from(std::env::current_dir().unwrap())
        .unwrap()
        .into();
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: Some(&[]),
    };
    let profile = PermissionProfile::from_runtime_permissions(
        &filesystem.for_approved_command(&context),
        NetworkSandboxPolicy::Restricted,
    );
    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert(
        "NOVA_TEST_DENIED".into(),
        denied.to_string_lossy().into_owned(),
    );
    env.insert(
        "NOVA_TEST_OUTPUT".into(),
        output_file.to_string_lossy().into_owned(),
    );
    let output = run_linux_sandbox_direct(
        &["bash", "-c", concat!(
            "set -e; printf test >/dev/null; ",
            "head -c 1 /dev/zero >/dev/null; head -c 1 /dev/urandom >/dev/null; ",
            "printf sink >\"$NOVA_TEST_OUTPUT\"; test \"$(cat \"$NOVA_TEST_OUTPUT\")\" = sink; ",
            "if cat \"$NOVA_TEST_DENIED\" >\"$NOVA_TEST_OUTPUT\" 2>&1; then exit 1; fi; ",
            "grep -q 'Permission denied' \"$NOVA_TEST_OUTPUT\"",
        )],
        &profile, /*allow_network_for_proxy*/ false, env, NETWORK_TIMEOUT_MS,
    ).await;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn managed_proxy_readiness_survives_closed_standard_descriptors() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());

    let mut command = linux_sandbox_command(
        &["bash", "-c", "true"],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
    );
    unsafe {
        command.pre_exec(|| {
            libc::close(libc::STDIN_FILENO);
            libc::close(libc::STDOUT_FILENO);
            Ok(())
        });
    }

    let output = tokio::time::timeout(Duration::from_millis(NETWORK_TIMEOUT_MS), command.output())
        .await
        .expect("sandbox command should not time out")
        .expect("sandbox command should execute");

    assert_eq!(
        output.status.success(),
        true,
        "managed proxy readiness should survive closed standard descriptors; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn managed_proxy_mode_fails_closed_without_proxy_env() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);

    let output = run_linux_sandbox_direct(
        &["bash", "-c", "true"],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(output.status.success(), false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("managed proxy mode requires proxy environment variables"),
        "expected fail-closed managed-proxy message, got stderr: {stderr}"
    );
}

#[tokio::test]
async fn managed_proxy_mode_routes_through_bridge_and_blocks_direct_egress() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind proxy listener");
    let proxy_port = listener
        .local_addr()
        .expect("proxy listener local addr")
        .port();
    let (request_tx, request_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept proxy connection");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set read timeout");
        let mut buf = [0_u8; 4096];
        let read = stream.read(&mut buf).expect("read proxy request");
        let request = String::from_utf8_lossy(&buf[..read]).to_string();
        request_tx.send(request).expect("send proxy request");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
            .expect("write proxy response");
    });

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert(
        "HTTP_PROXY".to_string(),
        format!("http://127.0.0.1:{proxy_port}"),
    );
    env.insert(
        "WSS_PROXY".to_string(),
        format!("http://127.0.0.1:{proxy_port}"),
    );

    let sandbox_helper_dir = std::path::Path::new(env!("CARGO_BIN_EXE_nova-linux-sandbox"))
        .parent()
        .expect("sandbox helper should have a parent");
    let file_system_sandbox_policy =
        FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        }])
        .with_additional_readable_roots(
            std::env::current_dir()
                .expect("current directory should exist")
                .as_path(),
            &[AbsolutePathBuf::try_from(sandbox_helper_dir).expect("absolute helper dir")],
        );
    let permission_profile = PermissionProfile::from_runtime_permissions(
        &file_system_sandbox_policy,
        NetworkSandboxPolicy::Restricted,
    );

    let routed_output = run_linux_sandbox_direct(
        &[
            "bash",
            "-c",
            "proxy=\"${WSS_PROXY#*://}\"; host=\"${proxy%%:*}\"; port=\"${proxy##*:}\"; exec 3<>/dev/tcp/${host}/${port}; printf 'GET http://example.com/ HTTP/1.1\\r\\nHost: example.com\\r\\n\\r\\n' >&3; IFS= read -r line <&3; printf '%s\\n' \"$line\"",
        ],
        &permission_profile,
        /*allow_network_for_proxy*/ true,
        env.clone(),
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        routed_output.status.success(),
        true,
        "expected routed command to execute successfully; status={:?}; stdout={}; stderr={}",
        routed_output.status.code(),
        String::from_utf8_lossy(&routed_output.stdout),
        String::from_utf8_lossy(&routed_output.stderr)
    );
    let stdout = String::from_utf8_lossy(&routed_output.stdout);
    assert!(
        stdout.contains("HTTP/1.1 200 OK"),
        "expected bridge-routed proxy response, got stdout: {stdout}"
    );

    let request = request_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("expected proxy request");
    assert!(
        request.contains("GET http://example.com/ HTTP/1.1"),
        "expected HTTP proxy absolute-form request, got request: {request}"
    );

    let direct_egress_output = run_linux_sandbox_direct(
        &["bash", "-c", "echo hi > /dev/tcp/192.0.2.1/80"],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;
    assert_eq!(direct_egress_output.status.success(), false);
}

#[tokio::test]
async fn managed_proxy_mode_denies_af_unix_socket_but_allows_socketpair() {
    if let Some(skip_reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {skip_reason}");
        return;
    }

    let python_available = Command::new("bash")
        .arg("-c")
        .arg("command -v python3 >/dev/null")
        .status()
        .await
        .expect("python3 probe should execute")
        .success();
    if !python_available {
        eprintln!("skipping managed proxy AF_UNIX test: python3 is unavailable");
        return;
    }

    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string());

    let output = run_linux_sandbox_direct(
        &[
            "python3",
            "-c",
            "import socket,sys\ntry:\n    socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\nexcept PermissionError:\n    pass\nexcept OSError:\n    sys.exit(2)\nelse:\n    sys.exit(1)\nleft,right = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)\nleft.sendall(b'ok')\nif right.recv(2) != b'ok':\n    sys.exit(3)\n",
        ],
        &PermissionProfile::Disabled,
        /*allow_network_for_proxy*/ true,
        env,
        NETWORK_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        output.status.code(),
        Some(0),
        "expected AF_UNIX socket creation to be denied and socketpair to work; status={:?}; stdout={}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs as the model-controlled command, after the trusted listener handoff.
#[test]
#[ignore = "invoked inside the managed proxy sandbox"]
fn handoff_client() {
    let Ok(label) = std::env::var("NOVA_TEST_HANDOFF_LABEL") else {
        return;
    };
    assert!(std::env::var_os(PROXY_ATTRIBUTION_TOKEN_ENV_KEY).is_none());
    let inherited_sockets = std::fs::read_dir("/proc/self/fd")
        .expect("enumerate inherited descriptors")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let target = std::fs::read_link(entry.path()).ok()?;
            target
                .to_string_lossy()
                .starts_with("socket:")
                .then(|| (entry.file_name(), target))
        })
        .collect::<Vec<_>>();
    assert_eq!(inherited_sockets, Vec::new(), "privileged socket leaked");

    let shared = std::env::var("NOVA_TEST_HANDOFF_SHARED").expect("shared directory");
    let shared = Path::new(&shared);
    let peer = std::env::var("NOVA_TEST_HANDOFF_PEER").expect("peer label");
    std::fs::write(shared.join(&label), b"ready").expect("announce sandbox readiness");
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    while !shared.join(&peer).exists() {
        assert!(Instant::now() < deadline, "peer sandbox did not start");
        std::thread::sleep(Duration::from_millis(/*millis*/ 10));
    }

    let http =
        Url::parse(&std::env::var("HTTP_PROXY").expect("HTTP proxy")).expect("parse HTTP proxy");
    let https =
        Url::parse(&std::env::var("HTTPS_PROXY").expect("HTTPS proxy")).expect("parse HTTPS proxy");
    let other =
        Url::parse(&std::env::var("ALL_PROXY").expect("other proxy")).expect("parse other proxy");
    for (route, proxy) in [("http", http), ("https", https), ("all", other)] {
        let endpoint = (
            proxy.host_str().expect("proxy host"),
            proxy.port().expect("proxy port"),
        );
        let mut stream = TcpStream::connect(endpoint).expect("connect through handoff listener");
        stream
            .set_read_timeout(Some(OPERATION_TIMEOUT))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(OPERATION_TIMEOUT))
            .expect("write timeout");
        let expected = format!("{label}/{route}");
        stream
            .write_all(expected.as_bytes())
            .expect("send route marker");
        stream.shutdown(Shutdown::Write).expect("finish request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read routed reply");
        assert_eq!(response, expected);
    }
    println!("handoff routes verified for {label}");
}

/// Both filesystem policies must preserve route identity across concurrent launches.
#[tokio::test]
async fn handoff_isolates_concurrent_endpoints_and_closes_privileged_descriptors() {
    if let Some(reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {reason}");
        return;
    }

    let shared = tempfile::tempdir_in("/tmp").expect("shared writable test directory");
    let test_executable = std::env::current_exe().expect("integration test executable");
    let test_executable = test_executable.to_str().expect("UTF-8 executable path");
    // nova 套件文件即集成测试 crate 根（无模块前缀）——selector 直接用测试名
    // （codex 侧经 module_path 拆前缀，因其套件挂在 tests/all.rs 的 mod 下）
    let client_test = "handoff_client".to_string();
    let mut commands = Vec::new();
    let mut servers = Vec::new();
    for (label, peer, profile) in [
        ("first", "second", PermissionProfile::workspace_write()),
        ("second", "first", PermissionProfile::Disabled),
    ] {
        let mut env = create_env_from_core_vars();
        strip_proxy_env(&mut env);
        env.insert(
            PROXY_ATTRIBUTION_TOKEN_ENV_KEY.to_string(),
            format!("handoff-{label}"),
        );
        env.insert("NOVA_TEST_HANDOFF_LABEL".to_string(), label.to_string());
        env.insert("NOVA_TEST_HANDOFF_PEER".to_string(), peer.to_string());
        env.insert(
            "NOVA_TEST_HANDOFF_SHARED".to_string(),
            shared.path().to_string_lossy().into_owned(),
        );

        for (routes, keys) in [
            (&["http", "https"][..], &["HTTP_PROXY", "HTTPS_PROXY"][..]),
            (&["all"][..], &["ALL_PROXY"][..]),
        ] {
            let listener =
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("local proxy listener");
            let endpoint = listener.local_addr().expect("proxy endpoint");
            for key in keys {
                env.insert((*key).to_string(), format!("http://{endpoint}"));
            }
            listener
                .set_nonblocking(/*nonblocking*/ true)
                .expect("bounded accept");
            servers.push(std::thread::spawn(move || {
                for route in routes {
                    let deadline = Instant::now() + OPERATION_TIMEOUT;
                    let (mut stream, _) = loop {
                        match listener.accept() {
                            Ok(connection) => break connection,
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(Instant::now() < deadline, "proxy request timed out");
                                std::thread::sleep(Duration::from_millis(/*millis*/ 10));
                            }
                            Err(error) => panic!("accept proxy request: {error}"),
                        }
                    };
                    stream
                        .set_read_timeout(Some(OPERATION_TIMEOUT))
                        .expect("read timeout");
                    stream
                        .set_write_timeout(Some(OPERATION_TIMEOUT))
                        .expect("write timeout");
                    let marker = format!("{label}/{route}");
                    let mut expected = Vec::new();
                    write_attribution_frame(&mut expected, &format!("handoff-{label}"))
                        .expect("expected attribution frame");
                    expected.extend_from_slice(marker.as_bytes());
                    let mut request = Vec::new();
                    stream
                        .read_to_end(&mut request)
                        .expect("read attributed marker");
                    assert_eq!(request, expected);
                    stream
                        .write_all(marker.as_bytes())
                        .expect("reply with route marker");
                }
            }));
        }

        let mut command = linux_sandbox_command(
            &[
                test_executable,
                "--exact",
                &client_test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ],
            &profile,
            /*allow_network_for_proxy*/ true,
            env,
        );
        command.kill_on_drop(true);
        commands.push(command);
    }

    let mut second = commands.pop().expect("second sandbox command");
    let mut first = commands.pop().expect("first sandbox command");
    let outputs = tokio::time::timeout(SANDBOX_TIMEOUT, async {
        tokio::join!(first.output(), second.output())
    })
    .await
    .expect("concurrent sandboxes should finish and release output");
    for (label, output) in [("first", outputs.0), ("second", outputs.1)] {
        let output = output.expect("run sandbox");
        assert_eq!(
            output.status.success(),
            true,
            "{label} sandbox failed; stdout={}; stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("handoff routes verified for {label}"))
        );
    }
    for server in servers {
        server.join().expect("proxy responder should succeed");
    }
}

#[tokio::test]
async fn cancelling_sandbox_closes_active_proxy_connection() {
    if let Some(reason) = managed_proxy_skip_reason().await {
        eprintln!("skipping managed proxy test: {reason}");
        return;
    }

    for profile in [
        PermissionProfile::workspace_write(),
        PermissionProfile::Disabled,
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("local proxy listener");
        listener
            .set_nonblocking(/*nonblocking*/ true)
            .expect("bounded accept");
        let mut env = create_env_from_core_vars();
        strip_proxy_env(&mut env);
        env.remove(PROXY_ATTRIBUTION_TOKEN_ENV_KEY);
        env.insert(
            "HTTP_PROXY".to_string(),
            format!("http://{}", listener.local_addr().expect("proxy endpoint")),
        );
        let mut command = linux_sandbox_command(
            &[
                "bash",
                "-c",
                concat!(
                    "set -eu; proxy=${HTTP_PROXY#*://}; ",
                    "exec 3<>/dev/tcp/${proxy%:*}/${proxy##*:}; ",
                    "printf ready >&3; IFS= read -r response <&3",
                ),
            ],
            &profile,
            /*allow_network_for_proxy*/ true,
            env,
        );
        command.kill_on_drop(true);
        let mut child = command.spawn().expect("launch sandbox");
        let (mut upstream, _) = tokio::time::timeout(OPERATION_TIMEOUT, async {
            loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(Duration::from_millis(/*millis*/ 10)).await;
                    }
                    Err(error) => panic!("accept proxy connection: {error}"),
                }
            }
        })
        .await
        .expect("sandbox should establish its proxy connection");
        upstream
            .set_read_timeout(Some(OPERATION_TIMEOUT))
            .expect("bounded read");
        let mut ready = [0; 5];
        upstream
            .read_exact(&mut ready)
            .expect("read client readiness");
        assert_eq!(ready, *b"ready");

        child.start_kill().expect("cancel sandbox");
        let output = tokio::time::timeout(OPERATION_TIMEOUT, child.wait_with_output())
            .await
            .expect("cancelled sandbox should release output")
            .expect("wait for cancelled sandbox");
        assert_eq!(output.status.success(), false);
        assert_eq!(
            upstream
                .read(&mut [0])
                .expect("host bridge should close its active connection"),
            0,
            "cancelling the sandbox must stop its host bridge"
        );
    }
}

/// 显式 unix socket 授予保持托管代理网络隔离（移植自 codex 99914f4950
/// tests/suite/managed_proxy_unix_sockets_tests.rs；nova 套件为单文件集成测试，
/// 内联为子模块，字段名适配 nova 形状）。
mod unix_sockets {
    use super::*;
    use nova_exec_server_network_proxy::ConfigReloader;
    use nova_exec_server_network_proxy::ConfigReloaderFuture;
    use nova_exec_server_network_proxy::ConfigState;
    use nova_exec_server_network_proxy::NetworkProxy;
    use nova_exec_server_network_proxy::NetworkProxyConfig;
    use nova_exec_server_network_proxy::NetworkProxyConstraints;
    use nova_exec_server_network_proxy::NetworkProxyState;
    use nova_exec_server_network_proxy::build_config_state;
    use pretty_assertions::assert_eq;
    use std::os::unix::net::UnixListener;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    struct TestConfigReloader(ConfigState);

    impl ConfigReloader for TestConfigReloader {
        fn source_label(&self) -> String {
            "managed proxy Unix socket test".to_string()
        }

        fn maybe_reload(&self) -> ConfigReloaderFuture<'_, Option<ConfigState>> {
            Box::pin(async { Ok(None) })
        }

        fn reload_now(&self) -> ConfigReloaderFuture<'_, ConfigState> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    #[tokio::test]
    async fn managed_proxy_allow_all_unix_sockets_preserves_network_isolation() {
        if let Some(reason) = managed_proxy_skip_reason().await {
            eprintln!("skipping managed proxy Unix socket test: {reason}");
            return;
        }
        if !Command::new("python3")
            .arg("--version")
            .output()
            .await
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("skipping managed proxy Unix socket test: python3 is unavailable");
            return;
        }

        let temp = tempfile::tempdir().expect("socket directory");
        let socket_path = temp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket_path).expect("host Unix listener");
        let mut control = UnixStream::connect(&socket_path).expect("host Unix control connection");
        let (mut control_peer, _) = listener.accept().expect("accept host Unix control");
        control.write_all(b"ok").expect("write host control");
        let mut control_payload = [0; 2];
        control_peer
            .read_exact(&mut control_payload)
            .expect("read host control");
        assert_eq!(control_payload, *b"ok");

        // Use another loopback address so the namespace's proxy listener cannot
        // collide with this host-only endpoint even if it selects the same port.
        let tcp_listener =
            TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).expect("host TCP listener");
        let tcp_addr = tcp_listener.local_addr().expect("host TCP address");
        let _tcp_control = TcpStream::connect(tcp_addr).expect("host TCP control connection");
        let _tcp_peer = tcp_listener.accept().expect("accept host TCP control");

        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + OPERATION_TIMEOUT * 2;
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(OPERATION_TIMEOUT))
                            .expect("set Unix read timeout");
                        let mut request = [0; 4];
                        stream.read_exact(&mut request).expect("read Unix request");
                        assert_eq!(request, *b"ping");
                        stream.write_all(b"pong").expect("write Unix response");
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "Unix request timed out");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("accept Unix request: {error}"),
                }
            }
        });

        let probe = r#"
import errno, socket, sys
path, port, mode = sys.argv[1:]
try:
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
except OSError as error:
    assert mode == 'deny' and error.errno == errno.EPERM, error
else:
    assert mode == 'allow', 'Unix socket unexpectedly allowed'
    with client:
        client.settimeout(2)
        client.connect(path)
        client.sendall(b'ping')
        assert client.recv(4, socket.MSG_WAITALL) == b'pong'
for address in [('127.0.0.2', int(port)), ('192.0.2.1', 80)]:
    try:
        connection = socket.create_connection(address, timeout=0.5)
    except OSError:
        pass
    else:
        connection.close()
        raise AssertionError(('direct network unexpectedly allowed', address))
for family in (socket.AF_NETLINK, getattr(socket, 'AF_VSOCK', 40)):
    try:
        unexpected = socket.socket(family, socket.SOCK_STREAM)
    except OSError as error:
        assert error.errno == errno.EPERM, (family, error)
    else:
        unexpected.close()
        raise AssertionError(('socket family unexpectedly allowed', family))
"#;
        let cwd = std::env::current_dir().expect("current directory");
        for (label, dangerously_allow_all_unix_sockets, allow_path) in [
            ("default denial", false, false),
            ("path grant stays restricted", false, true),
            ("explicit allow-all", true, false),
        ] {
            let mut env = create_env_from_core_vars();
            strip_proxy_env(&mut env);
            let mut config = NetworkProxyConfig {
                enabled: true,
                proxy_url: Some("http://127.0.0.1:9".to_string()),
                dangerously_allow_all_unix_sockets: Some(dangerously_allow_all_unix_sockets),
                ..Default::default()
            };
            if allow_path {
                config.set_allow_unix_sockets(vec![socket_path.to_string_lossy().into_owned()]);
            }
            let state = build_config_state(
                config,
                NetworkProxyConstraints::default(),
                nova_exec_server_network_proxy::Platform::native(),
            )
            .expect("valid managed network configuration");
            let network = NetworkProxy::builder()
                .state(Arc::new(NetworkProxyState::with_reloader(
                    state.clone(),
                    Arc::new(TestConfigReloader(state)),
                )))
                .managed_by_nova(/*managed_by_nova*/ false)
                .build()
                .await
                .expect("build managed network proxy");
            let prepared = network
                .prepare_for_optional_environment(env, /*environment_id*/ None)
                .expect("prepare managed network policy");
            let mut command = Command::new(env!("CARGO_BIN_EXE_nova-linux-sandbox"));
            command
                .arg("--sandbox-policy-cwd")
                .arg(&cwd)
                .arg("--permission-profile")
                .arg(serde_json::to_string(&PermissionProfile::Disabled).unwrap())
                .arg("--managed-network")
                .arg(serde_json::to_string(&prepared.sandbox_context).unwrap())
                .args(["--", "python3", "-c", probe])
                .arg(&socket_path)
                .arg(tcp_addr.port().to_string())
                .arg(if dangerously_allow_all_unix_sockets {
                    "allow"
                } else {
                    "deny"
                })
                .env_clear()
                .envs(prepared.env)
                .kill_on_drop(true);
            let output = tokio::time::timeout(OPERATION_TIMEOUT, command.output())
                .await
                .expect("Unix socket probe timed out")
                .expect("Unix socket probe should execute");
            assert!(
                output.status.success(),
                "{label}; stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        server.join().expect("Unix server should finish");
    }
}

// 对位上游 `linux-sandbox/tests/suite/managed_proxy.rs` 的 #[path] 子模块
// 挂载（与 landlock_suite 同款）：碎片是独立子模块文件，`//!` 与
// `use super::*` 天然合法；子目录避免被 cargo 自动发现为独立 test target。
#[path = "managed_proxy_parts/managed_proxy_bridge_lifecycle_tests.rs"]
mod bridge_lifecycle;
#[path = "managed_proxy_parts/managed_tcp.rs"]
mod managed_tcp;
